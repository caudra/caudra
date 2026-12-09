//! Writes a config file only while it still holds what its writer read, so a
//! concurrent edit is never lost, and replaces it atomically.

#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf, absolute};
use std::sync::{Mutex, PoisonError};

use caudra_storage::private_file::FileRevision;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::warn;

use crate::own_writes;

/// Serializes this process's commits, so two edits from one process cannot both pass the
/// revision check, even where the file system takes no locks.
static COMMITS: Mutex<()> = Mutex::new(());
#[cfg(not(unix))]
const LOCK_SUFFIX: &str = "lock";

#[derive(Debug, Error)]
pub enum AtomicFileError {
    #[error("{} changed since it was loaded; reload it and make the change again", path.display())]
    Conflict { path: PathBuf },
    #[error("cannot update {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot lock {} against other processes' edits: {source}", path.display())]
    LockUnavailable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// What a commit does where the file system takes no lock, as an NFS home may refuse one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locking {
    /// Goes on with only this process's commits serialized, for an edit the user makes here.
    BestEffort,
    /// Refuses with [`AtomicFileError::LockUnavailable`], for an edit from another machine,
    /// which no one here sees race a local one.
    Required,
}

/// The file's bytes, or `None` when there is none.
pub fn read(path: &Path) -> Result<Option<Vec<u8>>, AtomicFileError> {
    read_bytes(path).map_err(|source| AtomicFileError::Io {
        path: path.to_path_buf(),
        source,
    })
}

pub fn revision_of(bytes: Option<&[u8]>) -> FileRevision {
    bytes.map_or(FileRevision::Missing, |bytes| {
        FileRevision::Present(Sha256::digest(bytes).into())
    })
}

/// Replaces the file with `contents` while it still holds `expected`.
pub fn commit(
    path: &Path,
    expected: &FileRevision,
    contents: &[u8],
    locking: Locking,
) -> Result<FileRevision, AtomicFileError> {
    commit_after(path, expected, contents, locking, || Ok(())).map(|(revision, ())| revision)
}

/// [`commit`], running `prepare` once the file is known to still hold `expected` and to be
/// writable, and replacing it only when `prepare` succeeds.
///
/// Writes through a symlink to the file it names, so a linked dotfile stays linked. The new
/// file keeps the old one's permissions; a new file is owner-only. A read-only file is
/// refused rather than replaced.
pub fn commit_after<T>(
    path: &Path,
    expected: &FileRevision,
    contents: &[u8],
    locking: Locking,
    prepare: impl FnOnce() -> io::Result<T>,
) -> Result<(FileRevision, T), AtomicFileError> {
    let _serialized = COMMITS.lock().unwrap_or_else(PoisonError::into_inner);
    let failed = |source: io::Error| AtomicFileError::Io {
        path: path.to_path_buf(),
        source,
    };
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(error) if error.kind() == io::ErrorKind::NotFound => absolute(path).map_err(failed)?,
        Err(error) => return Err(failed(error)),
    };
    let directory = target
        .parent()
        .ok_or_else(|| failed(io::ErrorKind::InvalidInput.into()))?;
    fs::create_dir_all(directory).map_err(failed)?;
    let _locked = lock_for(directory, &target, locking)?;
    let current = read_bytes(&target).map_err(failed)?;
    if revision_of(current.as_deref()) != *expected {
        return Err(AtomicFileError::Conflict {
            path: path.to_path_buf(),
        });
    }
    let permissions = match current {
        Some(_) => Some(fs::metadata(&target).map_err(failed)?.permissions()),
        None => None,
    };
    if permissions
        .as_ref()
        .is_some_and(|permissions| permissions.readonly())
    {
        return Err(failed(io::ErrorKind::PermissionDenied.into()));
    }
    let prepared = prepare().map_err(failed)?;
    if current.as_deref().unwrap_or_default() == contents {
        return Ok((expected.clone(), prepared));
    }
    let mut staged = tempfile::Builder::new()
        .prefix(&staging_prefix(&target))
        .tempfile_in(directory)
        .map_err(failed)?;
    staged.write_all(contents).map_err(failed)?;
    if let Some(permissions) = permissions {
        staged
            .as_file()
            .set_permissions(permissions)
            .map_err(failed)?;
    }
    staged.as_file().sync_all().map_err(failed)?;
    staged
        .persist(&target)
        .map_err(|error| failed(error.error))?;
    if let Err(error) = File::open(directory).and_then(|directory| directory.sync_all()) {
        warn!(path = %target.display(), %error, "config directory sync failed after an edit");
    }
    own_writes::record(path, contents);
    Ok((revision_of(Some(contents)), prepared))
}

/// Holds a lock for `target`'s directory until the guard drops, so another process's commit
/// waits for this one before it checks the revision. Where the file system takes no locks, as
/// NFS may refuse one with `ENOLCK` or `EBADF`, [`Locking`] says whether the commit goes on
/// without one (`None`) or is refused.
fn lock_for(
    directory: &Path,
    target: &Path,
    locking: Locking,
) -> Result<Option<File>, AtomicFileError> {
    match lock_handle(directory, target).and_then(|lock| lock.lock().map(|()| lock)) {
        Ok(lock) => Ok(Some(lock)),
        Err(source) if locking == Locking::Required => Err(AtomicFileError::LockUnavailable {
            path: target.to_path_buf(),
            source,
        }),
        Err(error) => {
            warn!(path = %target.display(), %error, "config file lock unavailable, committing unlocked");
            Ok(None)
        }
    }
}

/// The directory itself, so a lock leaves no file behind in a dotfiles or project folder.
#[cfg(unix)]
fn lock_handle(directory: &Path, _target: &Path) -> io::Result<File> {
    File::open(directory)
}

/// `.{file}.lock` beside the file, since Windows locks no directory.
#[cfg(not(unix))]
fn lock_handle(_directory: &Path, target: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(target.with_file_name(format!("{}{LOCK_SUFFIX}", staging_prefix(target))))
}

/// `.{file}.`, so a staged file left by a crash names the file it was for and stays hidden.
fn staging_prefix(target: &Path) -> String {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    format!(".{name}.")
}

fn read_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::io::{self, BufRead, BufReader, Read};
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use tempfile::TempDir;
    #[cfg(unix)]
    use test_case::test_case;

    use super::{AtomicFileError, Locking, commit, commit_after, read, revision_of};
    use crate::own_writes;

    /// Set in the second writer, to the file both processes commit to.
    const SECOND_WRITER: &str = "CAUDRA_ATOMIC_FILE_SECOND_WRITER";
    const SECOND_WRITER_TEST: &str =
        "atomic_file::tests::a_commit_in_another_process_waits_and_then_conflicts";
    const SECOND_WRITER_STARTED: &str = "second writer committing";
    const FILE: &str = "mcp.toml";
    const BEFORE: &str = "version = 1\n";
    const AFTER: &str = "version = 1\n[mcp.a]\nenabled = false\n";
    const ELSEWHERE: &str = "# edited elsewhere\n";
    #[cfg(unix)]
    const OWNER_ONLY: u32 = 0o600;
    #[cfg(unix)]
    const SHARED: u32 = 0o644;
    #[cfg(unix)]
    const READ_ONLY: u32 = 0o444;
    #[cfg(unix)]
    const MODE_BITS: u32 = 0o777;
    /// Writable and searchable but not readable, so the directory cannot be opened to lock it.
    #[cfg(unix)]
    const UNLOCKABLE_DIRECTORY: u32 = 0o300;
    #[cfg(unix)]
    const OWNER_DIRECTORY: u32 = 0o700;

    fn fixture(contents: Option<&str>) -> (TempDir, std::path::PathBuf) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(FILE);
        if let Some(contents) = contents {
            fs::write(&path, contents).unwrap();
        }
        (directory, path)
    }

    #[test]
    fn a_commit_replaces_the_file_it_read_and_records_the_write() {
        let (_directory, path) = fixture(Some(BEFORE));
        let revision = revision_of(read(&path).unwrap().as_deref());

        let committed = commit(&path, &revision, AFTER.as_bytes(), Locking::BestEffort).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), AFTER);
        assert_eq!(committed, revision_of(Some(AFTER.as_bytes())));
        assert!(own_writes::is_own(&path, AFTER.as_bytes()));
    }

    #[test]
    fn a_commit_over_a_changed_file_conflicts_and_skips_prepare() {
        let (_directory, path) = fixture(Some(BEFORE));
        let revision = revision_of(read(&path).unwrap().as_deref());
        fs::write(&path, ELSEWHERE).unwrap();

        let error = commit_after(
            &path,
            &revision,
            AFTER.as_bytes(),
            Locking::BestEffort,
            || -> io::Result<()> { panic!("prepare ran over a conflict") },
        )
        .unwrap_err();

        assert!(matches!(error, AtomicFileError::Conflict { .. }), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), ELSEWHERE);
    }

    /// The first writer starts the second while it holds the file between its check and its
    /// rename. The second, committing against the same revision, must wait and then conflict
    /// rather than pass its own check before the first replaced the file.
    #[test]
    fn a_commit_in_another_process_waits_and_then_conflicts() {
        if let Some(path) = env::var_os(SECOND_WRITER) {
            println!("{SECOND_WRITER_STARTED}");
            let error = commit(
                &PathBuf::from(path),
                &revision_of(Some(BEFORE.as_bytes())),
                ELSEWHERE.as_bytes(),
                Locking::BestEffort,
            )
            .unwrap_err();
            assert!(matches!(error, AtomicFileError::Conflict { .. }), "{error}");
            return;
        }
        let (_directory, path) = fixture(Some(BEFORE));
        let revision = revision_of(read(&path).unwrap().as_deref());

        let (mut second, mut output) = commit_after(
            &path,
            &revision,
            AFTER.as_bytes(),
            Locking::BestEffort,
            || {
                let mut second = Command::new(env::current_exe()?)
                    .args(["--exact", SECOND_WRITER_TEST, "--nocapture"])
                    .env(SECOND_WRITER, &path)
                    .stdout(Stdio::piped())
                    .spawn()?;
                let mut output = BufReader::new(second.stdout.take().expect("piped stdout"));
                let mut line = String::new();
                while !line.contains(SECOND_WRITER_STARTED) && output.read_line(&mut line)? > 0 {}
                Ok((second, output))
            },
        )
        .unwrap()
        .1;

        let mut rest = String::new();
        output.read_to_string(&mut rest).unwrap();
        assert!(second.wait().unwrap().success(), "{rest}");
        assert_eq!(fs::read_to_string(&path).unwrap(), AFTER);
    }

    #[test]
    fn a_failed_prepare_leaves_the_file_alone() {
        let (_directory, path) = fixture(Some(BEFORE));
        let revision = revision_of(read(&path).unwrap().as_deref());

        let error = commit_after(
            &path,
            &revision,
            AFTER.as_bytes(),
            Locking::BestEffort,
            || Err::<(), _>(io::ErrorKind::Other.into()),
        )
        .unwrap_err();

        assert!(matches!(error, AtomicFileError::Io { .. }), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), BEFORE);
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_is_owner_only_and_an_old_one_keeps_its_mode() {
        let (_directory, path) = fixture(None);
        commit(
            &path,
            &revision_of(None),
            BEFORE.as_bytes(),
            Locking::BestEffort,
        )
        .unwrap();
        let mode = |path| fs::metadata(path).unwrap().permissions().mode() & MODE_BITS;
        assert_eq!(mode(&path), OWNER_ONLY);

        fs::set_permissions(&path, fs::Permissions::from_mode(SHARED)).unwrap();
        commit(
            &path,
            &revision_of(Some(BEFORE.as_bytes())),
            AFTER.as_bytes(),
            Locking::BestEffort,
        )
        .unwrap();
        assert_eq!(mode(&path), SHARED);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_file_is_refused() {
        let (_directory, path) = fixture(Some(BEFORE));
        fs::set_permissions(&path, fs::Permissions::from_mode(READ_ONLY)).unwrap();

        let error = commit(
            &path,
            &revision_of(Some(BEFORE.as_bytes())),
            AFTER.as_bytes(),
            Locking::BestEffort,
        )
        .unwrap_err();

        assert!(matches!(error, AtomicFileError::Io { .. }), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), BEFORE);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_written_through_and_stays_a_link() {
        let (directory, target) = fixture(Some(BEFORE));
        let link = directory.path().join("linked.toml");
        symlink(&target, &link).unwrap();

        commit(
            &link,
            &revision_of(Some(BEFORE.as_bytes())),
            AFTER.as_bytes(),
            Locking::BestEffort,
        )
        .unwrap();

        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), AFTER);
    }

    #[cfg(unix)]
    #[test_case(Locking::BestEffort, AFTER ; "a_local_edit_goes_on_unlocked")]
    #[test_case(Locking::Required, BEFORE ; "a_remote_edit_is_refused")]
    fn a_directory_that_takes_no_lock(locking: Locking, expected: &str) {
        let (directory, path) = fixture(Some(BEFORE));
        fs::set_permissions(
            directory.path(),
            fs::Permissions::from_mode(UNLOCKABLE_DIRECTORY),
        )
        .unwrap();

        let committed = commit(
            &path,
            &revision_of(Some(BEFORE.as_bytes())),
            AFTER.as_bytes(),
            locking,
        );

        fs::set_permissions(
            directory.path(),
            fs::Permissions::from_mode(OWNER_DIRECTORY),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        if locking == Locking::Required {
            assert!(
                matches!(committed, Err(AtomicFileError::LockUnavailable { .. })),
                "{committed:?}"
            );
        }
    }
}
