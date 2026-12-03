//! Browser profiles: each keeps its own cookies, storage and history in a user-data directory that
//! one Chromium holds at a time. A project without a named profile gets one of its own.

use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process;

use caudra_storage::atomic_write_permissions;

use crate::BrowserError;

/// Prefix of the profile each project gets when it has no named one.
pub const AUTO_PREFIX: &str = "project-";
const MAX_NAME: usize = 64;
/// Beside each lock file, the file that names the process that last took the lock.
const OWNER_EXTENSION: &str = "owner";
const OWNER_MODE: u32 = 0o600;
/// More than any process ID takes, which is all an owner file holds.
const MAX_OWNER_BYTES: u64 = 32;
pub const NO_LOCKS: &str = "the file system that holds the browser profiles does not support file locks, which keep two Caudra processes off one profile; move Caudra's state directory to a local disk";
pub const NAME_INVALID: &str = "a profile name has 1 to 64 lowercase letters, digits, - and _, and starts with a letter or digit";
pub const NAME_RESERVED: &str =
    "names that start with project- are kept for each project's own profile";

/// One profile, the directory Chromium keeps it in, and the file whose lock says which process
/// owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub dir: PathBuf,
    pub lock: PathBuf,
}

/// The profile's lock, held while its Chromium may run or while it is deleted: one Caudra process
/// at a time owns a profile. The lock goes with the value.
#[derive(Debug)]
pub struct ProfileLock {
    _file: File,
}

impl Profile {
    /// Takes the profile's lock without waiting, and refuses while another holder has it.
    pub fn lock(&self) -> Result<ProfileLock, BrowserError> {
        let failed = |error: std::io::Error| BrowserError::Launch(error.to_string());
        if let Some(parent) = self.lock.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.lock)
            .map_err(failed)?;
        match file.try_lock() {
            Ok(()) => {
                let owner = self.owner();
                if let Err(error) = atomic_write_permissions(
                    &owner,
                    process::id().to_string().as_bytes(),
                    OWNER_MODE,
                ) {
                    tracing::warn!(
                        %error,
                        owner = %owner.display(),
                        "could not note which process holds a browser profile"
                    );
                }
                Ok(ProfileLock { _file: file })
            }
            Err(TryLockError::WouldBlock) => Err(BrowserError::ProfileBusy {
                profile: self.name.clone(),
                holder: recorded_owner(&self.owner()),
            }),
            Err(TryLockError::Error(error)) => Err(lock_failed(error, &self.lock)),
        }
    }

    /// The file that names the process that last took this profile's lock.
    fn owner(&self) -> PathBuf {
        self.lock.with_extension(OWNER_EXTENSION)
    }
}

/// The process the owner file at `path` names, the one that last took the lock.
fn recorded_owner(path: &Path) -> Option<u32> {
    let mut named = String::new();
    File::open(path)
        .ok()?
        .take(MAX_OWNER_BYTES)
        .read_to_string(&mut named)
        .ok()?;
    named.trim().parse().ok()
}

/// Why taking a profile's lock failed for a reason other than another holder.
fn lock_failed(error: io::Error, lock: &Path) -> BrowserError {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ENOLCK) {
        return BrowserError::Launch(format!("{NO_LOCKS}: {}", lock.display()));
    }
    BrowserError::Launch(format!("{}: {error}", lock.display()))
}

/// The profile project `project` uses while it has no named one.
pub fn auto_name(project: &str) -> String {
    format!("{AUTO_PREFIX}{project}")
}

/// Refuses a name that is no safe directory name, or one kept for a project's own profile.
pub fn check_name(name: &str) -> Result<(), BrowserError> {
    let safe = name.len() <= MAX_NAME
        && name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    match (safe, name.starts_with(AUTO_PREFIX)) {
        (false, _) => Err(BrowserError::Refused(NAME_INVALID.to_owned())),
        (true, true) => Err(BrowserError::Refused(NAME_RESERVED.to_owned())),
        (true, false) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::process;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{BrowserError, NAME_INVALID, NAME_RESERVED, Profile, check_name};

    const NAME: &str = "work";
    const LOCK: &str = "locks/work.lock";
    const HOLDER: u32 = 123;
    const BUSY_NAMED: &str = "browser profile work is in use by another Caudra process (last recorded PID 123); try again once its browser stops";
    const BUSY_UNNAMED: &str = "browser profile work is in use by another Caudra process; try again once its browser stops";

    #[cfg(unix)]
    #[test]
    fn a_file_system_without_locks_is_named_as_the_cause() {
        use std::io;
        use std::path::Path;

        let failed =
            super::lock_failed(io::Error::from_raw_os_error(libc::ENOLCK), Path::new(LOCK));

        assert_eq!(
            failed,
            BrowserError::Launch(format!("{}: {LOCK}", super::NO_LOCKS))
        );
    }

    #[test]
    fn one_holder_at_a_time_owns_a_profile() {
        let state = TempDir::new().unwrap();
        let profile = Profile {
            name: NAME.to_owned(),
            dir: state.path().join(NAME),
            lock: state.path().join(LOCK),
        };

        let held = profile.lock().unwrap();
        let contended = profile.lock().map(drop);
        drop(held);

        let Err(BrowserError::ProfileBusy {
            profile: busy,
            holder,
        }) = contended
        else {
            panic!("{contended:?}")
        };
        assert_eq!(busy, NAME);
        if cfg!(unix) {
            assert_eq!(holder, Some(process::id()));
        }
        assert!(profile.lock().is_ok());
    }

    #[test_case(Some(HOLDER), BUSY_NAMED ; "named_holder")]
    #[test_case(None, BUSY_UNNAMED ; "unnamed_holder")]
    fn a_busy_profile_names_the_process_that_holds_it(holder: Option<u32>, said: &str) {
        let busy = BrowserError::ProfileBusy {
            profile: NAME.to_owned(),
            holder,
        };

        assert_eq!(busy.to_string(), said);
    }

    #[test_case("work", None ; "plain")]
    #[test_case("qa_2-eu", None ; "digits_and_separators")]
    #[test_case("", Some(NAME_INVALID) ; "empty")]
    #[test_case("Work", Some(NAME_INVALID) ; "upper_case")]
    #[test_case("-work", Some(NAME_INVALID) ; "leading_dash")]
    #[test_case("../work", Some(NAME_INVALID) ; "traversal")]
    #[test_case("a b", Some(NAME_INVALID) ; "space")]
    #[test_case(&"a".repeat(65), Some(NAME_INVALID) ; "too_long")]
    #[test_case("project-p1", Some(NAME_RESERVED) ; "auto_name")]
    fn profile_names_are_safe_directory_names(name: &str, refusal: Option<&str>) {
        assert_eq!(
            check_name(name),
            refusal.map_or(Ok(()), |why| Err(BrowserError::Refused(why.to_owned())))
        );
    }
}
