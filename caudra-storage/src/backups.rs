//! Copies Caudra takes before it rewrites a file in place: the session
//! database before a schema migration or a permission repair, the rows a
//! usage merge changes, a config file before a format upgrade, and a link
//! file before a reset. Everything
//! lands under `backups/` in the state directory, which is private and is
//! not the config directory users sync between machines. Nothing here
//! prunes.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use jiff::Timestamp;

use crate::id::OperationId;
use crate::projects::project_id;
use crate::sessions::SESSIONS_DB_FILE;
use crate::{StateClass, StateDir, StorageError, sync_parent_dir_durable};

pub const BACKUPS_DIR: &str = "backups";
const CONFIG_DIR: &str = "config";
const LINK_DIR: &str = "link";
const GLOBAL_DIR: &str = "global";
const PROJECTS_DIR: &str = "projects";
const USAGE_MERGE_DIR: &str = "usage-merge";
const BACKUP_EXTENSION: &str = "bak";
const JSON_EXTENSION: &str = "json";
const PENDING_EXTENSION: &str = "pending";
const UNDONE_EXTENSION: &str = "undone";
pub(crate) const UNDONE_ALREADY: &str = "it was undone already";
const STAMP_FORMAT: &str = "%Y%m%dT%H%M%SZ";
#[cfg(unix)]
const BACKUP_FILE_MODE: u32 = 0o600;

/// Whose config file a backup copies.
#[derive(Debug, Clone, Copy)]
pub enum BackupScope<'a> {
    /// A file in the global config directory.
    Global,
    /// A file under the `.caudra/` directory of the project at this root.
    Project(&'a Path),
}

/// The backups directory of `state_dir`, created private if it is missing.
/// During an ephemeral run this is the volatile root, beside the database.
pub fn backups_dir(state_dir: &StateDir) -> Result<PathBuf, StorageError> {
    state_dir.ensure_subdir(BACKUPS_DIR)
}

/// Where the database is copied before migrating it from schema `from`.
pub(crate) fn database_migration_backup(
    state_dir: &StateDir,
    from: i64,
) -> Result<PathBuf, StorageError> {
    Ok(backups_dir(state_dir)?.join(format!("{SESSIONS_DB_FILE}.v{from}.{BACKUP_EXTENSION}")))
}

/// Where the database is copied before a permission review repair.
pub(crate) fn permission_review_backup(state_dir: &StateDir) -> Result<PathBuf, StorageError> {
    Ok(backups_dir(state_dir)?.join(format!(
        "{SESSIONS_DB_FILE}.permission-review-{}.{BACKUP_EXTENSION}",
        OperationId::generate()
    )))
}

/// The directory usage merge backups are kept in, under the persistent root.
pub(crate) fn usage_merge_backups(state_dir: &StateDir) -> Result<PathBuf, StorageError> {
    state_dir
        .for_class(StateClass::Persistent)
        .ensure_subdir(Path::new(BACKUPS_DIR).join(USAGE_MERGE_DIR))
}

/// Writes `contents`, the rows a usage merge changes as they were before it,
/// to `backups/usage-merge/usage-merge.{at as YYYYMMDDTHHMMSSZ}.{id}.json.pending`
/// under the persistent root, and returns its path. It holds a merge that
/// may yet roll back until [`settle_usage_merge_backup`] names it for undo.
pub(crate) fn back_up_usage_merge(
    state_dir: &StateDir,
    contents: &[u8],
    at: Timestamp,
) -> Result<PathBuf, StorageError> {
    let path = usage_merge_backups(state_dir)?.join(format!(
        "{USAGE_MERGE_DIR}.{}.{}.{JSON_EXTENSION}.{PENDING_EXTENSION}",
        at.strftime(STAMP_FORMAT),
        OperationId::generate()
    ));
    write_new_private(&path, contents)?;
    Ok(path)
}

/// Names the backup at `pending` for undo, once its merge committed.
pub(crate) fn settle_usage_merge_backup(pending: &Path) -> Result<PathBuf, StorageError> {
    let settled = pending.with_extension("");
    fs::rename(pending, &settled)?;
    sync_parent_dir_durable(&settled)?;
    Ok(settled)
}

/// Marks the backup at `path` used, once its undo committed, so it cannot
/// be applied twice.
pub(crate) fn retire_usage_merge_backup(path: &Path) -> Result<PathBuf, StorageError> {
    let retired = retired_usage_merge_backup(path);
    fs::rename(path, &retired)?;
    sync_parent_dir_durable(&retired)?;
    Ok(retired)
}

/// Where the backup at `path` lies once its undo committed.
pub(crate) fn retired_usage_merge_backup(path: &Path) -> PathBuf {
    let mut retired = path.as_os_str().to_owned();
    retired.push(format!(".{UNDONE_EXTENSION}"));
    PathBuf::from(retired)
}

/// Whether `name` is a usage merge backup that can be undone, `Err` with
/// why not.
pub(crate) fn usage_merge_backup_name(name: &str) -> Result<(), &'static str> {
    if name.ends_with(&format!(".{UNDONE_EXTENSION}")) {
        return Err(UNDONE_ALREADY);
    }
    if name.ends_with(&format!(".{PENDING_EXTENSION}")) {
        return Err("its merge never committed");
    }
    if name.starts_with(&format!("{USAGE_MERGE_DIR}."))
        && name.ends_with(&format!(".{JSON_EXTENSION}"))
    {
        return Ok(());
    }
    Err("it is not a usage merge backup")
}

/// The bytes of the backup at `path`, refusing a symbolic link.
pub(crate) fn read_usage_merge_backup(path: &Path) -> Result<Vec<u8>, StorageError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let mut contents = Vec::new();
    options.open(path)?.read_to_end(&mut contents)?;
    Ok(contents)
}

/// Writes `contents`, the bytes of config `file` at format version `from`, to
/// `backups/config/global/` or `backups/config/projects/{project_id}/`, named
/// `{file}.v{from}.{at as YYYYMMDDTHHMMSSZ}.bak`, and returns its path.
///
/// Config backups go under the persistent root even during an ephemeral run,
/// because the files they copy outlive the run.
///
/// The backup is created, never replaced: a second backup of the same file and
/// version within the same second fails with `AlreadyExists`. The first one
/// already holds the bytes from before the upgrade, so refusing keeps it intact,
/// and the caller can stop before writing anything rather than lose the copy.
pub fn back_up_config(
    state_dir: &StateDir,
    scope: BackupScope<'_>,
    file: &str,
    from: u32,
    contents: &[u8],
    at: Timestamp,
) -> Result<PathBuf, StorageError> {
    let config_dir = Path::new(BACKUPS_DIR).join(CONFIG_DIR);
    let subdir = match scope {
        BackupScope::Global => config_dir.join(GLOBAL_DIR),
        BackupScope::Project(root) => config_dir.join(PROJECTS_DIR).join(project_id(root)),
    };
    let dir = state_dir
        .for_class(StateClass::Persistent)
        .ensure_subdir(subdir)?;
    let stamp = at.strftime(STAMP_FORMAT);
    let path = dir.join(format!("{file}.v{from}.{stamp}.{BACKUP_EXTENSION}"));
    write_new_private(&path, contents)?;
    Ok(path)
}

/// Writes `contents`, the bytes of link file `file` before a reset, to
/// `backups/link/`, named `{file}.{at as YYYYMMDDTHHMMSSZ}.bak` under the
/// persistent root, and returns its path. As with [`back_up_config`], a
/// second backup within the same second fails with `AlreadyExists`.
pub fn back_up_link(
    state_dir: &StateDir,
    file: &str,
    contents: &[u8],
    at: Timestamp,
) -> Result<PathBuf, StorageError> {
    let dir = state_dir
        .for_class(StateClass::Persistent)
        .ensure_subdir(Path::new(BACKUPS_DIR).join(LINK_DIR))?;
    let path = dir.join(format!(
        "{file}.{}.{BACKUP_EXTENSION}",
        at.strftime(STAMP_FORMAT)
    ));
    write_new_private(&path, contents)?;
    Ok(path)
}

fn write_new_private(path: &Path, contents: &[u8]) -> Result<(), StorageError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options
        .mode(BACKUP_FILE_MODE)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let mut file = options.open(path)?;
    if let Err(error) = file.write_all(contents).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error.into());
    }
    sync_parent_dir_durable(path)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const CONFIG_FILE: &str = "caudra.toml";
    const CONFIG_CONTENTS: &[u8] = b"\xEF\xBB\xBF# keep me\r\n[ui]\nmode = \"dark\"\n";
    const FROM_VERSION: u32 = 1;
    const BACKUP_AT: Timestamp = Timestamp::constant(1_792_404_000, 0);
    const BACKUP_NAME: &str = "caudra.toml.v1.20261019T100000Z.bak";
    const PROJECT_ROOT: &str = "/work/example";
    const LINK_FILE: &str = "hubs.json";
    const LINK_BACKUP_NAME: &str = "hubs.json.20261019T100000Z.bak";

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, state_dir)
    }

    fn expected_dir(state_dir: &StateDir, scope: BackupScope<'_>) -> PathBuf {
        let config = state_dir.path().join(BACKUPS_DIR).join(CONFIG_DIR);
        match scope {
            BackupScope::Global => config.join(GLOBAL_DIR),
            BackupScope::Project(root) => config.join(PROJECTS_DIR).join(project_id(root)),
        }
    }

    #[test_case(BackupScope::Global; "global")]
    #[test_case(BackupScope::Project(Path::new(PROJECT_ROOT)); "project")]
    fn config_backup_is_a_private_byte_identical_copy(scope: BackupScope<'_>) {
        let (_temp, state_dir) = state_dir();

        let path = back_up_config(
            &state_dir,
            scope,
            CONFIG_FILE,
            FROM_VERSION,
            CONFIG_CONTENTS,
            BACKUP_AT,
        )
        .unwrap();

        assert_eq!(path, expected_dir(&state_dir, scope).join(BACKUP_NAME));
        assert_eq!(fs::read(&path).unwrap(), CONFIG_CONTENTS);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            BACKUP_FILE_MODE
        );
    }

    #[test]
    fn second_backup_in_the_same_second_keeps_the_first() {
        let (_temp, state_dir) = state_dir();
        let path = back_up_config(
            &state_dir,
            BackupScope::Global,
            CONFIG_FILE,
            FROM_VERSION,
            CONFIG_CONTENTS,
            BACKUP_AT,
        )
        .unwrap();

        let error = back_up_config(
            &state_dir,
            BackupScope::Global,
            CONFIG_FILE,
            FROM_VERSION,
            b"",
            BACKUP_AT,
        )
        .unwrap_err();

        assert!(
            matches!(&error, StorageError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists),
            "{error}"
        );
        assert_eq!(fs::read(&path).unwrap(), CONFIG_CONTENTS);
    }

    #[test]
    fn link_backup_is_a_private_copy_under_the_persistent_root() {
        let (_volatile_temp, volatile) = state_dir();
        let (_persistent_temp, persistent) = state_dir();
        let split = StateDir::split(
            volatile.path().to_path_buf(),
            persistent.path().to_path_buf(),
        );

        let path = back_up_link(&split, LINK_FILE, CONFIG_CONTENTS, BACKUP_AT).unwrap();

        assert_eq!(
            path,
            persistent
                .path()
                .join(BACKUPS_DIR)
                .join(LINK_DIR)
                .join(LINK_BACKUP_NAME)
        );
        assert_eq!(fs::read(&path).unwrap(), CONFIG_CONTENTS);
    }

    #[test]
    fn config_backups_outlive_an_ephemeral_run() {
        let (_volatile_temp, volatile) = state_dir();
        let (_persistent_temp, persistent) = state_dir();
        let split = StateDir::split(
            volatile.path().to_path_buf(),
            persistent.path().to_path_buf(),
        );

        let path = back_up_config(
            &split,
            BackupScope::Global,
            CONFIG_FILE,
            FROM_VERSION,
            CONFIG_CONTENTS,
            BACKUP_AT,
        )
        .unwrap();

        assert!(path.starts_with(persistent.path()));
    }
}
