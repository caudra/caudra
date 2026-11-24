use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::client::{Event, Reader, connect, query};
use crate::error::Error;
use crate::protocol::Info;
use crate::sys::effective_uid;

const SOCKET_EXTENSION: &str = "sock";
const LOG_EXTENSION: &str = "log";
const LOCK_FILE: &str = "lock";
const DIR_MODE: u32 = 0o700;
const LOCK_MODE: u32 = 0o600;
const GROUP_AND_OTHER_BITS: u32 = 0o077;

/// The instance [`close_all`] attaches as.
const CLOSE_ALL_INSTANCE: &str = "close-all";

/// How long [`close_all`] waits for the holders to report their shells' exit.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// How long the log of a holder that ended abnormally stays to diagnose it.
const STALE_LOG_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub fn socket_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(id.to_string()).with_extension(SOCKET_EXTENSION)
}

pub fn log_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(id.to_string()).with_extension(LOG_EXTENSION)
}

/// The holder sockets in `dir` by terminal id, live or not.
pub fn sockets(dir: &Path) -> Vec<(u64, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension() == Some(OsStr::new(SOCKET_EXTENSION)))
        .filter_map(|path| Some((path.file_stem()?.to_str()?.parse().ok()?, path)))
        .collect();
    found.sort();
    found
}

/// Removes the logs in `dir` that no holder's socket sits beside and that
/// nothing wrote to in [`STALE_LOG_AGE`]: those of holders that ended
/// abnormally. Run it once the sockets no holder listens on are gone.
/// Returns how many it removed.
pub fn remove_stale_logs(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let Some(stale_before) = SystemTime::now().checked_sub(STALE_LOG_AGE) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension() == Some(OsStr::new(LOG_EXTENSION)))
        .filter(|path| {
            let id = path
                .file_stem()
                .and_then(OsStr::to_str)
                .and_then(|stem| stem.parse().ok());
            id.is_some_and(|id| fs::symlink_metadata(socket_path(dir, id)).is_err())
        })
        .filter(|path| {
            fs::symlink_metadata(path).is_ok_and(|metadata| {
                metadata.is_file()
                    && metadata
                        .modified()
                        .is_ok_and(|modified| modified < stale_before)
            })
        })
        .filter(|path| fs::remove_file(path).is_ok())
        .count()
}

/// The one process that uses a holders' directory: it adopts the holders
/// there and starts new ones, for as long as it keeps this.
#[derive(Debug)]
pub struct DirLock {
    _file: File,
}

/// Takes the lock on `dir`, which [`secure_dir`] makes private first, or
/// `None` while another process holds it.
pub fn lock_dir(dir: &Path) -> Result<Option<DirLock>, Error> {
    secure_dir(dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(LOCK_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(DirLock { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// What tells a holder apart from one that later listens on its socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub id: u64,
    pub pid: u32,
    pub started_unix_ms: u64,
}

impl Info {
    pub fn identity(&self) -> Identity {
        Identity {
            id: self.id,
            pid: self.pid,
            started_unix_ms: self.started_unix_ms,
        }
    }
}

/// What each holder in `dir` that answers holds, asked without attaching.
pub fn holders(dir: &Path) -> Vec<Info> {
    sockets(dir)
        .iter()
        .filter_map(|(_, socket)| query(socket).ok())
        .collect()
}

/// Closes every holder in `dir` and removes the sockets no holder listens
/// on. Returns how many holders reported their shell's exit in time.
pub fn close_all(dir: &Path) -> usize {
    close_these(dir, |_| true)
}

/// Closes the holders in `dir` whose terminal `chosen` picks, and removes
/// the sockets no holder listens on. Returns how many holders reported
/// their shell's exit in time.
pub fn close_these(dir: &Path, chosen: impl Fn(&Info) -> bool) -> usize {
    let mut closing = Vec::new();
    for (_, socket) in sockets(dir) {
        match query(&socket) {
            Ok(info) if chosen(&info) => {}
            Ok(_) => continue,
            Err(Error::Io(error)) if error.kind() == ErrorKind::ConnectionRefused => {
                fs::remove_file(&socket).ok();
                continue;
            }
            Err(_) => continue,
        }
        match connect(&socket, CLOSE_ALL_INSTANCE, u64::MAX) {
            Ok((reader, mut writer, _)) => {
                if writer.close().is_ok() {
                    closing.push(reader);
                }
            }
            Err(Error::Io(error)) if error.kind() == ErrorKind::ConnectionRefused => {
                fs::remove_file(&socket).ok();
            }
            Err(_) => {}
        }
    }
    let deadline = Instant::now() + CLOSE_WAIT;
    closing
        .into_iter()
        .filter_map(|mut reader| exited_by(&mut reader, deadline))
        .count()
}

fn exited_by(reader: &mut Reader, deadline: Instant) -> Option<i32> {
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())?;
        reader.set_timeout(Some(left)).ok()?;
        match reader.next_event().ok()?? {
            Event::Exited(code) => return Some(code),
            Event::Output { .. } | Event::Replaced { .. } | Event::Written { .. } => {}
        }
    }
}

/// Creates `dir` for this user only, or narrows an existing one to this
/// user. Refuses a symlink, a file, or a directory another user owns.
pub fn secure_dir(dir: &Path) -> Result<(), Error> {
    DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(dir)?;
    let unsafe_dir = |reason| Error::UnsafeDirectory {
        path: dir.to_owned(),
        reason,
    };
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir() {
        return Err(unsafe_dir("it is no directory"));
    }
    if metadata.uid() != effective_uid() {
        return Err(unsafe_dir("another user owns it"));
    }
    if metadata.mode() & GROUP_AND_OTHER_BITS != 0 {
        fs::set_permissions(dir, Permissions::from_mode(DIR_MODE))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        DIR_MODE, STALE_LOG_AGE, log_path, remove_stale_logs, secure_dir, socket_path, sockets,
    };
    use crate::error::Error;

    const PERMISSION_BITS: u32 = 0o777;
    const ID: u64 = 7;
    const A_DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & PERMISSION_BITS
    }

    #[test_case(None ; "created")]
    #[test_case(Some(0o755) ; "narrowed")]
    #[test_case(Some(0o700) ; "kept")]
    fn secure_dir_leaves_a_private_directory(existing: Option<u32>) {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("terminals");
        if let Some(existing) = existing {
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, Permissions::from_mode(existing)).unwrap();
        }
        secure_dir(&dir).unwrap();
        assert_eq!(mode(&dir), DIR_MODE);
    }

    #[test]
    fn secure_dir_refuses_a_symlink() {
        let temp = TempDir::new().unwrap();
        let target = temp.path().join("elsewhere");
        fs::create_dir(&target).unwrap();
        let link = temp.path().join("terminals");
        symlink(&target, &link).unwrap();
        assert!(matches!(
            secure_dir(&link),
            Err(Error::UnsafeDirectory { .. })
        ));
    }

    #[test]
    fn sockets_lists_holder_sockets_by_id() {
        let temp = TempDir::new().unwrap();
        let _listeners: Vec<_> = [10, 2]
            .into_iter()
            .map(|id| UnixListener::bind(socket_path(temp.path(), id)).unwrap())
            .collect();
        fs::write(log_path(temp.path(), 2), "").unwrap();
        fs::write(temp.path().join("notes.sock"), "").unwrap();
        let ids: Vec<u64> = sockets(temp.path()).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, [2, 10]);
    }

    fn written_ago(path: &Path, ago: Duration) {
        File::create(path)
            .unwrap()
            .set_modified(SystemTime::now() - ago)
            .unwrap();
    }

    #[test_case(STALE_LOG_AGE + A_DAY, false, true ; "stale_without_a_socket")]
    #[test_case(STALE_LOG_AGE + A_DAY, true, false ; "stale_beside_a_socket")]
    #[test_case(STALE_LOG_AGE - A_DAY, false, false ; "recent")]
    fn remove_stale_logs_removes_only_old_logs_of_gone_holders(
        ago: Duration,
        socket: bool,
        removed: bool,
    ) {
        let temp = TempDir::new().unwrap();
        let log = log_path(temp.path(), ID);
        written_ago(&log, ago);
        let _listener = socket.then(|| UnixListener::bind(socket_path(temp.path(), ID)).unwrap());

        assert_eq!(remove_stale_logs(temp.path()), usize::from(removed));
        assert_eq!(log.exists(), !removed);
    }

    #[test]
    fn remove_stale_logs_leaves_other_logs() {
        let temp = TempDir::new().unwrap();
        let other = temp.path().join("notes.log");
        written_ago(&other, STALE_LOG_AGE + A_DAY);

        assert_eq!(remove_stale_logs(temp.path()), 0);
        assert!(other.exists());
    }
}
