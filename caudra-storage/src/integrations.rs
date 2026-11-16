//! The services the web UI is connected to. `integrations/connections.json`
//! under the persistent root lists each connection without its secret; a
//! connection that holds a token keeps it in one owner-only file of its own
//! under `integrations/secrets/`. A connection whose service keeps no viewed
//! marks itself has them in one owner-only file under `integrations/viewed/`.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::auth::read_private_credential;
use crate::id::ConnectionId;
use crate::paths::ensure_private_dir;
use crate::secrets::{remove_if_present, write_private};
use crate::{StateDir, StorageError, atomic_write};

pub const INTEGRATIONS_DIR: &str = "integrations";
pub const CONNECTIONS_FILE: &str = "connections.json";
const SECRETS_DIR: &str = "secrets";
const VIEWED_DIR: &str = "viewed";
const VIEWED_EXTENSION: &str = ".json";
pub const CONNECTIONS_VERSION: u32 = 1;
pub const VIEWED_VERSION: u32 = 1;
const MAX_CONNECTIONS_FILE_BYTES: usize = 1024 * 1024;
const MAX_CREDENTIAL_FILE_BYTES: usize = 64 * 1024;
/// Room for the 200 change requests of 1,000 paths each the hub keeps.
const MAX_VIEWED_FILE_BYTES: usize = 64 * 1024 * 1024;
const INVALID_ID: &str = "a connection id is a `conn_` id";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredSource {
    Token,
    Cli,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAccount {
    pub login: String,
    pub name: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionRecord {
    pub id: String,
    pub integration: String,
    pub host: String,
    pub source: StoredSource,
    /// Who the credential signed in as when it was last checked.
    pub account: Option<StoredAccount>,
    /// The credential fields that are not secret, such as an account's email.
    /// Absent from files written before any service asked for one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct ConnectionsFile {
    version: u32,
    connections: Vec<ConnectionRecord>,
}

/// The files one viewer marked viewed in one change request, each with the
/// revision it had when marked, or `None` where the service named none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewedRecord {
    pub repo: String,
    pub number: u64,
    pub viewer: String,
    pub files: BTreeMap<String, Option<String>>,
}

/// Least recently written first.
#[derive(Serialize, Deserialize)]
struct ViewedFile {
    version: u32,
    change_requests: Vec<ViewedRecord>,
}

/// The credential fields of one connection, by field id. No `Debug`, so it
/// cannot reach a log.
#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StoredCredential(pub BTreeMap<String, String>);

pub fn new_connection_id() -> String {
    ConnectionId::generate().to_string()
}

fn integrations_dir(state_dir: &StateDir) -> PathBuf {
    state_dir.persistent_path().join(INTEGRATIONS_DIR)
}

fn secrets_dir(state_dir: &StateDir) -> PathBuf {
    integrations_dir(state_dir).join(SECRETS_DIR)
}

pub fn connections_path(state_dir: &StateDir) -> PathBuf {
    integrations_dir(state_dir).join(CONNECTIONS_FILE)
}

pub fn credential_path(state_dir: &StateDir, id: &str) -> Result<PathBuf, StorageError> {
    Ok(secrets_dir(state_dir).join(checked(id)?))
}

/// The saved connections; none when the file does not exist yet.
pub fn load_connections(state_dir: &StateDir) -> Result<Vec<ConnectionRecord>, StorageError> {
    let Some(data) = read_private_credential(
        &connections_path(state_dir),
        MAX_CONNECTIONS_FILE_BYTES,
        StorageError::InvalidIntegrations,
    )?
    else {
        return Ok(Vec::new());
    };
    let file: ConnectionsFile = serde_json::from_str(&data)?;
    if file.version != CONNECTIONS_VERSION {
        return Err(StorageError::InvalidIntegrations(format!(
            "unsupported connections version {}",
            file.version
        )));
    }
    Ok(file.connections)
}

pub fn save_connections(
    state_dir: &StateDir,
    connections: &[ConnectionRecord],
) -> Result<(), StorageError> {
    let directory = integrations_dir(state_dir);
    if let Some(parent) = directory.parent() {
        fs::create_dir_all(parent)?;
    }
    ensure_private_dir(&directory)?;
    let file = ConnectionsFile {
        version: CONNECTIONS_VERSION,
        connections: connections.to_vec(),
    };
    atomic_write(
        &connections_path(state_dir),
        &serde_json::to_vec_pretty(&file)?,
    )
}

pub fn save_credential(
    state_dir: &StateDir,
    id: &str,
    credential: &StoredCredential,
) -> Result<(), StorageError> {
    write_private(
        &secrets_dir(state_dir),
        checked(id)?,
        &serde_json::to_vec(credential)?,
    )
}

/// Refuses a link, a file another user owns or may read, or one past the size
/// cap, as every other private credential does.
pub fn load_credential(
    state_dir: &StateDir,
    id: &str,
) -> Result<Option<StoredCredential>, StorageError> {
    read_private_credential(
        &credential_path(state_dir, id)?,
        MAX_CREDENTIAL_FILE_BYTES,
        StorageError::InvalidSecret,
    )?
    .map(|data| serde_json::from_str(&data).map_err(StorageError::from))
    .transpose()
}

pub fn delete_credential(state_dir: &StateDir, id: &str) -> Result<bool, StorageError> {
    remove_if_present(&credential_path(state_dir, id)?)
}

pub fn viewed_path(state_dir: &StateDir, id: &str) -> Result<PathBuf, StorageError> {
    Ok(viewed_dir(state_dir).join(viewed_name(id)?))
}

fn viewed_dir(state_dir: &StateDir) -> PathBuf {
    integrations_dir(state_dir).join(VIEWED_DIR)
}

fn viewed_name(id: &str) -> Result<String, StorageError> {
    Ok(format!("{}{VIEWED_EXTENSION}", checked(id)?))
}

/// The viewed marks of the connection `id`, least recently written first,
/// or none when it has no file yet.
pub fn load_viewed(state_dir: &StateDir, id: &str) -> Result<Vec<ViewedRecord>, StorageError> {
    let Some(data) = read_private_credential(
        &viewed_path(state_dir, id)?,
        MAX_VIEWED_FILE_BYTES,
        StorageError::InvalidIntegrations,
    )?
    else {
        return Ok(Vec::new());
    };
    let file: ViewedFile = serde_json::from_str(&data)?;
    if file.version != VIEWED_VERSION {
        return Err(StorageError::InvalidIntegrations(format!(
            "unsupported viewed files version {}",
            file.version
        )));
    }
    Ok(file.change_requests)
}

pub fn save_viewed(
    state_dir: &StateDir,
    id: &str,
    change_requests: &[ViewedRecord],
) -> Result<(), StorageError> {
    write_private(
        &viewed_dir(state_dir),
        &viewed_name(id)?,
        &serde_json::to_vec(&ViewedFile {
            version: VIEWED_VERSION,
            change_requests: change_requests.to_vec(),
        })?,
    )
}

pub fn delete_viewed(state_dir: &StateDir, id: &str) -> Result<bool, StorageError> {
    remove_if_present(&viewed_path(state_dir, id)?)
}

/// `id` when it names a connection, in the prefixed form or the bare base58 one older
/// builds stored, so it is safe as a file name.
fn checked(id: &str) -> Result<&str, StorageError> {
    id.parse::<ConnectionId>()
        .map(|_| id)
        .map_err(|_| StorageError::InvalidSecret(INVALID_ID.to_owned()))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::slice;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const HOST: &str = "github.com";
    const INTEGRATION: &str = "github";
    const TOKEN_FIELD: &str = "token";
    const TOKEN: &str = "ghp_canary4711";
    const LOGIN: &str = "octo";
    const EMAIL_FIELD: &str = "email";
    const EMAIL: &str = "ada@example.com";
    const REPO: &str = "octo/hello";
    const PATH: &str = "src/main.rs";
    const REVISION: &str = "blob1";
    #[cfg(unix)]
    const FILE_MODE: u32 = 0o600;
    #[cfg(unix)]
    const MODE_MASK: u32 = 0o777;

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        (temp, state)
    }

    fn record(id: &str) -> ConnectionRecord {
        ConnectionRecord {
            id: id.to_owned(),
            integration: INTEGRATION.to_owned(),
            host: HOST.to_owned(),
            source: StoredSource::Token,
            account: Some(StoredAccount {
                login: LOGIN.to_owned(),
                name: None,
                url: None,
            }),
            fields: BTreeMap::new(),
        }
    }

    fn credential() -> StoredCredential {
        StoredCredential(BTreeMap::from([(TOKEN_FIELD.to_owned(), TOKEN.to_owned())]))
    }

    #[test]
    fn a_legacy_connection_keeps_its_credential() {
        let (_temp, state) = state();
        let id = ConnectionId::generate().legacy_base58();
        save_credential(&state, &id, &credential()).unwrap();

        let loaded = load_credential(&state, &id).unwrap().unwrap();
        assert_eq!(loaded.0[TOKEN_FIELD], TOKEN);
    }

    #[test]
    fn connections_load_back_without_their_secret() {
        let (_temp, state) = state();
        let id = new_connection_id();
        save_credential(&state, &id, &credential()).unwrap();
        save_connections(&state, &[record(&id)]).unwrap();

        assert_eq!(load_connections(&state).unwrap(), [record(&id)]);
        let listed = fs::read_to_string(connections_path(&state)).unwrap();
        assert!(!listed.contains(TOKEN), "{listed}");
        let loaded = load_credential(&state, &id).unwrap().unwrap();
        assert_eq!(loaded.0[TOKEN_FIELD], TOKEN);
    }

    #[test]
    fn a_file_without_plain_fields_still_loads() {
        let (_temp, state) = state();
        save_connections(&state, &[]).unwrap();
        let path = connections_path(&state);
        let older = format!(
            r#"{{"version": {CONNECTIONS_VERSION}, "connections": [{{"id": "a1", "integration": "{INTEGRATION}", "host": "{HOST}", "source": "token", "account": null}}]}}"#
        );
        fs::write(&path, older).unwrap();

        let loaded = load_connections(&state).unwrap();

        assert!(loaded[0].fields.is_empty());
    }

    #[test]
    fn plain_fields_load_back() {
        let (_temp, state) = state();
        let mut saved = record(&new_connection_id());
        saved
            .fields
            .insert(EMAIL_FIELD.to_owned(), EMAIL.to_owned());
        save_connections(&state, slice::from_ref(&saved)).unwrap();

        assert_eq!(load_connections(&state).unwrap(), [saved]);
    }

    #[test]
    fn nothing_saved_loads_as_no_connections() {
        let (_temp, state) = state();

        assert!(load_connections(&state).unwrap().is_empty());
        assert!(
            load_credential(&state, &new_connection_id())
                .unwrap()
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_secret_file_is_owner_only() {
        let (_temp, state) = state();
        let id = new_connection_id();
        save_credential(&state, &id, &credential()).unwrap();

        let mode = fs::metadata(credential_path(&state, &id).unwrap())
            .unwrap()
            .permissions()
            .mode();

        assert_eq!(mode & MODE_MASK, FILE_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_secret_file_is_refused() {
        let (temp, state) = state();
        let id = new_connection_id();
        save_credential(&state, &id, &credential()).unwrap();
        let path = credential_path(&state, &id).unwrap();
        let target = temp.path().join(TOKEN_FIELD);
        fs::rename(&path, &target).unwrap();
        symlink(&target, &path).unwrap();

        let loaded = load_credential(&state, &id);

        assert!(matches!(loaded, Err(StorageError::InvalidSecret(_))));
    }

    #[test]
    fn deleting_removes_the_secret_file() {
        let (_temp, state) = state();
        let id = new_connection_id();
        save_credential(&state, &id, &credential()).unwrap();

        assert!(delete_credential(&state, &id).unwrap());
        assert!(!credential_path(&state, &id).unwrap().exists());
        assert!(!delete_credential(&state, &id).unwrap());
    }

    #[test]
    fn a_newer_file_is_refused() {
        let (_temp, state) = state();
        save_connections(&state, &[]).unwrap();
        let path = connections_path(&state);
        let newer = fs::read_to_string(&path).unwrap().replace(
            &format!("\"version\": {CONNECTIONS_VERSION}"),
            &format!("\"version\": {}", CONNECTIONS_VERSION + 1),
        );
        fs::write(&path, newer).unwrap();

        assert!(matches!(
            load_connections(&state),
            Err(StorageError::InvalidIntegrations(_))
        ));
    }

    fn viewed(number: u64) -> ViewedRecord {
        ViewedRecord {
            repo: REPO.to_owned(),
            number,
            viewer: LOGIN.to_owned(),
            files: BTreeMap::from([(PATH.to_owned(), Some(REVISION.to_owned()))]),
        }
    }

    #[test]
    fn viewed_marks_load_back_in_order() {
        let (_temp, state) = state();
        let id = new_connection_id();
        let marks = [viewed(2), viewed(1)];
        save_viewed(&state, &id, &marks).unwrap();

        assert_eq!(load_viewed(&state, &id).unwrap(), marks);
        assert!(delete_viewed(&state, &id).unwrap());
        assert!(load_viewed(&state, &id).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn the_viewed_file_is_owner_only() {
        let (_temp, state) = state();
        let id = new_connection_id();
        save_viewed(&state, &id, &[viewed(1)]).unwrap();

        let mode = fs::metadata(viewed_path(&state, &id).unwrap())
            .unwrap()
            .permissions()
            .mode();

        assert_eq!(mode & MODE_MASK, FILE_MODE);
    }

    #[test_case("../escape"; "traversal")]
    #[test_case("a_b"; "underscore")]
    #[test_case("ses_01k8zpx2scfn79y451pb1x9sfp"; "another_kinds_id")]
    #[test_case(""; "empty")]
    fn an_id_that_is_not_plain_never_becomes_a_path(id: &str) {
        let (_temp, state) = state();

        assert!(matches!(
            save_credential(&state, id, &credential()),
            Err(StorageError::InvalidSecret(message)) if message == INVALID_ID
        ));
    }
}
