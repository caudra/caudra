//! Opening git repositories so that no object read can allocate without bound.
//!
//! A packed object can be stored as a chain of deltas over a base of any size, so even a small
//! object can take gigabytes to rebuild. Every repository opened here carries
//! `gitoxide.objects.allocLimit`, which gix checks against every size a loose object, a pack
//! entry, a delta chain or a delta result declares before it allocates for it, and refuses the
//! read with an allocation-limit error otherwise.
//!
//! Opening a repository reads files from its git directories before any object, and gix reads
//! each whole and without checking what it is, so a FIFO there blocks the open forever and a huge
//! file takes as much memory. [`open`] and [`discover`] first check every file gix reads to open
//! the repository it would pick, and refuse one that is not a regular file or is too large: the
//! repository's records, its alternates, the user's and the system's configuration and every
//! file their includes name, and its replace refs.
//!
//! The check is best effort, and misses a path gix spells differently (a symbolic link before a
//! `..`, `core.precomposeUnicode`), a repository whose `HEAD` cannot be read that discovery passes
//! over for one further up, a file that reports a size of 0 though it reads more, as files under
//! `/proc` do, and a file swapped in between the check and gix's read.

use std::collections::HashSet;
use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::iter;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use gix::bstr::{BStr, BString, ByteSlice};
use gix::config::path::interpolate::{Context, home_for_user};
use gix::config::{File as ConfigFile, Path as ConfigPath, Source};
use gix::discover::path::{from_gitdir_file, from_plain_file, from_plain_file_relative_to_file};
use gix::error::{Class, ResourceExhaustionKind, classify};
use gix::odb::alternate;
use gix::odb::find::Header;
use gix::open::{Options, Permissions};
use gix::path::RelativePath;
use gix::refs::Namespace;
use gix::refs::namespace::expand;
use gix::sec::Permission;
use gix::{Repository, ThreadSafeRepository};

#[cfg(debug_assertions)]
pub mod testing;

/// The most bytes one allocation for a git object may take. Rebuilding an object from a delta
/// holds its base, its result and the delta data at once, so this fits every object GitHub
/// accepts (100 MiB) rebuilt from a delta, twelve times the largest blob measured in this
/// repository (20.8 MiB) and in Godot's (16.6 MiB).
pub const MAX_OBJECT_ALLOCATION_BYTES: usize = 256 * 1024 * 1024;
/// The most deltas a header-checked read rebuilds an object through. gix bounds the memory of a
/// chain but not its length, and each link copies up to half the allocation limit, which took
/// 5.8 ms for each 64 MiB measured, so this keeps such a read under a minute. `git pack-objects` never writes a
/// longer chain, and the packs measured hold none past 50.
pub const MAX_DELTA_CHAIN: u32 = 4095;
/// Set in a debug build's environment, it has every repository opened here read objects without
/// gix's allocation limit, as gix 0.92 reads them, for tests of what else bounds a read.
#[cfg(debug_assertions)]
pub const UNBOUNDED_VARIABLE: &str = "WORKCELL_GIT_UNBOUNDED";
const ALLOC_LIMIT_KEY: &str = "gitoxide.objects.allocLimit";
const ALLOCATION_LIMIT: Class = Class::ResourceExhaustion(ResourceExhaustionKind::AllocationLimit);
const ALLOCATION_FAILURE: Class =
    Class::ResourceExhaustion(ResourceExhaustionKind::AllocationFailure);
/// `HEAD`, `commondir`, `gitdir`, a `.git` file and `alternates` each hold a ref or a few paths,
/// and gix already refuses a `commondir` or `gitdir` file past this size.
const MAX_POINTER_FILE_BYTES: u64 = 64 * KIB;
/// gix reads `config` and `config.worktree` whole, and this repository's config takes 2 KiB.
const MAX_CONFIG_BYTES: u64 = MIB;
/// gix maps a large `packed-refs` rather than reading it, and every ref of Godot's, pull
/// requests included, takes 4 MiB.
const MAX_PACKED_REFS_BYTES: u64 = 256 * MIB;
/// The most object directories gix reads objects from for one repository, its own included: gix
/// follows alternates without a depth limit, and git stops five deep.
const MAX_OBJECT_STORES: usize = 32;
/// The most entries gix reads from all of one repository's alternates files.
const MAX_ALTERNATE_ENTRIES: usize = 128;
/// How deep gix follows includes before it refuses the configuration, as git does.
const MAX_INCLUDE_DEPTH: u8 = 10;
/// The most includes the configuration gix reads for one repository may name, counting each as
/// often as it is named: gix reads an include each time it is named, so a file naming itself ten
/// times takes ten billion reads.
const MAX_CONFIG_INCLUDES: usize = 64;
/// The most entries gix may meet walking for one repository's replace refs: a repository replaces
/// a handful of objects, and gix reads each loose ref there whole.
const MAX_REPLACE_REF_ENTRIES: usize = 4096;
/// The most distinct replace ref bases and namespaces, the default base included, that the
/// environment and configuration of one repository may set: gix walks for every pair of them,
/// and git takes one of each.
const MAX_REPLACE_REF_NAMES: usize = 16;
/// The most bytes all those bases and namespaces may take.
const MAX_REPLACE_REF_NAME_BYTES: usize = 4 * KIB as usize;
const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const DOT_GIT: &str = ".git";
const HEAD: &str = "HEAD";
const COMMON_DIR_FILE: &str = "commondir";
const GIT_DIR_FILE: &str = "gitdir";
const OBJECTS: &str = "objects";
const REFS: &str = "refs";
const INFO: &str = "info";
const ALTERNATES: &str = "alternates";
const CONFIG: &str = "config";
const WORKTREE_CONFIG: &str = "config.worktree";
const PACKED_REFS: &str = "packed-refs";
const HOME_VARIABLE: &str = "HOME";
const XDG_CONFIG_HOME_VARIABLE: &str = "XDG_CONFIG_HOME";
const GIT_VARIABLE_PREFIX: &str = "GIT_";
#[cfg(unix)]
const NULL_DEVICE: &str = "/dev/null";
#[cfg(not(unix))]
const NULL_DEVICE: &str = "NUL";
const REPLACE_REF_BASE_VARIABLE: &str = "GIT_REPLACE_REF_BASE";
const NAMESPACE_VARIABLE: &str = "GIT_NAMESPACE";
const REPLACE_REF_BASE_KEY: &str = "gitoxide.objects.replaceRefBase";
const NAMESPACE_KEY: &str = "gitoxide.core.refsNamespace";
const DEFAULT_REPLACE_REF_BASE: &str = "refs/replace/";
const INCLUDE_SECTION: &str = "include";
const INCLUDE_IF_SECTION: &str = "includeIf";
const INCLUDE_PATH_KEY: &str = "path";

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("{} is not a regular file", .0.display())]
    NotRegularFile(PathBuf),
    #[error("{} is larger than {}", .path.display(), size(*.limit))]
    TooLarge { path: PathBuf, limit: u64 },
    #[error("{} borrows objects from more than {MAX_OBJECT_STORES} object directories", .0.display())]
    TooManyObjectStores(PathBuf),
    #[error("the alternates of {} name more than {MAX_ALTERNATE_ENTRIES} object directories", .0.display())]
    TooManyAlternates(PathBuf),
    #[error("the configuration that {} reads includes more than {MAX_CONFIG_INCLUDES} files", .0.display())]
    TooManyIncludes(PathBuf),
    #[error("{} holds more than {MAX_REPLACE_REF_ENTRIES} entries where replace refs are looked up", .0.display())]
    TooManyReplaceRefs(PathBuf),
    #[error("the configuration that {} reads sets more than {MAX_REPLACE_REF_NAMES} replace ref bases and namespaces, or more than {} of them", .0.display(), size(MAX_REPLACE_REF_NAME_BYTES as u64))]
    TooManyReplaceRefNames(PathBuf),
    #[error("{0}")]
    Git(#[from] gix::Error),
}

impl OpenError {
    /// Whether gix found no repository there.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Git(error) if error.is_not_found())
    }
}

/// `options` with every object read bounded by [`MAX_OBJECT_ALLOCATION_BYTES`]. It sets the
/// options' API configuration overrides, which outrank every configuration file.
pub fn bounded(options: Options) -> Options {
    #[cfg(debug_assertions)]
    if env::var_os(UNBOUNDED_VARIABLE).is_some() {
        return options;
    }
    options.config_overrides([format!("{ALLOC_LIMIT_KEY}={MAX_OBJECT_ALLOCATION_BYTES}")])
}

/// [`gix::open`] with every object read bounded and every file it opens with checked.
#[expect(
    clippy::disallowed_methods,
    reason = "the guarded open every other open goes through"
)]
pub fn open(path: impl Into<PathBuf>) -> Result<Repository, OpenError> {
    open_opts(path, Options::default())
}

/// [`gix::open_opts`] with every object read bounded and every file it opens with checked, as
/// `options.permissions` let gix read them. The check cannot see the CLI overrides and the
/// configuration paths `options` may set, which gix keeps private, so leave those unset.
#[expect(
    clippy::disallowed_methods,
    reason = "the guarded open every other open goes through"
)]
pub fn open_opts(path: impl Into<PathBuf>, options: Options) -> Result<Repository, OpenError> {
    let path = path.into();
    check_repository_at(&path, &Environment::current(&options.permissions))?;
    Ok(gix::open_opts(path, bounded(options))?)
}

/// [`gix::discover`] with every object read bounded and every file it opens with checked,
/// keeping the options gix picks for the repository's trust level, all of which permit
/// everything.
#[expect(
    clippy::disallowed_methods,
    reason = "the guarded discovery every other discovery goes through"
)]
pub fn discover(directory: &Path) -> Result<Repository, OpenError> {
    check_discovered(directory, &Environment::current(&Permissions::all()))?;
    let repository =
        ThreadSafeRepository::discover_opts(directory, Default::default(), |options, _| {
            bounded(options)
        })?;
    Ok(repository.into())
}

/// Checks the repository `gix::discover` picks: the first of `directory` and each folder above
/// it, physically and on the same file system, holding a `.git` or being one.
fn check_discovered(directory: &Path, environment: &Environment) -> Result<(), OpenError> {
    let Ok(start) = fs::metadata(directory) else {
        return Ok(());
    };
    let resolved = directory
        .canonicalize()
        .unwrap_or_else(|_| directory.to_path_buf());
    for folder in iter::once(directory).chain(resolved.ancestors().skip(1)) {
        if fs::metadata(folder).map_or(true, |metadata| device(&metadata) != device(&start)) {
            return Ok(());
        }
        if check_repository_at(folder, environment)? {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn device(metadata: &Metadata) -> Option<u64> {
    Some(metadata.dev())
}

#[cfg(not(unix))]
fn device(_: &Metadata) -> Option<u64> {
    None
}

/// Whether `metadata`, at `path`, is the null device's, as a global configuration set to it to
/// turn it off is.
#[cfg(unix)]
fn is_null_device(_: &Path, metadata: &Metadata) -> bool {
    metadata.file_type().is_char_device()
        && fs::metadata(NULL_DEVICE).is_ok_and(|null| null.rdev() == metadata.rdev())
}

#[cfg(not(unix))]
fn is_null_device(path: &Path, _: &Metadata) -> bool {
    path.as_os_str().eq_ignore_ascii_case(NULL_DEVICE)
}

/// Checks the files gix reads to open the repository at `folder`, from `folder/.git`, else
/// `folder` itself, answering whether gix finds one there.
fn check_repository_at(folder: &Path, environment: &Environment) -> Result<bool, OpenError> {
    let dot_git = (!folder.ends_with(DOT_GIT)).then(|| folder.join(DOT_GIT));
    for candidate in dot_git.iter().map(PathBuf::as_path).chain([folder]) {
        if let Some((private, common)) = git_dirs(candidate)? {
            check_git_dirs(&private, &common, environment)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// What gix reads from the process environment to open a repository with some permissions.
struct Environment {
    /// The configuration files gix reads before a repository's own: the installation's, the
    /// system's, and the user's.
    globals: Vec<PathBuf>,
    /// Configuration given by `GIT_CONFIG_COUNT` and the keys and values it numbers.
    variables: Option<ConfigFile>,
    follows_includes: bool,
    home: Option<PathBuf>,
    install_dir: Option<PathBuf>,
    replace_ref_base: Option<BString>,
    namespace: Option<BString>,
}

impl Environment {
    fn current(permissions: &Permissions) -> Self {
        Self {
            variables: permissions
                .config
                .env
                .then(|| ConfigFile::from_env(Default::default()).ok().flatten())
                .flatten(),
            ..Self::of(permissions, gix::path::env::var)
        }
    }

    /// The environment `var` describes, read as gix reads it with `permissions`.
    fn of(permissions: &Permissions, mut var: impl FnMut(&str) -> Option<OsString>) -> Self {
        let allowed = permissions.env;
        let mut permitted =
            |permission: Permission, name: &str| permission.check_opt(name).and_then(&mut var);
        let mut source_variable = |name: &str| {
            let permission = match name {
                HOME_VARIABLE => allowed.home,
                XDG_CONFIG_HOME_VARIABLE => allowed.xdg_config_home,
                git if git.starts_with(GIT_VARIABLE_PREFIX) => allowed.git_prefix,
                _ => Permission::Deny,
            };
            permitted(permission, name)
        };
        let config = permissions.config;
        let globals = [
            (Source::GitInstallation, config.git_binary),
            (Source::System, config.system),
            (Source::Git, config.git),
            (Source::User, config.user),
        ]
        .into_iter()
        .filter(|(_, read)| *read)
        .filter_map(|(source, _)| source.storage_location(&mut source_variable))
        .collect();
        let home = permitted(allowed.home, HOME_VARIABLE).map(PathBuf::from);
        let mut bytes = |permission, name| {
            permitted(permission, name)
                .and_then(|value| gix::path::os_string_into_bstring(value).ok())
        };
        Self {
            globals,
            variables: None,
            follows_includes: config.includes,
            home,
            install_dir: env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf)),
            replace_ref_base: bytes(allowed.objects, REPLACE_REF_BASE_VARIABLE),
            namespace: bytes(allowed.git_prefix, NAMESPACE_VARIABLE),
        }
    }

    fn interpolation(&self) -> Context<'_> {
        Context {
            git_install_dir: self.install_dir.as_deref(),
            home_dir: self.home.as_deref(),
            home_for_user: Some(home_for_user),
        }
    }
}

/// Checks the files gix reads to open the repository whose git directory is `private`, and whose
/// common one is `common`, in `environment`.
fn check_git_dirs(
    private: &Path,
    common: &Path,
    environment: &Environment,
) -> Result<(), OpenError> {
    check(&common.join(PACKED_REFS), MAX_PACKED_REFS_BYTES)?;
    let configs = read_configs(
        &[common.join(CONFIG), private.join(WORKTREE_CONFIG)],
        environment,
    )?;
    check_alternates(&common.join(OBJECTS))?;
    check_replace_refs(&[private, common], &configs, environment)
}

/// Checks every configuration file gix reads besides a repository's own, `locals`, and every file
/// an include in one of them names, however deep gix follows it, and answers them parsed. Every
/// include counts, whatever its condition, as many times as it is named.
fn read_configs(
    locals: &[PathBuf],
    environment: &Environment,
) -> Result<Vec<ConfigFile>, OpenError> {
    let mut pending = Vec::new();
    for path in environment.globals.iter().chain(locals) {
        if check(path, MAX_CONFIG_BYTES)? {
            pending.extend(parse_config(path).map(|file| (file, 0)));
        }
    }
    pending.extend(environment.variables.clone().map(|file| (file, 0)));
    let mut includes = 0;
    let mut read = Vec::new();
    while let Some((file, depth)) = pending.pop() {
        if environment.follows_includes && depth < MAX_INCLUDE_DEPTH {
            for path in included(&file, environment) {
                includes += 1;
                if includes > MAX_CONFIG_INCLUDES {
                    return Err(OpenError::TooManyIncludes(locals[0].clone()));
                }
                if check_included(&path)? {
                    pending.extend(parse_config(&path).map(|file| (file, depth + 1)));
                }
            }
        }
        read.push(file);
    }
    Ok(read)
}

fn parse_config(path: &Path) -> Option<ConfigFile> {
    ConfigFile::from_path_no_includes(path.to_path_buf(), Source::Local).ok()
}

/// The files `include.path` and every `includeIf.<condition>.path` of `file` name, resolved as
/// gix resolves them: interpolated, and a relative one from the folder of `file`.
fn included(file: &ConfigFile, environment: &Environment) -> Vec<PathBuf> {
    let folder = file.meta().path.as_deref().and_then(Path::parent);
    file.sections()
        .filter(|section| {
            let header = section.header();
            let name = match header.subsection_name() {
                None => INCLUDE_SECTION,
                Some(_) => INCLUDE_IF_SECTION,
            };
            header.name().eq_ignore_ascii_case(name.as_bytes())
        })
        .flat_map(|section| section.values(INCLUDE_PATH_KEY))
        .filter_map(|value| {
            let path = ConfigPath::from(value)
                .interpolate(environment.interpolation())
                .ok()?;
            match path.is_relative() {
                true => Some(folder?.join(path)),
                false => Some(path),
            }
        })
        .collect()
}

/// Checks an included configuration file, which gix passes over unless it is a regular file and
/// otherwise reads whole, answering whether gix reads it.
fn check_included(path: &Path) -> Result<bool, OpenError> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => check(path, MAX_CONFIG_BYTES),
        _ => Ok(false),
    }
}

/// Checks the loose refs gix reads to find replacement objects, those named by the replace ref
/// base under the namespace, in each git directory in `git_dirs`. Every base and namespace the
/// environment or a configuration file in `configs` sets counts, whether or not gix takes it or
/// uses replacements at all. Refuses more than [`MAX_REPLACE_REF_NAMES`] distinct bases and
/// namespaces, or [`MAX_REPLACE_REF_NAME_BYTES`] of them, before walking for each pair, and more
/// than [`MAX_REPLACE_REF_ENTRIES`] entries in the folders gix walks to find them.
fn check_replace_refs(
    git_dirs: &[&Path],
    configs: &[ConfigFile],
    environment: &Environment,
) -> Result<(), OpenError> {
    let values = |key: &'static str| {
        configs
            .iter()
            .flat_map(move |config| config.raw_values(key).unwrap_or_default())
    };
    let set_bases = environment
        .replace_ref_base
        .iter()
        .cloned()
        .chain(values(REPLACE_REF_BASE_KEY))
        .map(|base| (base, true));
    let set_namespaces = environment
        .namespace
        .iter()
        .cloned()
        .chain(values(NAMESPACE_KEY))
        .map(|namespace| (namespace, false));
    let mut bases = HashSet::from([BString::from(DEFAULT_REPLACE_REF_BASE)]);
    let mut namespaces = HashSet::new();
    let mut bytes = DEFAULT_REPLACE_REF_BASE.len();
    for (name, is_base) in set_bases.chain(set_namespaces) {
        let size = name.len();
        let added = match is_base {
            true => bases.insert(name),
            false => namespaces.insert(name),
        };
        bytes += if added { size } else { 0 };
        if bases.len() + namespaces.len() > MAX_REPLACE_REF_NAMES
            || bytes > MAX_REPLACE_REF_NAME_BYTES
        {
            return Err(OpenError::TooManyReplaceRefNames(git_dirs[0].to_path_buf()));
        }
    }
    let namespaces: Vec<Option<Namespace>> = iter::once(None)
        .chain(
            namespaces
                .iter()
                .filter_map(|namespace| expand(namespace.as_bstr()).ok())
                .map(Some),
        )
        .collect();
    let mut walks = HashSet::new();
    for base in &bases {
        let Ok(relative) = <&RelativePath>::try_from(base.as_bstr()) else {
            continue;
        };
        for namespace in &namespaces {
            let prefix = match namespace.clone() {
                Some(namespace) => namespace.into_namespaced_prefix(relative),
                None => base.clone(),
            };
            walks.extend(git_dirs.iter().map(|git_dir| (*git_dir, prefix.clone())));
        }
    }
    let mut entries = 0;
    for (git_dir, prefix) in walks {
        check_loose_refs(git_dir, prefix.as_bstr(), &mut entries)?;
    }
    Ok(())
}

/// Checks each regular file whose name in `git_dir` starts with `prefix`, in the folder gix walks
/// for it: `prefix` itself when it ends in a slash, else the folder holding it. gix follows no
/// symbolic link there and passes over anything but a folder or a regular file. Counts every
/// entry it meets into `entries`.
fn check_loose_refs(git_dir: &Path, prefix: &BStr, entries: &mut usize) -> Result<(), OpenError> {
    let Ok(folder) = gix::path::from_bstr(prefix) else {
        return Ok(());
    };
    let named = git_dir.join(folder);
    let root = match prefix.ends_with(b"/") {
        true => named,
        false => named.parent().map_or(named.clone(), Path::to_path_buf),
    };
    let mut pending = vec![root.clone()];
    while let Some(folder) = pending.pop() {
        let Ok(listing) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in listing.flatten() {
            *entries += 1;
            if *entries > MAX_REPLACE_REF_ENTRIES {
                return Err(OpenError::TooManyReplaceRefs(root));
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && ref_name(git_dir, &path).starts_with(prefix) {
                check(&path, MAX_POINTER_FILE_BYTES)?;
            }
        }
    }
    Ok(())
}

/// The name of the loose ref at `path` in `git_dir`.
fn ref_name(git_dir: &Path, path: &Path) -> BString {
    path.strip_prefix(git_dir)
        .ok()
        .and_then(|relative| gix::path::into_bstr(relative).ok())
        .map(|name| gix::path::to_unix_separators_on_windows(name).into_owned())
        .unwrap_or_default()
}

/// The private and common git directories gix opens for `candidate` when it takes `candidate` for
/// a git directory or a `.git` file, checking each file gix reads to tell. It tells as
/// `gix::discover::is_git` does, by a `commondir` only when a `gitdir` names a worktree back, but
/// opens by any `commondir` there.
fn git_dirs(candidate: &Path) -> Result<Option<(PathBuf, PathBuf)>, OpenError> {
    let Ok(metadata) = fs::metadata(candidate) else {
        return Ok(None);
    };
    let linked = metadata.is_file();
    let private = if linked {
        check(candidate, MAX_POINTER_FILE_BYTES)?;
        let Ok(private) = from_gitdir_file(candidate) else {
            return Ok(None);
        };
        private
    } else {
        candidate.to_path_buf()
    };
    if !check(&private.join(HEAD), MAX_POINTER_FILE_BYTES)? {
        return Ok(None);
    }
    let common_dir_file = private.join(COMMON_DIR_FILE);
    check(&common_dir_file, MAX_POINTER_FILE_BYTES)?;
    let opened = match from_plain_file(&common_dir_file) {
        Some(Ok(common)) => Some(private.join(common)),
        Some(Err(_)) if linked => return Ok(None),
        _ => None,
    };
    let told_by = match &opened {
        Some(common) if linked || names_a_worktree(&private.join(GIT_DIR_FILE))? => common,
        _ => &private,
    };
    let is_git_dir = told_by.join(OBJECTS).is_dir() && told_by.join(REFS).is_dir();
    let common = opened.unwrap_or_else(|| private.clone());
    Ok(is_git_dir.then_some((private, common)))
}

fn names_a_worktree(git_dir_file: &Path) -> Result<bool, OpenError> {
    check(git_dir_file, MAX_POINTER_FILE_BYTES)?;
    Ok(matches!(
        from_plain_file_relative_to_file(git_dir_file),
        Some(Ok(_))
    ))
}

/// Checks `objects/info/alternates` and those of every alternate it names, however deep, as gix
/// resolves them: each relative entry from `objects`, and each directory once. Refuses more than
/// [`MAX_OBJECT_STORES`] directories or [`MAX_ALTERNATE_ENTRIES`] entries, all of which gix
/// would read.
fn check_alternates(objects: &Path) -> Result<(), OpenError> {
    let mut pending = vec![objects.to_path_buf()];
    let mut seen = HashSet::new();
    let mut entries = 0;
    while let Some(directory) = pending.pop() {
        let Ok(canonical) = directory.canonicalize() else {
            continue;
        };
        if !seen.insert(canonical) {
            continue;
        }
        if seen.len() > MAX_OBJECT_STORES {
            return Err(OpenError::TooManyObjectStores(objects.to_path_buf()));
        }
        let file = directory.join(INFO).join(ALTERNATES);
        if !check(&file, MAX_POINTER_FILE_BYTES)? {
            continue;
        }
        let Some(found) = fs::read(&file)
            .ok()
            .and_then(|content| alternate::parse(&content).ok())
        else {
            continue;
        };
        entries += found.len();
        if entries > MAX_ALTERNATE_ENTRIES {
            return Err(OpenError::TooManyAlternates(objects.to_path_buf()));
        }
        pending.extend(found.into_iter().map(|entry| objects.join(entry)));
    }
    Ok(())
}

/// Refuses the file at `path` when it is not a regular file, as a FIFO or a device is not, or is
/// larger than `limit` bytes, following symbolic links as gix does, and answers whether there is
/// something to read there: the null device, which reads nothing, passes as absent.
fn check(path: &Path, limit: u64) -> Result<bool, OpenError> {
    match fs::metadata(path) {
        Ok(metadata) if is_null_device(path, &metadata) => Ok(false),
        Ok(metadata) if !metadata.is_file() => Err(OpenError::NotRegularFile(path.to_path_buf())),
        Ok(metadata) if metadata.len() > limit => Err(OpenError::TooLarge {
            path: path.to_path_buf(),
            limit,
        }),
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// `bytes` in MiB when it is a whole number of them, else in KiB.
fn size(bytes: u64) -> String {
    match bytes % MIB {
        0 => format!("{} MiB", bytes / MIB),
        _ => format!("{} KiB", bytes / KIB),
    }
}

/// Whether the object `header` describes is rebuilt through more than [`MAX_DELTA_CHAIN`]
/// deltas. Finding the header follows the chain without rebuilding anything.
pub fn chain_too_long(header: &Header) -> bool {
    header
        .num_deltas()
        .is_some_and(|deltas| deltas > MAX_DELTA_CHAIN)
}

/// Whether `error` comes from an object whose size, or the size of what rebuilding it takes,
/// is over [`MAX_OBJECT_ALLOCATION_BYTES`].
pub fn is_over_limit(error: &(dyn Error + 'static)) -> bool {
    classify(error).has(ALLOCATION_LIMIT)
}

/// Whether `error` comes from an allocation for an object that the system refused, as one past
/// a process's memory cap is refused.
pub fn is_out_of_memory(error: &(dyn Error + 'static)) -> bool {
    classify(error).has(ALLOCATION_FAILURE)
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "the guard's tests open the repositories they check and read objects to prove the bound"
)]
mod tests {
    use std::fs;

    use gix::ObjectId;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::testing::{Link, write_pack};

    const TIP: &[u8] = b"tip";
    const LINK: &[u8] = b"link";
    const SMALL_BASE: u64 = 1024;
    const HUGE_BASE: u64 = MAX_OBJECT_ALLOCATION_BYTES as u64 + 1;
    const LONG_CHAIN: usize = 1000;
    const MISSING: &[u8] = b"0123456789abcdef0123456789abcdef01234567";
    const RAISED_LIMIT: &str = "[gitoxide \"objects\"]\n\tallocLimit = 4294967296\n";

    fn bare_repository() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        gix::init_bare(dir.path()).unwrap();
        dir
    }

    fn read(repo: &Repository, id: ObjectId) -> gix::Result<Vec<u8>> {
        Ok(repo.find_object(id)?.detach().data)
    }

    /// Half of a long chain, then links that double [`LINK`] until it is over `size` bytes,
    /// then the other half ending in [`TIP`].
    fn chain_swelling_past(size: usize) -> Vec<Link> {
        let doublings = (0..).find(|n| LINK.len() << n > size).unwrap();
        let mut chain = vec![Link::Insert(LINK); LONG_CHAIN / 2];
        chain.extend(vec![Link::Double; doublings]);
        chain.extend(vec![Link::Insert(LINK); LONG_CHAIN / 2]);
        chain.push(Link::Insert(TIP));
        chain
    }

    #[test_case(HUGE_BASE, vec![Link::Insert(TIP)] ; "small_delta_of_a_huge_base")]
    #[test_case(SMALL_BASE, chain_swelling_past(MAX_OBJECT_ALLOCATION_BYTES / 2) ; "long_chain_through_a_link_too_big_to_rebuild")]
    fn reading_an_object_over_the_limit_is_refused(base_size: u64, chain: Vec<Link>) {
        let dir = bare_repository();
        let tip = write_pack(&dir.path().join("objects"), base_size, &chain);
        let repo = open(dir.path()).unwrap();

        let error = read(&repo, tip).unwrap_err();

        assert!(is_over_limit(&error), "{error:?}");
    }

    #[test_case(SMALL_BASE, vec![Link::Insert(TIP)] ; "small_delta_of_a_small_base")]
    #[test_case(SMALL_BASE, vec![Link::Insert(TIP); LONG_CHAIN] ; "long_chain_of_small_links")]
    #[test_case(SMALL_BASE, chain_swelling_past(MAX_OBJECT_ALLOCATION_BYTES / 8) ; "long_chain_through_a_link_within_the_limit")]
    fn reading_an_object_within_the_limit_succeeds(base_size: u64, chain: Vec<Link>) {
        let dir = bare_repository();
        let tip = write_pack(&dir.path().join("objects"), base_size, &chain);
        let repo = open(dir.path()).unwrap();

        assert_eq!(read(&repo, tip).unwrap(), TIP);
    }

    #[test_case(MAX_DELTA_CHAIN as usize => false ; "at_the_limit")]
    #[test_case(MAX_DELTA_CHAIN as usize + 1 => true ; "past_the_limit")]
    fn a_chain_is_too_long(links: usize) -> bool {
        let dir = bare_repository();
        let tip = write_pack(
            &dir.path().join("objects"),
            SMALL_BASE,
            &vec![Link::Insert(TIP); links],
        );
        let repo = open(dir.path()).unwrap();

        chain_too_long(&repo.find_header(tip).unwrap())
    }

    #[test]
    fn a_missing_object_is_not_over_the_limit() {
        let dir = bare_repository();
        let repo = open(dir.path()).unwrap();

        let error = read(&repo, ObjectId::from_hex(MISSING).unwrap()).unwrap_err();

        assert!(!is_over_limit(&error), "{error:?}");
    }

    #[test]
    fn discovered_repositories_are_bounded() {
        let dir = bare_repository();
        let tip = write_pack(&dir.path().join("objects"), HUGE_BASE, &[Link::Insert(TIP)]);
        let repo = discover(dir.path()).unwrap();

        assert!(is_over_limit(&read(&repo, tip).unwrap_err()));
    }

    #[test]
    fn the_repository_configuration_cannot_raise_the_limit() {
        let dir = bare_repository();
        let config = dir.path().join("config");
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str(RAISED_LIMIT);
        fs::write(&config, text).unwrap();
        let tip = write_pack(&dir.path().join("objects"), HUGE_BASE, &[Link::Insert(TIP)]);
        let repo = open(dir.path()).unwrap();

        assert!(is_over_limit(&read(&repo, tip).unwrap_err()));
    }
}

#[cfg(all(test, unix))]
#[expect(
    clippy::disallowed_methods,
    reason = "the guard's tests open the repositories they check"
)]
mod guard_tests {
    use std::ffi::OsStr;
    use std::fs::{self, File};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use gix::config::file::Metadata;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const REPOSITORY: &str = "r";
    const WORKTREE_GIT_DIR: &str = "r/.git/worktrees/wt";
    const SUBMODULE_GIT_DIR: &str = "r/.git/modules/m";
    const FIFO: &str = "fifo";
    const MKFIFO: &str = "mkfifo";
    const OTHER: &str = "o";
    const COMMON_DIR_FILE_OF_REPOSITORY: &str = "r/.git/commondir";

    enum Opener {
        Open(&'static str),
        Discover(&'static str),
    }

    impl Opener {
        fn run(&self, root: &Path) -> Result<Repository, OpenError> {
            match self {
                Self::Open(path) => open(root.join(path)),
                Self::Discover(path) => discover(&root.join(path)),
            }
        }
    }

    /// `r`, a repository with a folder `r/sub` and a submodule `r/m`, whose objects borrow from
    /// `s` through a symbolic link to it, which borrows from `t`; and `wt`, a linked worktree of
    /// `r` with a folder `wt/sub`.
    fn layout() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        gix::init(root.join(REPOSITORY)).unwrap();
        fs::create_dir(root.join("r/sub")).unwrap();

        gix::init(root.join("r/m")).unwrap();
        fs::create_dir(root.join("r/.git/modules")).unwrap();
        fs::rename(root.join("r/m/.git"), root.join(SUBMODULE_GIT_DIR)).unwrap();
        fs::write(root.join("r/m/.git"), "gitdir: ../.git/modules/m\n").unwrap();

        let worktree = root.join(WORKTREE_GIT_DIR);
        fs::create_dir_all(&worktree).unwrap();
        fs::write(worktree.join("HEAD"), "ref: refs/heads/side\n").unwrap();
        fs::write(worktree.join("commondir"), "../..\n").unwrap();
        let dot_git = root.join("wt/.git");
        fs::write(worktree.join("gitdir"), format!("{}\n", dot_git.display())).unwrap();
        fs::create_dir_all(root.join("wt/sub")).unwrap();
        fs::write(&dot_git, format!("gitdir: {}\n", worktree.display())).unwrap();

        for name in ["s", "t"] {
            gix::init_bare(root.join(name)).unwrap();
        }
        symlink(root.join("s"), root.join("s-link")).unwrap();
        write_alternates(&root.join("r/.git/objects"), &root.join("s-link/objects"));
        write_alternates(&root.join("s/objects"), &root.join("t/objects"));
        dir
    }

    fn write_alternates(objects: &Path, alternate: &Path) {
        let info = objects.join("info");
        fs::create_dir_all(&info).unwrap();
        fs::write(
            info.join("alternates"),
            format!("{}\n", alternate.display()),
        )
        .unwrap();
    }

    /// Puts a FIFO that no one writes at `relative`, in place of any file there.
    fn fifo_at(root: &Path, relative: &str) -> PathBuf {
        let path = root.join(relative);
        let _ = fs::remove_file(&path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let made = Command::new(MKFIFO).arg(&path).status().unwrap();
        assert!(made.success(), "{made}");
        path
    }

    fn same_file(refused: &Path, expected: &Path) -> bool {
        let parent = |path: &Path| path.parent().unwrap().canonicalize().unwrap();
        refused.file_name() == expected.file_name() && parent(refused) == parent(expected)
    }

    #[test_case("r/.git/HEAD", Opener::Discover("r/sub") ; "head_found_upward")]
    #[test_case("r/.git/config", Opener::Open(REPOSITORY) ; "config")]
    #[test_case("r/.git/config.worktree", Opener::Open("r/.git") ; "worktree_config")]
    #[test_case("r/.git/packed-refs", Opener::Discover(REPOSITORY) ; "packed_refs")]
    #[test_case("r/.git/commondir", Opener::Open(REPOSITORY) ; "common_dir")]
    #[test_case("r/.git/objects/info/alternates", Opener::Open(REPOSITORY) ; "alternates")]
    #[test_case("s/objects/info/alternates", Opener::Discover("r/sub") ; "alternates_of_an_alternate")]
    #[test_case("t/objects/info/alternates", Opener::Open(REPOSITORY) ; "alternates_two_deep")]
    #[test_case("r/.git/worktrees/wt/HEAD", Opener::Open("wt") ; "linked_worktree_head")]
    #[test_case("r/.git/worktrees/wt/commondir", Opener::Discover("wt/sub") ; "linked_worktree_common_dir")]
    #[test_case("r/.git/worktrees/wt/gitdir", Opener::Open(WORKTREE_GIT_DIR) ; "linked_worktree_git_dir_file")]
    #[test_case("r/.git/worktrees/wt/config.worktree", Opener::Open("wt") ; "linked_worktree_config")]
    #[test_case("r/.git/config", Opener::Discover("wt/sub") ; "config_of_a_linked_worktree")]
    #[test_case("r/.git/modules/m/HEAD", Opener::Open("r/m") ; "submodule_head")]
    #[test_case("r/.git/modules/m/config", Opener::Discover("r/m") ; "submodule_config")]
    fn a_fifo_gix_reads_is_refused(relative: &str, opener: Opener) {
        let dir = layout();
        let fifo = fifo_at(dir.path(), relative);

        let error = opener.run(dir.path()).unwrap_err();

        assert!(
            matches!(&error, OpenError::NotRegularFile(path) if same_file(path, &fifo)),
            "{error:?}"
        );
    }

    /// A git directory whose `commondir` names another with no `gitdir` naming a worktree back
    /// is told a repository by itself, yet gix opens the one its `commondir` names.
    #[test_case("o/config" ; "config")]
    #[test_case("o/packed-refs" ; "packed_refs")]
    #[test_case("o/objects/info/alternates" ; "alternates")]
    fn a_fifo_where_a_commondir_without_a_backlink_points_is_refused(relative: &str) {
        let dir = layout();
        gix::init_bare(dir.path().join(OTHER)).unwrap();
        fs::write(dir.path().join(COMMON_DIR_FILE_OF_REPOSITORY), "../../o\n").unwrap();
        let fifo = fifo_at(dir.path(), relative);

        let error = open(dir.path().join(REPOSITORY)).unwrap_err();

        assert!(
            matches!(&error, OpenError::NotRegularFile(path) if same_file(path, &fifo)),
            "{error:?}"
        );
    }

    #[test]
    fn a_symbolic_link_to_a_fifo_is_refused() {
        let dir = layout();
        let fifo = fifo_at(dir.path(), FIFO);
        let config = dir.path().join("r/.git/config");
        fs::remove_file(&config).unwrap();
        symlink(&fifo, &config).unwrap();

        let error = open(dir.path().join(REPOSITORY)).unwrap_err();

        assert!(
            matches!(&error, OpenError::NotRegularFile(path) if *path == config),
            "{error:?}"
        );
    }

    #[test_case("r/.git/HEAD", MAX_POINTER_FILE_BYTES ; "head")]
    #[test_case("r/.git/config", MAX_CONFIG_BYTES ; "config")]
    #[test_case("r/.git/packed-refs", MAX_PACKED_REFS_BYTES ; "packed_refs")]
    #[test_case("s/objects/info/alternates", MAX_POINTER_FILE_BYTES ; "alternates_of_an_alternate")]
    fn a_sparse_file_over_its_limit_is_refused(relative: &str, limit: u64) {
        let dir = layout();
        let file = dir.path().join(relative);
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(limit + 1)
            .unwrap();

        let error = open(dir.path().join(REPOSITORY)).unwrap_err();

        assert!(
            matches!(&error, OpenError::TooLarge { path, limit: refused } if same_file(path, &file) && *refused == limit),
            "{error:?}"
        );
    }

    #[test_case(Opener::Open(REPOSITORY) ; "repository")]
    #[test_case(Opener::Discover("r/sub") ; "repository_found_upward")]
    #[test_case(Opener::Open("wt") ; "linked_worktree")]
    #[test_case(Opener::Discover("wt/sub") ; "linked_worktree_found_upward")]
    #[test_case(Opener::Open(WORKTREE_GIT_DIR) ; "linked_worktree_git_dir")]
    #[test_case(Opener::Open("r/m") ; "submodule")]
    #[test_case(Opener::Discover("r/m") ; "submodule_found")]
    #[test_case(Opener::Open("s") ; "bare_repository_borrowing_objects")]
    #[test_case(Opener::Discover("t/objects") ; "bare_repository_found_upward")]
    fn regular_repositories_open(opener: Opener) {
        let dir = layout();

        opener.run(dir.path()).unwrap();
    }

    /// Has the objects of `r` borrow from `names`, each a directory, created where missing.
    fn borrow_from(root: &Path, names: &[String]) {
        let entries: String = names
            .iter()
            .map(|name| {
                let objects = root.join(name);
                fs::create_dir_all(&objects).unwrap();
                format!("{}\n", objects.display())
            })
            .collect();
        fs::write(root.join("r/.git/objects/info/alternates"), entries).unwrap();
    }

    #[test_case(MAX_OBJECT_STORES - 1 => true ; "at_the_limit")]
    #[test_case(MAX_OBJECT_STORES => false ; "past_the_limit")]
    fn object_stores_past_the_limit_are_refused(borrowed: usize) -> bool {
        let dir = layout();
        let names: Vec<String> = (0..borrowed).map(|store| format!("a{store}")).collect();
        borrow_from(dir.path(), &names);

        match open(dir.path().join(REPOSITORY)) {
            Ok(_) => true,
            Err(OpenError::TooManyObjectStores(_)) => false,
            Err(error) => panic!("{error:?}"),
        }
    }

    #[test_case(MAX_ALTERNATE_ENTRIES => true ; "at_the_limit")]
    #[test_case(MAX_ALTERNATE_ENTRIES + 1 => false ; "past_the_limit")]
    fn alternates_entries_past_the_limit_are_refused(entries: usize) -> bool {
        let dir = layout();
        borrow_from(dir.path(), &vec![OTHER.to_owned(); entries]);

        match open(dir.path().join(REPOSITORY)) {
            Ok(_) => true,
            Err(OpenError::TooManyAlternates(_)) => false,
            Err(error) => panic!("{error:?}"),
        }
    }

    #[test]
    fn a_repository_borrowing_objects_two_alternates_deep_opens() {
        let dir = layout();

        let repo = open(dir.path().join(REPOSITORY)).unwrap();

        let alternates = repo.objects.store_ref().alternate_db_paths().unwrap();
        assert_eq!(alternates.len(), 2, "{alternates:?}");
    }

    const GIT_DIR: &str = "r/.git";
    const CONFIG_OF_REPOSITORY: &str = "r/.git/config";
    const HOME_FOLDER: &str = "home";
    const BIG: &str = "big";
    const REPLACE_REF: &str = "r/.git/refs/replace/0123456789012345678901234567890123456789";

    /// The environment whose variables are `paths`, each a path in `root`, and `texts`.
    fn environment(root: &Path, paths: &[(&str, &str)], texts: &[(&str, &str)]) -> Environment {
        permitted_environment(&Permissions::all(), root, paths, texts)
    }

    /// [`environment`] as gix reads it with `permissions`.
    fn permitted_environment(
        permissions: &Permissions,
        root: &Path,
        paths: &[(&str, &str)],
        texts: &[(&str, &str)],
    ) -> Environment {
        let paths = paths
            .iter()
            .map(|(name, path)| (*name, root.join(path).into_os_string()));
        let texts = texts
            .iter()
            .map(|(name, text)| (*name, OsString::from(text)));
        environment_of(permissions, paths.chain(texts).collect())
    }

    fn environment_of(permissions: &Permissions, variables: Vec<(&str, OsString)>) -> Environment {
        Environment::of(permissions, |name| {
            variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| value.clone())
        })
    }

    fn check_repository(root: &Path, environment: &Environment) -> Result<(), OpenError> {
        let git_dir = root.join(GIT_DIR);
        check_git_dirs(&git_dir, &git_dir, environment)
    }

    fn append(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut content = fs::read_to_string(&path).unwrap_or_default();
        content.push_str(text);
        fs::write(path, content).unwrap();
    }

    /// Puts a file of `size` bytes that takes no room on disk at `relative`.
    fn sparse_at(root: &Path, relative: &str, size: u64) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        File::create(&path).unwrap().set_len(size).unwrap();
        path
    }

    fn include(path: &str) -> String {
        format!("[include]\n\tpath = {path}\n")
    }

    #[test_case(("GIT_CONFIG_GLOBAL", "g"), "g" ; "global_configuration_variable")]
    #[test_case(("HOME", HOME_FOLDER), "home/.gitconfig" ; "home_configuration")]
    #[test_case(("HOME", HOME_FOLDER), "home/.config/git/config" ; "configuration_in_the_home_configuration_folder")]
    #[test_case(("XDG_CONFIG_HOME", "x"), "x/git/config" ; "configuration_in_the_configuration_folder")]
    #[test_case(("GIT_CONFIG_SYSTEM", "sys"), "sys" ; "system_configuration_variable")]
    fn a_fifo_among_the_configuration_gix_reads_first_is_refused(
        variable: (&str, &str),
        relative: &str,
    ) {
        let dir = layout();
        let fifo = fifo_at(dir.path(), relative);

        let error =
            check_repository(dir.path(), &environment(dir.path(), &[variable], &[])).unwrap_err();

        assert!(
            matches!(&error, OpenError::NotRegularFile(path) if *path == fifo),
            "{error:?}"
        );
    }

    #[test]
    fn a_system_configuration_git_is_told_to_pass_over_is_not_checked() {
        let dir = layout();
        fifo_at(dir.path(), FIFO);
        let environment = environment(
            dir.path(),
            &[("GIT_CONFIG_SYSTEM", FIFO)],
            &[("GIT_CONFIG_NOSYSTEM", "1")],
        );

        check_repository(dir.path(), &environment).unwrap();
    }

    #[test_case("GIT_CONFIG_GLOBAL" ; "global")]
    #[test_case("GIT_CONFIG_SYSTEM" ; "system")]
    fn a_configuration_turned_off_with_the_null_device_opens(variable: &str) {
        let dir = layout();
        let environment = environment(dir.path(), &[], &[(variable, NULL_DEVICE)]);

        check_repository(dir.path(), &environment).unwrap();
    }

    #[test]
    fn a_home_configuration_linked_to_the_null_device_opens() {
        let dir = layout();
        fs::create_dir(dir.path().join(HOME_FOLDER)).unwrap();
        symlink(NULL_DEVICE, dir.path().join("home/.gitconfig")).unwrap();
        let environment = environment(dir.path(), &[("HOME", HOME_FOLDER)], &[]);

        check_repository(dir.path(), &environment).unwrap();
    }

    fn without_user_configuration(permissions: &mut Permissions) {
        permissions.config.user = false;
    }

    fn without_git_configuration(permissions: &mut Permissions) {
        permissions.config.git = false;
    }

    fn without_system_configuration(permissions: &mut Permissions) {
        permissions.config.system = false;
    }

    fn without_home(permissions: &mut Permissions) {
        permissions.env.home = Permission::Deny;
    }

    fn without_git_variables(permissions: &mut Permissions) {
        permissions.env.git_prefix = Permission::Deny;
    }

    fn without_configuration_folder(permissions: &mut Permissions) {
        permissions.env.xdg_config_home = Permission::Deny;
    }

    #[test_case(without_user_configuration, ("HOME", HOME_FOLDER), "home/.gitconfig" ; "user_configuration_turned_off")]
    #[test_case(without_git_configuration, ("HOME", HOME_FOLDER), "home/.config/git/config" ; "git_configuration_turned_off")]
    #[test_case(without_system_configuration, ("GIT_CONFIG_SYSTEM", "sys"), "sys" ; "system_configuration_turned_off")]
    #[test_case(without_home, ("HOME", HOME_FOLDER), "home/.gitconfig" ; "home_variable_denied")]
    #[test_case(without_git_variables, ("GIT_CONFIG_GLOBAL", "g"), "g" ; "git_variables_denied")]
    #[test_case(without_configuration_folder, ("XDG_CONFIG_HOME", "x"), "x/git/config" ; "configuration_folder_denied")]
    fn a_configuration_the_permissions_keep_gix_from_is_not_checked(
        restrict: fn(&mut Permissions),
        variable: (&str, &str),
        relative: &str,
    ) {
        let dir = layout();
        fifo_at(dir.path(), relative);
        let mut permissions = Permissions::all();
        restrict(&mut permissions);
        let environment = permitted_environment(&permissions, dir.path(), &[variable], &[]);

        check_repository(dir.path(), &environment).unwrap();
    }

    #[test]
    fn includes_the_permissions_keep_gix_from_are_not_checked() {
        let dir = layout();
        append(dir.path(), CONFIG_OF_REPOSITORY, &include("../../big"));
        sparse_at(dir.path(), BIG, MAX_CONFIG_BYTES + 1);
        let repository = dir.path().join(REPOSITORY);

        let refused = open(&repository).unwrap_err();
        open_opts(&repository, Options::isolated()).unwrap();

        assert!(matches!(refused, OpenError::TooLarge { .. }), "{refused:?}");
    }

    #[test_case(REPLACE_REF_BASE_VARIABLE, b"refs/\xff/", b"r/.git/refs/\xff/x" ; "replace_ref_base")]
    #[test_case(NAMESPACE_VARIABLE, b"\xff", b"r/.git/refs/namespaces/\xff/refs/replace/x" ; "namespace")]
    fn a_replace_ref_under_a_variable_that_is_not_text_past_its_limit_is_refused(
        variable: &str,
        value: &[u8],
        relative: &[u8],
    ) {
        let dir = layout();
        let big = dir.path().join(OsStr::from_bytes(relative));
        fs::create_dir_all(big.parent().unwrap()).unwrap();
        File::create(&big)
            .unwrap()
            .set_len(MAX_POINTER_FILE_BYTES + 1)
            .unwrap();
        let environment = environment_of(
            &Permissions::all(),
            vec![(variable, OsString::from_vec(value.to_vec()))],
        );

        let error = check_repository(dir.path(), &environment).unwrap_err();

        assert!(
            matches!(&error, OpenError::TooLarge { path, .. } if *path == big),
            "{error:?}"
        );
    }

    #[test_case(&[(CONFIG_OF_REPOSITORY, include("../../big"))], BIG ; "relative_to_the_including_file")]
    #[test_case(&[(CONFIG_OF_REPOSITORY, "[includeIf \"gitdir:/nowhere/\"]\n\tpath = ../../big\n".into())], BIG ; "under_a_condition_that_does_not_hold")]
    #[test_case(&[(CONFIG_OF_REPOSITORY, "[includeIf \"onbranch:main\"]\n\tpath = ../../big\n".into())], BIG ; "under_a_branch_condition")]
    #[test_case(&[(CONFIG_OF_REPOSITORY, include("~/big"))], "home/big" ; "in_the_home_folder")]
    #[test_case(&[("r/.git/config.worktree", include("../../big"))], BIG ; "from_the_worktree_configuration")]
    #[test_case(&[("home/.gitconfig", include(BIG))], "home/big" ; "from_the_home_configuration")]
    #[test_case(&[(CONFIG_OF_REPOSITORY, include("../../a")), ("a", include("b/c")), ("b/c", include("../big"))], BIG ; "nested")]
    fn an_included_configuration_past_its_limit_is_refused(
        configs: &[(&str, String)],
        relative: &str,
    ) {
        let dir = layout();
        for (config, text) in configs {
            append(dir.path(), config, text);
        }
        let big = sparse_at(dir.path(), relative, MAX_CONFIG_BYTES + 1);
        let environment = environment(dir.path(), &[("HOME", HOME_FOLDER)], &[]);

        let error = check_repository(dir.path(), &environment).unwrap_err();

        assert!(
            matches!(&error, OpenError::TooLarge { path, limit } if same_file(path, &big) && *limit == MAX_CONFIG_BYTES),
            "{error:?}"
        );
    }

    #[test]
    fn an_included_configuration_from_the_environment_past_its_limit_is_refused() {
        let dir = layout();
        let big = sparse_at(dir.path(), BIG, MAX_CONFIG_BYTES + 1);
        let mut environment = environment(dir.path(), &[], &[]);
        environment.variables = Some(
            ConfigFile::from_bytes_no_includes(
                include(&big.display().to_string()).as_bytes(),
                Metadata::from(Source::Env),
                Default::default(),
            )
            .unwrap(),
        );

        let error = check_repository(dir.path(), &environment).unwrap_err();

        assert!(
            matches!(&error, OpenError::TooLarge { path, .. } if *path == big),
            "{error:?}"
        );
    }

    #[test]
    fn a_fifo_an_include_names_is_passed_over_as_gix_does() {
        let dir = layout();
        fifo_at(dir.path(), FIFO);
        append(dir.path(), CONFIG_OF_REPOSITORY, &include("../../fifo"));

        check_repository(dir.path(), &environment(dir.path(), &[], &[])).unwrap();
    }

    /// Has the repository's configuration include a chain of files, the last of which is past its
    /// limit `depth` includes deep.
    #[test_case(MAX_INCLUDE_DEPTH => false ; "as_deep_as_gix_reads")]
    #[test_case(MAX_INCLUDE_DEPTH + 1 => true ; "deeper_than_gix_reads")]
    fn includes_are_checked_as_deep_as_gix_reads_them(depth: u8) -> bool {
        let dir = layout();
        append(dir.path(), CONFIG_OF_REPOSITORY, &include("../../i1"));
        for level in 1..depth {
            append(
                dir.path(),
                &format!("i{level}"),
                &include(&format!("i{}", level + 1)),
            );
        }
        sparse_at(dir.path(), &format!("i{depth}"), MAX_CONFIG_BYTES + 1);

        match check_repository(dir.path(), &environment(dir.path(), &[], &[])) {
            Ok(()) => true,
            Err(OpenError::TooLarge { .. }) => false,
            Err(error) => panic!("{error:?}"),
        }
    }

    #[test_case(MAX_CONFIG_INCLUDES => true ; "at_the_limit")]
    #[test_case(MAX_CONFIG_INCLUDES + 1 => false ; "past_the_limit")]
    fn includes_past_the_limit_are_refused(includes: usize) -> bool {
        let dir = layout();
        append(dir.path(), "small", "");
        append(
            dir.path(),
            CONFIG_OF_REPOSITORY,
            &include("../../small").repeat(includes),
        );

        match check_repository(dir.path(), &environment(dir.path(), &[], &[])) {
            Ok(()) => true,
            Err(OpenError::TooManyIncludes(_)) => false,
            Err(error) => panic!("{error:?}"),
        }
    }

    #[test_case(&[], "", REPLACE_REF ; "under_the_default_base")]
    #[test_case(&[], "", "r/.git/refs/replace/a/b" ; "nested")]
    #[test_case(&[("GIT_REPLACE_REF_BASE", "refs/alt/")], "", "r/.git/refs/alt/x" ; "under_a_base_from_the_environment")]
    #[test_case(&[], "[gitoxide \"objects\"]\n\treplaceRefBase = refs/alt/\n", "r/.git/refs/alt/x" ; "under_a_base_from_the_configuration")]
    #[test_case(&[("GIT_REPLACE_REF_BASE", "refs/al")], "", "r/.git/refs/alt/x" ; "under_a_base_naming_part_of_a_folder")]
    #[test_case(&[("GIT_NAMESPACE", "n")], "", "r/.git/refs/namespaces/n/refs/replace/x" ; "in_a_namespace_from_the_environment")]
    #[test_case(&[], "[gitoxide \"core\"]\n\trefsNamespace = n/m\n", "r/.git/refs/namespaces/n/refs/namespaces/m/refs/replace/x" ; "in_a_nested_namespace_from_the_configuration")]
    #[test_case(&[], "[core]\n\tuseReplaceRefs = false\n", REPLACE_REF ; "with_replacements_turned_off")]
    fn a_replace_ref_past_its_limit_is_refused(
        texts: &[(&str, &str)],
        config: &str,
        relative: &str,
    ) {
        let dir = layout();
        append(dir.path(), CONFIG_OF_REPOSITORY, config);
        let big = sparse_at(dir.path(), relative, MAX_POINTER_FILE_BYTES + 1);

        let error = check_repository(dir.path(), &environment(dir.path(), &[], texts)).unwrap_err();

        assert!(
            matches!(&error, OpenError::TooLarge { path, limit } if *path == big && *limit == MAX_POINTER_FILE_BYTES),
            "{error:?}"
        );
    }

    #[test]
    fn a_replace_ref_in_a_linked_worktree_past_its_limit_is_refused() {
        let dir = layout();
        let big = sparse_at(
            dir.path(),
            "r/.git/worktrees/wt/refs/replace/x",
            MAX_POINTER_FILE_BYTES + 1,
        );
        let environment = environment(dir.path(), &[], &[]);

        let error = check_git_dirs(
            &dir.path().join(WORKTREE_GIT_DIR),
            &dir.path().join(GIT_DIR),
            &environment,
        )
        .unwrap_err();

        assert!(
            matches!(&error, OpenError::TooLarge { path, .. } if *path == big),
            "{error:?}"
        );
    }

    #[test]
    fn a_large_file_gix_never_takes_for_a_replace_ref_is_not_checked() {
        let dir = layout();
        let big = sparse_at(dir.path(), BIG, MAX_POINTER_FILE_BYTES + 1);
        fs::create_dir_all(dir.path().join("r/.git/refs/replace")).unwrap();
        symlink(&big, dir.path().join(REPLACE_REF)).unwrap();
        fifo_at(dir.path(), "r/.git/refs/replace/fifo");
        sparse_at(
            dir.path(),
            "r/.git/refs/other/x",
            MAX_POINTER_FILE_BYTES + 1,
        );
        let environment = environment(dir.path(), &[], &[("GIT_REPLACE_REF_BASE", "refs/al")]);

        check_repository(dir.path(), &environment).unwrap();
    }

    #[test_case(MAX_REPLACE_REF_ENTRIES => true ; "at_the_limit")]
    #[test_case(MAX_REPLACE_REF_ENTRIES + 1 => false ; "past_the_limit")]
    fn replace_ref_entries_past_the_limit_are_refused(entries: usize) -> bool {
        let dir = layout();
        let replace = dir.path().join("r/.git/refs/replace");
        fs::create_dir_all(&replace).unwrap();
        for entry in 0..entries {
            File::create(replace.join(entry.to_string())).unwrap();
        }

        match check_repository(dir.path(), &environment(dir.path(), &[], &[])) {
            Ok(()) => true,
            Err(OpenError::TooManyReplaceRefs(_)) => false,
            Err(error) => panic!("{error:?}"),
        }
    }

    const REPEATS: usize = 1000;

    fn replace_ref_base(base: &str) -> String {
        format!("[gitoxide \"objects\"]\n\treplaceRefBase = {base}\n")
    }

    fn refs_namespace(namespace: &str) -> String {
        format!("[gitoxide \"core\"]\n\trefsNamespace = {namespace}\n")
    }

    #[test]
    fn a_base_and_a_namespace_set_many_times_count_once() {
        let dir = layout();
        let config = replace_ref_base("refs/alt/") + &refs_namespace("n");
        append(dir.path(), CONFIG_OF_REPOSITORY, &config.repeat(REPEATS));

        check_repository(dir.path(), &environment(dir.path(), &[], &[])).unwrap();
    }

    #[test_case(MAX_REPLACE_REF_NAMES - 1, 0 => true ; "bases_at_the_limit")]
    #[test_case(MAX_REPLACE_REF_NAMES, 0 => false ; "bases_past_the_limit")]
    #[test_case(1, MAX_REPLACE_REF_NAMES - 2 => true ; "with_namespaces_at_the_limit")]
    #[test_case(1, MAX_REPLACE_REF_NAMES - 1 => false ; "with_namespaces_past_the_limit")]
    fn replace_ref_names_past_the_limit_are_refused(bases: usize, namespaces: usize) -> bool {
        let dir = layout();
        let bases = (0..bases).map(|base| replace_ref_base(&format!("refs/b{base}/")));
        let namespaces = (0..namespaces).map(|namespace| refs_namespace(&format!("n{namespace}")));
        append(
            dir.path(),
            CONFIG_OF_REPOSITORY,
            &bases.chain(namespaces).collect::<String>(),
        );

        match check_repository(dir.path(), &environment(dir.path(), &[], &[])) {
            Ok(()) => true,
            Err(OpenError::TooManyReplaceRefNames(_)) => false,
            Err(error) => panic!("{error:?}"),
        }
    }

    #[test_case(MAX_REPLACE_REF_NAME_BYTES - DEFAULT_REPLACE_REF_BASE.len() => true ; "at_the_limit")]
    #[test_case(MAX_REPLACE_REF_NAME_BYTES - DEFAULT_REPLACE_REF_BASE.len() + 1 => false ; "past_the_limit")]
    fn replace_ref_name_bytes_past_the_limit_are_refused(bytes: usize) -> bool {
        let dir = layout();
        let namespace = "n".repeat(bytes);
        let environment = environment(dir.path(), &[], &[(NAMESPACE_VARIABLE, &namespace)]);

        match check_repository(dir.path(), &environment) {
            Ok(()) => true,
            Err(OpenError::TooManyReplaceRefNames(_)) => false,
            Err(error) => panic!("{error:?}"),
        }
    }
}
