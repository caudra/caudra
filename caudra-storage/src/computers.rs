//! Computers: microVMs `caudra serve` starts from OCI images. This table is Caudra's record of
//! each one, its source of truth beside the backend's own state: who made it, for which project,
//! from which image, and the settings it was created with.

mod firewall;
mod lifecycle;
mod mirrors;
mod nodes;
mod templates;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

pub use firewall::{
    Firewall, FirewallProfile, FirewallProfileId, FirewallRevision, FirewallSource, HubMirror,
    MirrorPlan, MirrorSync, ProfileSource,
};
pub use lifecycle::{
    BootPurpose, Claim, ComputerKind, Intent, Launch, Lease, Lifecycle, LifecycleError, Origin,
    Pending, Reference,
};
pub(crate) use mirrors::TEMPLATE_MIRRORS;
pub use mirrors::{Mirror, MirrorRestart, MirrorStatus, ReviewedFollower, TemplateSource};
pub use nodes::ComputerNode;
pub(crate) use nodes::{NODE_RESTART, TABLES as NODE_BINDINGS};
pub use templates::{Sealed, SystemId, SystemState, Template, TemplateSystem};

use crate::StateDir;
use crate::id::{ComputerId, IdParseError, SpaceId};
use crate::sessions::{SessionDatabase, SessionError, from_i64};
use crate::spaces::{self, ItemKind, SpaceError, SpaceTree};

pub(crate) const BOOT_PURPOSE: &str = r#"
ALTER TABLE computer_lifecycles ADD COLUMN boot_purpose TEXT NOT NULL DEFAULT 'unconfirmed'
    CHECK (boot_purpose IN ('unconfirmed', 'normal', 'maintenance'));
ALTER TABLE computer_lifecycles ADD COLUMN mirror_policy TEXT;
"#;

pub(crate) const LIFECYCLES: &str = r#"
CREATE TABLE computer_templates (
    template_id     TEXT PRIMARY KEY REFERENCES computers (computer_id),
    name            TEXT NOT NULL UNIQUE,
    current_version INTEGER,
    last_version    INTEGER NOT NULL,
    revision        INTEGER NOT NULL,
    created_ms      INTEGER NOT NULL
) STRICT;
CREATE TABLE computer_template_systems (
    system_id    INTEGER PRIMARY KEY AUTOINCREMENT,
    template_id  TEXT NOT NULL REFERENCES computer_templates (template_id),
    version      INTEGER CHECK (version > 0),
    state        TEXT NOT NULL
        CHECK (state IN ('candidate', 'tested', 'published', 'stale', 'retired')),
    artifact     TEXT NOT NULL,
    parent_id    INTEGER REFERENCES computer_template_systems (system_id),
    size_bytes   INTEGER NOT NULL,
    notes        TEXT NOT NULL,
    sealed_ms    INTEGER NOT NULL,
    published_ms INTEGER,
    UNIQUE (template_id, version),
    CHECK (state <> 'published' OR version IS NOT NULL)
) STRICT;
CREATE INDEX computer_template_systems_parent ON computer_template_systems (parent_id)
    WHERE parent_id IS NOT NULL;
CREATE TABLE computer_firewall_profiles (
    profile_id INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL UNIQUE,
    policy     TEXT NOT NULL,
    revision   INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE computer_lifecycles (
    computer_id           TEXT PRIMARY KEY REFERENCES computers (computer_id) ON DELETE CASCADE,
    kind                  TEXT NOT NULL
        CHECK (kind IN ('independent', 'draft', 'linked', 'disposable')),
    template_id           TEXT REFERENCES computer_templates (template_id),
    pinned_version        INTEGER,
    system_id             INTEGER REFERENCES computer_template_systems (system_id),
    boot                  INTEGER NOT NULL DEFAULT 0,
    revision              INTEGER NOT NULL DEFAULT 0,
    intent                TEXT
        CHECK (intent IN ('create', 'start', 'stop', 'capture', 'clone', 'export', 'discard')),
    intent_owner          TEXT,
    intent_plan           TEXT,
    intent_ms             INTEGER,
    launched_by           TEXT,
    job                   TEXT,
    deadline_ms           INTEGER,
    firewall_profile      INTEGER REFERENCES computer_firewall_profiles (profile_id),
    firewall_policy       TEXT,
    firewall_revision     INTEGER NOT NULL DEFAULT 0,
    firewall_applied      INTEGER NOT NULL DEFAULT 0,
    firewall_applied_boot INTEGER,
    FOREIGN KEY (template_id, pinned_version)
        REFERENCES computer_template_systems (template_id, version),
    CHECK ((kind IN ('draft', 'linked')) = (template_id IS NOT NULL)),
    CHECK (kind = 'linked' OR pinned_version IS NULL),
    CHECK ((intent IS NULL) = (intent_owner IS NULL) AND (intent IS NULL) = (intent_ms IS NULL)),
    CHECK (firewall_profile IS NULL OR firewall_policy IS NULL)
) STRICT;
CREATE INDEX computer_lifecycles_template ON computer_lifecycles (template_id)
    WHERE template_id IS NOT NULL;
CREATE INDEX computer_lifecycles_system ON computer_lifecycles (system_id)
    WHERE system_id IS NOT NULL;
CREATE INDEX computer_lifecycles_profile ON computer_lifecycles (firewall_profile)
    WHERE firewall_profile IS NOT NULL;
INSERT INTO computer_lifecycles (computer_id, kind) SELECT computer_id, 'independent' FROM computers;
"#;

/// Schema 92: where each firewall profile comes from. A hub's copy names the hub, the tenure it
/// managed this machine in, and the hub's id of the profile; a detached one keeps the hub's id.
pub(crate) const HUB_FIREWALL_PROFILES: &str = r#"
ALTER TABLE computer_firewall_profiles ADD COLUMN source TEXT NOT NULL DEFAULT 'local'
    CHECK (source IN ('local', 'hub', 'detached'));
ALTER TABLE computer_firewall_profiles ADD COLUMN hub TEXT;
ALTER TABLE computer_firewall_profiles ADD COLUMN tenure TEXT;
ALTER TABLE computer_firewall_profiles ADD COLUMN hub_profile_id TEXT;
ALTER TABLE computer_firewall_profiles ADD COLUMN digest TEXT;
CREATE UNIQUE INDEX computer_firewall_profiles_hub
    ON computer_firewall_profiles (hub, hub_profile_id) WHERE hub_profile_id IS NOT NULL;
"#;

/// Schema 90.
pub(crate) const TABLES: &str = r#"
CREATE TABLE computers (
    computer_id  TEXT PRIMARY KEY,
    name         TEXT NOT NULL UNIQUE,
    backend      TEXT NOT NULL,
    image_ref    TEXT NOT NULL,
    image_digest TEXT,
    project      TEXT,
    created_by   TEXT NOT NULL,
    created_ms   INTEGER NOT NULL,
    used_ms      INTEGER NOT NULL,
    desktop_port INTEGER CHECK (desktop_port BETWEEN 1 AND 65535),
    settings     TEXT NOT NULL
) STRICT;
"#;

const COLUMNS: &str = "computer_id, name, backend, image_ref, image_digest, project, created_by, \
     created_ms, used_ms, desktop_port, settings";
const SPACE_ACTOR: &str = "computers";
const COMPUTER_ID_FIELD: &str = "computers.computer_id";
const DESKTOP_PORT_FIELD: &str = "computers.desktop_port";
const CREATED_MS_FIELD: &str = "computers.created_ms";
const USED_MS_FIELD: &str = "computers.used_ms";

#[derive(Debug, thiserror::Error)]
pub enum ComputerStoreError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("a computer named `{0}` already exists")]
    NameTaken(String),
    #[error("no computer is named `{0}`")]
    Unknown(String),
    #[error(transparent)]
    Space(Box<SpaceError>),
}

impl From<rusqlite::Error> for ComputerStoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Session(error.into())
    }
}

impl From<SpaceError> for ComputerStoreError {
    fn from(error: SpaceError) -> Self {
        Self::Space(Box::new(error))
    }
}

/// One computer as Caudra records it. `settings` is the JSON the computer crate owns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerRecord {
    pub id: ComputerId,
    pub name: String,
    pub backend: String,
    pub image_ref: String,
    pub image_digest: Option<String>,
    pub project: Option<String>,
    /// `user`, or the id of the session that created it.
    pub created_by: String,
    pub created_ms: u64,
    pub used_ms: u64,
    pub desktop_port: Option<u16>,
    pub settings: String,
}

/// Synchronous operations; callers must keep database work off async executors.
pub struct ComputerStore {
    database: SessionDatabase,
}

impl ComputerStore {
    pub fn state_dir(&self) -> &StateDir {
        self.database.state_dir()
    }

    pub fn open(state: &StateDir) -> Result<Self, ComputerStoreError> {
        Ok(Self {
            database: SessionDatabase::open_state(state)?,
        })
    }

    /// Reads the records without making or migrating a database.
    pub fn open_read_only(state: &StateDir) -> Result<Self, ComputerStoreError> {
        Ok(Self {
            database: SessionDatabase::open_read_only(state)?,
        })
    }

    /// Records a computer that belongs to `space`.
    pub fn insert(
        &mut self,
        record: &ComputerRecord,
        space: SpaceId,
    ) -> Result<(), ComputerStoreError> {
        let transaction = self.immediate()?;
        insert_record(&transaction, record, space)?;
        lifecycle::insert_independent(&transaction, record.id)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn get(&self, name: &str) -> Result<Option<ComputerRecord>, ComputerStoreError> {
        record_named(self.database.connection(), name)
    }

    /// Every computer, oldest first.
    pub fn list(&self) -> Result<Vec<ComputerRecord>, ComputerStoreError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {COLUMNS} FROM computers ORDER BY created_ms, computer_id"
        ))?;
        let mut rows = statement.query([])?;
        let mut records = Vec::new();
        while let Some(row) = rows.next()? {
            records.push(record_row(row)?);
        }
        Ok(records)
    }

    /// Marks the computer used now, which the idle stop reads.
    pub fn touch(&mut self, name: &str, now_ms: u64) -> Result<(), ComputerStoreError> {
        self.update(
            name,
            "UPDATE computers SET used_ms = max(used_ms, ?2) WHERE name = ?1",
            i64::try_from(now_ms).unwrap_or(i64::MAX),
        )
    }

    /// The host loopback port the desktop is published on while the computer runs.
    pub fn set_desktop_port(
        &mut self,
        name: &str,
        port: Option<u16>,
    ) -> Result<(), ComputerStoreError> {
        self.update(
            name,
            "UPDATE computers SET desktop_port = ?2 WHERE name = ?1",
            port,
        )
    }

    pub fn set_image_digest(&mut self, name: &str, digest: &str) -> Result<(), ComputerStoreError> {
        self.update(
            name,
            "UPDATE computers SET image_digest = ?2 WHERE name = ?1",
            digest,
        )
    }

    pub fn set_settings(&mut self, name: &str, settings: &str) -> Result<(), ComputerStoreError> {
        self.update(
            name,
            "UPDATE computers SET settings = ?2 WHERE name = ?1",
            settings,
        )
    }

    /// Replaces the settings of computer `name` with `settings` while its record is still
    /// `computer`'s and holds `read`, and says whether it did, so a change another process made
    /// since `read` is never overwritten.
    pub fn set_settings_if(
        &mut self,
        name: &str,
        computer: ComputerId,
        read: &str,
        settings: &str,
    ) -> Result<bool, ComputerStoreError> {
        let changed = self.database.connection().execute(
            "UPDATE computers SET settings = ?4 WHERE name = ?1 AND computer_id = ?2 AND settings = ?3",
            params![name, computer.to_string(), read, settings],
        )?;
        Ok(changed > 0)
    }

    /// Deletes the record of computer `name` while it is still `computer`'s, and says whether
    /// it did.
    pub fn remove_if(
        &mut self,
        name: &str,
        computer: ComputerId,
    ) -> Result<bool, ComputerStoreError> {
        Ok(self.delete(name, Some(computer))?.is_some())
    }

    pub fn remove(&mut self, name: &str) -> Result<(), ComputerStoreError> {
        self.delete(name, None)?
            .map(drop)
            .ok_or_else(|| ComputerStoreError::Unknown(name.to_owned()))
    }

    /// Deletes the record of computer `name`, only while it is `expected`'s when that names one,
    /// along with its home and shares, and returns whose record it was.
    fn delete(
        &mut self,
        name: &str,
        expected: Option<ComputerId>,
    ) -> Result<Option<String>, ComputerStoreError> {
        let transaction = self.immediate()?;
        let deleted: Option<String> = transaction
            .prepare_cached(
                "DELETE FROM computers WHERE name = ?1 AND computer_id = coalesce(?2, computer_id) \
                 RETURNING computer_id",
            )?
            .query_row(
                params![name, expected.map(|computer| computer.to_string())],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(computer) = &deleted {
            spaces::forget(&transaction, ItemKind::Computer, computer, SPACE_ACTOR)?;
        }
        transaction.commit()?;
        Ok(deleted)
    }

    pub fn space(&self, computer: ComputerId) -> Result<SpaceId, ComputerStoreError> {
        let spaces = self.spaces()?;
        Ok(spaces.home(ItemKind::Computer, &computer.to_string()))
    }

    pub fn spaces(&self) -> Result<SpaceTree, ComputerStoreError> {
        Ok(spaces::tree(self.database.connection())?)
    }

    fn update(
        &mut self,
        name: &str,
        sql: &str,
        value: impl rusqlite::ToSql,
    ) -> Result<(), ComputerStoreError> {
        let changed = self
            .database
            .connection()
            .execute(sql, params![name, value])?;
        if changed == 0 {
            return Err(ComputerStoreError::Unknown(name.to_owned()));
        }
        Ok(())
    }

    fn immediate(&mut self) -> Result<Transaction<'_>, ComputerStoreError> {
        Ok(self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

/// Records a computer that belongs to `space`, or to the one that took over what a deleted `space`
/// held.
fn insert_record(
    transaction: &Transaction<'_>,
    record: &ComputerRecord,
    space: SpaceId,
) -> Result<(), ComputerStoreError> {
    if record_named(transaction, &record.name)?.is_some() {
        return Err(ComputerStoreError::NameTaken(record.name.clone()));
    }
    transaction.execute(
        &format!("INSERT INTO computers ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"),
        params![
            record.id.to_string(),
            record.name,
            record.backend,
            record.image_ref,
            record.image_digest,
            record.project,
            record.created_by,
            i64::try_from(record.created_ms).unwrap_or(i64::MAX),
            i64::try_from(record.used_ms).unwrap_or(i64::MAX),
            record.desktop_port,
            record.settings,
        ],
    )?;
    let home = spaces::resolve(transaction, space)?.unwrap_or(space);
    Ok(spaces::place(
        transaction,
        ItemKind::Computer,
        &record.id.to_string(),
        home,
        SPACE_ACTOR,
    )?)
}

fn parse_computer_id(text: &str, field: &'static str) -> Result<ComputerId, SessionError> {
    text.parse()
        .map_err(|error: IdParseError| SessionError::CorruptDatabaseValue {
            field,
            reason: error.to_string(),
        })
}

fn record_named(
    connection: &Connection,
    name: &str,
) -> Result<Option<ComputerRecord>, ComputerStoreError> {
    connection
        .prepare_cached(&format!("SELECT {COLUMNS} FROM computers WHERE name = ?1"))?
        .query_row([name], |row| Ok(record_row(row)))
        .optional()?
        .transpose()
}

fn record_row(row: &Row<'_>) -> Result<ComputerRecord, ComputerStoreError> {
    let id: String = row.get(0)?;
    let desktop_port: Option<i64> = row.get(9)?;
    Ok(ComputerRecord {
        id: parse_computer_id(&id, COMPUTER_ID_FIELD)?,
        name: row.get(1)?,
        backend: row.get(2)?,
        image_ref: row.get(3)?,
        image_digest: row.get(4)?,
        project: row.get(5)?,
        created_by: row.get(6)?,
        created_ms: from_i64(row.get(7)?, CREATED_MS_FIELD)?,
        used_ms: from_i64(row.get(8)?, USED_MS_FIELD)?,
        desktop_port: desktop_port
            .map(|port| {
                u16::try_from(port).map_err(|_| SessionError::CorruptDatabaseValue {
                    field: DESKTOP_PORT_FIELD,
                    reason: port.to_string(),
                })
            })
            .transpose()?,
        settings: row.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        Claim, ComputerKind, ComputerRecord, ComputerStore, ComputerStoreError, Lease, Origin,
    };
    use crate::StateDir;
    use crate::id::{ComputerId, SpaceId};
    use crate::spaces::{Access, GENERAL, ItemKind, SpaceError};

    const NAME: &str = "web-test";
    const OWNER: &str = "serve:1";
    const IMAGE: &str = "ghcr.io/caudra/computer-desktop-ubuntu:latest";
    const SETTINGS: &str = r#"{"cpus":2}"#;
    const NEW_SETTINGS: &str = r#"{"cpus":4}"#;
    const NEWER_SETTINGS: &str = r#"{"cpus":8}"#;
    const CREATED: u64 = 1_000;
    const LATER: u64 = 5_000;
    const DESKTOP_PORT: u16 = 40_123;

    pub(super) fn fixture() -> (TempDir, ComputerStore) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let store = ComputerStore::open(&state).unwrap();
        (temp, store)
    }

    pub(super) fn record(name: &str) -> ComputerRecord {
        ComputerRecord {
            id: ComputerId::generate(),
            name: name.to_owned(),
            backend: "fake".to_owned(),
            image_ref: IMAGE.to_owned(),
            image_digest: None,
            project: None,
            created_by: "user".to_owned(),
            created_ms: CREATED,
            used_ms: CREATED,
            desktop_port: None,
            settings: SETTINGS.to_owned(),
        }
    }

    pub(super) fn claim() -> Claim {
        Claim {
            owner: OWNER.to_owned(),
            plan: None,
            now_ms: CREATED,
        }
    }

    /// Records the computer `name` of General, whose creation the lease holds.
    pub(super) fn inserted(store: &mut ComputerStore, name: &str, origin: &Origin) -> Lease {
        store
            .insert_as(&record(name), origin, GENERAL, &claim())
            .unwrap()
    }

    #[test]
    fn a_computer_recorded_without_an_origin_is_independent_and_idle() {
        let (_temp, mut store) = fixture();
        let recorded = record(NAME);
        store.insert(&recorded, GENERAL).unwrap();

        let lifecycle = store.lifecycle(recorded.id).unwrap().unwrap();

        assert_eq!(lifecycle.kind, ComputerKind::Independent);
        assert_eq!((lifecycle.boot, lifecycle.revision), (0, 0));
        assert_eq!(lifecycle.pending, None);
        store.remove(NAME).unwrap();
        assert_eq!(store.lifecycle(recorded.id).unwrap(), None);
    }

    #[test]
    fn a_computer_round_trips_and_its_name_stays_unique() {
        let (_temp, mut store) = fixture();
        let first = record(NAME);
        store.insert(&first, GENERAL).unwrap();
        assert_eq!(store.get(NAME).unwrap(), Some(first));
        assert!(matches!(
            store.insert(&record(NAME), GENERAL),
            Err(ComputerStoreError::NameTaken(name)) if name == NAME
        ));
    }

    #[test]
    fn touching_never_moves_last_use_back_and_ports_digests_and_settings_are_kept() {
        let (_temp, mut store) = fixture();
        store.insert(&record(NAME), GENERAL).unwrap();
        store.touch(NAME, LATER).unwrap();
        store.touch(NAME, CREATED).unwrap();
        store.set_desktop_port(NAME, Some(DESKTOP_PORT)).unwrap();
        store.set_image_digest(NAME, "sha256:abc").unwrap();
        store.set_settings(NAME, NEW_SETTINGS).unwrap();
        let stored = store.get(NAME).unwrap().unwrap();
        assert_eq!(stored.used_ms, LATER);
        assert_eq!(stored.desktop_port, Some(DESKTOP_PORT));
        assert_eq!(stored.image_digest.as_deref(), Some("sha256:abc"));
        assert_eq!(stored.settings, NEW_SETTINGS);
    }

    #[test]
    fn listing_is_oldest_first_and_removal_forgets_the_computer() {
        let (_temp, mut store) = fixture();
        let mut newer = record("newer");
        newer.created_ms = LATER;
        store.insert(&newer, GENERAL).unwrap();
        store.insert(&record(NAME), GENERAL).unwrap();
        let names: Vec<String> = store.list().unwrap().into_iter().map(|r| r.name).collect();
        assert_eq!(names, [NAME, "newer"]);
        store.remove(NAME).unwrap();
        assert!(matches!(
            store.remove(NAME),
            Err(ComputerStoreError::Unknown(name)) if name == NAME
        ));
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test_case(true, SETTINGS, true; "unchanged_since_read")]
    #[test_case(true, NEW_SETTINGS, false; "changed_since_read")]
    #[test_case(false, SETTINGS, false; "of_another_computer")]
    fn settings_are_replaced_only_as_read(same_computer: bool, read: &str, replaced: bool) {
        let (_temp, mut store) = fixture();
        let recorded = record(NAME);
        store.insert(&recorded, GENERAL).unwrap();
        let computer = match same_computer {
            true => recorded.id,
            false => ComputerId::generate(),
        };

        let done = store
            .set_settings_if(NAME, computer, read, NEWER_SETTINGS)
            .unwrap();

        assert_eq!(done, replaced);
        let expected = if replaced { NEWER_SETTINGS } else { SETTINGS };
        assert_eq!(store.get(NAME).unwrap().unwrap().settings, expected);
    }

    #[test]
    fn a_record_is_removed_only_for_its_own_computer() {
        let (_temp, mut store) = fixture();
        let recorded = record(NAME);
        store.insert(&recorded, GENERAL).unwrap();

        assert!(!store.remove_if(NAME, ComputerId::generate()).unwrap());
        assert!(store.get(NAME).unwrap().is_some());
        assert!(store.remove_if(NAME, recorded.id).unwrap());
        assert!(store.get(NAME).unwrap().is_none());
    }

    #[test]
    fn computer_home_is_atomic() {
        let (_temp, mut store) = fixture();
        let recorded = record(NAME);
        let release = store.database.spaces().made("Release");

        assert!(matches!(
            store.insert(&recorded, SpaceId::generate()),
            Err(ComputerStoreError::Space(error)) if matches!(*error, SpaceError::NotFound(_))
        ));
        assert_eq!(store.get(NAME).unwrap(), None);
        store.insert(&recorded, release).unwrap();
        assert_eq!(store.space(recorded.id).unwrap(), release);
    }

    #[test]
    fn a_computer_of_a_deleted_space_belongs_to_the_one_that_took_over() {
        let (_temp, mut store) = fixture();
        let recorded = record(NAME);
        let [release, client] =
            ["Release", "Client"].map(|name| store.database.spaces().made(name));
        let spaces = store.database.spaces();
        spaces.delete(release, client, OWNER).unwrap();

        store.insert(&recorded, release).unwrap();

        assert_eq!(store.space(recorded.id).unwrap(), client);
    }

    #[test]
    fn stale_remove_preserves_home() {
        let (_temp, mut store) = fixture();
        let recorded = record(NAME);
        let [release, client] =
            ["Release", "Client"].map(|name| store.database.spaces().made(name));
        let id = recorded.id.to_string();
        store.insert(&recorded, release).unwrap();
        store
            .database
            .spaces()
            .share(ItemKind::Computer, &id, client, Some(Access::Use), OWNER)
            .unwrap();
        let access = |store: &ComputerStore| {
            let tree = store.database.spaces().tree().unwrap();
            [release, client].map(|space| tree.access(space, ItemKind::Computer, &id))
        };

        assert!(!store.remove_if(NAME, ComputerId::generate()).unwrap());
        assert_eq!(access(&store), [Some(Access::Home), Some(Access::Use)]);
        assert!(store.remove_if(NAME, recorded.id).unwrap());
        assert_eq!(access(&store), [None, None]);
        assert_eq!(store.space(recorded.id).unwrap(), GENERAL);
    }
}
