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
//! the repository it would pick, and refuse one that is not a regular file or is too large.

use std::collections::HashSet;
#[cfg(debug_assertions)]
use std::env;
use std::error::Error;
use std::fs::{self, Metadata};
use std::iter;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use gix::discover::path::{from_gitdir_file, from_plain_file, from_plain_file_relative_to_file};
use gix::error::{Class, ResourceExhaustionKind, classify};
use gix::odb::alternate;
use gix::odb::find::Header;
use gix::open::Options;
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
const PRIVATE_FILES: [(&str, u64); 1] = [("config.worktree", MAX_CONFIG_BYTES)];
const COMMON_FILES: [(&str, u64); 2] = [
    ("config", MAX_CONFIG_BYTES),
    ("packed-refs", MAX_PACKED_REFS_BYTES),
];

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
pub fn open(path: impl Into<PathBuf>) -> Result<Repository, OpenError> {
    open_opts(path, Options::default())
}

/// [`gix::open_opts`] with every object read bounded and every file it opens with checked.
pub fn open_opts(path: impl Into<PathBuf>, options: Options) -> Result<Repository, OpenError> {
    let path = path.into();
    check_opened(&path)?;
    Ok(gix::open_opts(path, bounded(options))?)
}

/// [`gix::discover`] with every object read bounded and every file it opens with checked,
/// keeping the options gix picks for the repository's trust level.
pub fn discover(directory: &Path) -> Result<Repository, OpenError> {
    check_discovered(directory)?;
    let repository =
        ThreadSafeRepository::discover_opts(directory, Default::default(), |options, _| {
            bounded(options)
        })?;
    Ok(repository.into())
}

/// Checks the repository `gix::open_opts` picks for `path`.
fn check_opened(path: &Path) -> Result<(), OpenError> {
    check_repository_at(path).map(drop)
}

/// Checks the repository `gix::discover` picks: the first of `directory` and each folder above
/// it, physically and on the same file system, holding a `.git` or being one.
fn check_discovered(directory: &Path) -> Result<(), OpenError> {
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
        if check_repository_at(folder)? {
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

/// Checks the files gix reads to open the repository at `folder`, from `folder/.git`, else
/// `folder` itself, answering whether gix finds one there.
fn check_repository_at(folder: &Path) -> Result<bool, OpenError> {
    let dot_git = (!folder.ends_with(DOT_GIT)).then(|| folder.join(DOT_GIT));
    for candidate in dot_git.iter().map(PathBuf::as_path).chain([folder]) {
        if let Some((private, common)) = git_dirs(candidate)? {
            for (name, limit) in PRIVATE_FILES {
                check(&private.join(name), limit)?;
            }
            for (name, limit) in COMMON_FILES {
                check(&common.join(name), limit)?;
            }
            check_alternates(&common.join(OBJECTS))?;
            return Ok(true);
        }
    }
    Ok(false)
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
/// larger than `limit` bytes, following symbolic links as gix does, and answers whether it is
/// there. Not covered: a file swapped in between this check and gix's read.
fn check(path: &Path, limit: u64) -> Result<bool, OpenError> {
    match fs::metadata(path) {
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
mod guard_tests {
    use std::fs::{self, File};
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use rustix::fs::{CWD, Mode, mkfifoat};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const REPOSITORY: &str = "r";
    const WORKTREE_GIT_DIR: &str = "r/.git/worktrees/wt";
    const SUBMODULE_GIT_DIR: &str = "r/.git/modules/m";
    const FIFO: &str = "fifo";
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
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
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
}
