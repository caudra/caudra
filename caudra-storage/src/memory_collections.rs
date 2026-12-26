//! Global memory collections: notes every project a rule maps to can see,
//! kept beside the projects' own under the persistent state root.
//!
//! A collection's directory and journal scope derive from its name, so the
//! name is one path segment that can never reach a project's directory.
//!
//! Every journal scope is a collection with a row of metadata: a project's
//! own memory on this machine is `local` and never syncs, and a named
//! collection under [`GLOBAL_DIR`] is `shared`, which a hub may sync. The
//! row says what belongs in the collection and which projects see it.
//! Every change to a row names the revision it read, so two editors never
//! overwrite each other unseen.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::OnceLock;
use std::{fmt, io};

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::SpaceId;
use crate::memory_groups::RunLedger;
use crate::memory_journal::{LIVE, MemoryJournal, MemoryJournalError, purge_scope};
use crate::project_identity::Target;
use crate::project_registry::ProjectRegistryError;
use crate::sessions::{SessionError, from_i64, from_i64_usize};
use crate::spaces::{self, ItemKind, SpaceError};

pub const GLOBAL_DIR: &str = "global";
/// The collection a project sees when no rule maps it to another.
pub const DEFAULT_COLLECTION: &str = "default";
/// What the memory tool and the catalog call a project's own collection, so
/// no shared collection may take the name.
pub const LOCAL_COLLECTION: &str = "local";
pub const MAX_COLLECTION_BYTES: usize = 64;
pub(crate) const SCOPE_SEPARATOR: char = '/';
pub const DEFAULT_DESCRIPTION: &str = "Your own preferences and habits that hold in every project";
/// What a project's own memory holds when nobody described it otherwise.
pub const LOCAL_DESCRIPTION: &str =
    "Facts that hold only on this machine: paths, local tooling, in-flight progress";
pub const MAX_SHARED_COLLECTIONS: usize = 32;
pub const MAX_DESCRIPTION_BYTES: usize = 1024;
/// Most bytes of what belongs in a collection, and of what stays out.
pub const MAX_RULE_BYTES: usize = 2 * 1024;
pub const MAX_TARGETS: usize = 64;
const DESCRIPTION_FIELD: &str = "description";
const BELONGS_FIELD: &str = "belongs";
const EXCLUDES_FIELD: &str = "excludes";
const KIND_FIELD: &str = "memory collection kind";
const CREATED_BY_FIELD: &str = "memory collection creator";
const TARGETS_FIELD: &str = "memory collection targets";
const REVISION_FIELD: &str = "memory collection revision";
const COUNT_FIELD: &str = "shared memory collection count";
const ENSURE_OPERATION: &str = "memory collection ensure";
const CREATE_OPERATION: &str = "memory collection create";
const UPDATE_OPERATION: &str = "memory collection update";
const DELETE_OPERATION: &str = "memory collection delete";
const USE_OPERATION: &str = "memory collection use";
/// Who the history of a space names when a collection was made or deleted.
const SPACE_ACTOR: &str = "memory";
const META_COLUMNS: &str = "scope, kind, description, belongs, excludes, sensitive, everywhere, \
     targets, created_by, origin_node, created_ms, updated_ms, operator_edited_ms, revision, \
     used_here";
/// Shared rows, the fallback collection (`?1`) first, then by name.
const SHARED_ORDER: &str = "ORDER BY scope <> ?1, scope";
const INSERT_SHARED: &str = "INSERT INTO memory_collections \
     (scope, kind, description, everywhere, created_by, origin_node, created_ms, updated_ms) \
     VALUES (?1, 'shared', ?2, ?3, ?4, ?5, ?6, ?6) ON CONFLICT(scope) DO NOTHING";

/// Schema 77: each collection's metadata, where each moved note came from,
/// and the collections a node asked a hub to create. `from_seq` is the
/// delete that ended the note's life in `from_scope`, `to_seq` the entry
/// that began it in `to_scope`. A create names its hub once a hub's channel
/// sends it, and its refusal once the hub refused it. A hub's membership
/// alone shares a collection now, so the offers a node recorded go.
pub(crate) const TABLES: &str = r#"
CREATE TABLE memory_collections (
    scope              TEXT PRIMARY KEY,
    kind               TEXT NOT NULL CHECK(kind IN ('local', 'shared')),
    description        TEXT NOT NULL DEFAULT '',
    belongs            TEXT NOT NULL DEFAULT '',
    excludes           TEXT NOT NULL DEFAULT '',
    sensitive          INTEGER NOT NULL DEFAULT 0 CHECK(sensitive IN (0, 1)),
    everywhere         INTEGER NOT NULL DEFAULT 0 CHECK(everywhere IN (0, 1)),
    targets            TEXT NOT NULL DEFAULT '[]'
        CHECK(json_valid(targets) AND json_type(targets) = 'array'),
    created_by         TEXT NOT NULL
        CHECK(created_by IN ('learner', 'dreamer', 'operator', 'agent', 'system')),
    origin_node        TEXT,
    created_ms         INTEGER NOT NULL,
    updated_ms         INTEGER NOT NULL,
    operator_edited_ms INTEGER,
    revision           INTEGER NOT NULL DEFAULT 1 CHECK(revision >= 1),
    deleting           INTEGER NOT NULL DEFAULT 0 CHECK(deleting IN (0, 1)),
    CHECK(kind = 'shared' OR (everywhere = 0 AND targets = '[]' AND sensitive = 0)),
    CHECK(everywhere = 0 OR targets = '[]')
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_transfers (
    from_scope TEXT NOT NULL,
    to_scope   TEXT NOT NULL,
    name       TEXT NOT NULL,
    from_seq   INTEGER NOT NULL CHECK(from_seq >= 0),
    to_seq     INTEGER NOT NULL CHECK(to_seq >= 0),
    moved_ms   INTEGER NOT NULL,
    cutoff     INTEGER,
    PRIMARY KEY(to_scope, to_seq)
) STRICT, WITHOUT ROWID;
CREATE INDEX memory_transfers_to ON memory_transfers(to_scope, name);
CREATE INDEX memory_transfers_from ON memory_transfers(from_scope, name);
CREATE TABLE memory_sync_creates (
    collection   TEXT PRIMARY KEY,
    hub          TEXT,
    requested_ms INTEGER NOT NULL,
    acknowledged INTEGER,
    refused      TEXT CHECK(refused IN ('name_taken', 'cap_reached', 'invalid', 'unknown_project'))
) STRICT, WITHOUT ROWID;
DROP TABLE memory_sync_offers;
ALTER TABLE memory_sync_accepted ADD COLUMN epoch INTEGER;
CREATE TABLE memory_sync_detached (
    id INTEGER PRIMARY KEY, hub TEXT NOT NULL, epoch INTEGER NOT NULL,
    collection TEXT NOT NULL, name TEXT NOT NULL, base INTEGER NOT NULL
) STRICT;
CREATE TABLE memory_sync_former (
    collection TEXT NOT NULL, node TEXT NOT NULL, epoch INTEGER NOT NULL,
    PRIMARY KEY(collection, node, epoch)
) STRICT, WITHOUT ROWID;
CREATE TABLE memory_sync_history (
    collection TEXT NOT NULL, name TEXT NOT NULL, version INTEGER NOT NULL, seq INTEGER NOT NULL,
    PRIMARY KEY(collection, name, version)
) STRICT, WITHOUT ROWID;
"#;

/// Schema 79: preserve incarnation identity across deletion and name reuse.
pub(crate) const GENERATIONS: &str = "
CREATE TABLE memory_collection_generations (id INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL UNIQUE) STRICT;
INSERT INTO memory_collection_generations(scope) SELECT scope FROM memory_collections ORDER BY scope;
CREATE TRIGGER memory_collection_born AFTER INSERT ON memory_collections BEGIN
  INSERT INTO memory_collection_generations(scope) VALUES(NEW.scope);
END;
CREATE TRIGGER memory_collection_gone AFTER DELETE ON memory_collections BEGIN
  DELETE FROM memory_collection_generations WHERE scope = OLD.scope;
END;
";

/// Schema 81: whether this machine's own sessions use a shared collection.
/// Only this machine reads it, so no hub or node ever hears of it.
pub(crate) const USED_HERE: &str = "
ALTER TABLE memory_collections ADD COLUMN used_here INTEGER NOT NULL DEFAULT 1 CHECK(used_here IN (0, 1));
";

/// Runs after each change to a shared collection's row in this process.
static CHANGED: OnceLock<fn()> = OnceLock::new();

text_enum! {
    CollectionKind as "memory collection kind" {
        Local = "local",
        Shared = "shared",
    }
}

text_enum! {
    CreatedBy as "memory collection creator" {
        Learner = "learner",
        Dreamer = "dreamer",
        Operator = "operator",
        Agent = "agent",
        System = "system",
    }
}

text_enum! {
    CreateRefusal as "memory collection create refusal" {
        NameTaken = "name_taken",
        CapReached = "cap_reached",
        Invalid = "invalid",
        UnknownProject = "unknown_project",
    }
}

/// Has `hook` run after each change to a shared collection's row made in
/// this process, as a hub's sync needs to tell its nodes. Only the first
/// hook set runs.
pub fn on_change(hook: fn()) {
    let _ = CHANGED.set(hook);
}

fn changed() {
    if let Some(hook) = CHANGED.get() {
        hook();
    }
}

/// A collection's row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionMeta {
    /// The journal scope the collection's notes live in.
    pub scope: String,
    pub kind: CollectionKind,
    pub description: String,
    /// What belongs in the collection.
    pub belongs: String,
    /// What stays out of it.
    pub excludes: String,
    /// Only the operator may say otherwise once set.
    pub sensitive: bool,
    /// Seen by every project, rather than by its targets alone.
    pub everywhere: bool,
    pub targets: Vec<Target>,
    pub created_by: CreatedBy,
    /// The node the collection came from; `None` for this machine.
    pub origin_node: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// When an operator last changed the row, which marks it as theirs.
    pub operator_edited_ms: Option<i64>,
    pub revision: u64,
    /// This machine's own sessions see it. Never travels: a hub may keep a
    /// collection only for the nodes it syncs it to.
    pub used_here: bool,
}

/// What a row says that its owner may change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollectionDraft {
    pub description: String,
    pub belongs: String,
    pub excludes: String,
    pub sensitive: bool,
    pub everywhere: bool,
    pub targets: Vec<Target>,
}

/// A change to a row: each field given replaces the row's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollectionPatch {
    pub description: Option<String>,
    pub belongs: Option<String>,
    pub excludes: Option<String>,
    pub sensitive: Option<bool>,
    pub everywhere: Option<bool>,
    pub targets: Option<Vec<Target>>,
}

#[derive(Debug, Error)]
pub enum CollectionStoreError {
    #[error(transparent)]
    Project(#[from] ProjectRegistryError),
    #[error(transparent)]
    Journal(#[from] MemoryJournalError),
    #[error(transparent)]
    Space(#[from] SpaceError),
    #[error("memory collection storage operation failed: {0}")]
    Session(#[from] SessionError),
    #[error("memory collection database operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("memory collection `{0}` already exists")]
    NameTaken(String),
    #[error("at most {MAX_SHARED_COLLECTIONS} shared memory collections may exist")]
    CapReached,
    #[error("memory collection `{0}` does not exist")]
    NotFound(String),
    #[error("memory collection changed since it was read and is now at revision {current}")]
    Stale { current: u64 },
    #[error("`{0}` is not a project's own memory scope")]
    NotLocal(String),
    #[error("a project's own memory is never sensitive, shown everywhere or given targets")]
    LocalShared,
    #[error("a memory collection shown everywhere takes no targets")]
    EverywhereWithTargets,
    #[error("memory collection {field} is {bytes} bytes, maximum is {maximum}")]
    TooLong {
        field: &'static str,
        bytes: usize,
        maximum: usize,
    },
    #[error("memory collection names {0} targets, maximum is {MAX_TARGETS}")]
    TooManyTargets(usize),
    #[error("only the operator may mark a sensitive memory collection as not sensitive")]
    SensitiveNeedsOperator,
    #[error("a project's own memory collection is never deleted")]
    LocalKind,
    #[error("memory collection `{0}` still holds notes")]
    HoldsNotes(String),
    #[error("memory collection `{0}` is shared with other machines")]
    SharedWithNodes(String),
    #[error("memory collection `{0}` is mirrored from a hub, which alone changes it")]
    Mirrored(String),
    #[error("a project's own memory is always used on its machine")]
    LocalAlwaysUsed,
    #[error("invalid {field}: {value}")]
    Invalid { field: &'static str, value: String },
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CollectionError {
    #[error("collection name is empty")]
    Empty,
    #[error("collection name `{0}` is longer than {MAX_COLLECTION_BYTES} bytes")]
    TooLong(String),
    #[error("collection name `{0}` may hold only lowercase ASCII letters, digits and `-`")]
    Invalid(String),
    #[error("collection name `{LOCAL_COLLECTION}` names each project's own memory")]
    Reserved,
}

/// One collection's name: lowercase ASCII letters, digits and `-`, so never
/// hidden, never `..`, and never more than one path segment.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct Collection(String);

impl Collection {
    pub fn new(name: &str) -> Result<Self, CollectionError> {
        if name.is_empty() {
            return Err(CollectionError::Empty);
        }
        if name.len() > MAX_COLLECTION_BYTES {
            return Err(CollectionError::TooLong(name.to_owned()));
        }
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(CollectionError::Invalid(name.to_owned()));
        }
        if name == LOCAL_COLLECTION {
            return Err(CollectionError::Reserved);
        }
        Ok(Self(name.to_owned()))
    }

    pub fn fallback() -> Self {
        Self(DEFAULT_COLLECTION.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Where the collection lives relative to the persistent state root.
    pub fn subdir(&self) -> PathBuf {
        Path::new(GLOBAL_DIR).join(&self.0)
    }

    /// The memory journal's scope for the collection.
    pub fn scope(&self) -> String {
        format!("{GLOBAL_DIR}{SCOPE_SEPARATOR}{}", self.0)
    }

    /// The collection a journal scope names, or `None` for a project's.
    pub fn from_scope(scope: &str) -> Option<Self> {
        let name = scope
            .strip_prefix(GLOBAL_DIR)?
            .strip_prefix(SCOPE_SEPARATOR)?;
        Self::new(name).ok()
    }
}

impl FromStr for Collection {
    type Err = CollectionError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::new(name)
    }
}

impl fmt::Display for Collection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl CollectionMeta {
    pub fn draft(&self) -> CollectionDraft {
        CollectionDraft {
            description: self.description.clone(),
            belongs: self.belongs.clone(),
            excludes: self.excludes.clone(),
            sensitive: self.sensitive,
            everywhere: self.everywhere,
            targets: self.targets.clone(),
        }
    }

    /// The row as callers see it: a project's own memory nobody described
    /// reads as [`LOCAL_DESCRIPTION`].
    fn presented(mut self) -> Self {
        if self.kind == CollectionKind::Local && self.description.is_empty() {
            self.description = LOCAL_DESCRIPTION.to_owned();
        }
        self
    }
}

impl CollectionPatch {
    pub fn apply(&self, draft: &mut CollectionDraft) {
        let replace = |field: &mut String, value: &Option<String>| {
            if let Some(value) = value {
                field.clone_from(value);
            }
        };
        replace(&mut draft.description, &self.description);
        replace(&mut draft.belongs, &self.belongs);
        replace(&mut draft.excludes, &self.excludes);
        draft.sensitive = self.sensitive.unwrap_or(draft.sensitive);
        draft.everywhere = self.everywhere.unwrap_or(draft.everywhere);
        if let Some(targets) = &self.targets {
            draft.targets.clone_from(targets);
        }
    }
}

/// The collection rows, read and changed through the journal's database.
pub struct CollectionStore<'a> {
    journal: &'a MemoryJournal,
}

impl MemoryJournal {
    pub fn collections(&self) -> CollectionStore<'_> {
        CollectionStore { journal: self }
    }
}

impl CollectionStore<'_> {
    pub fn get(&self, scope: &str) -> Result<Option<CollectionMeta>, CollectionStoreError> {
        Ok(read_row(self.journal.connection(), scope)?.map(CollectionMeta::presented))
    }

    /// Every row, by scope.
    pub fn list(&self) -> Result<Vec<CollectionMeta>, CollectionStoreError> {
        self.rows(
            &format!("SELECT {META_COLUMNS} FROM memory_collections ORDER BY scope"),
            [],
        )
    }

    /// At most `limit` catalog rows, in indexed scope order.
    pub fn first_rows(&self, limit: u32) -> Result<Vec<CollectionMeta>, CollectionStoreError> {
        self.rows(
            &format!("SELECT {META_COLUMNS} FROM memory_collections ORDER BY scope LIMIT ?1"),
            [limit],
        )
    }

    /// Every shared collection, the fallback first, then by name.
    pub fn list_shared(&self) -> Result<Vec<CollectionMeta>, CollectionStoreError> {
        self.rows(
            &format!(
                "SELECT {META_COLUMNS} FROM memory_collections WHERE kind = 'shared' \
                 {SHARED_ORDER}"
            ),
            [Collection::fallback().scope()],
        )
    }

    /// The shared collections every project sees, the fallback first, then
    /// by name.
    pub fn everywhere(&self) -> Result<Vec<CollectionMeta>, CollectionStoreError> {
        self.rows(
            &format!(
                "SELECT {META_COLUMNS} FROM memory_collections \
                 WHERE kind = 'shared' AND everywhere = 1 {SHARED_ORDER}"
            ),
            [Collection::fallback().scope()],
        )
    }

    /// Gives the project memory at `scope` its row unless it has one. True
    /// when this added it.
    pub fn ensure_local(&self, scope: &str) -> Result<bool, CollectionStoreError> {
        if Collection::from_scope(scope).is_some() {
            return Err(CollectionStoreError::NotLocal(scope.to_owned()));
        }
        if self.exists(scope)? {
            return Ok(false);
        }
        Ok(self.journal.write_one(
            ENSURE_OPERATION,
            "INSERT INTO memory_collections (scope, kind, created_by, created_ms, updated_ms) \
             VALUES (?1, 'local', ?2, ?3, ?3) ON CONFLICT(scope) DO NOTHING",
            params![scope, CreatedBy::System.as_str(), now_ms()],
        )? > 0)
    }

    /// Gives `collection` its row unless it has one, seen everywhere when
    /// the system makes it. True when this added it. Never counts against
    /// [`MAX_SHARED_COLLECTIONS`]: the collection is there already.
    pub fn ensure_shared(
        &self,
        collection: &Collection,
        created_by: CreatedBy,
        origin_node: Option<&str>,
    ) -> Result<bool, CollectionStoreError> {
        if self.exists(&collection.scope())? {
            return Ok(false);
        }
        let transaction = self.journal.begin_write(ENSURE_OPERATION)?;
        let added = insert_shared(&transaction, collection, created_by, origin_node)?;
        transaction.commit()?;
        Ok(added)
    }

    /// Creates `collection` in `space`, which it belongs to from then on.
    pub fn create(
        &self,
        collection: &Collection,
        draft: &CollectionDraft,
        created_by: CreatedBy,
        space: SpaceId,
    ) -> Result<CollectionMeta, CollectionStoreError> {
        let transaction = self.journal.begin_write(CREATE_OPERATION)?;
        let created = insert_created(
            &transaction,
            collection,
            draft,
            created_by,
            space,
            None,
            now_ms(),
        )?;
        transaction.commit()?;
        changed();
        Ok(created)
    }

    /// Creates `collection` in `space` for node `node`, which asked for it,
    /// and shares it with that node alone, in one step. A node asking again
    /// for a collection it created and still shares gets the row as it
    /// stands.
    pub fn create_for(
        &self,
        collection: &Collection,
        mut draft: CollectionDraft,
        created_by: CreatedBy,
        space: SpaceId,
        node: &str,
    ) -> Result<u64, CollectionStoreError> {
        let transaction = self.journal.begin_write(CREATE_OPERATION)?;
        if let Some(row) = read_row(&transaction, &collection.scope())?
            && row.origin_node.as_deref() == Some(node)
            && let Some(epoch) = transaction
                .query_row(
                    "SELECT epoch FROM memory_sync_members WHERE collection = ?1 AND node = ?2",
                    params![collection.as_str(), node],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
        {
            return Ok(from_i64(epoch, REVISION_FIELD)?);
        }
        if !draft.targets.is_empty() {
            check(CollectionKind::Shared, &draft)?;
            let registry = self.journal.project_registry();
            for target in &mut draft.targets {
                target.project = registry
                    .get(target.project)?
                    .ok_or(ProjectRegistryError::NotFound(target.project))?
                    .id;
            }
        }
        insert_created(
            &transaction,
            collection,
            &draft,
            created_by,
            space,
            Some(node),
            now_ms(),
        )?;
        let epoch: i64 = transaction.query_row(
            "INSERT INTO memory_sync_members (collection, node) VALUES (?1, ?2) \
             RETURNING epoch",
            params![collection.as_str(), node],
            |row| row.get(0),
        )?;
        transaction.commit()?;
        changed();
        Ok(from_i64(epoch, REVISION_FIELD)?)
    }

    /// Creates `collection` on this node in `space` and queues the ask that a
    /// hub create it too, which the first hub to sync takes on.
    pub fn request(
        &self,
        collection: &Collection,
        draft: &CollectionDraft,
        created_by: CreatedBy,
        space: SpaceId,
    ) -> Result<CollectionMeta, CollectionStoreError> {
        let transaction = self.journal.begin_write(CREATE_OPERATION)?;
        let created = insert_created(
            &transaction,
            collection,
            draft,
            created_by,
            space,
            None,
            now_ms(),
        )?;
        queue_request(&transaction, collection, created.created_ms)?;
        transaction.commit()?;
        Ok(created)
    }

    /// [`Self::create`], or [`Self::request`] when `request`, as `run`'s
    /// operation. `None`, and nothing created, once the run lost its lease.
    pub fn create_in_run(
        &self,
        collection: &Collection,
        draft: &CollectionDraft,
        created_by: CreatedBy,
        space: SpaceId,
        request: bool,
        run: &RunLedger<'_>,
    ) -> Result<Option<CollectionMeta>, CollectionStoreError> {
        let transaction = self.journal.begin_write(CREATE_OPERATION)?;
        if !run.record(&transaction, None)? {
            return Ok(None);
        }
        let created = insert_created(
            &transaction,
            collection,
            draft,
            created_by,
            space,
            None,
            run.now_ms,
        )?;
        if request {
            queue_request(&transaction, collection, created.created_ms)?;
        }
        transaction.commit()?;
        changed();
        Ok(Some(created))
    }

    /// Changes the row of `scope` as `patch` asks, provided it is still at
    /// `expected_revision`, and moves it to the next. An operator's change
    /// marks the row as edited by them; only theirs may clear `sensitive`.
    pub fn update(
        &self,
        scope: &str,
        expected_revision: u64,
        patch: &CollectionPatch,
        by_operator: bool,
    ) -> Result<CollectionMeta, CollectionStoreError> {
        let transaction = self.journal.begin_write(UPDATE_OPERATION)?;
        let updated = update_row(&transaction, scope, expected_revision, patch, by_operator)?;
        transaction.commit()?;
        changed();
        Ok(updated)
    }

    /// [`Self::update`] as `run`'s operation, never the operator's. `None`,
    /// and nothing changed, once the run lost its lease.
    pub fn update_in_run(
        &self,
        scope: &str,
        expected_revision: u64,
        patch: &CollectionPatch,
        run: &RunLedger<'_>,
    ) -> Result<Option<CollectionMeta>, CollectionStoreError> {
        let transaction = self.journal.begin_write(UPDATE_OPERATION)?;
        if !run.record(&transaction, None)? {
            return Ok(None);
        }
        let updated = update_row(&transaction, scope, expected_revision, patch, false)?;
        transaction.commit()?;
        changed();
        Ok(Some(updated))
    }

    /// Deletes the row of the shared collection `scope`, provided it is
    /// still at `expected_revision`. Its notes are the caller's to remove.
    pub fn delete(&self, scope: &str, expected_revision: u64) -> Result<(), CollectionStoreError> {
        let transaction = self.journal.begin_write(DELETE_OPERATION)?;
        if current_at(&transaction, scope, expected_revision)?.kind == CollectionKind::Local {
            return Err(CollectionStoreError::LocalKind);
        }
        delete_row(&transaction, scope)?;
        transaction.commit()?;
        changed();
        Ok(())
    }

    /// Claims this revision before removing files. A failed cleanup leaves the claim
    /// intact: another DELETE at the same revision resumes it, but a PATCH cannot.
    pub fn delete_shared(
        &self,
        collection: &Collection,
        revision: u64,
        with_notes: bool,
        remove: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), CollectionStoreError> {
        self.delete_incarnation(collection, revision, None, with_notes, remove)
    }

    pub fn generations(
        &self,
    ) -> Result<std::collections::BTreeMap<String, String>, CollectionStoreError> {
        Ok(self
            .journal
            .connection()
            .prepare("SELECT scope, CAST(id AS TEXT) FROM memory_collection_generations")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    pub fn delete_incarnation(
        &self,
        collection: &Collection,
        revision: u64,
        generation: Option<&str>,
        with_notes: bool,
        remove: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), CollectionStoreError> {
        let scope = collection.scope();
        let tx = self.journal.begin_write(DELETE_OPERATION)?;
        let deleting: Option<(i64, bool, String)> = tx
            .query_row(
                "SELECT revision, deleting, CAST(id AS TEXT) FROM memory_collections JOIN memory_collection_generations USING(scope) WHERE scope = ?1",
                [&scope],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((current, claimed, incarnation)) = deleting else {
            return Err(CollectionStoreError::NotFound(scope));
        };
        if i64::try_from(revision) != Ok(current)
            || generation.is_some_and(|expected| expected != incarnation)
        {
            return Err(CollectionStoreError::Stale {
                current: from_i64(current, REVISION_FIELD)?,
            });
        }
        if !claimed {
            if self.journal.mirrors(collection.as_str())? {
                return Err(CollectionStoreError::Mirrored(collection.to_string()));
            }
            tx.execute(
                "UPDATE memory_collections SET deleting = 1 WHERE scope = ?1",
                [&scope],
            )?;
            tx.execute(
                "DELETE FROM memory_sync_members WHERE collection = ?1",
                [collection.as_str()],
            )?;
        }
        // Destructive cleanup is resumable. An empty-only request never inherits
        // that authorization, and a refusal must not end any memberships.
        let tx = if with_notes {
            tx.commit()?;
            self.journal.begin_write(DELETE_OPERATION)?
        } else {
            let notes = format!(
                "SELECT EXISTS(SELECT 1 FROM memory_entries WHERE scope = ?1 AND {LIVE}) OR EXISTS(SELECT 1 FROM memory_pending WHERE scope = ?1)"
            );
            if tx.query_row(&notes, [&scope], |row| row.get::<_, bool>(0))? {
                return Err(CollectionStoreError::HoldsNotes(collection.to_string()));
            }
            tx
        };
        if tx.execute(
            "DELETE FROM memory_collections WHERE scope = ?1 AND revision = ?2 AND deleting = 1 AND EXISTS(SELECT 1 FROM memory_collection_generations WHERE scope = ?1 AND id = ?3)",
            params![scope, current, incarnation],
        )? == 0
        {
            return Err(CollectionStoreError::NotFound(scope));
        }
        match remove() {
            Err(error) if !with_notes && error.kind() == io::ErrorKind::DirectoryNotEmpty => {
                return Err(CollectionStoreError::HoldsNotes(collection.to_string()));
            }
            result => result.map_err(MemoryJournalError::Io)?,
        }
        purge_collection(&tx, collection)?;
        tx.commit()?;
        changed();
        Ok(())
    }

    /// Deletes the row of the shared collection `scope` while it is at
    /// `expected_revision`, holds no live note, is shared with no node and
    /// mirrored from no hub, so nothing is lost and nobody else drops it.
    /// `remove` deletes its folder first, as one without a row is General's.
    /// Returns the row it deleted.
    pub fn retire(
        &self,
        scope: &str,
        expected_revision: u64,
        remove: impl FnOnce() -> io::Result<()>,
    ) -> Result<CollectionMeta, CollectionStoreError> {
        let transaction = self.journal.begin_write(DELETE_OPERATION)?;
        let retired = retire_row(&transaction, scope, expected_revision)?;
        remove().map_err(MemoryJournalError::Io)?;
        transaction.commit()?;
        changed();
        Ok(retired)
    }

    /// [`Self::retire`] as `run`'s operation. `None`, and nothing deleted,
    /// once the run lost its lease.
    pub fn retire_in_run(
        &self,
        scope: &str,
        expected_revision: u64,
        run: &RunLedger<'_>,
        remove: impl FnOnce() -> io::Result<()>,
    ) -> Result<Option<CollectionMeta>, CollectionStoreError> {
        let transaction = self.journal.begin_write(DELETE_OPERATION)?;
        if !run.record(&transaction, None)? {
            return Ok(None);
        }
        let retired = retire_row(&transaction, scope, expected_revision)?;
        remove().map_err(MemoryJournalError::Io)?;
        transaction.commit()?;
        changed();
        Ok(Some(retired))
    }

    /// Has this machine's own sessions use shared collection `scope`, or
    /// hides it from them, as `used` says. A hub keeps syncing a hidden
    /// collection to its nodes, which never hear of the flag, so neither
    /// the row's revision nor the sync moves. A collection mirrored from a
    /// hub is that hub's to place, and a project's own memory is always
    /// used. True when this changed it.
    pub fn set_used_here(&self, scope: &str, used: bool) -> Result<bool, CollectionStoreError> {
        let transaction = self.journal.begin_write(USE_OPERATION)?;
        let current = read_row(&transaction, scope)?
            .ok_or_else(|| CollectionStoreError::NotFound(scope.to_owned()))?;
        let Some(collection) =
            Collection::from_scope(scope).filter(|_| current.kind == CollectionKind::Shared)
        else {
            return Err(CollectionStoreError::LocalAlwaysUsed);
        };
        if self.journal.mirrors(collection.as_str())? {
            return Err(CollectionStoreError::Mirrored(collection.to_string()));
        }
        let changed = transaction.execute(
            "UPDATE memory_collections SET used_here = ?2 WHERE scope = ?1 AND used_here <> ?2",
            params![scope, used],
        )? > 0;
        transaction.commit()?;
        Ok(changed)
    }

    fn exists(&self, scope: &str) -> Result<bool, CollectionStoreError> {
        Ok(self
            .journal
            .connection()
            .query_row(
                "SELECT 1 FROM memory_collections WHERE scope = ?1",
                [scope],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    fn rows(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<CollectionMeta>, CollectionStoreError> {
        self.journal
            .connection()
            .prepare(sql)?
            .query_and_then(params, |row| meta(row).map(CollectionMeta::presented))?
            .collect()
    }
}

/// Adds the row of shared `collection` unless it has one. True when this
/// added it.
pub(crate) fn insert_shared(
    connection: &Connection,
    collection: &Collection,
    created_by: CreatedBy,
    origin_node: Option<&str>,
) -> rusqlite::Result<bool> {
    let description = match *collection == Collection::fallback() {
        true => DEFAULT_DESCRIPTION,
        false => "",
    };
    Ok(connection.execute(
        INSERT_SHARED,
        params![
            collection.scope(),
            description,
            created_by == CreatedBy::System,
            created_by.as_str(),
            origin_node,
            now_ms()
        ],
    )? > 0)
}

/// Clears all that shared `collection` leaves behind once its row is gone:
/// its journal, its home and shares, and what this machine synced of it. A
/// Forget still owed to an earlier hub stays, or the note would live on there.
fn purge_collection(
    transaction: &Transaction<'_>,
    collection: &Collection,
) -> Result<(), CollectionStoreError> {
    let scope = collection.scope();
    let name = collection.as_str();
    purge_scope(transaction, &scope)?;
    spaces::forget(transaction, ItemKind::Memory, name, SPACE_ACTOR)?;
    for table in [
        "memory_sync_heads",
        "memory_sync_notes",
        "memory_sync_members",
        "memory_sync_former",
        "memory_sync_accepted",
        "memory_sync_creates",
        "memory_sync_mirror",
        "memory_sync_history",
        "memory_sync_outbox",
    ] {
        transaction.execute(
            &format!("DELETE FROM {table} WHERE collection = ?1"),
            [name],
        )?;
    }
    for table in ["memory_sync_deleted", "memory_sync_forgotten"] {
        transaction.execute(&format!("DELETE FROM {table} WHERE scope = ?1"), [&scope])?;
    }
    Ok(())
}

/// Puts shared `collection`, which has no row yet, in `space`. A retired
/// collection of the name comes back with its history and its shares, unless
/// it belonged to another space than `space`, which gets nothing of it.
pub(crate) fn place_new(
    transaction: &Transaction<'_>,
    collection: &Collection,
    space: SpaceId,
    actor: &str,
) -> Result<(), CollectionStoreError> {
    let name = collection.as_str();
    if spaces::home(transaction, ItemKind::Memory, name)? != space {
        purge_collection(transaction, collection)?;
        spaces::place(transaction, ItemKind::Memory, name, space, actor)?;
    }
    Ok(())
}

/// Adds the row of shared `collection` as `draft` describes it in `space`,
/// refused when the name is taken or [`MAX_SHARED_COLLECTIONS`] exist.
fn insert_created(
    transaction: &Transaction<'_>,
    collection: &Collection,
    draft: &CollectionDraft,
    created_by: CreatedBy,
    space: SpaceId,
    origin_node: Option<&str>,
    created_ms: i64,
) -> Result<CollectionMeta, CollectionStoreError> {
    check(CollectionKind::Shared, draft)?;
    let scope = collection.scope();
    if read_row(transaction, &scope)?.is_some() {
        return Err(CollectionStoreError::NameTaken(collection.to_string()));
    }
    let shared = transaction.query_row_and_then(
        "SELECT count(*) FROM memory_collections WHERE kind = 'shared'",
        [],
        |row| from_i64_usize(row.get(0)?, COUNT_FIELD),
    )?;
    if shared >= MAX_SHARED_COLLECTIONS {
        return Err(CollectionStoreError::CapReached);
    }
    place_new(transaction, collection, space, SPACE_ACTOR)?;
    transaction.query_row_and_then(
        &format!(
            "INSERT INTO memory_collections (scope, kind, description, belongs, excludes, \
             sensitive, everywhere, targets, created_by, origin_node, created_ms, updated_ms) \
             VALUES (?1, 'shared', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10) \
             RETURNING {META_COLUMNS}"
        ),
        params![
            scope,
            draft.description,
            draft.belongs,
            draft.excludes,
            draft.sensitive,
            draft.everywhere,
            targets_json(&draft.targets)?,
            created_by.as_str(),
            origin_node,
            created_ms
        ],
        meta,
    )
}

/// Queues the ask that a hub create `collection` too, which the first hub
/// to sync takes on.
fn queue_request(
    connection: &Connection,
    collection: &Collection,
    requested_ms: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO memory_sync_creates (collection, requested_ms) VALUES (?1, ?2) \
         ON CONFLICT(collection) DO UPDATE SET hub = NULL, \
         requested_ms = excluded.requested_ms, refused = NULL",
        params![collection.as_str(), requested_ms],
    )?;
    Ok(())
}

fn update_row(
    connection: &Connection,
    scope: &str,
    expected_revision: u64,
    patch: &CollectionPatch,
    by_operator: bool,
) -> Result<CollectionMeta, CollectionStoreError> {
    let current = current_at(connection, scope, expected_revision)?;
    let mut draft = current.draft();
    patch.apply(&mut draft);
    if current.sensitive && !draft.sensitive && !by_operator {
        return Err(CollectionStoreError::SensitiveNeedsOperator);
    }
    check(current.kind, &draft)?;
    if by_operator && draft != current.draft() {
        crate::memory_placement::remember_original(connection, &current.clone().presented())?;
    }
    let updated = connection.query_row_and_then(
        &format!(
            "UPDATE memory_collections SET description = ?2, belongs = ?3, excludes = ?4, \
             sensitive = ?5, everywhere = ?6, targets = ?7, updated_ms = ?8, \
             operator_edited_ms = CASE WHEN ?9 THEN ?8 ELSE operator_edited_ms END, \
             revision = revision + 1 WHERE scope = ?1 RETURNING {META_COLUMNS}"
        ),
        params![
            scope,
            draft.description,
            draft.belongs,
            draft.excludes,
            draft.sensitive,
            draft.everywhere,
            targets_json(&draft.targets)?,
            now_ms(),
            by_operator
        ],
        meta,
    )?;
    Ok(updated.presented())
}

pub(crate) fn retire_row(
    connection: &Connection,
    scope: &str,
    expected_revision: u64,
) -> Result<CollectionMeta, CollectionStoreError> {
    let current = current_at(connection, scope, expected_revision)?;
    let Some(collection) = Collection::from_scope(scope) else {
        return Err(CollectionStoreError::LocalKind);
    };
    let found = |sql: &str, value: &str| -> rusqlite::Result<bool> {
        Ok(connection
            .query_row(sql, [value], |_| Ok(()))
            .optional()?
            .is_some())
    };
    let live = format!("SELECT 1 FROM memory_entries WHERE scope = ?1 AND {LIVE}");
    if found(&live, scope)? {
        return Err(CollectionStoreError::HoldsNotes(collection.to_string()));
    }
    if found(
        "SELECT 1 FROM memory_sync_members WHERE collection = ?1",
        collection.as_str(),
    )? {
        return Err(CollectionStoreError::SharedWithNodes(
            collection.to_string(),
        ));
    }
    if found(
        "SELECT 1 FROM memory_sync_accepted WHERE collection = ?1 AND active = 1",
        collection.as_str(),
    )? {
        return Err(CollectionStoreError::Mirrored(collection.to_string()));
    }
    delete_row(connection, scope)?;
    Ok(current.presented())
}

fn delete_row(connection: &Connection, scope: &str) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM memory_collections WHERE scope = ?1", [scope])?;
    if let Some(collection) = Collection::from_scope(scope) {
        connection.execute(
            "DELETE FROM memory_sync_creates WHERE collection = ?1",
            [collection.as_str()],
        )?;
    }
    Ok(())
}

/// Writes `row`, a shared collection's row as its hub holds it, over this
/// machine's.
pub(crate) fn upsert_row(
    connection: &Connection,
    row: &CollectionMeta,
) -> Result<(), CollectionStoreError> {
    connection.execute(
        "INSERT INTO memory_collections (scope, kind, description, belongs, excludes, sensitive, \
         everywhere, targets, created_by, origin_node, created_ms, updated_ms, revision) \
         VALUES (?1, 'shared', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
         ON CONFLICT(scope) DO UPDATE SET kind = 'shared', description = excluded.description, \
         belongs = excluded.belongs, excludes = excluded.excludes, \
         sensitive = excluded.sensitive, everywhere = excluded.everywhere, \
         targets = excluded.targets, created_by = excluded.created_by, \
         origin_node = excluded.origin_node, created_ms = excluded.created_ms, \
         updated_ms = excluded.updated_ms, revision = excluded.revision",
        params![
            row.scope,
            row.description,
            row.belongs,
            row.excludes,
            row.sensitive,
            row.everywhere,
            targets_json(&row.targets)?,
            row.created_by.as_str(),
            row.origin_node,
            row.created_ms,
            row.updated_ms,
            i64::try_from(row.revision).unwrap_or(i64::MAX)
        ],
    )?;
    Ok(())
}

/// Part of schema 77: a row, seen everywhere, for each collection the
/// journal or the sync already knows, naming the hub it was accepted from.
pub(crate) fn backfill(connection: &Connection) -> rusqlite::Result<()> {
    let prefix = format!("{GLOBAL_DIR}{SCOPE_SEPARATOR}");
    let known: Vec<(String, Option<String>)> = connection
        .prepare(
            "SELECT scope, (SELECT hub FROM memory_sync_accepted WHERE ?1 || collection = scope) \
             FROM (SELECT scope FROM memory_entries \
                UNION SELECT ?1 || collection FROM memory_sync_members \
                UNION SELECT ?1 || collection FROM memory_sync_accepted \
                UNION SELECT ?1 || collection FROM memory_sync_heads)",
        )?
        .query_map([prefix], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (scope, hub) in known {
        if let Some(collection) = Collection::from_scope(&scope) {
            insert_shared(connection, &collection, CreatedBy::System, hub.as_deref())?;
        }
    }
    Ok(())
}

pub(crate) fn read_row(
    connection: &Connection,
    scope: &str,
) -> Result<Option<CollectionMeta>, CollectionStoreError> {
    connection
        .query_row(
            &format!("SELECT {META_COLUMNS} FROM memory_collections WHERE scope = ?1"),
            [scope],
            |row| Ok(meta(row)),
        )
        .optional()?
        .transpose()
}

/// The row of `scope` as stored, provided it is at `expected_revision`.
fn current_at(
    connection: &Connection,
    scope: &str,
    expected_revision: u64,
) -> Result<CollectionMeta, CollectionStoreError> {
    let current = read_row(connection, scope)?
        .ok_or_else(|| CollectionStoreError::NotFound(scope.to_owned()))?;
    if current.revision != expected_revision
        || connection.query_row(
            "SELECT deleting FROM memory_collections WHERE scope = ?1",
            [scope],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(CollectionStoreError::Stale {
            current: current.revision,
        });
    }
    Ok(current)
}

pub fn check(kind: CollectionKind, draft: &CollectionDraft) -> Result<(), CollectionStoreError> {
    for (field, text, maximum) in [
        (DESCRIPTION_FIELD, &draft.description, MAX_DESCRIPTION_BYTES),
        (BELONGS_FIELD, &draft.belongs, MAX_RULE_BYTES),
        (EXCLUDES_FIELD, &draft.excludes, MAX_RULE_BYTES),
    ] {
        if text.len() > maximum {
            return Err(CollectionStoreError::TooLong {
                field,
                bytes: text.len(),
                maximum,
            });
        }
    }
    if draft.targets.len() > MAX_TARGETS {
        return Err(CollectionStoreError::TooManyTargets(draft.targets.len()));
    }
    if kind == CollectionKind::Local
        && (draft.sensitive || draft.everywhere || !draft.targets.is_empty())
    {
        return Err(CollectionStoreError::LocalShared);
    }
    if draft.everywhere && !draft.targets.is_empty() {
        return Err(CollectionStoreError::EverywhereWithTargets);
    }
    Ok(())
}

fn targets_json(targets: &[Target]) -> Result<String, CollectionStoreError> {
    serde_json::to_string(targets).map_err(|error| CollectionStoreError::Invalid {
        field: TARGETS_FIELD,
        value: error.to_string(),
    })
}

/// Reads a row selected with [`META_COLUMNS`].
fn meta(row: &Row<'_>) -> Result<CollectionMeta, CollectionStoreError> {
    let targets: String = row.get(7)?;
    Ok(CollectionMeta {
        scope: row.get(0)?,
        kind: parse_column(row, 1, KIND_FIELD)?,
        description: row.get(2)?,
        belongs: row.get(3)?,
        excludes: row.get(4)?,
        sensitive: row.get(5)?,
        everywhere: row.get(6)?,
        targets: serde_json::from_str(&targets).map_err(|_| CollectionStoreError::Invalid {
            field: TARGETS_FIELD,
            value: targets.clone(),
        })?,
        created_by: parse_column(row, 8, CREATED_BY_FIELD)?,
        origin_node: row.get(9)?,
        created_ms: row.get(10)?,
        updated_ms: row.get(11)?,
        operator_edited_ms: row.get(12)?,
        revision: from_i64(row.get(13)?, REVISION_FIELD)?,
        used_here: row.get(14)?,
    })
}

fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

#[cfg(test)]
mod tests {
    use std::path::Component;

    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::memory_journal::{EntryOrigin, JournalChange, Provenance};
    use crate::memory_sync::SyncLedger;
    use crate::project_identity::ProjectId;
    use crate::sessions::COLLECTION_GENERATIONS_DOWNGRADE;
    use crate::spaces::limits::Limits;
    use crate::spaces::{ALL_SPACES, Access, GENERAL, NewSpace, SpaceTree};

    const PROJECT_SCOPE: &str = "projects/abc";
    const WORK: &str = "work";
    const TEAM: &str = "team";
    const NODE: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const FIRST_EPOCH: u64 = 1;
    const DESCRIPTION: &str = "Release habits of the team";
    const SUBPATH: &str = "services/billing/";
    const NOTE: &str = "guide.md";
    const OWNER: &str = "Owner";
    const OTHER: &str = "Other";
    const ADDED_ONCE: &str = "ensuring a row must add it once and leave it after";
    const STALE_REFUSED: &str = "a change naming an old revision must be refused";
    const ROUND_TRIP: &str = "targets must read back exactly as they were stored";

    #[test_case("default" ; "fallback")]
    #[test_case("work" ; "word")]
    #[test_case("client-a2" ; "dash_and_digit")]
    #[test_case("0" ; "single_digit")]
    fn valid_names_are_one_plain_segment(name: &str) {
        let collection = Collection::new(name).unwrap();

        let subdir = collection.subdir();
        let parts: Vec<Component<'_>> = subdir.components().collect();
        assert_eq!(
            parts,
            [
                Component::Normal(GLOBAL_DIR.as_ref()),
                Component::Normal(name.as_ref())
            ]
        );
        assert_eq!(
            Collection::from_scope(&collection.scope()),
            Some(collection)
        );
    }

    #[test_case("", CollectionError::Empty ; "empty")]
    #[test_case("..", CollectionError::Invalid("..".into()) ; "parent")]
    #[test_case(".work", CollectionError::Invalid(".work".into()) ; "hidden")]
    #[test_case("a/b", CollectionError::Invalid("a/b".into()) ; "two_segments")]
    #[test_case("a\\b", CollectionError::Invalid("a\\b".into()) ; "backslash")]
    #[test_case("Work", CollectionError::Invalid("Work".into()) ; "uppercase")]
    #[test_case("my work", CollectionError::Invalid("my work".into()) ; "space")]
    #[test_case("café", CollectionError::Invalid("café".into()) ; "non_ascii")]
    #[test_case(LOCAL_COLLECTION, CollectionError::Reserved ; "reserved_local")]
    fn invalid_names_are_refused(name: &str, expected: CollectionError) {
        assert_eq!(Collection::new(name), Err(expected));
    }

    #[test]
    fn a_name_over_the_limit_is_refused() {
        let long = "a".repeat(MAX_COLLECTION_BYTES + 1);

        assert_eq!(
            Collection::new(&long),
            Err(CollectionError::TooLong(long.clone()))
        );
        assert!(Collection::new(&long[1..]).is_ok());
    }

    #[test_case("projects/abc" ; "project")]
    #[test_case("global" ; "bare_prefix")]
    #[test_case("global/" ; "empty_name")]
    #[test_case("global/a/b" ; "nested")]
    #[test_case("globalx/a" ; "longer_prefix")]
    fn only_a_collection_scope_names_a_collection(scope: &str) {
        assert_eq!(Collection::from_scope(scope), None);
    }

    fn fixture() -> (TempDir, MemoryJournal) {
        let root = tempdir().unwrap();
        let journal = MemoryJournal::open(&StateDir::from_path(root.path().to_path_buf())).unwrap();
        (root, journal)
    }

    fn collection(name: &str) -> Collection {
        Collection::new(name).unwrap()
    }

    fn create(journal: &MemoryJournal, name: &str, draft: &CollectionDraft) -> CollectionMeta {
        journal
            .collections()
            .create(&collection(name), draft, CreatedBy::Operator, GENERAL)
            .unwrap()
    }

    fn write_note(journal: &MemoryJournal, scope: &str) {
        let note = JournalChange::Note {
            name: NOTE.to_owned(),
            body: DESCRIPTION.to_owned(),
            created_ms: 1,
            provenance: Provenance::default(),
        };
        journal
            .append(scope, note, &EntryOrigin::External, || Ok(()))
            .unwrap();
    }

    fn space(journal: &MemoryJournal, name: &str) -> SpaceId {
        let space = NewSpace {
            name: name.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        journal.spaces().create(space, SPACE_ACTOR).unwrap().id
    }

    fn create_in(journal: &MemoryJournal, space: SpaceId) -> CollectionMeta {
        let draft = CollectionDraft::default();
        journal
            .collections()
            .create(&collection(WORK), &draft, CreatedBy::Dreamer, space)
            .unwrap()
    }

    /// Makes [`WORK`] in `owner`, shares it with General and for a while with
    /// [`NODE`], writes, syncs and deletes a note of it, and retires it.
    fn retire_from(journal: &MemoryJournal, owner: SpaceId) -> CollectionMeta {
        let row = create_in(journal, owner);
        journal
            .spaces()
            .share(
                ItemKind::Memory,
                WORK,
                GENERAL,
                Some(Access::Read),
                SPACE_ACTOR,
            )
            .unwrap();
        journal.add_sync_member(WORK, NODE).unwrap();
        write_note(journal, &row.scope);
        let synced = SyncLedger::Note {
            collection: WORK.to_owned(),
            name: NOTE.to_owned(),
            body: Some(DESCRIPTION.to_owned()),
            hash: journal
                .current_hashes(&row.scope)
                .unwrap()
                .get(NOTE)
                .copied(),
            seen: None,
            op: None,
            sibling: false,
        };
        assert!(journal.record_sync(&row.scope, &synced).unwrap());
        journal.remove_sync_member(WORK, NODE).unwrap();
        let delete = JournalChange::Delete {
            name: NOTE.to_owned(),
            created_ms: 2,
        };
        journal
            .append(&row.scope, delete, &EntryOrigin::External, || Ok(()))
            .unwrap();
        journal
            .collections()
            .retire(&row.scope, row.revision, || Ok(()))
            .unwrap()
    }

    fn accesses(tree: &SpaceTree, spaces: [SpaceId; 3]) -> [Option<Access>; 3] {
        spaces.map(|space| tree.access(space, ItemKind::Memory, WORK))
    }

    fn sensitive() -> CollectionDraft {
        CollectionDraft {
            sensitive: true,
            ..CollectionDraft::default()
        }
    }

    fn targets(count: usize) -> Vec<Target> {
        (0..count)
            .map(|_| Target {
                project: ProjectId::generate(),
                subpath: None,
            })
            .collect()
    }

    #[test]
    fn ensuring_adds_each_row_once_with_its_defaults() {
        let (_root, journal) = fixture();
        let store = journal.collections();

        assert!(store.ensure_local(PROJECT_SCOPE).unwrap(), "{ADDED_ONCE}");
        assert!(!store.ensure_local(PROJECT_SCOPE).unwrap(), "{ADDED_ONCE}");
        assert!(
            store
                .ensure_shared(&Collection::fallback(), CreatedBy::System, None)
                .unwrap()
        );
        assert!(
            !store
                .ensure_shared(&Collection::fallback(), CreatedBy::Agent, None)
                .unwrap(),
            "{ADDED_ONCE}"
        );
        assert!(
            store
                .ensure_shared(&collection(WORK), CreatedBy::Agent, Some(NODE))
                .unwrap()
        );

        let local = store.get(PROJECT_SCOPE).unwrap().unwrap();
        assert_eq!(
            (local.kind, local.description.as_str(), local.revision),
            (CollectionKind::Local, LOCAL_DESCRIPTION, 1)
        );
        let fallback = store.get(&Collection::fallback().scope()).unwrap().unwrap();
        assert_eq!(fallback.description, DEFAULT_DESCRIPTION);
        assert!(fallback.everywhere);
        let work = store.get(&collection(WORK).scope()).unwrap().unwrap();
        assert!(!work.everywhere);
        assert_eq!(work.origin_node.as_deref(), Some(NODE));
    }

    #[test]
    fn a_collection_scope_is_never_a_project_s_own() {
        let (_root, journal) = fixture();

        let ensured = journal
            .collections()
            .ensure_local(&collection(WORK).scope());

        assert!(matches!(ensured, Err(CollectionStoreError::NotLocal(_))));
    }

    #[test]
    fn everywhere_lists_the_fallback_first_then_by_name() {
        let (_root, journal) = fixture();
        let store = journal.collections();
        for name in [WORK, TEAM] {
            store
                .ensure_shared(&collection(name), CreatedBy::System, None)
                .unwrap();
        }
        store
            .ensure_shared(&Collection::fallback(), CreatedBy::System, None)
            .unwrap();
        create(&journal, "private", &CollectionDraft::default());
        store.ensure_local(PROJECT_SCOPE).unwrap();

        let scopes: Vec<String> = store
            .everywhere()
            .unwrap()
            .into_iter()
            .map(|meta| meta.scope)
            .collect();

        assert_eq!(
            scopes,
            [DEFAULT_COLLECTION, TEAM, WORK].map(|name| collection(name).scope())
        );
        assert_eq!(store.list_shared().unwrap().len(), 4);
        assert_eq!(store.list().unwrap().len(), 5);
    }

    #[test]
    fn a_taken_name_is_refused() {
        let (_root, journal) = fixture();
        create(&journal, WORK, &CollectionDraft::default());

        let created = journal.collections().create(
            &collection(WORK),
            &CollectionDraft::default(),
            CreatedBy::Agent,
            GENERAL,
        );

        assert!(matches!(created, Err(CollectionStoreError::NameTaken(name)) if name == WORK));
    }

    #[test]
    fn no_shared_collection_is_created_past_the_cap() {
        let (_root, journal) = fixture();
        for index in 0..MAX_SHARED_COLLECTIONS {
            create(&journal, &format!("c{index}"), &CollectionDraft::default());
        }

        let created = journal.collections().create(
            &collection(WORK),
            &CollectionDraft::default(),
            CreatedBy::Operator,
            GENERAL,
        );

        assert!(matches!(created, Err(CollectionStoreError::CapReached)));
        assert!(
            journal
                .collections()
                .ensure_shared(&collection(WORK), CreatedBy::System, None)
                .unwrap()
        );
    }

    #[test]
    fn targets_round_trip_through_the_table() {
        let (_root, journal) = fixture();
        let mut stored = targets(2);
        stored[0].subpath = Some(SUBPATH.parse().unwrap());
        let draft = CollectionDraft {
            targets: stored.clone(),
            ..CollectionDraft::default()
        };

        create(&journal, WORK, &draft);

        let read = journal
            .collections()
            .get(&collection(WORK).scope())
            .unwrap()
            .unwrap();
        assert_eq!(read.targets, stored, "{ROUND_TRIP}");
        let raw: String = journal
            .connection()
            .query_row(
                "SELECT targets FROM memory_collections WHERE scope = ?1",
                [collection(WORK).scope()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(raw, serde_json::to_string(&stored).unwrap(), "{ROUND_TRIP}");
    }

    #[test_case(true ; "operator")]
    #[test_case(false ; "not_operator")]
    fn an_update_takes_the_next_revision_and_refuses_a_stale_one(by_operator: bool) {
        let (_root, journal) = fixture();
        let created = create(&journal, WORK, &CollectionDraft::default());
        let patch = CollectionPatch {
            description: Some(DESCRIPTION.to_owned()),
            ..CollectionPatch::default()
        };

        let updated = journal
            .collections()
            .update(&created.scope, created.revision, &patch, by_operator)
            .unwrap();
        let stale =
            journal
                .collections()
                .update(&created.scope, created.revision, &patch, by_operator);

        assert_eq!(updated.description, DESCRIPTION);
        assert_eq!(updated.revision, created.revision + 1);
        assert_eq!(updated.operator_edited_ms.is_some(), by_operator);
        assert!(
            matches!(stale, Err(CollectionStoreError::Stale { current }) if current == updated.revision),
            "{STALE_REFUSED}"
        );
    }

    #[test_case(
        CollectionPatch { everywhere: Some(true), ..CollectionPatch::default() },
        CollectionStoreError::LocalShared
        ; "local_everywhere"
    )]
    #[test_case(
        CollectionPatch { sensitive: Some(true), ..CollectionPatch::default() },
        CollectionStoreError::LocalShared
        ; "local_sensitive"
    )]
    #[test_case(
        CollectionPatch { targets: Some(targets(1)), ..CollectionPatch::default() },
        CollectionStoreError::LocalShared
        ; "local_targets"
    )]
    #[test_case(
        CollectionPatch {
            description: Some("x".repeat(MAX_DESCRIPTION_BYTES + 1)),
            ..CollectionPatch::default()
        },
        CollectionStoreError::TooLong {
            field: DESCRIPTION_FIELD,
            bytes: MAX_DESCRIPTION_BYTES + 1,
            maximum: MAX_DESCRIPTION_BYTES,
        }
        ; "long_description"
    )]
    fn a_project_s_own_memory_refuses_what_only_shared_ones_hold(
        patch: CollectionPatch,
        expected: CollectionStoreError,
    ) {
        let (_root, journal) = fixture();
        journal.collections().ensure_local(PROJECT_SCOPE).unwrap();

        let updated = journal.collections().update(PROJECT_SCOPE, 1, &patch, true);

        assert_eq!(updated.unwrap_err().to_string(), expected.to_string());
    }

    #[test_case(
        CollectionDraft { everywhere: true, targets: targets(1), ..CollectionDraft::default() },
        CollectionStoreError::EverywhereWithTargets
        ; "everywhere_with_targets"
    )]
    #[test_case(
        CollectionDraft { targets: targets(MAX_TARGETS + 1), ..CollectionDraft::default() },
        CollectionStoreError::TooManyTargets(MAX_TARGETS + 1)
        ; "too_many_targets"
    )]
    #[test_case(
        CollectionDraft { belongs: "x".repeat(MAX_RULE_BYTES + 1), ..CollectionDraft::default() },
        CollectionStoreError::TooLong {
            field: BELONGS_FIELD,
            bytes: MAX_RULE_BYTES + 1,
            maximum: MAX_RULE_BYTES,
        }
        ; "long_belongs"
    )]
    #[test_case(
        CollectionDraft { excludes: "x".repeat(MAX_RULE_BYTES + 1), ..CollectionDraft::default() },
        CollectionStoreError::TooLong {
            field: EXCLUDES_FIELD,
            bytes: MAX_RULE_BYTES + 1,
            maximum: MAX_RULE_BYTES,
        }
        ; "long_excludes"
    )]
    fn an_invalid_shared_collection_is_refused(
        draft: CollectionDraft,
        expected: CollectionStoreError,
    ) {
        let (_root, journal) = fixture();

        let created =
            journal
                .collections()
                .create(&collection(WORK), &draft, CreatedBy::Operator, GENERAL);

        assert_eq!(created.unwrap_err().to_string(), expected.to_string());
        assert!(journal.collections().list().unwrap().is_empty());
    }

    #[test_case(false, false ; "agent_refused")]
    #[test_case(true, true ; "operator_allowed")]
    fn only_the_operator_clears_sensitive(by_operator: bool, cleared: bool) {
        let (_root, journal) = fixture();
        let created = create(&journal, WORK, &sensitive());
        let patch = CollectionPatch {
            sensitive: Some(false),
            ..CollectionPatch::default()
        };

        let updated =
            journal
                .collections()
                .update(&created.scope, created.revision, &patch, by_operator);

        match cleared {
            true => assert!(!updated.unwrap().sensitive),
            false => assert!(matches!(
                updated,
                Err(CollectionStoreError::SensitiveNeedsOperator)
            )),
        }
    }

    #[test]
    fn delete_takes_a_shared_row_at_its_revision_and_never_a_local_one() {
        let (_root, journal) = fixture();
        let store = journal.collections();
        let created = create(&journal, WORK, &CollectionDraft::default());
        store.ensure_local(PROJECT_SCOPE).unwrap();

        let stale = store.delete(&created.scope, created.revision + 1);
        let local = store.delete(PROJECT_SCOPE, 1);
        store.delete(&created.scope, created.revision).unwrap();

        assert!(
            matches!(stale, Err(CollectionStoreError::Stale { current }) if current == created.revision),
            "{STALE_REFUSED}"
        );
        assert!(matches!(local, Err(CollectionStoreError::LocalKind)));
        assert!(store.get(&created.scope).unwrap().is_none());
        assert!(store.get(PROJECT_SCOPE).unwrap().is_some());
    }

    #[test_case(true ; "cleanup_interrupted")]
    #[test_case(false ; "stale_revision")]
    fn deleting_files_requires_a_claim_and_failed_cleanup_can_resume(interrupt: bool) {
        let (_root, journal) = fixture();
        let store = journal.collections();
        let key = collection(WORK);
        let row = create(&journal, WORK, &sensitive());
        journal.add_sync_member(WORK, NODE).unwrap();
        let result = store.delete_shared(&key, row.revision + u64::from(!interrupt), true, || {
            assert!(interrupt);
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        assert!(result.is_err());
        assert_eq!(journal.sync_members(WORK).unwrap().is_empty(), interrupt);
        if interrupt {
            assert!(
                store
                    .update(&row.scope, row.revision, &CollectionPatch::default(), true)
                    .is_err()
            );
            store
                .delete_shared(&key, row.revision, true, || Ok(()))
                .unwrap();
            assert!(store.get(&row.scope).unwrap().is_none());
        }
    }

    #[test]
    fn empty_only_delete_refuses_recreation_after_final_read() {
        let (_root, journal) = fixture();
        let store = journal.collections();
        let key = collection(WORK);
        let first = create(&journal, WORK, &sensitive());
        let reviewed = store.generations().unwrap()[&first.scope].clone();
        store
            .delete_incarnation(&key, first.revision, Some(&reviewed), false, || Ok(()))
            .unwrap();
        let next = create(&journal, WORK, &sensitive());
        assert_eq!(first.revision, next.revision);
        assert!(matches!(
            store.delete_incarnation(&key, first.revision, Some(&reviewed), false, || panic!(
                "would delete replacement"
            )),
            Err(CollectionStoreError::Stale { .. })
        ));
        assert_eq!(store.get(&first.scope).unwrap().unwrap(), next);
    }

    #[test]
    fn schema_78_migrates_existing_collection_incarnations() {
        let (root, journal) = fixture();
        let row = create(&journal, WORK, &sensitive());
        let connection = journal.connection();
        connection
            .execute_batch(COLLECTION_GENERATIONS_DOWNGRADE)
            .unwrap();
        connection.pragma_update(None, "user_version", 78).unwrap();
        drop(journal);
        let journal = MemoryJournal::open(&StateDir::from_path(root.path().to_owned())).unwrap();
        let store = journal.collections();
        let first = store.generations().unwrap()[&row.scope].clone();
        store
            .delete_incarnation(&collection(WORK), row.revision, Some(&first), false, || {
                Ok(())
            })
            .unwrap();
        create(&journal, WORK, &sensitive());
        assert_ne!(store.generations().unwrap()[&row.scope], first);
    }

    #[test_case(false; "new_delete")]
    #[test_case(true; "previous_destructive_claim")]
    fn empty_only_delete_refuses_live_journal_notes_even_without_files(claimed: bool) {
        let (_root, journal) = fixture();
        let row = create(&journal, WORK, &sensitive());
        let key = collection(WORK);
        let store = journal.collections();
        write_note(&journal, &row.scope);
        journal.add_sync_member(WORK, NODE).unwrap();
        if claimed {
            assert!(
                store
                    .delete_shared(&key, row.revision, true, || Err(
                        io::ErrorKind::Interrupted.into()
                    ))
                    .is_err()
            );
        }
        let result = store.delete_shared(&key, row.revision, false, || {
            panic!("a live note must prevent cleanup")
        });
        assert!(matches!(result, Err(CollectionStoreError::HoldsNotes(_))));
        assert!(journal.live(&row.scope, NOTE).unwrap().is_some());
        assert_eq!(journal.sync_members(WORK).unwrap().is_empty(), claimed);
    }

    #[test]
    fn a_collection_that_is_gone_takes_no_note() {
        let (_root, journal) = fixture();
        let row = create_in(&journal, GENERAL);
        let rows = journal.collections();
        rows.retire(&row.scope, row.revision, || Ok(())).unwrap();
        let note = JournalChange::Note {
            name: NOTE.to_owned(),
            body: DESCRIPTION.to_owned(),
            created_ms: 1,
            provenance: Provenance::default(),
        };
        let mut written = false;

        let refused = journal.append(&row.scope, note, &EntryOrigin::External, || {
            written = true;
            Ok(())
        });

        assert!(matches!(refused, Err(MemoryJournalError::Gone(scope)) if scope == row.scope));
        assert!(!written);
    }

    #[test]
    fn a_collection_whose_folder_stays_is_not_retired() {
        let (_root, journal) = fixture();
        let row = create_in(&journal, GENERAL);
        let rows = journal.collections();

        let kept = rows.retire(&row.scope, row.revision, || {
            Err(io::ErrorKind::PermissionDenied.into())
        });

        assert!(kept.is_err());
        assert!(rows.get(&row.scope).unwrap().is_some());
    }

    #[test]
    fn reuse_by_another_space_starts_empty() {
        let (_root, journal) = fixture();
        let [owner, other] = [OWNER, OTHER].map(|name| space(&journal, name));
        let retired = retire_from(&journal, owner);

        create_in(&journal, other);

        assert_eq!(journal.len(&retired.scope).unwrap(), 0);
        assert!(journal.synced_meta(WORK, 0).unwrap().is_empty());
        assert_eq!(journal.sync_head(WORK).unwrap(), 0);
        assert!(!journal.former_member(WORK, NODE, FIRST_EPOCH).unwrap());
        let tree = journal.spaces().tree().unwrap();
        assert_eq!(
            accesses(&tree, [other, owner, GENERAL]),
            [Some(Access::Home), None, None]
        );
    }

    #[test]
    fn reuse_by_the_same_space_keeps_the_journal() {
        let (_root, journal) = fixture();
        let owner = space(&journal, OWNER);
        let retired = retire_from(&journal, owner);
        let entries = journal.len(&retired.scope).unwrap();

        create_in(&journal, owner);

        assert!(entries > 0);
        assert_eq!(journal.len(&retired.scope).unwrap(), entries);
        assert_eq!(journal.synced_meta(WORK, 0).unwrap().len(), 1);
        assert!(journal.former_member(WORK, NODE, FIRST_EPOCH).unwrap());
        let tree = journal.spaces().tree().unwrap();
        assert_eq!(
            accesses(&tree, [owner, GENERAL, ALL_SPACES]),
            [Some(Access::Home), Some(Access::Read), None]
        );
    }

    #[test]
    fn delete_forgets_the_home() {
        let (_root, journal) = fixture();
        let owner = space(&journal, OWNER);
        let row = create_in(&journal, owner);

        journal
            .collections()
            .delete_shared(&collection(WORK), row.revision, true, || Ok(()))
            .unwrap();

        let tree = journal.spaces().tree().unwrap();
        assert_eq!(tree.items().count(), 0);
    }

    #[test]
    fn sharing_or_accepting_a_collection_gives_it_a_row() {
        let (_root, journal) = fixture();

        journal.add_sync_member(TEAM, NODE).unwrap();
        journal.accept_collection(WORK, NODE, 0).unwrap();

        let store = journal.collections();
        let team = store.get(&collection(TEAM).scope()).unwrap().unwrap();
        let work = store.get(&collection(WORK).scope()).unwrap().unwrap();
        assert_eq!(
            (team.kind, team.everywhere, team.origin_node),
            (CollectionKind::Shared, true, None)
        );
        assert_eq!(work.origin_node.as_deref(), Some(NODE));
    }

    #[test]
    fn a_collection_created_for_a_node_is_shared_with_it_alone_and_asking_again_keeps_it() {
        let (_root, journal) = fixture();
        let store = journal.collections();
        let draft = CollectionDraft {
            description: DESCRIPTION.to_owned(),
            ..CollectionDraft::default()
        };

        let created = store
            .create_for(
                &collection(WORK),
                draft.clone(),
                CreatedBy::Learner,
                GENERAL,
                NODE,
            )
            .unwrap();
        let again = store
            .create_for(
                &collection(WORK),
                draft.clone(),
                CreatedBy::Learner,
                GENERAL,
                NODE,
            )
            .unwrap();
        let other = store.create_for(&collection(WORK), draft, CreatedBy::Learner, GENERAL, TEAM);

        let row = store.get(&collection(WORK).scope()).unwrap().unwrap();
        assert_eq!(row.origin_node.as_deref(), Some(NODE));
        assert_eq!(row.created_by, CreatedBy::Learner);
        assert_eq!(again, created);
        assert!(matches!(other, Err(CollectionStoreError::NameTaken(name)) if name == WORK));
        assert_eq!(
            journal
                .sync_members(WORK)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            [NODE]
        );
    }

    #[test]
    fn hiding_a_collection_here_changes_neither_its_revision_nor_what_travels() {
        let (_root, journal) = fixture();
        let store = journal.collections();
        let created = create(&journal, WORK, &CollectionDraft::default());

        let hidden = store.set_used_here(&created.scope, false).unwrap();
        let again = store.set_used_here(&created.scope, false).unwrap();

        let row = store.get(&created.scope).unwrap().unwrap();
        assert_eq!((hidden, again, row.used_here), (true, false, false));
        assert_eq!(
            row,
            CollectionMeta {
                used_here: false,
                ..created
            }
        );
        assert!(store.set_used_here(&row.scope, true).unwrap());
    }

    #[test]
    fn a_hub_row_written_over_keeps_whether_it_is_used_here() {
        let (_root, journal) = fixture();
        let created = create(&journal, WORK, &CollectionDraft::default());
        journal
            .collections()
            .set_used_here(&created.scope, false)
            .unwrap();

        upsert_row(
            journal.connection(),
            &CollectionMeta {
                description: DESCRIPTION.to_owned(),
                revision: created.revision + 1,
                used_here: true,
                ..created.clone()
            },
        )
        .unwrap();

        let row = journal.collections().get(&created.scope).unwrap().unwrap();
        assert_eq!(
            (row.description.as_str(), row.used_here),
            (DESCRIPTION, false)
        );
    }

    #[test]
    fn only_a_shared_collection_this_machine_owns_is_hidden_here() {
        let (_root, journal) = fixture();
        let store = journal.collections();
        store.ensure_local(PROJECT_SCOPE).unwrap();
        create(&journal, TEAM, &CollectionDraft::default());
        journal
            .connection()
            .execute(
                "INSERT INTO memory_sync_accepted (collection, hub, accepted_ms) VALUES (?1, ?2, 0)",
                params![TEAM, NODE],
            )
            .unwrap();

        let local = store.set_used_here(PROJECT_SCOPE, false);
        let unknown = store.set_used_here(&collection(WORK).scope(), false);
        let mirrored = store.set_used_here(&collection(TEAM).scope(), false);

        assert!(matches!(local, Err(CollectionStoreError::LocalAlwaysUsed)));
        assert!(matches!(unknown, Err(CollectionStoreError::NotFound(_))));
        assert!(matches!(mirrored, Err(CollectionStoreError::Mirrored(name)) if name == TEAM));
        assert!(store.get(PROJECT_SCOPE).unwrap().unwrap().used_here);
    }
}
