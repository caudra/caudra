//! The named endpoint a class of endpoints uses, such as decision or
//! embedding endpoints, kept in one global state row per class: the name of
//! one of this machine's own, or `hub:<hub>/<name>` for one a hub lends.

use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind};
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::auth::{AUTH_DIR, AUTH_FILE_MODE, read_private_credential, save_auth, validate_name};
use crate::id::OperationId;
use crate::state::{self, SCOPE_GLOBAL, StateKey};
use crate::{
    StateClass, StateDir, StorageError, atomic_write_volatile, exclusive_state_lock, lock_until,
    sync_parent_dir, try_exclusive_state_lock, try_shared_state_lock,
};

/// Holds only [`ENDPOINTS_CHANGED_FILE`], so a watch on it never wakes for
/// the database writes the state directory itself sees all the time.
pub const ENDPOINT_CHANGES_DIR: &str = "endpoint-changes";
/// Rewritten with fresh bytes each time an active row or a key changes, so
/// every other process on the state directory can watch for it.
pub const ENDPOINTS_CHANGED_FILE: &str = "changed";
#[cfg(unix)]
const ENDPOINT_CHANGES_DIR_MODE: u32 = 0o700;
const ENDPOINTS_LOCK: &str = "endpoints.lock";
/// How long a reader waits for an edit of the endpoints to finish.
const ENDPOINTS_SHARE_WAIT: Duration = Duration::from_secs(2);
/// Beside the class directories of the endpoints' keys, where no listing
/// takes it for a key.
const PENDING_RENAME_FILE: &str = "endpoint-renaming.json";
const MAX_PENDING_RENAME_BYTES: usize = 1024;
/// Counts every save and deletion of a named endpoint's key, of any class.
const KEY_GENERATION: StateKey = StateKey {
    name: "endpoints.key_generation",
    class: StateClass::Persistent,
};
/// How a selection of a provider account or endpoint a hub lends is spelled:
/// `hub:<hub>/<name>`.
pub(crate) const HUB_SELECTION_PREFIX: &str = "hub:";
pub(crate) const HUB_SELECTION_SEPARATOR: char = '/';

/// Holds every other process's edit of the named endpoints, their keys and
/// active rows off until the returned file drops, so an edit checks what it
/// read and writes in one step.
pub fn lock_endpoints(dir: &StateDir) -> Result<File, StorageError> {
    exclusive_state_lock(&dir.persistent_path().join(ENDPOINTS_LOCK), AUTH_FILE_MODE)
}

/// [`lock_endpoints`], or `None` at once while another holder has it.
pub fn try_lock_endpoints(dir: &StateDir) -> Result<Option<File>, StorageError> {
    try_exclusive_state_lock(&dir.persistent_path().join(ENDPOINTS_LOCK), AUTH_FILE_MODE)
}

/// Holds every edit [`lock_endpoints`] guards off until dropped, for a
/// reader that must never see one half made, such as a rename between its
/// steps. Readers share it. Waits a moment, then answers `None`.
pub fn share_endpoints(dir: &StateDir) -> Result<Option<File>, StorageError> {
    let path = dir.persistent_path().join(ENDPOINTS_LOCK);
    lock_until(Instant::now() + ENDPOINTS_SHARE_WAIT, || {
        try_shared_state_lock(&path, AUTH_FILE_MODE)
    })
}

/// What moves each time a named endpoint's key is saved or deleted, so a
/// revision of the endpoints changes with a key it never reads.
pub fn key_generation(dir: &StateDir) -> u64 {
    state::get(dir, SCOPE_GLOBAL, KEY_GENERATION)
        .unwrap_or_else(|error| {
            warn!(%error, "failed to read the endpoint key generation");
            None
        })
        .unwrap_or_default()
}

pub fn advance_key_generation(dir: &StateDir) -> Result<(), StorageError> {
    state::update(dir, SCOPE_GLOBAL, KEY_GENERATION, |generation: &mut u64| {
        *generation = generation.wrapping_add(1);
    })?;
    mark_endpoints_changed(dir);
    Ok(())
}

/// Where [`ENDPOINTS_CHANGED_FILE`] lives under the state directory `dir`.
pub fn endpoint_changes_dir(dir: &StateDir) -> PathBuf {
    dir.persistent_path().join(ENDPOINT_CHANGES_DIR)
}

/// Creates `root`, and each parent it lacks, as directories only their
/// owner may enter, so a watch can be placed before the first change.
pub fn create_endpoint_changes_dir(root: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(ENDPOINT_CHANGES_DIR_MODE);
    builder.create(root)
}

/// Tells every process watching `dir` that an active endpoint or a key may
/// have changed. The change itself is made, so a failure here only delays
/// the others until their next reason to look.
fn mark_endpoints_changed(dir: &StateDir) {
    let root = endpoint_changes_dir(dir);
    let nonce = OperationId::generate().to_string();
    let marked = create_endpoint_changes_dir(&root)
        .map_err(StorageError::from)
        .and_then(|()| {
            atomic_write_volatile(
                &root.join(ENDPOINTS_CHANGED_FILE),
                nonce.as_bytes(),
                AUTH_FILE_MODE,
            )
        });
    if let Err(error) = marked {
        warn!(path = %root.display(), %error, "could not tell other processes the model endpoints changed");
    }
}

/// A rename of a named endpoint that began and has not finished every step,
/// kept on disk so the next edit of the endpoints finishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingEndpointRename {
    /// The class as its endpoints' messages name it, such as `decision`.
    pub class: String,
    pub from: String,
    pub to: String,
}

fn pending_rename_file(dir: &StateDir) -> PathBuf {
    dir.persistent_path()
        .join(AUTH_DIR)
        .join(PENDING_RENAME_FILE)
}

/// Records `rename` before its first change. For a caller holding
/// [`lock_endpoints`].
pub fn begin_endpoint_rename(
    dir: &StateDir,
    rename: &PendingEndpointRename,
) -> Result<(), StorageError> {
    validate_name(&rename.to)?;
    save_auth(&pending_rename_file(dir), rename)
}

pub fn pending_endpoint_rename(
    dir: &StateDir,
) -> Result<Option<PendingEndpointRename>, StorageError> {
    let path = pending_rename_file(dir);
    let Some(data) = read_private_credential(
        &path,
        MAX_PENDING_RENAME_BYTES,
        StorageError::InvalidEndpointRename,
    )?
    else {
        return Ok(None);
    };
    let rename: PendingEndpointRename = serde_json::from_str(&data).map_err(|error| {
        StorageError::InvalidEndpointRename(format!("{}: {error}", path.display()))
    })?;
    validate_name(&rename.to)?;
    Ok(Some(rename))
}

pub fn end_endpoint_rename(dir: &StateDir) -> Result<(), StorageError> {
    let path = pending_rename_file(dir);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => {
            sync_parent_dir(&path);
            Ok(())
        }
    }
}

/// Where the endpoint in use comes from: one of this machine's own, or one
/// the hub `hub` lends under `name`, which never resolves to one of this
/// machine's of the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointSelection {
    Own(String),
    Hub { hub: String, name: String },
}

impl EndpointSelection {
    pub fn name(&self) -> &str {
        match self {
            Self::Own(name) | Self::Hub { name, .. } => name,
        }
    }

    /// A row as written. A name of this machine's own never holds the
    /// prefix's colon, so a row written before hub selections reads as its
    /// own.
    fn parse(value: &str) -> Self {
        value
            .strip_prefix(HUB_SELECTION_PREFIX)
            .and_then(|lent| lent.rsplit_once(HUB_SELECTION_SEPARATOR))
            .filter(|(hub, name)| !hub.is_empty() && !name.is_empty())
            .map_or_else(
                || Self::Own(value.to_owned()),
                |(hub, name)| Self::Hub {
                    hub: hub.to_owned(),
                    name: name.to_owned(),
                },
            )
    }
}

impl fmt::Display for EndpointSelection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Own(name) => formatter.write_str(name),
            Self::Hub { hub, name } => write!(
                formatter,
                "{HUB_SELECTION_PREFIX}{hub}{HUB_SELECTION_SEPARATOR}{name}"
            ),
        }
    }
}

pub struct ActiveEndpoint {
    key: StateKey,
    /// What the class is, as a failed read logs it.
    class: &'static str,
}

impl ActiveEndpoint {
    pub(crate) const fn new(row: &'static str, class: &'static str) -> Self {
        Self {
            key: StateKey {
                name: row,
                class: StateClass::Persistent,
            },
            class,
        }
    }

    pub(crate) const fn row(&self) -> &'static str {
        self.key.name
    }

    /// The active endpoint and where it comes from. An absent or unreadable
    /// row means none is.
    pub fn selection(&self, dir: &StateDir) -> Option<EndpointSelection> {
        self.try_selection(dir).unwrap_or_else(|error| {
            warn!(%error, class = self.class, "failed to read the active endpoint");
            None
        })
    }

    /// The active endpoint and where it comes from, or why the row could
    /// not be read, for a change that must not take an unread row for none.
    pub fn try_selection(&self, dir: &StateDir) -> Result<Option<EndpointSelection>, StorageError> {
        Ok(state::get::<String>(dir, SCOPE_GLOBAL, self.key)?
            .filter(|name| !name.is_empty())
            .map(|value| EndpointSelection::parse(&value)))
    }

    /// The name of the active endpoint while it is one of this machine's
    /// own, `None` while none is or a hub's is.
    pub fn read(&self, dir: &StateDir) -> Option<String> {
        match self.selection(dir)? {
            EndpointSelection::Own(name) => Some(name),
            EndpointSelection::Hub { .. } => None,
        }
    }

    /// Makes this machine's own `name` the one in use. `None` turns the
    /// class off. The error reaches the caller because the user asked for
    /// the switch and has to hear when it did not stick.
    pub fn persist(&self, dir: &StateDir, name: Option<&str>) -> Result<(), StorageError> {
        self.persist_selection(
            dir,
            name.map(|name| EndpointSelection::Own(name.to_owned()))
                .as_ref(),
        )
    }

    pub fn persist_selection(
        &self,
        dir: &StateDir,
        selection: Option<&EndpointSelection>,
    ) -> Result<(), StorageError> {
        match selection {
            Some(selection) => state::set(dir, SCOPE_GLOBAL, self.key, &selection.to_string()),
            None => state::delete(dir, SCOPE_GLOBAL, self.key).map(drop),
        }?;
        mark_endpoints_changed(dir);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const TYPESAFE: &str = "typesafe";
    const TUNNEL: &str = "tunnel";
    const HUB: &str = "hub-fingerprint";
    /// A value no row of a name holds.
    const UNREADABLE_ROW: u64 = 7;
    const FIRST: ActiveEndpoint = ActiveEndpoint::new("test.first", "first");
    const SECOND: ActiveEndpoint = ActiveEndpoint::new("test.second", "second");
    const NO_MARKER: &str = "the change wrote no marker for other processes";

    #[test_case(&[Some(TYPESAFE)], Some(TYPESAFE); "set")]
    #[test_case(&[Some(TYPESAFE), Some(TUNNEL)], Some(TUNNEL); "replace")]
    #[test_case(&[Some(TYPESAFE), None], None; "off")]
    #[test_case(&[None], None; "off_without_row")]
    #[test_case(&[], None; "absent")]
    fn active_endpoint_round_trip(writes: &[Option<&str>], expected: Option<&str>) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        for name in writes {
            FIRST.persist(&dir, *name).unwrap();
        }
        assert_eq!(FIRST.read(&dir).as_deref(), expected);
    }

    #[test]
    fn the_key_generation_moves_with_each_advance() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let before = key_generation(&dir);
        advance_key_generation(&dir).unwrap();
        let after = key_generation(&dir);
        advance_key_generation(&dir).unwrap();
        assert_ne!(before, after);
        assert_ne!(after, key_generation(&dir));
    }

    /// A hub's endpoint keeps its hub through the row, and reads as no
    /// endpoint of this machine's own, while a name written before hub
    /// selections reads as this machine's.
    #[test_case(EndpointSelection::Own(TUNNEL.into()), Some(TUNNEL); "own")]
    #[test_case(EndpointSelection::Hub { hub: HUB.into(), name: TUNNEL.into() }, None; "hub")]
    fn a_selection_keeps_its_source(selection: EndpointSelection, own: Option<&str>) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        FIRST.persist_selection(&dir, Some(&selection)).unwrap();
        assert_eq!(FIRST.selection(&dir), Some(selection));
        assert_eq!(FIRST.read(&dir).as_deref(), own);
    }

    #[test_case("hub:/tunnel" ; "no_hub")]
    #[test_case("hub:abc" ; "no_name")]
    #[test_case("hub:abc/" ; "empty_name")]
    fn a_malformed_hub_row_reads_as_written(value: &str) {
        assert_eq!(
            EndpointSelection::parse(value),
            EndpointSelection::Own(value.to_owned())
        );
    }

    #[test]
    fn a_pending_rename_stays_until_it_ends() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let rename = PendingEndpointRename {
            class: FIRST.class.into(),
            from: TUNNEL.into(),
            to: TYPESAFE.into(),
        };
        begin_endpoint_rename(&dir, &rename).unwrap();
        assert_eq!(pending_endpoint_rename(&dir).unwrap(), Some(rename));
        end_endpoint_rename(&dir).unwrap();
        end_endpoint_rename(&dir).unwrap();
        assert_eq!(pending_endpoint_rename(&dir).unwrap(), None);
    }

    /// A row that does not read is an error to a change, while a reader
    /// takes it for none.
    #[test]
    fn an_unreadable_row_fails_a_fallible_read() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        state::set(&dir, SCOPE_GLOBAL, FIRST.key, &UNREADABLE_ROW).unwrap();

        assert!(FIRST.try_selection(&dir).is_err());
        assert_eq!(FIRST.selection(&dir), None);
    }

    fn marker(dir: &StateDir) -> Option<Vec<u8>> {
        fs::read(endpoint_changes_dir(dir).join(ENDPOINTS_CHANGED_FILE)).ok()
    }

    #[test_case(|dir| FIRST.persist(dir, Some(TUNNEL)); "a_row_set")]
    #[test_case(|dir| FIRST.persist(dir, None); "a_row_cleared")]
    #[test_case(advance_key_generation; "a_key_changed")]
    fn each_change_rewrites_the_marker_others_watch(
        change: fn(&StateDir) -> Result<(), StorageError>,
    ) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        change(&dir).unwrap();
        let first = marker(&dir).expect(NO_MARKER);
        change(&dir).unwrap();
        assert_ne!(marker(&dir), Some(first));
    }

    #[test]
    fn classes_keep_rows_of_their_own() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        FIRST.persist(&dir, Some(TYPESAFE)).unwrap();
        SECOND.persist(&dir, Some(TUNNEL)).unwrap();
        FIRST.persist(&dir, None).unwrap();
        assert_eq!(FIRST.read(&dir), None);
        assert_eq!(SECOND.read(&dir).as_deref(), Some(TUNNEL));
    }
}
