//! Secrets the user hands a session's shell commands. A session's own live in
//! `sessions/<id>/secrets/`, one owner-only JSON file per variable name, and go
//! with the session. Remembered ones live in `secrets/` under the persistent
//! root, the raw value only, so `[agent.shell_env] set NAME = "{file:…}"` reads
//! them as they are. Those of a space other than General live in
//! `secrets/<space>/`, and every function here takes their [`scoped`] key.
//!
//! [`scoped`]: crate::spaces::scoped

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::warn;

#[cfg(unix)]
use crate::auth::AUTH_FILE_MODE;
use crate::auth::{now_millis, read_private_credential};
use crate::id::{SessionId, SpaceId};
use crate::paths::ensure_private_dir;
use crate::sessions::SESSIONS_DIR;
use crate::spaces::{GENERAL, split_scoped};
use crate::{StateDir, StorageError, durable_rename, sync_parent_dir};

pub const SESSION_SECRETS_DIR: &str = "secrets";
pub const REMEMBERED_SECRETS_DIR: &str = "secrets";
const PARTIAL_SUFFIX: &str = ".partial";
/// How old a partial write is before a sweep takes it for one a crash left, far past the time any
/// write of a secret file takes.
const ABANDONED_PARTIAL_AGE: Duration = Duration::from_secs(10 * 60);
#[cfg(unix)]
const SECRETS_DIR_MODE: u32 = 0o700;
const MAX_SECRET_FILE_BYTES: usize = 64 * 1024;
const INVALID_NAME: &str = "a secret name holds only ASCII letters, digits and _";

static PARTIAL_WRITES: AtomicU64 = AtomicU64::new(0);

/// One session secret as its file holds it. No `Debug`, so it cannot reach a log.
#[derive(Serialize, Deserialize)]
pub struct StoredSecret {
    pub value: String,
    /// Where its lifetime starts, in Unix milliseconds: the last save, or later once extended.
    pub saved_at: u64,
}

pub fn session_secrets_dir(state_dir: &StateDir, session_id: SessionId) -> PathBuf {
    state_dir
        .path()
        .join(SESSIONS_DIR)
        .join(session_id.to_string())
        .join(SESSION_SECRETS_DIR)
}

pub fn remembered_secrets_dir(state_dir: &StateDir) -> PathBuf {
    state_dir.persistent_path().join(REMEMBERED_SECRETS_DIR)
}

fn space_secrets_dir(state_dir: &StateDir, space: SpaceId) -> PathBuf {
    let directory = remembered_secrets_dir(state_dir);
    if space == GENERAL {
        return directory;
    }
    directory.join(space.to_string())
}

/// The one file a remembered secret lives in, for both the writer and the `{file:…}` reference.
pub fn remembered_path(state_dir: &StateDir, key: &str) -> Result<PathBuf, StorageError> {
    let (space, name) = split_scoped(key);
    Ok(space_secrets_dir(state_dir, space).join(checked(name)?))
}

/// The session's secrets as their files hold them, expired ones included, deleting nothing, so
/// any process may read them while another writes. A file that cannot be read is skipped with a
/// warning, never fatal.
pub fn load_session_secrets(
    state_dir: &StateDir,
    session_id: SessionId,
) -> Result<BTreeMap<String, StoredSecret>, StorageError> {
    let mut secrets = BTreeMap::new();
    for (name, path) in secret_files(&session_secrets_dir(state_dir, session_id))? {
        match read_secret(&path) {
            Ok(Some(stored)) => {
                secrets.insert(name, stored);
            }
            Ok(None) => {}
            Err(error) => {
                warn!(session = %session_id, %name, %error, "skipped an unreadable session secret");
            }
        }
    }
    Ok(secrets)
}

/// Deletes the session's secrets saved before `ttl` and the partial writes a crash left behind,
/// for the session that opens them. A file is deleted only while it still holds an expired
/// secret when read just before, and a partial write only once older than any write takes, so
/// another process's save survives.
pub fn sweep_session_secrets(
    state_dir: &StateDir,
    session_id: SessionId,
    ttl: Duration,
) -> Result<(), StorageError> {
    let directory = session_secrets_dir(state_dir, session_id);
    let oldest = now_millis().saturating_sub(ttl.as_millis().try_into().unwrap_or(u64::MAX));
    for (_, path) in secret_files(&directory)? {
        if read_secret(&path)
            .is_ok_and(|stored| stored.is_some_and(|stored| stored.saved_at < oldest))
        {
            remove_if_present(&path)?;
        }
    }
    for path in partial_writes(&directory)? {
        let abandoned = fs::symlink_metadata(&path)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| {
                modified
                    .elapsed()
                    .is_ok_and(|age| age >= ABANDONED_PARTIAL_AGE)
            });
        if abandoned {
            remove_if_present(&path)?;
        }
    }
    Ok(())
}

/// The secret files of `directory` by name, partial writes and other names left out.
fn secret_files(directory: &Path) -> Result<Vec<(String, PathBuf)>, StorageError> {
    Ok(directory_entries(directory)?
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?.to_owned();
            checked(&name).ok()?;
            Some((name, path))
        })
        .collect())
}

fn partial_writes(directory: &Path) -> Result<Vec<PathBuf>, StorageError> {
    Ok(directory_entries(directory)?
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(PARTIAL_SUFFIX))
        })
        .collect())
}

fn directory_entries(directory: &Path) -> Result<Vec<PathBuf>, StorageError> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    entries
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_, std::io::Error>>()
        .map_err(StorageError::from)
}

/// A session secret by name, never by value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSessionSecret {
    pub session_id: SessionId,
    pub name: String,
    pub saved_at: u64,
}

/// Every session's secrets under `state_dir`, expired ones included and none deleted, for a
/// caller outside the sessions. A file that cannot be read is skipped with a warning.
pub fn list_session_secrets(
    state_dir: &StateDir,
) -> Result<Vec<ListedSessionSecret>, StorageError> {
    let sessions = match fs::read_dir(state_dir.path().join(SESSIONS_DIR)) {
        Ok(sessions) => sessions,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut listed = Vec::new();
    for session in sessions {
        let session = session?;
        let Some(session_id) = session
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<SessionId>().ok())
        else {
            continue;
        };
        let Ok(entries) = fs::read_dir(session.path().join(SESSION_SECRETS_DIR)) else {
            continue;
        };
        for entry in entries {
            let path = entry?.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if checked(name).is_err() {
                continue;
            }
            match read_secret(&path) {
                Ok(Some(stored)) => listed.push(ListedSessionSecret {
                    session_id,
                    name: name.to_owned(),
                    saved_at: stored.saved_at,
                }),
                Ok(None) => {}
                Err(error) => {
                    warn!(session = %session_id, %name, %error, "skipped an unreadable session secret");
                }
            }
        }
    }
    Ok(listed)
}

pub fn save_session_secret(
    state_dir: &StateDir,
    session_id: SessionId,
    name: &str,
    secret: &StoredSecret,
) -> Result<(), StorageError> {
    write_private(
        &session_secrets_dir(state_dir, session_id),
        checked(name)?,
        &serde_json::to_vec(secret)?,
    )
}

pub fn delete_session_secret(
    state_dir: &StateDir,
    session_id: SessionId,
    name: &str,
) -> Result<bool, StorageError> {
    remove_if_present(&session_secrets_dir(state_dir, session_id).join(checked(name)?))
}

pub fn save_remembered_secret(
    state_dir: &StateDir,
    key: &str,
    value: &str,
) -> Result<(), StorageError> {
    let (space, name) = split_scoped(key);
    let name = checked(name)?;
    private_directory(&remembered_secrets_dir(state_dir))?;
    write_private(&space_secrets_dir(state_dir, space), name, value.as_bytes())
}

pub fn load_remembered_secret(
    state_dir: &StateDir,
    key: &str,
) -> Result<Option<String>, StorageError> {
    read_private_credential(
        &remembered_path(state_dir, key)?,
        MAX_SECRET_FILE_BYTES,
        StorageError::InvalidSecret,
    )
}

pub fn delete_remembered_secret(state_dir: &StateDir, key: &str) -> Result<bool, StorageError> {
    remove_if_present(&remembered_path(state_dir, key)?)
}

/// Whether `key` has a remembered file, a regular one and not a link.
pub fn is_remembered_secret(state_dir: &StateDir, key: &str) -> bool {
    remembered_path(state_dir, key).is_ok_and(|path| is_regular_file(&path))
}

/// The names remembered in `space`.
pub fn list_remembered_secrets(
    state_dir: &StateDir,
    space: SpaceId,
) -> Result<BTreeSet<String>, StorageError> {
    Ok(secret_files(&space_secrets_dir(state_dir, space))?
        .into_iter()
        .filter(|(_, path)| is_regular_file(path))
        .map(|(name, _)| name)
        .collect())
}

/// The spaces besides General that have a folder for what they remember.
pub fn spaces_with_secrets(state_dir: &StateDir) -> Result<Vec<SpaceId>, StorageError> {
    Ok(directory_entries(&remembered_secrets_dir(state_dir))?
        .iter()
        .filter_map(|path| path.file_name()?.to_str()?.parse().ok())
        .collect())
}

/// Deletes everything `space`, which is not General, remembers.
pub fn delete_space_secrets(state_dir: &StateDir, space: SpaceId) -> Result<(), StorageError> {
    let directory = remembered_secrets_dir(state_dir).join(space.to_string());
    match fs::remove_dir_all(directory) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

fn checked(name: &str) -> Result<&str, StorageError> {
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if valid {
        Ok(name)
    } else {
        Err(StorageError::InvalidSecret(INVALID_NAME.to_owned()))
    }
}

fn read_secret(path: &Path) -> Result<Option<StoredSecret>, StorageError> {
    read_private_credential(path, MAX_SECRET_FILE_BYTES, StorageError::InvalidSecret)?
        .map(|data| serde_json::from_str(&data).map_err(StorageError::from))
        .transpose()
}

/// Creates a partial write of this writer's own beside the target without following a link, then
/// renames it over, so writers in other processes never touch each other's.
pub(crate) fn write_private(
    directory: &Path,
    name: &str,
    contents: &[u8],
) -> Result<(), StorageError> {
    private_directory(directory)?;
    let target = directory.join(name);
    let writer = PARTIAL_WRITES.fetch_add(1, Ordering::Relaxed);
    let partial = directory.join(format!(
        "{name}.{}-{writer}{PARTIAL_SUFFIX}",
        std::process::id()
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options
        .mode(AUTH_FILE_MODE)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let written = options.open(&partial).and_then(|mut file| {
        file.write_all(contents)?;
        file.sync_all()?;
        durable_rename(&partial, &target)
    });
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written?;
    sync_parent_dir(&target);
    Ok(())
}

fn private_directory(directory: &Path) -> Result<(), StorageError> {
    if let Some(parent) = directory.parent() {
        fs::create_dir_all(parent)?;
    }
    ensure_private_dir(directory)?;
    #[cfg(unix)]
    fs::set_permissions(directory, fs::Permissions::from_mode(SECRETS_DIR_MODE))?;
    Ok(())
}

pub(crate) fn remove_if_present(path: &Path) -> Result<bool, StorageError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use std::time::SystemTime;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::spaces::scoped;

    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const REPLACED: &str = "secret-canary-0815";
    const TTL: Duration = Duration::from_secs(60);
    const EXPIRED_AGE_MS: u64 = 120_000;
    const OTHER_NAME: &str = "HCLOUD_TOKEN";
    const ABANDONED_WRITER: &str = "4242-0";
    const IN_FLIGHT_WRITER: &str = "4343-0";
    #[cfg(unix)]
    const FILE_MODE: u32 = 0o600;
    #[cfg(unix)]
    const MODE_MASK: u32 = 0o777;

    fn state() -> (TempDir, StateDir, SessionId) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        (temp, state, SessionId::generate())
    }

    fn stored(value: &str, saved_at: u64) -> StoredSecret {
        StoredSecret {
            value: value.to_owned(),
            saved_at,
        }
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & MODE_MASK
    }

    #[test]
    fn a_saved_secret_loads_back_and_a_replacement_wins() {
        let (_temp, state, id) = state();
        save_session_secret(&state, id, NAME, &stored(VALUE, now_millis())).unwrap();
        save_session_secret(&state, id, NAME, &stored(REPLACED, now_millis())).unwrap();

        let loaded = load_session_secrets(&state, id).unwrap();

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[NAME].value, REPLACED);
    }

    #[cfg(unix)]
    #[test]
    fn files_are_owner_only_in_an_owner_only_directory() {
        let (_temp, state, id) = state();
        let space = SpaceId::generate();
        save_session_secret(&state, id, NAME, &stored(VALUE, now_millis())).unwrap();
        save_remembered_secret(&state, &scoped(space, NAME), VALUE).unwrap();

        assert_eq!(mode(&remembered_secrets_dir(&state)), SECRETS_DIR_MODE);
        for directory in [
            session_secrets_dir(&state, id),
            space_secrets_dir(&state, space),
        ] {
            assert_eq!(mode(&directory), SECRETS_DIR_MODE);
            assert_eq!(mode(&directory.join(NAME)), FILE_MODE);
        }
    }

    #[test]
    fn spaces_remember_one_name_apart() {
        let (_temp, state, _id) = state();
        let space = SpaceId::generate();
        let own = scoped(space, NAME);
        save_remembered_secret(&state, NAME, VALUE).unwrap();
        save_remembered_secret(&state, &own, REPLACED).unwrap();
        save_remembered_secret(&state, &scoped(space, OTHER_NAME), VALUE).unwrap();

        assert_eq!(
            list_remembered_secrets(&state, GENERAL).unwrap(),
            BTreeSet::from([NAME.to_owned()])
        );
        assert_eq!(
            list_remembered_secrets(&state, space).unwrap(),
            BTreeSet::from([NAME.to_owned(), OTHER_NAME.to_owned()])
        );
        assert!(delete_remembered_secret(&state, NAME).unwrap());
        assert_eq!(
            load_remembered_secret(&state, &own).unwrap().as_deref(),
            Some(REPLACED)
        );
    }

    /// A partial write named as another process's would be.
    fn partial(directory: &Path, writer: &str, age: Duration) -> PathBuf {
        let partial = directory.join(format!("{NAME}.{writer}{PARTIAL_SUFFIX}"));
        fs::write(&partial, VALUE).unwrap();
        fs::File::options()
            .write(true)
            .open(&partial)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
        partial
    }

    #[test]
    fn loading_deletes_nothing_and_keeps_expired_secrets() {
        let (_temp, state, id) = state();
        let expired = now_millis() - EXPIRED_AGE_MS;
        save_session_secret(&state, id, NAME, &stored(VALUE, expired)).unwrap();
        let directory = session_secrets_dir(&state, id);
        let partial = partial(&directory, ABANDONED_WRITER, ABANDONED_PARTIAL_AGE);

        let loaded = load_session_secrets(&state, id).unwrap();

        assert_eq!(loaded[NAME].saved_at, expired);
        assert!(partial.exists());
        assert!(directory.join(NAME).exists());
    }

    #[test]
    fn a_sweep_deletes_expired_secrets_and_abandoned_partial_writes_only() {
        let (_temp, state, id) = state();
        let expired = now_millis() - EXPIRED_AGE_MS;
        save_session_secret(&state, id, NAME, &stored(VALUE, expired)).unwrap();
        save_session_secret(&state, id, OTHER_NAME, &stored(VALUE, now_millis())).unwrap();
        let directory = session_secrets_dir(&state, id);
        let abandoned = partial(&directory, ABANDONED_WRITER, ABANDONED_PARTIAL_AGE);
        let in_flight = partial(&directory, IN_FLIGHT_WRITER, Duration::ZERO);

        sweep_session_secrets(&state, id, TTL).unwrap();

        assert!(!directory.join(NAME).exists());
        assert!(!abandoned.exists());
        assert!(directory.join(OTHER_NAME).exists());
        assert!(in_flight.exists());
    }

    #[test]
    fn a_leftover_partial_write_does_not_block_the_next_save() {
        let (_temp, state, _id) = state();
        save_remembered_secret(&state, NAME, VALUE).unwrap();
        let partial = partial(
            &remembered_secrets_dir(&state),
            IN_FLIGHT_WRITER,
            Duration::ZERO,
        );

        save_remembered_secret(&state, NAME, REPLACED).unwrap();

        assert!(partial.exists());
        assert_eq!(
            load_remembered_secret(&state, NAME).unwrap().as_deref(),
            Some(REPLACED)
        );
    }

    #[test]
    fn the_remembered_file_holds_the_raw_value() {
        let (_temp, state, _id) = state();
        save_remembered_secret(&state, NAME, VALUE).unwrap();

        let path = remembered_path(&state, NAME).unwrap();

        assert_eq!(fs::read_to_string(path).unwrap(), VALUE);
        assert!(is_remembered_secret(&state, NAME));
        assert!(delete_remembered_secret(&state, NAME).unwrap());
        assert!(!is_remembered_secret(&state, NAME));
    }

    #[test]
    fn listing_names_every_sessions_secrets_and_deletes_none() {
        let (_temp, state, first) = state();
        let second = SessionId::generate();
        let expired = now_millis() - EXPIRED_AGE_MS;
        save_session_secret(&state, first, NAME, &stored(VALUE, expired)).unwrap();
        save_session_secret(&state, second, NAME, &stored(REPLACED, expired)).unwrap();
        let partial = session_secrets_dir(&state, second).join(format!("{NAME}{PARTIAL_SUFFIX}"));
        fs::write(&partial, VALUE).unwrap();

        let mut listed = list_session_secrets(&state).unwrap();

        listed.sort_by_key(|secret| secret.session_id);
        let expected = [first, second].map(|session_id| ListedSessionSecret {
            session_id,
            name: NAME.to_owned(),
            saved_at: expired,
        });
        assert_eq!(listed, expected);
        assert!(session_secrets_dir(&state, first).join(NAME).exists());
    }

    #[test_case("../escape"; "traversal")]
    #[test_case("spc_00000000000000000000000003/../escape"; "traversal_from_a_space")]
    #[test_case("A.partial"; "dot")]
    #[test_case(""; "empty")]
    fn a_name_that_is_not_a_variable_never_becomes_a_path(name: &str) {
        let (_temp, state, id) = state();

        let refused = save_session_secret(&state, id, name, &stored(VALUE, now_millis()));

        assert!(
            matches!(&refused, Err(StorageError::InvalidSecret(message)) if message == INVALID_NAME)
        );
        assert!(remembered_path(&state, name).is_err());
    }
}
