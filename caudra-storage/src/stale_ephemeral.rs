//! The volatile roots of ephemeral runs: making one, and removing those whose
//! runs are gone. A run whose sessions may outlive its stop leaves its root
//! behind rather than delete it under them, so the next ephemeral start
//! clears it once that run died.
//!
//! A run holds a lock in its root for its whole life, and the lock, not the
//! pid in the root's name, says whether it lives: a pid means nothing across
//! pid namespaces sharing the folder. A root takes its name only once its
//! lock is held, so no sweep ever sees it unlocked. A crash between making a
//! root and naming it leaves one hidden directory that no sweep removes.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, RawMode, openat, renameat, statat, unlinkat,
};
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
use rustix::fs::{RenameFlags, renameat_with};
use rustix::io::Errno;
use rustix::path::Arg;
use rustix::process::{Pid, test_kill_process};

use crate::{EPHEMERAL_DIR_PREFIX, EPHEMERAL_LOCK_FILE, PRIVATE_FILE_MODE, STATE_DIRECTORY_MODE};

const SHARED_MODE_BITS: u32 = 0o077;
const OTHERS_WRITE_BITS: u32 = 0o022;
const STICKY_BIT: u32 = 0o1000;
const ROOT_UID: u32 = 0;
/// Leads the name of a root still being made, which no sweep matches.
const STARTING_MARK: char = '.';
const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const LOCK_FLAGS: OFlags = OFlags::WRONLY
    .union(OFlags::CREATE)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
/// What `flock` answers on a file system that takes no locks.
const NO_LOCKS: [Errno; 3] = [Errno::NOLCK, Errno::OPNOTSUPP, Errno::NOTSUP];
/// Random bytes in a root's name, after its run's pid.
const SUFFIX_BYTES: usize = 6;
/// How many names a new root tries before it gives up, each taken already.
const NAME_ATTEMPTS: usize = 8;
/// How many folders deep a stale root is removed. Of a deeper one, its root
/// is kept.
const MAX_REMOVED_DEPTH: usize = 64;
/// What a file system answers that takes no flags on a rename.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
const NO_RENAME_FLAGS: [Errno; 4] = [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP];
const REPLACED: &str = "the root was replaced after it was checked";
const UNNAMED: &str = "the new ephemeral root has no name to take";
const NAMES_TAKEN: &str = "every name the new ephemeral root tried was taken";
const TOO_DEEP: &str = "the root is nested too deep to remove";

/// Makes a private root in `parent` holding its lock, taken with `lock`,
/// under a name no sweep matches, then gives it its run's name, ending in
/// `suffix`, without taking the place of anything named so already. Where
/// the folder takes no locks, the root runs unlocked, and the sweep, unable
/// to take its lock either, keeps it.
pub(crate) fn create_root(
    parent: &Path,
    lock: impl FnOnce(&File) -> Result<(), TryLockError>,
    mut suffix: impl FnMut() -> io::Result<String>,
) -> io::Result<(PathBuf, File)> {
    let pid = process::id();
    let starting = tempfile::Builder::new()
        .prefix(&format!("{STARTING_MARK}{EPHEMERAL_DIR_PREFIX}-{pid}-"))
        .permissions(fs::Permissions::from_mode(STATE_DIRECTORY_MODE))
        .tempdir_in(parent)?;
    let alive = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE_FILE_MODE)
        .open(starting.path().join(EPHEMERAL_LOCK_FILE))?;
    match lock(&alive) {
        Ok(()) => {}
        Err(TryLockError::Error(error)) if locks_unsupported(&error) => tracing::warn!(
            parent = %parent.display(),
            %error,
            "this folder takes no locks: later runs cannot tell whether this one lives, so they keep its state"
        ),
        Err(error) => return Err(error.into()),
    }
    let parent_dir = File::open(parent)?;
    let starting_name: OsString = starting
        .path()
        .file_name()
        .ok_or_else(|| io::Error::other(UNNAMED))?
        .to_owned();
    for _ in 0..NAME_ATTEMPTS {
        let name = format!("{EPHEMERAL_DIR_PREFIX}-{pid}-{}", suffix()?);
        match rename_new(parent, &parent_dir, &starting_name, &name) {
            Ok(()) => {
                let _renamed = starting.keep();
                return Ok((parent.join(name), alive));
            }
            Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::other(NAMES_TAKEN))
}

pub(crate) fn random_suffix() -> io::Result<String> {
    let mut bytes = [0; SUFFIX_BYTES];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bs58::encode(bytes).into_string())
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_new(parent: &Path, parent_dir: &File, from: &OsStr, to: &str) -> rustix::io::Result<()> {
    rename_without_replacing(parent, parent_dir, from, to, |parent_dir, from, to| {
        renameat_with(parent_dir, from, parent_dir, to, RenameFlags::NOREPLACE)
    })
}

/// Renames in `parent`, opened as `parent_dir`, with `no_replace`, or
/// plainly where the file system takes no rename flags: the name's random
/// suffix then keeps others from taking it first.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_without_replacing(
    parent: &Path,
    parent_dir: &File,
    from: &OsStr,
    to: &str,
    no_replace: impl FnOnce(&File, &OsStr, &str) -> rustix::io::Result<()>,
) -> rustix::io::Result<()> {
    match no_replace(parent_dir, from, to) {
        Err(error) if NO_RENAME_FLAGS.contains(&error) => {
            tracing::debug!(
                parent = %parent.display(),
                %error,
                errno = error.raw_os_error(),
                "this folder takes no rename flags: naming the new root with a plain rename"
            );
            renameat(parent_dir, from, parent_dir, to)
        }
        renamed => renamed,
    }
}

/// Where the system has no rename that refuses to replace, a plain one,
/// which takes an empty directory's place.
#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn rename_new(_parent: &Path, parent_dir: &File, from: &OsStr, to: &str) -> rustix::io::Result<()> {
    renameat(parent_dir, from, parent_dir, to)
}

fn locks_unsupported(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Unsupported
        || NO_LOCKS
            .iter()
            .any(|no_locks| error.raw_os_error() == Some(no_locks.raw_os_error()))
}

/// Removes every root in `parent` that a dead run of `owner` left: a real
/// directory, not a link to one, owned by `owner` and private to it, whose
/// lock no run holds. Sweeps only a `parent` where no one else can rename an
/// entry, so the root checked is the root removed.
pub(crate) fn remove_stale_roots(parent: &Path, owner: u32) {
    let Ok(parent_dir) = File::open(parent) else {
        return;
    };
    let Ok(parent_metadata) = parent_dir.metadata() else {
        return;
    };
    if !closed_to_others(parent_metadata.mode(), parent_metadata.uid(), owner) {
        tracing::debug!(
            parent = %parent.display(),
            "ephemeral roots not swept: others may rename entries in this folder"
        );
        return;
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(root) = StaleRoot::claim(&parent_dir, &name, owner) else {
            continue;
        };
        let path = parent.join(&name);
        match root.remove(&parent_dir, &name) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "removed the state a stopped run left behind")
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "stale ephemeral state root not removed");
            }
        }
    }
}

/// Whether only `owner`, or root, can rename entries in a folder with `mode`
/// owned by `uid`: it is sticky and one of theirs, since a sticky folder's
/// owner may rename any entry, or it is `owner`'s and no one else may write
/// to it.
fn closed_to_others(mode: u32, uid: u32, owner: u32) -> bool {
    let sticky = mode & STICKY_BIT != 0;
    let ours = uid == owner;
    (sticky && (ours || uid == ROOT_UID)) || (ours && mode & OTHERS_WRITE_BITS == 0)
}

/// A root a dead run left, open and locked so no run takes it while it goes.
struct StaleRoot {
    root: File,
    metadata: Metadata,
    _lock: File,
}

impl StaleRoot {
    fn claim(parent: &File, name: &OsStr, owner: u32) -> Option<Self> {
        if runs(run_of(name)?) {
            return None;
        }
        let root = open_dir(parent, name).ok()?;
        let metadata = root.metadata().ok()?;
        if metadata.uid() != owner || metadata.mode() & SHARED_MODE_BITS != 0 {
            return None;
        }
        let lock = File::from(
            openat(
                &root,
                EPHEMERAL_LOCK_FILE,
                LOCK_FLAGS,
                Mode::from_raw_mode(PRIVATE_FILE_MODE as RawMode),
            )
            .ok()?,
        );
        if !lock.metadata().ok()?.is_file() {
            return None;
        }
        lock.try_lock().ok()?;
        Some(Self {
            root,
            metadata,
            _lock: lock,
        })
    }

    /// Removes the root if `name` in `parent` still names the directory
    /// claimed.
    fn remove(self, parent: &File, name: &OsStr) -> io::Result<()> {
        self.check(parent, name)?;
        self.remove_checked(parent, name)
    }

    fn check(&self, parent: &File, name: &OsStr) -> io::Result<()> {
        let now = open_dir(parent, name)?.metadata()?;
        if (now.dev(), now.ino()) != (self.metadata.dev(), self.metadata.ino()) {
            return Err(io::Error::other(REPLACED));
        }
        Ok(())
    }

    /// What is in the root goes through the handle claimed, so a directory
    /// swapped in under `name` after the check goes only if it is empty.
    fn remove_checked(self, parent: &File, name: &OsStr) -> io::Result<()> {
        empty(&self.root, 0)?;
        Ok(unlinkat(parent, name, AtFlags::REMOVEDIR)?)
    }
}

fn open_dir(parent: &File, name: impl Arg) -> io::Result<File> {
    Ok(File::from(openat(
        parent,
        name,
        DIRECTORY_FLAGS,
        Mode::empty(),
    )?))
}

/// Removes everything in `dir`, `depth` folders below the root, through its
/// handle, following no link.
fn empty(dir: &File, depth: usize) -> io::Result<()> {
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if [c".", c".."].contains(&name) {
            continue;
        }
        let kind = match entry.file_type() {
            FileType::Unknown => {
                FileType::from_raw_mode(statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode)
            }
            kind => kind,
        };
        if kind == FileType::Directory {
            if depth == MAX_REMOVED_DEPTH {
                return Err(io::Error::other(TOO_DEEP));
            }
            empty(&open_dir(dir, name)?, depth + 1)?;
            unlinkat(dir, name, AtFlags::REMOVEDIR)?;
        } else {
            unlinkat(dir, name, AtFlags::empty())?;
        }
    }
    Ok(())
}

/// The process an ephemeral root's name says created it.
fn run_of(name: &OsStr) -> Option<u32> {
    let (pid, _) = name
        .to_str()?
        .strip_prefix(EPHEMERAL_DIR_PREFIX)?
        .strip_prefix('-')?
        .split_once('-')?;
    pid.parse().ok()
}

/// Whether the run a root's name points to may still run here, this process
/// included. Only a hint that keeps a root its run made but has not locked
/// yet: a pid seen as gone proves nothing in another pid namespace.
fn runs(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_none_or(|pid| test_kill_process(pid) != Err(Errno::SRCH))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs::{DirBuilder, Permissions};
    use std::os::unix::fs::{DirBuilderExt, symlink};
    use std::os::unix::process::parent_id;

    #[cfg(not(target_vendor = "apple"))]
    use rustix::fs::{CWD, mknodat};
    use rustix::process::getuid;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;

    const PRIVATE_MODE: u32 = 0o700;
    const SHARED_MODE: u32 = 0o755;
    const STICKY_PARENT_MODE: u32 = 0o1777;
    const OPEN_PARENT_MODE: u32 = 0o777;
    const GROUP_WRITABLE_PARENT_MODE: u32 = 0o770;
    const MODE_BITS: u32 = 0o7777;
    const OWNER: u32 = 1000;
    const SOMEONE_ELSE: u32 = 1001;
    /// Above any `pid_max`, so no process can ever hold it.
    const DEAD_PID: u32 = i32::MAX as u32;
    const DEAD_RUN_KEPT: &str = "a dead run's root outlived the next ephemeral start";
    const LIVE_STATE_REMOVED: &str = "the sweep removed what it must leave alone";
    const NOTE: &str = "note";
    const LINK_TARGET: &str = "target";
    const INNER_DIR: &str = "inner";
    const INNER_LINK: &str = "outside";
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    const TAKEN: &str = "taken";
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    const FREE: &str = "free";
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    const STARTING_ROOT: &str = ".starting-root";
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    const NAMED_ROOT: &str = "named-root";
    const UNLOCKED_ROOT_SEEN: &str = "a sweep could see a root whose lock is not held yet";

    enum Root {
        Dead,
        Locked,
        Live,
        Current,
        Shared,
        OtherOwner,
        Link,
        Unnamed,
        Starting,
    }

    struct Laid {
        kept: Vec<PathBuf>,
        owner: u32,
        _held: Option<File>,
    }

    fn root_name(pid: u32) -> String {
        format!("{EPHEMERAL_DIR_PREFIX}-{pid}-a1b2c3")
    }

    fn make_dir(path: &Path, mode: u32) {
        DirBuilder::new().mode(mode).create(path).unwrap();
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        fs::write(path.join(NOTE), NOTE).unwrap();
    }

    fn parent_with_mode(mode: u32) -> TempDir {
        let parent = TempDir::new().unwrap();
        fs::set_permissions(parent.path(), Permissions::from_mode(mode)).unwrap();
        parent
    }

    fn held_lock(root: &Path) -> File {
        let lock = File::create(root.join(EPHEMERAL_LOCK_FILE)).unwrap();
        lock.try_lock().unwrap();
        lock
    }

    /// Lays `root` out in `parent` with what the sweep must leave, the
    /// root's own path first, and the owner to sweep as.
    fn lay_out(parent: &Path, root: Root) -> Laid {
        let me = getuid().as_raw();
        let (pid, mode, owner) = match root {
            Root::Dead | Root::Locked | Root::Link | Root::Unnamed | Root::Starting => {
                (DEAD_PID, PRIVATE_MODE, me)
            }
            Root::Live => (parent_id(), PRIVATE_MODE, me),
            Root::Current => (process::id(), PRIVATE_MODE, me),
            Root::Shared => (DEAD_PID, SHARED_MODE, me),
            Root::OtherOwner => (DEAD_PID, PRIVATE_MODE, me + 1),
        };
        let path = match root {
            Root::Unnamed => parent.join(format!("caudra-{pid}-a1b2c3")),
            Root::Starting => parent.join(format!("{STARTING_MARK}{}", root_name(pid))),
            _ => parent.join(root_name(pid)),
        };
        if let Root::Link = root {
            let target = parent.join(LINK_TARGET);
            make_dir(&target, PRIVATE_MODE);
            symlink(&target, &path).unwrap();
            return Laid {
                kept: vec![path, target.join(NOTE)],
                owner,
                _held: None,
            };
        }
        make_dir(&path, mode);
        let lock = matches!(root, Root::Locked).then(|| held_lock(&path));
        Laid {
            kept: vec![path],
            owner,
            _held: lock,
        }
    }

    fn assert_kept(paths: &[PathBuf]) {
        for path in paths {
            assert!(
                fs::symlink_metadata(path).is_ok(),
                "{LIVE_STATE_REMOVED}: {}",
                path.display()
            );
        }
    }

    /// The names in `parent` a sweep would consider.
    fn names_a_sweep_sees(parent: &Path) -> Vec<OsString> {
        fs::read_dir(parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| run_of(name).is_some())
            .collect()
    }

    #[test]
    fn a_dead_runs_root_goes_at_the_next_ephemeral_start() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let laid = lay_out(parent.path(), Root::Dead);
        let persistent = StateDir::from_path(parent.path().to_owned());

        let (_, root) = StateDir::ephemeral_in(&persistent, parent.path()).unwrap();

        assert!(!laid.kept[0].exists(), "{DEAD_RUN_KEPT}");
        assert!(root.path().is_dir());
    }

    #[test]
    fn a_root_its_run_left_behind_goes_once_its_lock_is_gone() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let persistent = StateDir::from_path(parent.path().to_owned());
        let (_, left) = StateDir::ephemeral_in(&persistent, parent.path()).unwrap();
        let named_for_a_dead_run = parent.path().join(root_name(DEAD_PID));
        fs::rename(left.path(), &named_for_a_dead_run).unwrap();
        left._alive.unlock().unwrap();
        left.leave_behind();

        let (_, _next) = StateDir::ephemeral_in(&persistent, parent.path()).unwrap();

        assert!(!named_for_a_dead_run.exists(), "{DEAD_RUN_KEPT}");
    }

    #[test]
    fn a_new_root_is_private() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let persistent = StateDir::from_path(parent.path().to_owned());

        let (_, root) = StateDir::ephemeral_in(&persistent, parent.path()).unwrap();

        let mode = fs::metadata(root.path()).unwrap().mode() & MODE_BITS;
        assert_eq!(mode, PRIVATE_MODE);
    }

    #[test]
    fn a_root_takes_its_run_name_only_once_its_lock_is_held() {
        let parent = parent_with_mode(PRIVATE_MODE);

        let (root, _alive) = create_root(
            parent.path(),
            |alive| {
                assert!(
                    names_a_sweep_sees(parent.path()).is_empty(),
                    "{UNLOCKED_ROOT_SEEN}"
                );
                alive.try_lock()
            },
            random_suffix,
        )
        .unwrap();

        assert_eq!(
            names_a_sweep_sees(parent.path()),
            [root.file_name().unwrap()]
        );
        let other_handle = File::open(root.join(EPHEMERAL_LOCK_FILE)).unwrap();
        assert!(matches!(
            other_handle.try_lock(),
            Err(TryLockError::WouldBlock)
        ));
    }

    #[test_case(io::ErrorKind::Unsupported.into(); "unsupported")]
    #[test_case(io::Error::from_raw_os_error(Errno::NOLCK.raw_os_error()); "no_locks_available")]
    #[test_case(io::Error::from_raw_os_error(Errno::OPNOTSUPP.raw_os_error()); "operation_not_supported")]
    #[test_case(io::Error::from_raw_os_error(Errno::NOTSUP.raw_os_error()); "not_supported")]
    fn a_run_starts_where_the_folder_takes_no_locks(error: io::Error) {
        let parent = parent_with_mode(PRIVATE_MODE);

        let (root, _alive) = create_root(
            parent.path(),
            |_| Err(TryLockError::Error(error)),
            random_suffix,
        )
        .unwrap();

        assert!(root.is_dir());
    }

    #[test]
    fn a_root_whose_lock_is_taken_is_not_started() {
        let parent = parent_with_mode(PRIVATE_MODE);

        let created = create_root(
            parent.path(),
            |_| Err(TryLockError::WouldBlock),
            random_suffix,
        );

        assert!(created.is_err());
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    #[test]
    fn a_root_takes_another_name_when_someone_took_its_first() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let taken = parent
            .path()
            .join(format!("{EPHEMERAL_DIR_PREFIX}-{}-{TAKEN}", process::id()));
        fs::create_dir(&taken).unwrap();
        let mut suffixes = [TAKEN, FREE]
            .into_iter()
            .map(|suffix| Ok(suffix.to_owned()));

        let (root, _alive) =
            create_root(parent.path(), File::try_lock, || suffixes.next().unwrap()).unwrap();

        assert!(root.to_str().unwrap().ends_with(FREE));
        assert!(root.join(EPHEMERAL_LOCK_FILE).is_file());
        assert_eq!(fs::read_dir(&taken).unwrap().count(), 0);
    }

    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    #[test]
    fn a_root_whose_every_name_is_taken_is_not_started() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let taken = parent
            .path()
            .join(format!("{EPHEMERAL_DIR_PREFIX}-{}-{TAKEN}", process::id()));
        fs::create_dir(&taken).unwrap();

        let created = create_root(parent.path(), File::try_lock, || Ok(TAKEN.to_owned()));

        assert_eq!(created.unwrap_err().to_string(), NAMES_TAKEN);
        assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 1);
    }

    #[test_case(MAX_REMOVED_DEPTH, false; "as_deep_as_the_sweep_removes")]
    #[test_case(MAX_REMOVED_DEPTH + 1, true; "deeper_than_the_sweep_removes")]
    fn a_dead_runs_nested_root_is_kept_only_beyond_the_depth_removed(levels: usize, kept: bool) {
        let parent = parent_with_mode(PRIVATE_MODE);
        let laid = lay_out(parent.path(), Root::Dead);
        let root = &laid.kept[0];
        fs::create_dir_all((0..levels).fold(root.clone(), |dir, _| dir.join(INNER_DIR))).unwrap();

        remove_stale_roots(parent.path(), laid.owner);

        assert_eq!(root.exists(), kept);
    }

    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    #[test_case(Errno::INVAL, true; "invalid_argument")]
    #[test_case(Errno::NOSYS, true; "not_implemented")]
    #[test_case(Errno::NOTSUP, true; "not_supported")]
    #[test_case(Errno::OPNOTSUPP, true; "operation_not_supported")]
    #[test_case(Errno::EXIST, false; "name_taken")]
    #[test_case(Errno::PERM, false; "not_permitted")]
    fn a_rename_the_file_system_takes_no_flags_for_is_done_plainly(refusal: Errno, renamed: bool) {
        let parent = parent_with_mode(PRIVATE_MODE);
        fs::create_dir(parent.path().join(STARTING_ROOT)).unwrap();

        let result = rename_without_replacing(
            parent.path(),
            &File::open(parent.path()).unwrap(),
            OsStr::new(STARTING_ROOT),
            NAMED_ROOT,
            |_, _, _| Err(refusal),
        );

        assert_eq!(result, renamed.then_some(()).ok_or(refusal));
        assert_eq!(parent.path().join(NAMED_ROOT).is_dir(), renamed);
    }

    #[test_case(STICKY_PARENT_MODE, SOMEONE_ELSE, false; "sticky_and_someone_elses")]
    #[test_case(STICKY_PARENT_MODE, ROOT_UID, true; "sticky_and_roots")]
    #[test_case(STICKY_PARENT_MODE, OWNER, true; "sticky_and_ours")]
    #[test_case(PRIVATE_MODE, OWNER, true; "ours_and_private")]
    #[test_case(SHARED_MODE, OWNER, true; "ours_and_only_we_write")]
    #[test_case(GROUP_WRITABLE_PARENT_MODE, OWNER, false; "ours_and_the_group_writes")]
    #[test_case(PRIVATE_MODE, SOMEONE_ELSE, false; "someone_elses")]
    fn only_we_or_root_may_rename_in_a_folder_swept(mode: u32, uid: u32, closed: bool) {
        assert_eq!(closed_to_others(mode, uid, OWNER), closed);
    }

    #[test]
    fn a_dead_runs_root_goes_whole_but_not_what_it_links_to() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let laid = lay_out(parent.path(), Root::Dead);
        let inner = laid.kept[0].join(INNER_DIR);
        make_dir(&inner, PRIVATE_MODE);
        let outside = parent.path().join(LINK_TARGET);
        make_dir(&outside, PRIVATE_MODE);
        symlink(&outside, inner.join(INNER_LINK)).unwrap();

        remove_stale_roots(parent.path(), laid.owner);

        assert!(!laid.kept[0].exists(), "{DEAD_RUN_KEPT}");
        assert_kept(&[outside.join(NOTE)]);
    }

    #[cfg(not(target_vendor = "apple"))]
    #[test_case(false; "with_no_reader")]
    #[test_case(true; "open_for_reading")]
    fn a_lock_that_is_not_a_file_keeps_its_root(read: bool) {
        let parent = parent_with_mode(PRIVATE_MODE);
        let laid = lay_out(parent.path(), Root::Dead);
        let lock = laid.kept[0].join(EPHEMERAL_LOCK_FILE);
        mknodat(
            CWD,
            &lock,
            FileType::Fifo,
            Mode::from_raw_mode(PRIVATE_FILE_MODE as RawMode),
            0,
        )
        .unwrap();
        let _reader = read.then(|| {
            File::from(
                openat(CWD, &lock, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty()).unwrap(),
            )
        });

        remove_stale_roots(parent.path(), laid.owner);

        assert_kept(&laid.kept);
    }

    #[test]
    fn a_dead_runs_root_goes_from_a_sticky_folder() {
        let parent = parent_with_mode(STICKY_PARENT_MODE);
        let laid = lay_out(parent.path(), Root::Dead);

        remove_stale_roots(parent.path(), laid.owner);

        assert!(!laid.kept[0].exists(), "{DEAD_RUN_KEPT}");
    }

    #[test]
    fn a_running_ephemeral_root_outlasts_the_next_ones_sweep() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let persistent = StateDir::from_path(parent.path().to_owned());
        let (_, first) = StateDir::ephemeral_in(&persistent, parent.path()).unwrap();
        let renamed = parent.path().join(root_name(DEAD_PID));
        fs::rename(first.path(), &renamed).unwrap();

        let (_, _second) = StateDir::ephemeral_in(&persistent, parent.path()).unwrap();

        assert_kept(&[renamed]);
    }

    #[test_case(Root::Locked; "a_locked_root_named_for_a_dead_run")]
    #[test_case(Root::Live; "a_live_run")]
    #[test_case(Root::Current; "this_process")]
    #[test_case(Root::Shared; "a_root_others_may_read")]
    #[test_case(Root::OtherOwner; "another_users_root")]
    #[test_case(Root::Link; "a_link_to_a_directory")]
    #[test_case(Root::Unnamed; "a_directory_not_named_as_a_root")]
    #[test_case(Root::Starting; "a_root_still_being_made")]
    fn the_sweep_leaves_alone(root: Root) {
        let parent = parent_with_mode(STICKY_PARENT_MODE);
        let laid = lay_out(parent.path(), root);

        remove_stale_roots(parent.path(), laid.owner);

        assert_kept(&laid.kept);
    }

    #[test_case(OPEN_PARENT_MODE; "open_to_everyone")]
    #[test_case(GROUP_WRITABLE_PARENT_MODE; "open_to_the_group")]
    fn a_folder_others_may_rename_in_is_not_swept(mode: u32) {
        let parent = parent_with_mode(mode);
        let laid = lay_out(parent.path(), Root::Dead);

        remove_stale_roots(parent.path(), laid.owner);

        assert_kept(&laid.kept);
    }

    #[test]
    fn a_link_named_as_a_root_is_never_opened() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let laid = lay_out(parent.path(), Root::Link);
        let parent_dir = File::open(parent.path()).unwrap();

        let claimed = StaleRoot::claim(&parent_dir, laid.kept[0].file_name().unwrap(), laid.owner);

        let lock_in_target = parent.path().join(LINK_TARGET).join(EPHEMERAL_LOCK_FILE);
        assert!(claimed.is_none(), "{LIVE_STATE_REMOVED}");
        assert!(!lock_in_target.exists());
    }

    #[test]
    fn a_root_replaced_after_its_check_is_not_removed() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let laid = lay_out(parent.path(), Root::Dead);
        let checked = &laid.kept[0];
        let name = checked.file_name().unwrap();
        let parent_dir = File::open(parent.path()).unwrap();
        let root = StaleRoot::claim(&parent_dir, name, laid.owner).unwrap();
        let moved = parent.path().join("moved");
        let substitute = parent.path().join("substitute");
        make_dir(&substitute, PRIVATE_MODE);
        fs::rename(checked, &moved).unwrap();
        fs::rename(&substitute, checked).unwrap();

        let removed = root.remove(&parent_dir, name);

        assert_eq!(removed.unwrap_err().to_string(), REPLACED);
        assert_kept(&[checked.join(NOTE), moved.join(NOTE)]);
    }

    #[test]
    fn a_root_replaced_between_its_check_and_its_removal_keeps_the_substitute() {
        let parent = parent_with_mode(PRIVATE_MODE);
        let laid = lay_out(parent.path(), Root::Dead);
        let checked = &laid.kept[0];
        let name = checked.file_name().unwrap();
        let parent_dir = File::open(parent.path()).unwrap();
        let root = StaleRoot::claim(&parent_dir, name, laid.owner).unwrap();
        root.check(&parent_dir, name).unwrap();
        let moved = parent.path().join("moved");
        let substitute = parent.path().join("substitute");
        make_dir(&substitute, PRIVATE_MODE);
        fs::rename(checked, &moved).unwrap();
        fs::rename(&substitute, checked).unwrap();

        let removed = root.remove_checked(&parent_dir, name);

        assert_eq!(
            removed.unwrap_err().raw_os_error(),
            Some(Errno::NOTEMPTY.raw_os_error())
        );
        assert_kept(&[checked.join(NOTE)]);
    }
}
