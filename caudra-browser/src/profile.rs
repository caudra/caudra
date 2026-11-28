//! Browser profiles: each keeps its own cookies, storage and history in a user-data directory that
//! one Chromium holds at a time. A project without a named profile gets one of its own.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use crate::BrowserError;

/// Prefix of the profile each project gets when it has no named one.
pub const AUTO_PREFIX: &str = "project-";
const MAX_NAME: usize = 64;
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
            Ok(()) => Ok(ProfileLock { _file: file }),
            Err(TryLockError::WouldBlock) => Err(BrowserError::ProfileBusy(self.name.clone())),
            Err(TryLockError::Error(error)) => Err(lock_failed(error, &self.lock)),
        }
    }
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
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{BrowserError, NAME_INVALID, NAME_RESERVED, Profile, check_name};

    const NAME: &str = "work";
    const LOCK: &str = "locks/work.lock";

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

        assert_eq!(contended, Err(BrowserError::ProfileBusy(NAME.to_owned())));
        assert!(profile.lock().is_ok());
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
