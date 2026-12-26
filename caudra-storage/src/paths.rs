use std::env;
use std::ffi::OsStr;
#[cfg(debug_assertions)]
use std::ffi::OsString;
use std::fs;
use std::iter;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use etcetera::base_strategy::BaseStrategy;

use crate::projects::PROJECTS_DIR;
use crate::words::ends_with_phrase;

pub const NAMESPACE_ENV: &str = "CAUDRA_NAMESPACE";
/// Every variable whose value can move a directory Caudra resolves: its
/// namespace; etcetera's base strategy, XDG's below `HOME` on Linux and macOS
/// and the known folders below `USERPROFILE` on Windows; the temporary
/// directory `env::temp_dir` reads, `TMPDIR`, or on Windows `TMP`, `TEMP`, and
/// for a process running as SYSTEM `SystemTemp`; and the runtime directory an
/// ephemeral run keeps its sessions in.
pub const RESOLVER_VARIABLES: &[&str] = &[
    NAMESPACE_ENV,
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "TMPDIR",
    "TMP",
    "TEMP",
    "SystemTemp",
    crate::XDG_RUNTIME_DIR_ENV,
];
/// How many symlinks to nothing one path is followed through. Linux gives up
/// on a path after as many links.
const MAX_DANGLING_LINKS: usize = 40;
#[cfg(unix)]
const DIRECTORY_MODE: u32 = 0o700;
#[cfg(unix)]
const GROUP_OTHER_WRITE: u32 = 0o022;

/// Debug builds get their own directory so a development run never shares
/// config, sessions, auth, logs, or caches with an installed release.
const fn app_dir_name(debug_assertions: bool) -> &'static str {
    if debug_assertions {
        "caudra-debug"
    } else {
        "caudra"
    }
}

const APP_DIR_NAME: &str = app_dir_name(cfg!(debug_assertions));

/// Cargo names every test binary, unit and integration alike, `<crate>-<hash>`
/// with a hash this long, and runs the binaries it builds for `cargo run` and
/// `CARGO_BIN_EXE_*` from a copy without one.
#[cfg(debug_assertions)]
const TEST_BINARY_HASH_LEN: usize = 16;
#[cfg(debug_assertions)]
const TEST_ROOT_PREFIX: &str = "caudra-test-";
/// Each base a test binary resolves: the variable that names it, its directory
/// below the test root, and the default below `HOME` it must never reach.
#[cfg(debug_assertions)]
const TEST_BASES: [(&str, &str, &str); 4] = [
    ("XDG_CONFIG_HOME", "config", ".config"),
    ("XDG_DATA_HOME", "data", ".local/share"),
    ("XDG_STATE_HOME", "state", ".local/state"),
    ("XDG_CACHE_HOME", "cache", ".cache"),
];

/// Rejection of an explicit namespace. The override is authoritative: an
/// unusable value refuses to start rather than quietly falling back to the
/// build-profile default and writing to a directory nobody asked for.
#[derive(Debug, Clone, thiserror::Error)]
pub enum NamespaceError {
    #[error("{NAMESPACE_ENV} is not valid UTF-8")]
    NotUtf8,
    #[error("{NAMESPACE_ENV} must be a single directory name, got `{0}`")]
    NotASegment(String),
}

#[derive(Debug, Clone, thiserror::Error)]
enum PathsError {
    #[error("cannot determine base directories")]
    BaseDirs,
    #[error(transparent)]
    Namespace(#[from] NamespaceError),
    #[cfg(debug_assertions)]
    #[error(
        "a test binary refuses to use {}, the user's own directory. Point the XDG base variable that names it at a temporary directory, or unset it",
        .0.display()
    )]
    UserDirInTest(PathBuf),
}

static STRATEGY: OnceLock<Result<Paths, PathsError>> = OnceLock::new();

struct Paths {
    app_dir_name: String,
    config: PathBuf,
    data: PathBuf,
    state: PathBuf,
    logs: PathBuf,
    cache: PathBuf,
    scratch: PathBuf,
}

impl Paths {
    /// The same paths with every link above Caudra's own directories resolved.
    ///
    /// The parents belong to the platform or the user, who may reach them
    /// through a link (`/var` on macOS, a `~/.config` kept with dotfiles).
    /// SQLite's `SQLITE_OPEN_NOFOLLOW` and [`PrivateFile`](crate::private_file::PrivateFile)
    /// refuse a link anywhere on a path, so the state database, auth, and
    /// config would not open below one. Caudra's own directory stays as
    /// named, so [`ensure_private_dir`] still refuses a link planted there.
    /// Scratch keeps the temp root as given: nothing below it opens with that
    /// refusal, and `TMPDIR` is pointed inside it.
    fn with_platform_links_resolved(self) -> Self {
        Self {
            config: platform_links_resolved(&self.config),
            data: platform_links_resolved(&self.data),
            state: platform_links_resolved(&self.state),
            logs: platform_links_resolved(&self.logs),
            cache: platform_links_resolved(&self.cache),
            ..self
        }
    }
}

/// `path` with its parent resolved through the filesystem and its last
/// component kept. Windows keeps the path as given, since canonicalizing there
/// rewrites drive prefixes.
fn platform_links_resolved(path: &Path) -> PathBuf {
    #[cfg(unix)]
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Some(parent) = incremental_canonicalize(parent)
    {
        return parent.join(name);
    }
    path.to_path_buf()
}

/// Parse an explicit namespace override. Pure: the caller supplies the raw
/// value, so nothing here reads process environment.
fn namespace_from(raw: Option<&OsStr>) -> Result<Option<&str>, NamespaceError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let value = raw.to_str().ok_or(NamespaceError::NotUtf8)?.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let mut components = Path::new(value).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(segment)), None) if segment.to_str() == Some(value) => {
            Ok(Some(value))
        }
        _ => Err(NamespaceError::NotASegment(value.to_owned())),
    }
}

/// Lexical path normalization that never hits the filesystem.
///
/// Returns an absolute path with `..` and `.` components resolved, but without
/// calling `canonicalize`. This means no `\\?\` prefix on Windows and no symlink
/// resolution. Use this for display, logging, and scope matching.
pub fn normalize_path(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    normalize_abs_path(&abs)
}

fn normalize_abs_path(abs: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in abs.components() {
        match component {
            Component::ParentDir => {
                // Only pop if the trailing component is a normal directory,
                // never a root or prefix.
                if let Some(Component::Normal(_)) = result.components().next_back() {
                    result.pop();
                }
            }
            Component::CurDir => {}
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Canonicalize a path (resolving symlinks) but strip the `\\?\` prefix
/// that Windows adds. Falls back to `normalize_path` if the path does not
/// exist yet.
///
/// Contract: the input is a "normal" path (no `\\?\` prefix). The output is
/// always display-friendly: no `\\?\`, no `..` components. On Windows UNC
/// paths (`\\?\UNC\server\share`), the result is `\\server\share`.
///
/// The result is for display, logging, and scope matching only. Do not pass
/// it to Win32 filesystem APIs if the path exceeds 260 characters (the
/// `\\?\` prefix is what bypasses that limit).
pub fn canonicalize_clean(path: &Path) -> PathBuf {
    match fs::canonicalize(path) {
        Ok(canon) => strip_windows_extended_prefix(&canon),
        Err(_) => normalize_path(path),
    }
}

/// Canonicalize a path by resolving each component left-to-right through
/// the filesystem.
///
/// At each step, the accumulated path is canonicalized so that symlinks
/// are resolved *before* a subsequent `..` component can traverse through
/// them. For non-existent tail components, falls back to lexical append.
///
/// This is the correct canonicalization for security-sensitive path checks
/// (boundary verification, scope matching) where symlink escapes matter.
/// Unlike `canonicalize_clean`, this never resolves `..` lexically when
/// a symlink is in play. A symlink to nothing resolves to the path a write
/// through it would create.
///
/// Returns `None` if the root/prefix portion of the path cannot be resolved.
pub fn incremental_canonicalize(path: &Path) -> Option<PathBuf> {
    canonicalize_through(path, &mut { MAX_DANGLING_LINKS })
}

/// [`incremental_canonicalize`] that follows at most `links` more symlinks to
/// nothing.
fn canonicalize_through(path: &Path, links: &mut usize) -> Option<PathBuf> {
    let mut current = PathBuf::new();

    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                current.push(component);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                let next = current.join("..");
                if let Ok(canon) = next.canonicalize() {
                    current = strip_windows_extended_prefix(&canon);
                } else if let Some(Component::Normal(_)) = current.components().next_back() {
                    current.pop();
                }
            }
            Component::Normal(name) => {
                let next = current.join(name);
                current = match next.canonicalize() {
                    Ok(canon) => strip_windows_extended_prefix(&canon),
                    Err(_) => match fs::read_link(&next) {
                        Ok(target) if *links > 0 => {
                            *links -= 1;
                            canonicalize_through(&current.join(target), links)?
                        }
                        // `current` is already canonical from a prior iteration,
                        // so we can append the non-existent tail directly without
                        // re-resolving the parent.
                        _ => next,
                    },
                };
            }
        }
    }

    if current.as_os_str().is_empty() {
        None
    } else {
        Some(current)
    }
}

/// Strip the `\\?\` prefix that Windows `canonicalize` adds, using the
/// Rust `Prefix` enum for correct WTF-8 handling (no `.to_str()` lossy
/// conversion).
///
/// `\\?\C:\foo` becomes `C:\foo`.
/// `\\?\UNC\server\share\dir` becomes `\\server\share\dir`.
///
/// **Contract**: the result is for display, logging, and scope matching only.
/// Do not pass it to Win32 filesystem APIs if the path exceeds 260 characters
/// (the `\\?\` prefix is what bypasses that limit).
#[cfg(windows)]
fn strip_windows_extended_prefix(canon: &Path) -> PathBuf {
    use std::path::Prefix;

    let mut components = canon.components();
    let Some(Component::Prefix(pfx)) = components.next() else {
        return canon.to_path_buf();
    };
    let rest = components.as_path();
    match pfx.kind() {
        Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:", drive as char)).join(rest),
        Prefix::VerbatimUNC(server, share) => {
            let mut base = PathBuf::from(r"\\");
            base.push(server);
            base.push(share);
            base.join(rest)
        }
        _ => canon.to_path_buf(),
    }
}

#[cfg(not(windows))]
fn strip_windows_extended_prefix(canon: &Path) -> PathBuf {
    canon.to_path_buf()
}

fn state_logs(s: &impl BaseStrategy, fallback: &Path, app_dir_name: &str) -> (PathBuf, PathBuf) {
    let state_base = s.state_dir();
    let state = state_base
        .as_ref()
        .map(|d| d.join(app_dir_name))
        .unwrap_or_else(|| fallback.to_path_buf());
    let logs = state_base
        .as_ref()
        .and_then(|d| d.parent().map(|p| p.join("logs").join(app_dir_name)))
        .unwrap_or_else(|| fallback.to_path_buf());
    (state, logs)
}

/// `temp_root` is a parameter rather than an `env::temp_dir()` read so the join
/// stays pure and testable, and so the caller controls when it is sampled:
/// [`scratch_dir`] is what `TMPDIR` is later pointed at, and reading the
/// variable after that redirect would nest the namespace inside itself. A child
/// Caudra inherits the redirected variable, so the caller passes the root
/// [`unnested_temp_root`] finds above it.
fn paths_for(strategy: &impl BaseStrategy, app_dir_name: &str, temp_root: &Path) -> Paths {
    let config = strategy.config_dir().join(app_dir_name);
    let data = strategy.data_dir().join(app_dir_name);
    let cache = strategy.cache_dir().join(app_dir_name);
    let scratch = temp_root.join(app_dir_name);
    let (state, logs) = state_logs(strategy, &data, app_dir_name);
    Paths {
        app_dir_name: app_dir_name.to_owned(),
        config,
        data,
        state,
        logs,
        cache,
        scratch,
    }
}

/// The temp root above any project scratch directories `temp_dir` sits in.
/// A Caudra started by another, by a restart, a tool shell or a terminal,
/// inherits a `TMPDIR` aimed at that one's scratch directory, and taking it as
/// the temp root would nest every scratch path one level deeper per launch.
fn unnested_temp_root(temp_dir: &Path, namespaces: &[&str]) -> PathBuf {
    fn name(path: &Path) -> Option<&str> {
        path.file_name().and_then(OsStr::to_str)
    }
    let mut root = temp_dir;
    while name(root).is_some_and(ends_with_phrase)
        && let Some(namespace_dir) = root.parent()
        && name(namespace_dir).is_some_and(|name| namespaces.contains(&name))
        && let Some(outer) = namespace_dir.parent()
    {
        root = outer;
    }
    root.to_path_buf()
}

/// The bases a test binary resolves: each one its environment names, else a
/// directory of its own below a root only this process uses, so a test run by
/// hand never opens the session database, config, or caches that the user's
/// Caudra processes share. A base that names the user's own directory anyway
/// is refused rather than used.
#[cfg(debug_assertions)]
struct TestBases {
    home: PathBuf,
    config: PathBuf,
    data: PathBuf,
    state: PathBuf,
    cache: PathBuf,
}

#[cfg(debug_assertions)]
impl TestBases {
    fn new(
        home: &Path,
        root: &Path,
        variable: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, PathsError> {
        let [config, data, state, cache] = TEST_BASES.map(|(name, role, home_default)| {
            let base = variable(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| root.join(role));
            if base == home.join(home_default) {
                return Err(PathsError::UserDirInTest(base));
            }
            Ok(base)
        });
        Ok(Self {
            home: home.to_path_buf(),
            config: config?,
            data: data?,
            state: state?,
            cache: cache?,
        })
    }
}

#[cfg(debug_assertions)]
impl BaseStrategy for TestBases {
    fn home_dir(&self) -> &Path {
        &self.home
    }

    fn config_dir(&self) -> PathBuf {
        self.config.clone()
    }

    fn data_dir(&self) -> PathBuf {
        self.data.clone()
    }

    fn cache_dir(&self) -> PathBuf {
        self.cache.clone()
    }

    fn state_dir(&self) -> Option<PathBuf> {
        Some(self.state.clone())
    }

    fn runtime_dir(&self) -> Option<PathBuf> {
        None
    }
}

#[cfg(debug_assertions)]
fn is_test_binary() -> bool {
    env::current_exe().is_ok_and(|exe| {
        exe.file_stem()
            .and_then(OsStr::to_str)
            .and_then(|stem| stem.rsplit_once('-'))
            .is_some_and(|(_, hash)| {
                hash.len() == TEST_BINARY_HASH_LEN
                    && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
    })
}

fn resolve() -> Result<&'static Paths, &'static PathsError> {
    STRATEGY
        .get_or_init(|| {
            let raw = env::var_os(NAMESPACE_ENV);
            let namespace = namespace_from(raw.as_deref())?.unwrap_or(APP_DIR_NAME);
            let strategy = etcetera::choose_base_strategy().map_err(|_| PathsError::BaseDirs)?;
            let temp_root = env::temp_dir();
            let scratch_temp_root = unnested_temp_root(
                &temp_root,
                &[namespace, app_dir_name(false), app_dir_name(true)],
            );
            #[cfg(debug_assertions)]
            if is_test_binary() {
                let root = temp_root.join(format!("{TEST_ROOT_PREFIX}{}", std::process::id()));
                let bases = TestBases::new(strategy.home_dir(), &root, |name| env::var_os(name))?;
                return Ok(
                    paths_for(&bases, namespace, &scratch_temp_root).with_platform_links_resolved()
                );
            }
            Ok(paths_for(&strategy, namespace, &scratch_temp_root).with_platform_links_resolved())
        })
        .as_ref()
}

fn err(error: &PathsError) -> std::io::Error {
    let kind = match error {
        PathsError::BaseDirs => std::io::ErrorKind::NotFound,
        PathsError::Namespace(_) => std::io::ErrorKind::InvalidInput,
        #[cfg(debug_assertions)]
        PathsError::UserDirInTest(_) => std::io::ErrorKind::PermissionDenied,
    };
    std::io::Error::new(kind, error.to_string())
}

/// Validate an explicit namespace once, before anything touches a platform
/// directory, so a rejected value is reported where the user can act on it.
pub fn check_namespace_override() -> Result<(), NamespaceError> {
    match resolve() {
        Err(PathsError::Namespace(error)) => Err(error.clone()),
        _ => Ok(()),
    }
}

/// Parents belong to the platform and keep whatever mode it gives them; the
/// directory Caudra owns is created owner-only so that what lands on disk does
/// not depend on the umask of whichever run happened to create it first.
/// [`PrivateFile`](crate::private_file::PrivateFile) refuses to read through a
/// group-writable ancestor, so a permissive umask here makes config, auth, and
/// state unreadable.
fn ensure(path: &Path) -> Result<PathBuf, std::io::Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    ensure_private_dir(path)
}

/// Create one owner-only directory, refusing to accept an entry somebody else
/// put there first.
///
/// The scratch tree is the one part of Caudra that lives in a world-writable
/// directory under a predictable name, `TMPDIR` aims every child process at it,
/// and permission policy pre-allows writes below it. A local user who wins the
/// race and leaves a symlink behind would redirect all three. `create_dir_all`
/// follows such a link without complaint, so every directory Caudra owns is
/// created one at a time through this instead.
pub fn ensure_private_dir(path: &Path) -> Result<PathBuf, std::io::Error> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let builder = &mut fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(DIRECTORY_MODE);
            match builder.create(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            fs::symlink_metadata(path)?
        }
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing to use {} as a private directory", path.display()),
        ));
    }
    Ok(path.to_path_buf())
}

/// Repair the directories Caudra created for itself before it guaranteed their
/// mode, returning the ones actually changed so startup can say so.
///
/// Only Caudra's own directories are touched. An ancestor such as `~/.config`
/// is shared with every other application and its mode is not ours to decide,
/// and a directory owned by somebody else is a refusal to report rather than a
/// permission to change. Duplicates need no filtering: a path repaired once is
/// already owner-only when it is reached again as another role.
pub fn tighten_private_dirs() -> Vec<PathBuf> {
    let Ok(paths) = resolve() else {
        return Vec::new();
    };
    [
        &paths.config,
        &paths.data,
        &paths.state,
        &paths.logs,
        &paths.cache,
    ]
    .into_iter()
    .filter(|path| tighten_private_dir(path))
    .cloned()
    .chain(tighten_project_dirs(&paths.state))
    .collect()
}

/// The projects directory, each project's state directory, and the directories
/// directly inside those. A build from before [`crate::StateDir::ensure_subdir`]
/// set their mode created them with the ambient umask, and a plan below a
/// group-writable one is refused.
fn tighten_project_dirs(state: &Path) -> Vec<PathBuf> {
    let projects = state.join(PROJECTS_DIR);
    child_dirs(&projects)
        .flat_map(|project| child_dirs(&project).chain(iter::once(project)))
        .chain(iter::once(projects))
        .filter(|dir| tighten_private_dir(dir))
        .collect()
}

/// The directories in `dir`, never following a link.
fn child_dirs(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
}

#[cfg(unix)]
fn tighten_private_dir(path: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    let mode = metadata.mode() & 0o777;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || mode & GROUP_OTHER_WRITE == 0
    {
        return false;
    }
    match fs::set_permissions(path, fs::Permissions::from_mode(DIRECTORY_MODE)) {
        Ok(()) => {
            tracing::warn!(
                path = %path.display(),
                previous_mode = format!("{mode:o}"),
                mode = format!("{DIRECTORY_MODE:o}"),
                "tightened a group-writable Caudra directory to owner-only"
            );
            true
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                previous_mode = format!("{mode:o}"),
                %error,
                "cannot tighten a group-writable Caudra directory; private files under it stay unreadable"
            );
            false
        }
    }
}

#[cfg(not(unix))]
fn tighten_private_dir(_path: &Path) -> bool {
    false
}

fn active_path(field: fn(&Paths) -> &Path) -> Result<PathBuf, std::io::Error> {
    ensure(field(resolve().map_err(err)?))
}

pub fn config_dir() -> Result<PathBuf, std::io::Error> {
    active_path(|paths| &paths.config)
}

pub fn config_dir_path() -> Result<PathBuf, std::io::Error> {
    Ok(resolve().map_err(err)?.config.clone())
}

pub fn data_dir() -> Result<PathBuf, std::io::Error> {
    active_path(|paths| &paths.data)
}

pub fn data_dir_path() -> Result<PathBuf, std::io::Error> {
    Ok(resolve().map_err(err)?.data.clone())
}

pub fn state_dir() -> Result<PathBuf, std::io::Error> {
    active_path(|paths| &paths.state)
}

pub fn state_dir_path() -> Result<PathBuf, std::io::Error> {
    Ok(resolve().map_err(err)?.state.clone())
}

pub fn logs_dir() -> Result<PathBuf, std::io::Error> {
    active_path(|paths| &paths.logs)
}

pub fn logs_dir_path() -> Result<PathBuf, std::io::Error> {
    Ok(resolve().map_err(err)?.logs.clone())
}

pub fn cache_dir() -> Result<PathBuf, std::io::Error> {
    active_path(|paths| &paths.cache)
}

pub fn cache_dir_path() -> Result<PathBuf, std::io::Error> {
    Ok(resolve().map_err(err)?.cache.clone())
}

/// The root every project's scratch directory sits under. Namespaced like every
/// other directory, so a debug build never shares scratch with a release.
///
/// Permission policy pre-allows the whole root rather than the current project's
/// subdirectory. `/cd` rebinds the project but cannot move `TMPDIR`, which is
/// fixed for the life of the process, so a narrower grant would strand a path
/// the model was already handed.
///
/// Resolving this fixes the temp root for the process, which is why the redirect
/// that points `TMPDIR` inside it must call this before setting the variable.
pub fn scratch_root() -> Result<PathBuf, std::io::Error> {
    ensure_private_dir(&scratch_root_path()?)
}

pub fn scratch_root_path() -> Result<PathBuf, std::io::Error> {
    Ok(resolve().map_err(err)?.scratch.clone())
}

/// The single directory name every platform root is namespaced by, including
/// the `CAUDRA_NAMESPACE` override. A remote scratch directory joins it to a
/// temp root this process cannot see, so the name has to be available apart
/// from any local path built from it.
pub fn active_app_dir_name() -> Result<&'static str, std::io::Error> {
    Ok(&resolve().map_err(err)?.app_dir_name)
}

pub fn home() -> Option<PathBuf> {
    etcetera::home_dir().ok()
}

/// The user-level config directory for `subdir`. Pure: no env reads, no
/// process-home fallback. Production callers pass `config_dir().ok()`, which
/// honors `XDG_CONFIG_HOME` and the Windows `AppData\Roaming` strategy via
/// `resolve()`; tests pass tempdirs.
pub fn user_config_dir(config: Option<&Path>, subdir: &str) -> Option<PathBuf> {
    config.map(|dir| dir.join(subdir))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::process::Command;

    use test_case::test_case;

    use super::*;
    #[cfg(unix)]
    use crate::StateDir;
    use crate::derived_phrase;
    #[cfg(unix)]
    use crate::private_file::{FileRevision, PrivateFile};
    use crate::projects::project_scratch_name;
    #[cfg(unix)]
    use crate::sessions::SessionDatabase;

    const RESOLVES_ITS_DIRECTORIES: &str = "CAUDRA_TEST_RESOLVES_ITS_DIRECTORIES";
    #[cfg(unix)]
    const DIRECTORY_RESOLVER: &str = "paths::tests::directory_resolver_process";
    const RESOLVED_MARK: &str = "resolved=";
    #[cfg(unix)]
    const RESOLVING: &str = "resolving";
    #[cfg(unix)]
    const TEST_BASE_VARIABLES: [&str; 4] = [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ];
    #[cfg(unix)]
    const MODE_MASK: u32 = 0o777;
    #[cfg(unix)]
    const SHARED_MODE: u32 = 0o755;
    #[cfg(unix)]
    const GROUP_WRITABLE_MODE: u32 = 0o775;
    const TEMP_ROOT: &str = "/tmp";
    const RELEASE: &str = app_dir_name(false);
    const DEBUG: &str = app_dir_name(true);
    const PROJECT: &str = "/home/user/caudra";
    const PLAIN_NAME: &str = "tmp";
    #[cfg(unix)]
    const LINK_TARGET: &str = "private";
    #[cfg(unix)]
    const LINK_NAME: &str = "var";
    #[cfg(unix)]
    const CONFIG_BASE: &str = "config";
    #[cfg(unix)]
    const STATE_BASE: &str = "state";
    #[cfg(unix)]
    const PRIVATE_FILE_NAME: &str = "auth.json";
    #[cfg(unix)]
    const PRIVATE_CONTENTS: &[u8] = b"{}";

    struct TestStrategy {
        home: PathBuf,
        config: PathBuf,
        data: PathBuf,
        cache: PathBuf,
        state: Option<PathBuf>,
    }

    impl TestStrategy {
        fn new(root: &Path, has_state_dir: bool) -> Self {
            Self {
                home: root.join("home"),
                config: root.join("config"),
                data: root.join("data"),
                cache: root.join("cache"),
                state: has_state_dir.then(|| root.join("state")),
            }
        }
    }

    impl BaseStrategy for TestStrategy {
        fn home_dir(&self) -> &Path {
            &self.home
        }

        fn config_dir(&self) -> PathBuf {
            self.config.clone()
        }

        fn data_dir(&self) -> PathBuf {
            self.data.clone()
        }

        fn cache_dir(&self) -> PathBuf {
            self.cache.clone()
        }

        fn state_dir(&self) -> Option<PathBuf> {
            self.state.clone()
        }

        fn runtime_dir(&self) -> Option<PathBuf> {
            None
        }
    }

    /// Prints every directory Caudra resolves from its environment, when a
    /// test runs it as a child process. A no-op otherwise.
    #[test]
    fn directory_resolver_process() {
        if env::var_os(RESOLVES_ITS_DIRECTORIES).is_none() {
            return;
        }
        let paths = resolve().unwrap();
        let ephemeral = crate::ephemeral_parent();
        for dir in [
            &paths.config,
            &paths.data,
            &paths.state,
            &paths.logs,
            &paths.cache,
            &paths.scratch,
            &ephemeral,
        ] {
            println!("\n{RESOLVED_MARK}{}", dir.display());
        }
    }

    /// The resolver's process id beside the directories it printed.
    #[cfg(unix)]
    fn resolved_directories(mut resolver: Command) -> (u32, Vec<String>) {
        let child = resolver
            .args(["--exact", DIRECTORY_RESOLVER, "--nocapture"])
            .env(RESOLVES_ITS_DIRECTORIES, RESOLVING)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        let directories = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_once(RESOLVED_MARK))
            .map(|(_, dir)| dir.to_owned())
            .collect();
        (pid, directories)
    }

    /// Nothing outside [`RESOLVER_VARIABLES`] moves a directory Caudra
    /// resolves, of what this environment holds. The bases are named for
    /// both resolvers, since a test binary otherwise keeps them below a root
    /// named for its own process.
    #[cfg(unix)]
    #[test]
    fn directories_resolve_from_the_resolver_variables_alone() {
        let bases = tempfile::tempdir().unwrap();
        let named = TEST_BASE_VARIABLES.map(|name| (name, bases.path().join(name)));
        let resolver = env::current_exe().unwrap();
        let mut everything = Command::new(&resolver);
        everything.envs(named.clone());
        let mut alone = Command::new(&resolver);
        alone
            .env_clear()
            .envs(
                RESOLVER_VARIABLES
                    .iter()
                    .filter_map(|name| Some((name, env::var_os(name)?))),
            )
            .envs(named);

        let (_, from_everything) = resolved_directories(everything);
        let (_, from_the_resolver_variables) = resolved_directories(alone);

        assert!(!from_everything.is_empty());
        assert_eq!(from_the_resolver_variables, from_everything);
    }

    /// A test binary run by hand, without nextest's fresh directories, keeps
    /// every base its environment leaves unnamed below a root of its own, and
    /// nothing below `HOME`.
    #[cfg(all(unix, debug_assertions))]
    #[test_case(&[] ; "none named")]
    #[test_case(&["XDG_STATE_HOME"] ; "state named")]
    #[test_case(&TEST_BASE_VARIABLES ; "all named")]
    fn a_test_binary_resolves_unnamed_bases_below_a_root_of_its_own(named: &[&str]) {
        let home = tempfile::tempdir().unwrap();
        let temp_root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let mut resolver = Command::new(env::current_exe().unwrap());
        resolver
            .env_clear()
            .env("HOME", home.path())
            .env("TMPDIR", temp_root.path())
            .envs(named.iter().map(|name| (name, elsewhere.path().join(name))));

        let (pid, resolved) = resolved_directories(resolver);

        let root = fs::canonicalize(temp_root.path())
            .unwrap()
            .join(format!("{TEST_ROOT_PREFIX}{pid}"));
        for (name, role, _) in TEST_BASES {
            let base = if named.contains(&name) {
                fs::canonicalize(elsewhere.path()).unwrap().join(name)
            } else {
                root.join(role)
            };
            let expected = base.join(APP_DIR_NAME).display().to_string();
            assert!(resolved.contains(&expected), "{expected} in {resolved:?}");
        }
        assert!(
            resolved
                .iter()
                .all(|dir| !Path::new(dir).starts_with(home.path())),
            "{resolved:?}"
        );
    }

    #[cfg(debug_assertions)]
    #[test_case("XDG_CONFIG_HOME", ".config" ; "config")]
    #[test_case("XDG_DATA_HOME", ".local/share" ; "data")]
    #[test_case("XDG_STATE_HOME", ".local/state" ; "state")]
    #[test_case("XDG_CACHE_HOME", ".cache" ; "cache")]
    fn a_test_binary_refuses_a_base_that_names_the_users_own(name: &str, home_default: &str) {
        let home = tempfile::tempdir().unwrap();
        let users_own = home.path().join(home_default);

        let bases = TestBases::new(home.path(), &home.path().join("root"), |variable| {
            (variable == name).then(|| users_own.clone().into_os_string())
        });

        assert!(matches!(bases, Err(PathsError::UserDirInTest(dir)) if dir == users_own));
    }

    #[test]
    fn app_directory_name_is_isolated_by_build_profile() {
        assert_eq!(app_dir_name(false), "caudra");
        assert_eq!(app_dir_name(true), "caudra-debug");
    }

    #[test_case("caudra-debug" ; "build profile name")]
    #[test_case("caudra-scratch" ; "overridden name")]
    fn paths_use_selected_app_directory_name(name: &str) {
        let root = tempfile::tempdir().unwrap();
        let strategy = TestStrategy::new(root.path(), true);

        let paths = paths_for(&strategy, name, &root.path().join("tmp"));

        assert_eq!(paths.config, root.path().join("config").join(name));
        assert_eq!(paths.data, root.path().join("data").join(name));
        assert_eq!(paths.state, root.path().join("state").join(name));
        assert_eq!(paths.logs, root.path().join("logs").join(name));
        assert_eq!(paths.cache, root.path().join("cache").join(name));
        assert_eq!(paths.scratch, root.path().join("tmp").join(name));
    }

    /// A strategy root reached through a link, as macOS reaches its temp
    /// directory through `/var -> /private/var`, and the path naming it. Its
    /// config base is owner-only whatever the umask, as private files need.
    #[cfg(unix)]
    fn linked_strategy_root() -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(DIRECTORY_MODE))
            .tempdir()
            .unwrap();
        let linked = root.path().join(LINK_NAME);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(DIRECTORY_MODE)
            .create(root.path().join(LINK_TARGET).join(CONFIG_BASE))
            .unwrap();
        std::os::unix::fs::symlink(LINK_TARGET, &linked).unwrap();
        (root, linked)
    }

    #[cfg(unix)]
    fn resolved_paths_below(strategy_root: &Path) -> Paths {
        let strategy = TestStrategy::new(strategy_root, true);
        paths_for(&strategy, APP_DIR_NAME, &strategy_root.join(PLAIN_NAME))
            .with_platform_links_resolved()
    }

    #[cfg(unix)]
    #[test]
    fn a_base_below_a_linked_parent_opens_the_state_database_and_private_files() {
        let (_root, linked) = linked_strategy_root();
        let paths = resolved_paths_below(&linked);

        let state = StateDir::from_path(ensure(&paths.state).unwrap());
        SessionDatabase::open_state(&state).unwrap();
        let file = PrivateFile::new(
            ensure(&paths.config).unwrap().join(PRIVATE_FILE_NAME),
            PRIVATE_CONTENTS.len(),
        )
        .unwrap();
        file.compare_exchange(&FileRevision::Missing, Some(PRIVATE_CONTENTS))
            .unwrap();

        assert_eq!(file.load().unwrap().data.as_deref(), Some(PRIVATE_CONTENTS));
    }

    /// Resolving stops above Caudra's own directory, so a link planted in its
    /// place is refused as before.
    #[cfg(unix)]
    #[test]
    fn a_link_planted_as_caudras_own_directory_below_a_linked_parent_is_refused() {
        let (root, linked) = linked_strategy_root();
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::create_dir(linked.join(STATE_BASE)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, linked.join(STATE_BASE).join(APP_DIR_NAME)).unwrap();
        let paths = resolved_paths_below(&linked);

        let error = ensure(&paths.state).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test_case("art/page.png", "new/page.png" ; "through_each_of_them")]
    #[test_case("loop/page.png", "loop/page.png" ; "until_they_go_in_circles")]
    fn a_symlink_to_nothing_leads_to_what_a_write_would_create(path: &str, place: &str) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.join("folder")).unwrap();
        for (link, target) in [
            ("art", "folder/next"),
            ("folder/next", "../new"),
            ("loop", "loop/../loop"),
        ] {
            std::os::unix::fs::symlink(target, root.join(link)).unwrap();
        }
        assert_eq!(
            incremental_canonicalize(&root.join(path)),
            Some(root.join(place))
        );
    }

    /// The whole reason the scratch levels bypass `create_dir_all`: another
    /// local user can win the race in a world-writable temp root, and a
    /// symlink left behind would silently redirect everything `TMPDIR` aims
    /// at the directory, including writes permission policy pre-allows.
    #[test]
    #[cfg(unix)]
    fn a_planted_symlink_is_refused_rather_than_followed() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = root.path().join("elsewhere");
        let planted = root.path().join("planted");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &planted).unwrap();

        let error = ensure_private_dir(&planted).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    #[cfg(unix)]
    fn a_created_directory_is_owner_only_and_reopening_it_changes_nothing() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("scratch");

        let created = ensure_private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&created).unwrap().permissions().mode();

        assert_eq!(mode & MODE_MASK, DIRECTORY_MODE);
        assert_eq!(ensure_private_dir(&dir).unwrap(), created);
    }

    /// The parent is somebody else's directory — `~/.config` is shared with
    /// every other application — so creating ours must not restyle it, while
    /// ours lands owner-only whatever umask the run happened to have.
    #[test]
    #[cfg(unix)]
    fn ensure_creates_the_parent_without_deciding_its_mode() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("config");
        let ours = parent.join(APP_DIR_NAME);
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(SHARED_MODE)).unwrap();

        let created = ensure(&ours).unwrap();

        assert_eq!(mode_of(&created), DIRECTORY_MODE);
        assert_eq!(mode_of(&parent), SHARED_MODE);
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;

        fs::metadata(path).unwrap().permissions().mode() & MODE_MASK
    }

    #[cfg(unix)]
    #[test_case(0o775 ; "group writable")]
    #[test_case(0o777 ; "world writable")]
    #[test_case(0o702 ; "other write only")]
    fn a_writable_directory_is_repaired_without_touching_its_parent(mode: u32) {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("config");
        let ours = parent.join(APP_DIR_NAME);
        fs::create_dir_all(&ours).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(SHARED_MODE)).unwrap();
        fs::set_permissions(&ours, fs::Permissions::from_mode(mode)).unwrap();

        assert!(tighten_private_dir(&ours));

        assert_eq!(mode_of(&ours), DIRECTORY_MODE);
        assert_eq!(mode_of(&parent), SHARED_MODE);
    }

    /// Only write is rejected, so a group-readable directory is sound and stays
    /// as the user left it. Tightening it would be a preference, not a repair.
    #[cfg(unix)]
    #[test_case(DIRECTORY_MODE ; "already owner only")]
    #[test_case(0o750 ; "group readable but not writable")]
    fn a_sound_directory_is_left_as_the_user_left_it(mode: u32) {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(APP_DIR_NAME);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();

        assert!(!tighten_private_dir(&dir));
        assert_eq!(mode_of(&dir), mode);
    }

    /// A symlink is [`ensure_private_dir`]'s refusal to report rather than a
    /// mode to repair, and chasing it would tighten a directory Caudra does not
    /// own. An absent directory is created owner-only, never chmodded.
    #[test]
    #[cfg(unix)]
    fn a_planted_symlink_and_an_absent_directory_are_not_repaired() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let elsewhere = root.path().join("elsewhere");
        let planted = root.path().join("planted");
        fs::create_dir(&elsewhere).unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(GROUP_WRITABLE_MODE)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &planted).unwrap();

        assert!(!tighten_private_dir(&planted));
        assert!(!tighten_private_dir(&root.path().join("absent")));
        assert_eq!(mode_of(&elsewhere), GROUP_WRITABLE_MODE);
    }

    /// An older build left project state group-writable, which refuses every
    /// plan below it. Startup repairs the project and the directories in it,
    /// and leaves a linked project and anything deeper alone.
    #[test]
    #[cfg(unix)]
    fn group_writable_project_state_is_repaired() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let projects = root.path().join(PROJECTS_DIR);
        let project = projects.join("project");
        let plans = project.join("plans");
        let deeper = plans.join("deeper");
        let sound = projects.join("sound");
        let elsewhere = root.path().join("elsewhere");
        for dir in [&deeper, &sound, &elsewhere] {
            fs::create_dir_all(dir).unwrap();
        }
        std::os::unix::fs::symlink(&elsewhere, projects.join("linked")).unwrap();
        for dir in [&projects, &project, &plans, &deeper, &elsewhere] {
            fs::set_permissions(dir, fs::Permissions::from_mode(GROUP_WRITABLE_MODE)).unwrap();
        }
        fs::set_permissions(&sound, fs::Permissions::from_mode(DIRECTORY_MODE)).unwrap();

        let mut tightened = tighten_project_dirs(root.path());
        tightened.sort();

        assert_eq!(
            tightened,
            [projects.clone(), project.clone(), plans.clone()]
        );
        assert_eq!(mode_of(&projects), DIRECTORY_MODE);
        assert_eq!(mode_of(&project), DIRECTORY_MODE);
        assert_eq!(mode_of(&plans), DIRECTORY_MODE);
        assert_eq!(mode_of(&deeper), GROUP_WRITABLE_MODE);
        assert_eq!(mode_of(&elsewhere), GROUP_WRITABLE_MODE);
        assert!(tighten_project_dirs(root.path()).is_empty());
    }

    #[test]
    fn scratch_sits_beside_the_temp_root_rather_than_inside_a_previous_scratch() {
        let root = tempfile::tempdir().unwrap();
        let strategy = TestStrategy::new(root.path(), true);
        let temp_root = root.path().join("tmp");

        let first = paths_for(&strategy, APP_DIR_NAME, &temp_root);
        let second = paths_for(&strategy, APP_DIR_NAME, &temp_root);

        assert_eq!(first.scratch, second.scratch);
        assert_eq!(first.scratch.parent(), Some(temp_root.as_path()));
    }

    #[test_case(None, None ; "unset")]
    #[test_case(Some(""), None ; "empty")]
    #[test_case(Some("   "), None ; "whitespace only")]
    #[test_case(Some("caudra"), Some("caudra") ; "release name")]
    #[test_case(Some("caudra-scratch"), Some("caudra-scratch") ; "custom name")]
    #[test_case(Some(" caudra-scratch "), Some("caudra-scratch") ; "surrounding whitespace")]
    #[test_case(Some("work.space"), Some("work.space") ; "interior dot")]
    fn namespace_override_accepts_a_single_segment(raw: Option<&str>, expected: Option<&str>) {
        assert_eq!(namespace_from(raw.map(OsStr::new)).unwrap(), expected);
    }

    #[test_case("." ; "current directory")]
    #[test_case(".." ; "parent directory")]
    #[test_case("a/b" ; "nested")]
    #[test_case("a/" ; "trailing separator")]
    #[test_case("/abs" ; "absolute")]
    #[test_case("../escape" ; "traversal")]
    #[cfg_attr(windows, test_case(r"C:\x" ; "windows drive"))]
    fn namespace_override_rejects_anything_that_is_not_a_segment(raw: &str) {
        assert!(matches!(
            namespace_from(Some(OsStr::new(raw))),
            Err(NamespaceError::NotASegment(_))
        ));
    }

    #[test]
    #[cfg(unix)]
    fn namespace_override_rejects_non_utf8() {
        use std::os::unix::ffi::OsStrExt;

        assert!(matches!(
            namespace_from(Some(OsStr::from_bytes(&[0xff]))),
            Err(NamespaceError::NotUtf8)
        ));
    }

    #[test]
    fn paths_without_state_directory_use_namespaced_data_directory() {
        let root = tempfile::tempdir().unwrap();
        let strategy = TestStrategy::new(root.path(), false);

        let paths = paths_for(&strategy, "caudra-debug", &root.path().join("tmp"));
        let data = root.path().join("data/caudra-debug");

        assert_eq!(paths.state, data);
        assert_eq!(paths.logs, data);
    }

    #[test]
    fn normalize_path_resolves_parent() {
        let cwd = std::env::current_dir().unwrap();
        let input = cwd.join("a").join("b").join("..").join("c");
        let expected = cwd.join("a").join("c");
        assert_eq!(normalize_path(&input), expected);
    }

    #[test]
    fn normalize_path_resolves_dot() {
        let cwd = std::env::current_dir().unwrap();
        let input = cwd.join("a").join(".").join("b");
        let expected = cwd.join("a").join("b");
        assert_eq!(normalize_path(&input), expected);
    }

    #[test]
    fn normalize_path_does_not_pop_past_root() {
        // /../etc should produce /etc, not the relative "etc"
        let result = normalize_path(Path::new("/../etc"));
        assert!(result.is_absolute(), "must stay absolute: {result:?}");
        #[cfg(unix)]
        assert_eq!(result, PathBuf::from("/etc"));
    }

    #[test]
    #[cfg(windows)]
    fn strip_extended_prefix_local_drive() {
        let input = Path::new(r"\\?\C:\Users\test\file.txt");
        let result = strip_windows_extended_prefix(input);
        assert_eq!(result, PathBuf::from(r"C:\Users\test\file.txt"));
    }

    #[test]
    #[cfg(windows)]
    fn strip_extended_prefix_unc_share() {
        let input = Path::new(r"\\?\UNC\server\share\dir\file.txt");
        let result = strip_windows_extended_prefix(input);
        assert_eq!(result, PathBuf::from(r"\\server\share\dir\file.txt"));
    }

    #[test]
    #[cfg(windows)]
    fn strip_extended_prefix_no_prefix() {
        let input = Path::new(r"C:\already\normal\path.txt");
        let result = strip_windows_extended_prefix(input);
        assert_eq!(result, PathBuf::from(r"C:\already\normal\path.txt"));
    }

    #[test]
    #[cfg(windows)]
    fn canonicalize_clean_strips_extended_prefix() {
        let tmp = std::env::temp_dir();
        let result = canonicalize_clean(&tmp);
        let s = result.to_str().unwrap();
        assert!(
            !s.starts_with(r"\\?\"),
            "should not have \\\\?\\ prefix: {s}"
        );
    }

    #[test]
    fn user_config_dir_joins_the_given_config_root() {
        let config = tempfile::tempdir().unwrap();

        assert_eq!(
            user_config_dir(Some(config.path()), "AGENTS.md"),
            Some(config.path().join("AGENTS.md"))
        );
        assert_eq!(user_config_dir(None, "AGENTS.md"), None);
    }

    #[test]
    fn user_config_dir_does_not_depend_on_process_env() {
        let config = tempfile::tempdir().unwrap();
        let hostile = tempfile::tempdir().unwrap();

        let prev = std::env::var_os("XDG_CONFIG_HOME");
        // SAFETY: tests run single-threaded within a process nextest invokes once.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", hostile.path()) };

        let dir = user_config_dir(Some(config.path()), "AGENTS.md");

        // SAFETY: same single-threaded assumption as above.
        unsafe {
            match prev {
                Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                None => std::env::remove_var("XDG_CONFIG_HOME"),
            }
        }

        assert_eq!(dir, Some(config.path().join("AGENTS.md")));
    }

    fn scratch_dirs(levels: &[&str]) -> PathBuf {
        let scratch = project_scratch_name(Path::new(PROJECT));
        levels
            .iter()
            .fold(PathBuf::from(TEMP_ROOT), |path, namespace| {
                path.join(namespace).join(&scratch)
            })
    }

    #[test_case(&[] ; "no_scratch_directory")]
    #[test_case(&[RELEASE] ; "one_level")]
    #[test_case(&[RELEASE, RELEASE, RELEASE] ; "nested_by_restarts")]
    #[test_case(&[DEBUG, RELEASE] ; "release_started_from_a_debug_shell")]
    fn unnests_an_inherited_scratch_directory(levels: &[&str]) {
        assert_eq!(
            unnested_temp_root(&scratch_dirs(levels), &[RELEASE, DEBUG]),
            Path::new(TEMP_ROOT)
        );
    }

    #[test_case(Path::new(PROJECT).join(PLAIN_NAME) ; "leaf_is_no_phrase")]
    #[test_case(scratch_dirs(&[PLAIN_NAME]) ; "parent_is_no_namespace")]
    #[test_case(scratch_dirs(&[RELEASE]).join(PLAIN_NAME) ; "below_a_scratch_directory")]
    #[test_case(
        Path::new(TEMP_ROOT).join(RELEASE).join(derived_phrase(RELEASE, PROJECT.as_bytes()))
        ; "bare_phrase"
    )]
    fn keeps_a_temp_dir_that_is_no_scratch_directory(temp_dir: PathBuf) {
        assert_eq!(unnested_temp_root(&temp_dir, &[RELEASE, DEBUG]), temp_dir);
    }
}
