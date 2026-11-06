//! A missing database is built under a private name beside its real one and
//! renamed into place once it is complete. Another opener finds either no
//! database or a finished one, so none waits on the fsyncs that build it or
//! holds a lock while it is built. Two creators that race each build their
//! own; the one whose rename lands second deletes its copy and opens the
//! other's.

#[cfg(test)]
use std::cell::RefCell;
#[cfg(unix)]
use std::fs::Permissions;
use std::fs::{self, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
use rustix::fs::{CWD, RenameFlags, renameat_with};
use tempfile::{Builder, TempPath};
use tracing::warn;

#[cfg(unix)]
use super::OWNER_FILE_MODE;
use super::{SessionError, create_owner_only, create_schema, database_sidecars_exist};
use crate::{StorageError, sync_parent_dir_durable};

const BUILD_PREFIX: &str = ".caudra.db-";
const BUILD_SUFFIX: &str = ".new";
const BUILD_LEFT_SIDECARS: &str = "the database build left journal files behind";

#[cfg(test)]
thread_local! {
    /// Runs once a build is complete and closed, before it is published.
    static BUILT: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

/// Makes sure a database file is at `path`. Anything already there, a sidecar
/// left by a database that is gone, and a build that cannot be published are
/// left to the in-place path.
pub(super) fn create_database(path: &Path) -> Result<(), SessionError> {
    if !exists(path)?
        && !database_sidecars_exist(path)?.contains(&true)
        && let Err(error) = publish(path)
        && !exists(path)?
    {
        warn!(%error, path = %path.display(), "building the session database in place");
    }
    create_owner_only(path)
}

/// Removes the builds a creator left when it stopped midway. A build still
/// running loses its file, and its creator falls back to the in-place path.
pub(super) fn remove_abandoned_builds(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(BUILD_PREFIX) || !name.ends_with(BUILD_SUFFIX) {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                warn!(%error, path = %entry.path().display(), "abandoned database build kept")
            }
        }
    }
    Ok(())
}

fn exists(path: &Path) -> Result<bool, SessionError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(StorageError::from(error).into()),
    }
}

fn publish(path: &Path) -> Result<(), SessionError> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut builder = Builder::new();
    builder.prefix(BUILD_PREFIX).suffix(BUILD_SUFFIX);
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(OWNER_FILE_MODE));
    let build = builder
        .tempfile_in(directory)
        .map_err(StorageError::from)?
        .into_temp_path();
    build_schema(&build)?;
    #[cfg(test)]
    if let Some(mut hook) = BUILT.with_borrow_mut(Option::take) {
        hook();
    }
    if database_sidecars_exist(&build)?.contains(&true) {
        return Err(StorageError::Io(io::Error::other(BUILD_LEFT_SIDECARS)).into());
    }
    OpenOptions::new()
        .write(true)
        .open(&build)
        .and_then(|file| file.sync_all())
        .map_err(StorageError::from)?;
    rename_new(build, path).map_err(StorageError::from)?;
    sync_parent_dir_durable(path)?;
    Ok(())
}

/// Gives the build its real name unless something holds that name already.
/// Where the file system takes no rename flags, `persist_noclobber` links the
/// build there and unlinks it after, and in between the database has two
/// names, which `caudra permissions --database` refuses. This fails there
/// instead, and the database is built in place.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_new(build: TempPath, path: &Path) -> io::Result<()> {
    renameat_with(CWD, &*build, CWD, path, RenameFlags::NOREPLACE)?;
    build.keep()?;
    Ok(())
}

#[cfg(windows)]
fn rename_new(build: TempPath, path: &Path) -> io::Result<()> {
    Ok(build.persist_noclobber(path)?)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
fn rename_new(_build: TempPath, _path: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// No other connection opens a build, so it skips the journal and the syncs a
/// shared file needs, and `publish` syncs it once before it gets its name.
fn build_schema(path: &Path) -> Result<(), SessionError> {
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    connection.pragma_update(None, "synchronous", "OFF")?;
    connection.pragma_update(None, "journal_mode", "MEMORY")?;
    create_schema(&mut connection)?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use tempfile::TempDir;

    use super::super::{
        RuntimeRetry, SCHEMA_VERSION, SESSIONS_DB_FILE, SessionDatabase, WAL_SUFFIX,
        database_sidecar, initialize,
    };
    use super::*;
    use crate::{StateDir, lock_session_artifacts};

    const BUILD_NEVER_FINISHED: &str = "the creator never finished a build";
    const SCOPE: &str = "global";
    const KEY: &str = "fresh_database_marker";
    const MARKER: &str = "the rival's database";
    const ABANDONED: &str = ".caudra.db-abandoned.new";

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        (temp, state)
    }

    fn builds(state: &StateDir) -> Vec<String> {
        fs::read_dir(state.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(BUILD_PREFIX))
            .collect()
    }

    /// Runs `during` once a build is complete and before it is published.
    fn while_built(mut during: impl FnMut() + 'static) -> Rc<Cell<bool>> {
        let ran = Rc::new(Cell::new(false));
        BUILT.set(Some(Box::new({
            let ran = Rc::clone(&ran);
            move || {
                during();
                ran.set(true);
            }
        })));
        ran
    }

    /// The initialization lock another opener holds never keeps a runtime
    /// opener off a database that does not exist yet.
    #[test]
    fn a_runtime_opener_never_finds_an_empty_database_to_wait_on() {
        let (_temp, state) = state_dir();
        let path = state.path().join(SESSIONS_DB_FILE);
        let _initializer = lock_session_artifacts(&state).unwrap();
        let empty = || fs::metadata(&path).is_ok_and(|metadata| metadata.len() == 0);
        let retry = RuntimeRetry::new(None, &empty);

        SessionDatabase::open_runtime(&state, &retry).unwrap();

        assert_eq!(retry.retries.get(), 0);
    }

    /// A reader that comes while the database is built finds none, never an
    /// empty or half-built one.
    #[test]
    fn a_reader_during_creation_finds_no_database() {
        let (_temp, state) = state_dir();
        let found = Rc::new(RefCell::new(None));
        let ran = while_built({
            let state = state.clone();
            let found = Rc::clone(&found);
            move || {
                let read_only = SessionDatabase::open_read_only(&state).err();
                let existing = SessionDatabase::open_existing_state(&state).unwrap();
                *found.borrow_mut() = Some((read_only, existing.is_none()));
            }
        });

        SessionDatabase::open_state(&state).unwrap();

        assert!(ran.get(), "{BUILD_NEVER_FINISHED}");
        let (read_only, no_existing) = found.take().unwrap();
        assert!(
            matches!(
                read_only,
                Some(SessionError::Storage(StorageError::NotFound(_)))
            ),
            "{read_only:?}"
        );
        assert!(no_existing);
    }

    /// Two creators each build, and the one whose build lands second opens
    /// the other's database and leaves no build behind.
    #[test]
    fn a_creator_that_loses_the_race_opens_the_winners_database() {
        let (_temp, state) = state_dir();
        let ran = while_built({
            let state = state.clone();
            move || {
                SessionDatabase::open_state(&state)
                    .unwrap()
                    .state_set(SCOPE, KEY, &MARKER)
                    .unwrap();
            }
        });

        let database = SessionDatabase::open_state(&state).unwrap();

        assert!(ran.get(), "{BUILD_NEVER_FINISHED}");
        assert_eq!(
            database.state_get::<String>(SCOPE, KEY).unwrap().as_deref(),
            Some(MARKER)
        );
        assert_eq!(builds(&state), Vec::<String>::new());
    }

    /// A sidecar left by a database that is gone keeps creation in place,
    /// where a published database would take it for its own.
    #[test]
    fn a_leftover_sidecar_keeps_creation_in_place() {
        let (_temp, state) = state_dir();
        let path = state.path().join(SESSIONS_DB_FILE);
        create_owner_only(&database_sidecar(&path, WAL_SUFFIX)).unwrap();
        let ran = while_built(|| {});

        SessionDatabase::open_state(&state).unwrap();

        assert!(!ran.get());
    }

    /// A build that cannot take its name, whatever the error, leaves creation
    /// to the in-place path.
    #[test]
    fn a_build_that_cannot_be_published_is_built_in_place() {
        let (_temp, state) = state_dir();
        let ran = while_built({
            let state = state.clone();
            move || remove_abandoned_builds(state.path()).unwrap()
        });

        let database = SessionDatabase::open_state(&state).unwrap();

        assert!(ran.get(), "{BUILD_NEVER_FINISHED}");
        assert_eq!(database.stats().unwrap().schema_version, SCHEMA_VERSION);
    }

    #[test]
    fn a_published_database_matches_one_built_in_place() {
        let (_published_temp, published) = state_dir();
        let (_in_place_temp, in_place) = state_dir();
        let in_place_path = in_place.path().join(SESSIONS_DB_FILE);
        let mut connection = Connection::open(&in_place_path).unwrap();
        initialize(&mut connection, &in_place, None).unwrap();
        drop(connection);

        SessionDatabase::open_state(&published).unwrap();

        assert_eq!(
            signature(&published.path().join(SESSIONS_DB_FILE)),
            signature(&in_place_path)
        );
    }

    /// A schema object's type, name, and SQL.
    type SchemaObject = (String, String, Option<String>);

    fn signature(path: &Path) -> (Vec<i64>, String, Vec<SchemaObject>) {
        let connection = Connection::open(path).unwrap();
        let pragmas = ["page_size", "auto_vacuum", "application_id", "user_version"]
            .map(|pragma| {
                connection
                    .pragma_query_value(None, pragma, |row| row.get(0))
                    .unwrap()
            })
            .into();
        let journal_mode = connection
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        let schema = connection
            .prepare("SELECT type, name, sql FROM sqlite_schema ORDER BY rowid")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        (pragmas, journal_mode, schema)
    }

    #[test]
    fn an_open_removes_a_build_its_creator_abandoned() {
        let (_temp, state) = state_dir();
        fs::write(state.path().join(ABANDONED), b"").unwrap();

        SessionDatabase::open(&state).unwrap();

        assert_eq!(builds(&state), Vec::<String>::new());
    }
}
