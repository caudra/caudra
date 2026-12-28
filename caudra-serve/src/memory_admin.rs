//! The memory of one machine as the hub's device API and a node's manage API
//! read and change it: the global collections in its state directory, shared
//! or mirrored from a hub, and each project's own memory, a local collection.
//!
//! A route names a collection by its id: a shared collection by its name,
//! and a local one as `local:` followed by the unpadded base64url of its
//! project's state directory name under `projects/`. No collection name
//! holds a `:`, so the two never meet.
//!
//! Every write names what it read in `If-Match`: a collection's row by its
//! revision, a note by the journal number of its live entry, and a bulk
//! action or a change of members by the catalog's revision, a digest of
//! every row's revision and every membership. A note is created with
//! `If-None-Match: *` instead. A note an operator writes, moves or deletes
//! here is journaled as an edit made outside Caudra, which dreaming treats
//! as the user's own.

pub(crate) mod activity;
pub(crate) mod placement;
pub(crate) mod reviewed_move;
pub(crate) mod search;

#[cfg(test)]
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use axum::Json;
use axum::body::Bytes;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_agent::memory::store::{
    MemoryError, MemoryStore, folder_of, journal_body, note_name, now_ms, project_ids,
    project_of_scope, project_scope,
};
use caudra_agent::projects::BoundFolders;
use caudra_providers::tokens::estimate_tokens_cached;
use caudra_storage::anchored::AnchoredDir;
use caudra_storage::fault::{self, Fault};
use caudra_storage::id::SpaceId;
use caudra_storage::local_documents::MemoryFileStat;
use caudra_storage::memory_collections::{
    Collection, CollectionDraft, CollectionError, CollectionKind, CollectionMeta, CollectionPatch,
    CollectionStoreError, CreatedBy,
};
use caudra_storage::memory_groups::{BodyChange, ChangeGroup, Expected, Holds, Ledger, NoteChange};
use caudra_storage::memory_journal::{
    EntryMeta, EntryOrigin, MAX_ENTRY_BODY_BYTES, MemoryJournal, MemoryJournalError, Provenance,
    body_hash,
};
use caudra_storage::memory_placement::ActiveReview;
use caudra_storage::project_identity::{ProjectId, Target};
use caudra_storage::project_registry::ProjectRegistryError;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{GENERAL, SpaceTree};
use caudra_storage::{StateClass, StateDir};
use http::header::IF_NONE_MATCH;
use http::{HeaderMap, StatusCode};
use lru::LruCache;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::task;

use crate::manage::{ManageGuard, ManageRefusal};
use crate::node::SELF_NODE;
use crate::precondition::{STALE_KIND, Unmet, if_match, if_match_counter, with_etag};
use crate::spaces::{UNKNOWN_SPACE_KIND, unknown_space};

pub(crate) const LOCAL_PREFIX: &str = "local:";
const ESTIMATE_CAPACITY: NonZeroUsize = NonZeroUsize::new(32 * 1024).unwrap();
static ESTIMATES: LazyLock<Mutex<LruCache<PathBuf, Estimate>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(ESTIMATE_CAPACITY)));

#[cfg(test)]
thread_local! { static BODY_READS: Cell<usize> = const { Cell::new(0) }; }
/// What `If-None-Match` holds to create a note.
pub(crate) const ANY_REVISION: &str = "*";
/// The most notes one bulk action names.
pub(crate) const MAX_BULK_ITEMS: usize = 1024;
/// How many bytes of the catalog's digest its revision spells.
const CATALOG_DIGEST_BYTES: usize = 8;
const NOTE_READ_ATTEMPTS: usize = 3;
pub(crate) const NAME_FIELD: &str = "name";
pub(crate) const TARGETS_FIELD: &str = "targets";
const EVERYWHERE_FIELD: &str = "everywhere";
const SENSITIVE_FIELD: &str = "sensitive";
const BODY_FIELD: &str = "body";
const ERROR_FIELD: &str = "error";
const KIND_FIELD: &str = "kind";
const CURRENT_FIELD: &str = "current";
const FIELD_FIELD: &str = "field";
pub(crate) const NO_COLLECTION_KIND: &str = "no_collection";
pub(crate) const NO_NOTE_KIND: &str = "no_note";
pub(crate) const NAME_TAKEN_KIND: &str = "name_taken";
pub(crate) const CAP_REACHED_KIND: &str = "cap_reached";
pub(crate) const INVALID_KIND: &str = "invalid";
pub(crate) const INVALID_BODY_KIND: &str = "invalid_body";
pub(crate) const READ_ONLY_KIND: &str = "read_only";
pub(crate) const UNAVAILABLE_KIND: &str = "unavailable";
const INTERNAL_KIND: &str = "internal";
const NO_COLLECTION: &str = "No memory collection has this id";
const NO_NOTE: &str = "The collection has no note of this name";
const NAME_TAKEN: &str = "A memory collection of this name exists already";
const CAP_REACHED: &str = "This machine keeps the most shared memory collections it may";
const READ_ONLY: &str = "This machine mirrors the collection from its hub, so only the hub changes what the collection says";
const LOCAL_TEXT_ONLY: &str =
    "A project's own memory takes only a description, what belongs and what stays out";
const INVALID_TARGETS: &str = "A target is {\"project\": \"prj_…\"} with an optional \"subpath\"";
const INVALID_NAME: &str =
    "A collection name holds lowercase ASCII letters, digits and -, at most 64 bytes";
pub(crate) const RESERVED_NAME: &str =
    "local names each project's own memory, so a shared collection takes another name";
const EVERYWHERE_WITH_TARGETS: &str = "A collection shown everywhere takes no targets";
const TOO_LARGE: &str = "The note is larger than a memory note may be";
const UNAVAILABLE: &str = "The collection's folder is missing, so its notes cannot change now";
const INVALID_BODY: &str = "Send the fields this route takes, as JSON";
const INVALID_CONDITION: &str = "Send If-None-Match: * to create a note";
const NOTE_REVISION_REQUIRED: &str =
    "Send the revision the note was read at in If-Match, or If-None-Match: * to create it";
const COLLECTION_REVISION_REQUIRED: &str =
    "Send the revision the collection was read at in If-Match";
const CATALOG_REVISION_REQUIRED: &str =
    "Send the revision the memory collections were read at in If-Match";
const STALE_COLLECTION: &str =
    "The collection changed since it was read. Read it again and make the change again";
const STALE_NOTE: &str =
    "The note changed since it was read. Read it again and make the change again";
const STALE_CATALOG: &str =
    "The memory collections changed since they were read, so nothing changed. Read them again";
const NOT_READ: &str = "This machine could not read its memory. Its log says why";
const SAME_COLLECTION: &str = "The note is in this collection already";
const NOT_CHANGED: &str = "This machine could not change the note. Its log says why";
/// Why a local collection is never deleted.
pub(crate) const LOCAL_NOT_DELETED: &str =
    "A project's own memory is never deleted, though its notes may be";
pub(crate) const LOCAL_COLLECTION_KIND: &str = "local_collection";
static INVALID_BULK: LazyLock<String> = LazyLock::new(|| {
    format!(
        "Send {{\"action\": \"move\", \"to\": …}} or {{\"action\": \"delete\"}} with 1 to {MAX_BULK_ITEMS} \"items\", each {{\"collection\", \"name\", \"revision\"}} once"
    )
});

/// A collection as a route names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Address {
    Shared(Collection),
    /// A project's own memory, by its state directory's name.
    Local(String),
}

impl Address {
    pub(crate) fn parse(id: &str) -> Option<Self> {
        match id.strip_prefix(LOCAL_PREFIX) {
            Some(encoded) => URL_SAFE_NO_PAD
                .decode(encoded)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .filter(|project| project_of_scope(&project_scope(project)).is_some())
                .map(Self::Local),
            None => Collection::new(id).ok().map(Self::Shared),
        }
    }

    fn of_scope(scope: &str) -> Option<Self> {
        Collection::from_scope(scope)
            .map(Self::Shared)
            .or_else(|| project_of_scope(scope).map(|id| Self::Local(id.to_owned())))
    }

    fn scope(&self) -> String {
        match self {
            Self::Shared(collection) => collection.scope(),
            Self::Local(project) => project_scope(project),
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shared(collection) => formatter.write_str(collection.as_str()),
            Self::Local(project) => {
                write!(
                    formatter,
                    "{LOCAL_PREFIX}{}",
                    URL_SAFE_NO_PAD.encode(project)
                )
            }
        }
    }
}

/// A paired node as the routes name it, by its id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NodeView {
    pub id: String,
    pub label: String,
    pub online: bool,
    /// The hub grants it the `memory` scope, which a node needs to sync.
    pub memory_allowed: bool,
}

/// The nodes a hub pairs with, by id; none on a node.
pub(crate) type Nodes = BTreeMap<String, NodeView>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CollectionView {
    pub id: String,
    pub generation: Option<String>,
    /// The state directory name of the project a local collection is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// The registry's ID of the project a local collection belongs to, which
    /// decides its space. `None` for one of no project, and while there is only
    /// General.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(flatten)]
    pub meta: CollectionMeta,
    pub note_count: usize,
    pub tokens: u64,
    /// The nodes a hub shares it with.
    pub members: Vec<NodeView>,
    /// The hub this machine mirrors it from, whose row it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirrored_from: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Catalog {
    pub revision: String,
    pub collections: Vec<CollectionView>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CollectionDetail {
    #[serde(flatten)]
    pub collection: CollectionView,
    pub notes: Vec<NoteView>,
}

/// Who wrote a note's live version, as the memory inspector names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum NoteOrigin {
    Session {
        session: String,
    },
    /// Edited outside Caudra, or here by an operator.
    External,
    Import,
    Learner {
        run: i64,
    },
    Dream {
        run: i64,
    },
    Revert {
        run: i64,
    },
    /// Written on another machine and synced here.
    Synced,
}

impl From<&EntryOrigin> for NoteOrigin {
    fn from(origin: &EntryOrigin) -> Self {
        match origin {
            EntryOrigin::Session(session) => Self::Session {
                session: session.clone(),
            },
            EntryOrigin::External => Self::External,
            EntryOrigin::Import => Self::Import,
            EntryOrigin::Learner(run) => Self::Learner { run: *run },
            EntryOrigin::Dream(run) => Self::Dream { run: *run },
            EntryOrigin::Revert(run) => Self::Revert { run: *run },
            EntryOrigin::Synced => Self::Synced,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NoteView {
    pub name: String,
    pub tokens: u64,
    /// The journal number of its live entry, what a write names it by.
    pub revision: u64,
    pub updated_ms: i64,
    pub origin: NoteOrigin,
    /// The model that wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct NoteText {
    #[serde(flatten)]
    pub note: NoteView,
    pub body: String,
}

/// What `POST` asks a new collection to be.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewCollection {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    belongs: String,
    #[serde(default)]
    excludes: String,
    #[serde(default)]
    sensitive: bool,
    #[serde(default)]
    everywhere: bool,
    #[serde(default)]
    targets: Vec<Value>,
    /// The space it belongs to, General when unset.
    space: Option<SpaceId>,
}

/// What `PATCH` changes of a collection: each field given.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangedCollection {
    description: Option<String>,
    belongs: Option<String>,
    excludes: Option<String>,
    sensitive: Option<bool>,
    everywhere: Option<bool>,
    targets: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenNote {
    body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BulkKind {
    Move,
    Delete,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bulk {
    action: BulkKind,
    review: Option<reviewed_move::Review>,
    /// The collection a move takes the notes to.
    #[serde(default)]
    to: Option<String>,
    items: Vec<BulkItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkItem {
    collection: String,
    name: String,
    revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Moved,
    Deleted,
    /// The note's live version is not the one named.
    Stale,
    /// The collection a move goes to holds a note of the name.
    Taken,
    /// No live note of the name, or no such collection.
    Missing,
    Refused,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct BulkResult {
    pub collection: String,
    pub name: String,
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Serialize)]
struct BulkReply {
    results: Vec<BulkResult>,
}

/// What a note write expects to find.
enum NoteCondition {
    Absent,
    At(u64),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum AdminError {
    #[error("{NO_COLLECTION}")]
    NoCollection,
    #[error("{NO_NOTE}")]
    NoNote,
    #[error("{NAME_TAKEN}")]
    NameTaken,
    #[error("{CAP_REACHED}")]
    CapReached,
    #[error("{0}")]
    UnknownSpace(String),
    #[error("{message}")]
    Invalid {
        field: &'static str,
        message: String,
    },
    #[error("{0}")]
    InvalidBody(String),
    #[error("{message}")]
    InvalidQuery {
        field: &'static str,
        message: String,
    },
    #[error("{READ_ONLY}")]
    ReadOnly,
    #[error("{UNAVAILABLE}")]
    Unavailable,
    #[error("{STALE_COLLECTION}")]
    StaleCollection(Box<CollectionView>),
    #[error("{STALE_NOTE}")]
    StaleNote(Option<u64>),
    #[error("{STALE_CATALOG}")]
    StaleCatalog(String),
    /// `If-Match` names no revision: `texts` tells what to send, then that
    /// what it named is stale.
    #[error("{}", texts.0)]
    Precondition {
        unmet: Unmet,
        texts: (&'static str, &'static str),
    },
    #[error("{0}")]
    Refused(&'static str, &'static str, StatusCode),
    #[error(transparent)]
    PlacementBusy(ActiveReview),
    #[error(transparent)]
    Manage(#[from] ManageRefusal),
    #[error("{NOT_READ}")]
    Storage(String),
}

impl From<MemoryError> for AdminError {
    fn from(error: MemoryError) -> Self {
        match error {
            MemoryError::InvalidName { reason, .. } => Self::Invalid {
                field: NAME_FIELD,
                message: reason.to_owned(),
            },
            MemoryError::TooLarge { .. }
            | MemoryError::Journal(MemoryJournalError::TooLarge { .. }) => Self::Invalid {
                field: BODY_FIELD,
                message: TOO_LARGE.to_owned(),
            },
            MemoryError::Unavailable(_) => Self::Unavailable,
            MemoryError::Collections(error) => Self::from(error),
            error => Self::Storage(error.to_string()),
        }
    }
}

impl From<MemoryJournalError> for AdminError {
    fn from(error: MemoryJournalError) -> Self {
        Self::from(MemoryError::from(error))
    }
}

impl From<CollectionStoreError> for AdminError {
    fn from(error: CollectionStoreError) -> Self {
        let invalid = |field, message: String| Self::Invalid { field, message };
        match error {
            CollectionStoreError::NotFound(_) => Self::NoCollection,
            CollectionStoreError::NameTaken(_) => Self::NameTaken,
            CollectionStoreError::CapReached => Self::CapReached,
            CollectionStoreError::Space(error) => match unknown_space(&error) {
                Some(refusal) => Self::UnknownSpace(refusal),
                None => Self::Storage(error.to_string()),
            },
            CollectionStoreError::LocalKind => Self::Refused(
                LOCAL_NOT_DELETED,
                LOCAL_COLLECTION_KIND,
                StatusCode::CONFLICT,
            ),
            error @ CollectionStoreError::TooLong { field, .. } => {
                invalid(field, error.to_string())
            }
            error @ CollectionStoreError::TooManyTargets(_) => {
                invalid(TARGETS_FIELD, error.to_string())
            }
            CollectionStoreError::EverywhereWithTargets => {
                invalid(EVERYWHERE_FIELD, EVERYWHERE_WITH_TARGETS.to_owned())
            }
            CollectionStoreError::LocalShared => invalid(TARGETS_FIELD, LOCAL_TEXT_ONLY.to_owned()),
            error @ CollectionStoreError::SensitiveNeedsOperator => {
                invalid(SENSITIVE_FIELD, error.to_string())
            }
            error => Self::Storage(error.to_string()),
        }
    }
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        let message = self.to_string();
        let (status, kind, extra) = match self {
            Self::NoCollection => (StatusCode::NOT_FOUND, NO_COLLECTION_KIND, None),
            Self::NoNote => (StatusCode::NOT_FOUND, NO_NOTE_KIND, None),
            Self::NameTaken => (StatusCode::CONFLICT, NAME_TAKEN_KIND, None),
            Self::CapReached => (StatusCode::CONFLICT, CAP_REACHED_KIND, None),
            Self::UnknownSpace(_) => (StatusCode::NOT_FOUND, UNKNOWN_SPACE_KIND, None),
            Self::Invalid { field, .. } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                INVALID_KIND,
                Some((FIELD_FIELD, json!(field))),
            ),
            Self::InvalidBody(_) => (StatusCode::BAD_REQUEST, INVALID_BODY_KIND, None),
            Self::InvalidQuery { field, .. } => (
                StatusCode::BAD_REQUEST,
                INVALID_KIND,
                Some((FIELD_FIELD, json!(field))),
            ),
            Self::ReadOnly => (StatusCode::CONFLICT, READ_ONLY_KIND, None),
            Self::Unavailable => (StatusCode::CONFLICT, UNAVAILABLE_KIND, None),
            Self::StaleCollection(current) => (
                StatusCode::PRECONDITION_FAILED,
                STALE_KIND,
                Some((CURRENT_FIELD, json!(current))),
            ),
            Self::StaleNote(current) => (
                StatusCode::PRECONDITION_FAILED,
                STALE_KIND,
                Some((CURRENT_FIELD, json!(current))),
            ),
            Self::StaleCatalog(current) => (
                StatusCode::PRECONDITION_FAILED,
                STALE_KIND,
                Some((CURRENT_FIELD, json!(current))),
            ),
            Self::Precondition { unmet, texts } => return unmet.refusal(texts.0, texts.1),
            Self::Refused(_, kind, status) => (status, kind, None),
            Self::PlacementBusy(review) => (
                StatusCode::CONFLICT,
                "placement_busy",
                Some(("review", json!(review))),
            ),
            Self::Manage(refusal) => return refusal.into_response(),
            Self::Storage(error) => {
                tracing::error!(%error, "a memory request failed");
                (StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_KIND, None)
            }
        };
        let mut body = json!({ ERROR_FIELD: message, KIND_FIELD: kind });
        if let Some((field, value)) = extra {
            body[field] = value;
        }
        (status, Json(body)).into_response()
    }
}

/// The memory under one state directory. Every call reads the disk and the
/// database, so async code calls it off the runtime's workers.
#[derive(Clone)]
pub(crate) struct MemoryAdmin {
    state: StateDir,
}

struct Estimate {
    size: u64,
    modified_ms: i64,
    tokens: Option<u64>,
}

type Memberships = BTreeMap<String, BTreeSet<String>>;

impl MemoryAdmin {
    pub(crate) fn new(state: StateDir) -> Self {
        Self { state }
    }

    fn journal(&self) -> Result<MemoryJournal, AdminError> {
        Ok(MemoryJournal::open(&self.state)?)
    }

    fn implicit_collections(&self) -> Result<impl Iterator<Item = Address>, AdminError> {
        let projects = project_ids(&self.state).map_err(MemoryError::from)?;
        Ok(Some(Address::Shared(Collection::fallback()))
            .into_iter()
            .chain(projects.into_iter().map(Address::Local)))
    }

    /// Gives the collection every project falls back to and each project
    /// memory found on disk its row, as a session would, then answers the
    /// catalog's revision.
    fn settled(&self, journal: &MemoryJournal) -> Result<String, AdminError> {
        let rows = journal.collections();
        for address in self.implicit_collections()? {
            match address {
                Address::Shared(collection) => {
                    rows.ensure_shared(&collection, CreatedBy::System, None)?
                }
                Address::Local(_) => rows.ensure_local(&address.scope())?,
            };
        }
        catalog_revision(journal)
    }

    /// Membership needs only catalog metadata, never a note inventory.
    pub(crate) fn assignments(&self) -> Result<(String, Memberships), AdminError> {
        let journal = self.journal()?;
        let revision = self.settled(&journal)?;
        let mut assignments: BTreeMap<_, BTreeSet<_>> = journal
            .collections()
            .list_shared()?
            .into_iter()
            .filter_map(|m| Some((Collection::from_scope(&m.scope)?, m.used_here)))
            .map(|(c, used)| {
                let holders = used.then(|| SELF_NODE.to_owned()).into_iter().collect();
                (c.to_string(), holders)
            })
            .collect();
        for (c, node) in journal.sync_shared()? {
            if let Some(nodes) = assignments.get_mut(&c) {
                nodes.insert(node);
            }
        }
        Ok((revision, assignments))
    }

    /// The catalog's revision as it stands.
    pub(crate) fn revision(&self) -> Result<String, AdminError> {
        catalog_revision(&self.journal()?)
    }

    /// Every collection on this machine: shared ones first, the fallback
    /// leading, then each project's own.
    pub(crate) fn catalog(&self, nodes: &Nodes) -> Result<Catalog, AdminError> {
        let journal = self.journal()?;
        let revision = self.settled(&journal)?;
        let context = Context::read(&journal, nodes)?;
        let mut collections = Vec::new();
        for (address, meta) in catalog_rows(&journal)? {
            let (count, tokens) = self.totals(&journal, &address)?;
            collections.push(context.view(&address, meta, count, tokens));
        }
        Ok(Catalog {
            revision,
            collections,
        })
    }

    /// The collection `address` names with its notes, after taking in the
    /// changes made to its files.
    pub(crate) fn detail(
        &self,
        address: &Address,
        nodes: &Nodes,
    ) -> Result<CollectionDetail, AdminError> {
        let journal = self.journal()?;
        let store = self.store(&journal, address)?;
        let folder = self.folder(store.scope())?;
        let path = folder.path();
        store.reconcile_observing(|stat, body| {
            #[cfg(test)]
            BODY_READS.update(|n| n + 1);
            remember(path.join(&stat.name), stat, Some(body));
        })?;
        let inventory = self.inventory(&journal, address)?;
        let notes: Vec<_> = journal
            .current_metadata(store.scope())?
            .into_iter()
            .filter_map(|meta| Some(note_view(&meta, *inventory.get(&meta.name)?)))
            .collect();
        let meta = self.row(&journal, address)?;
        let collection = Context::read(&journal, nodes)?.view(
            address,
            meta,
            notes.len(),
            notes.iter().map(|note| note.tokens).sum(),
        );
        Ok(CollectionDetail { collection, notes })
    }

    /// Creates the shared collection `asked` describes, as the operator.
    pub(crate) fn create(
        &self,
        asked: NewCollection,
        nodes: &Nodes,
    ) -> Result<CollectionView, AdminError> {
        let collection = Collection::new(&asked.name).map_err(|error| AdminError::Invalid {
            field: NAME_FIELD,
            message: match error {
                CollectionError::Reserved => RESERVED_NAME,
                _ => INVALID_NAME,
            }
            .to_owned(),
        })?;
        let draft = CollectionDraft {
            description: asked.description,
            belongs: asked.belongs,
            excludes: asked.excludes,
            sensitive: asked.sensitive,
            everywhere: asked.everywhere,
            targets: self.known(targets(asked.targets)?, asked.everywhere, &[])?,
        };
        let space = asked.space.unwrap_or(GENERAL);
        let journal = self.journal()?;
        let meta = journal
            .collections()
            .create(&collection, &draft, CreatedBy::Operator, space)?;
        self.counted(&journal, &Address::Shared(collection), meta, nodes)
    }

    /// Changes what collection `address` says as the operator, while its
    /// row is at `expected`. A project's own memory takes text only, and a
    /// mirrored collection's row is its hub's.
    pub(crate) fn update(
        &self,
        address: &Address,
        expected: u64,
        changed: ChangedCollection,
        nodes: &Nodes,
    ) -> Result<CollectionView, AdminError> {
        let journal = self.journal()?;
        if let Address::Local(_) = address {
            let shared_field = [
                (SENSITIVE_FIELD, changed.sensitive.is_some()),
                (EVERYWHERE_FIELD, changed.everywhere.is_some()),
                (TARGETS_FIELD, changed.targets.is_some()),
            ]
            .into_iter()
            .find_map(|(field, given)| given.then_some(field));
            if let Some(field) = shared_field {
                return Err(AdminError::Invalid {
                    field,
                    message: LOCAL_TEXT_ONLY.to_owned(),
                });
            }
        }
        let row = self.row(&journal, address)?;
        if mirrors(&journal, address)? {
            return Err(AdminError::ReadOnly);
        }
        let patch = CollectionPatch {
            description: changed.description,
            belongs: changed.belongs,
            excludes: changed.excludes,
            sensitive: changed.sensitive,
            everywhere: changed.everywhere,
            targets: changed
                .targets
                .map(|asked| {
                    let everywhere = changed.everywhere.unwrap_or(row.everywhere);
                    self.known(targets(asked)?, everywhere, &row.targets)
                })
                .transpose()?,
        };
        match journal
            .collections()
            .update(&row.scope, expected, &patch, true)
        {
            Ok(meta) => self.counted(&journal, address, meta, nodes),
            Err(CollectionStoreError::Stale { .. }) => Err(self.stale(address, nodes)),
            Err(error) => Err(error.into()),
        }
    }

    fn project_database(&self) -> Result<SessionDatabase, AdminError> {
        SessionDatabase::open_state(&self.state.for_class(StateClass::Persistent))
            .map_err(|error| AdminError::Storage(error.to_string()))
    }

    pub(crate) fn target_projects(&self) -> Result<Value, AdminError> {
        self.project_database()?
            .project_registry()
            .atomically(|registry| {
                let mut aliases = BTreeMap::<ProjectId, Vec<ProjectId>>::new();
                for (alias, project) in registry.aliases()? {
                    aliases.entry(project).or_default().push(alias);
                }
                let projects: Vec<_> = registry
                    .list()?
                    .into_iter()
                    .map(|record| {
                        json!({
                            "id": record.id, "name": record.name, "description": record.description,
                            "aliases": aliases.remove(&record.id).unwrap_or_default()
                        })
                    })
                    .collect();
                Ok::<_, ProjectRegistryError>(json!({"projects": projects}))
            })
            .map_err(|error| AdminError::Storage(error.to_string()))
    }

    /// `targets` once each names a project this machine's registry holds,
    /// under its own id or one merged into another. A target `kept` holds
    /// already passes, so a project gone since does not block other changes,
    /// and a collection shown `everywhere` is left to refuse targets itself.
    fn known(
        &self,
        targets: Vec<Target>,
        everywhere: bool,
        kept: &[Target],
    ) -> Result<Vec<Target>, AdminError> {
        let mut asked = targets
            .iter()
            .filter(|target| !kept.contains(target))
            .peekable();
        if everywhere || asked.peek().is_none() {
            return Ok(targets);
        }
        let database = self.project_database()?;
        let registry = database.project_registry();
        for target in asked {
            if registry
                .get(target.project)
                .map_err(|error| AdminError::Storage(error.to_string()))?
                .is_none()
            {
                return Err(AdminError::Invalid {
                    field: TARGETS_FIELD,
                    message: unknown_project(target.project),
                });
            }
        }
        Ok(targets)
    }

    /// Collection `address` as it stands, without its notes.
    pub(crate) fn view(
        &self,
        address: &Address,
        nodes: &Nodes,
    ) -> Result<CollectionView, AdminError> {
        let journal = self.journal()?;
        let meta = self.row(&journal, address)?;
        self.counted(&journal, address, meta, nodes)
    }

    /// The refusal of a write that named a revision collection `address`
    /// left, with the collection as it stands.
    pub(crate) fn stale(&self, address: &Address, nodes: &Nodes) -> AdminError {
        match self.view(address, nodes) {
            Ok(current) => AdminError::StaleCollection(Box::new(current)),
            Err(error) => error,
        }
    }

    /// Whether shared collection `collection` has a row.
    pub(crate) fn holds(&self, collection: &Collection) -> Result<bool, AdminError> {
        Ok(self
            .journal()?
            .collections()
            .get(&collection.scope())?
            .is_some())
    }

    /// Has this machine's own sessions use shared `collection`, or hides it
    /// from them, as `used` says. True when this changed it.
    pub(crate) fn set_used_here(
        &self,
        collection: &Collection,
        used: bool,
    ) -> Result<bool, CollectionStoreError> {
        MemoryJournal::open(&self.state)?
            .collections()
            .set_used_here(&collection.scope(), used)
    }

    fn counted(
        &self,
        journal: &MemoryJournal,
        address: &Address,
        meta: CollectionMeta,
        nodes: &Nodes,
    ) -> Result<CollectionView, AdminError> {
        let (count, tokens) = self.totals(journal, address)?;
        Ok(Context::read(journal, nodes)?.view(address, meta, count, tokens))
    }

    fn totals(
        &self,
        journal: &MemoryJournal,
        address: &Address,
    ) -> Result<(usize, u64), AdminError> {
        let inventory = self.inventory(journal, address)?;
        Ok((inventory.len(), inventory.values().sum()))
    }

    fn inventory(
        &self,
        journal: &MemoryJournal,
        address: &Address,
    ) -> Result<HashMap<String, u64>, AdminError> {
        let scope = address.scope();
        let folder = self.folder(&scope)?;
        let path = folder.path();
        let mut inventory = HashMap::new();
        for stat in live_files(journal, &scope, &folder, || true)? {
            let key = path.join(&stat.name);
            let tokens = match cached(&key, &stat) {
                Some(tokens) => tokens,
                None => remember(
                    key,
                    &stat,
                    readable(&folder, &stat.name, stat.size)?.as_deref(),
                ),
            };
            if in_inventory(journal, &scope, &stat.name, tokens.is_some())? {
                inventory.insert(stat.name, tokens.unwrap_or_default());
            }
        }
        Ok(inventory)
    }

    fn folder(&self, scope: &str) -> Result<AnchoredDir, AdminError> {
        folder_of(&self.state, scope).ok_or(AdminError::NoCollection)
    }

    /// Note `name` of collection `address` as its file holds it.
    pub(crate) fn note(&self, address: &Address, name: &str) -> Result<NoteText, AdminError> {
        let journal = self.journal()?;
        let store = self.store(&journal, address)?;
        let name = note_name(name)?;
        for _ in 0..NOTE_READ_ATTEMPTS {
            store.reconcile()?;
            let entry = journal
                .live(store.scope(), &name)?
                .ok_or(AdminError::NoNote)?;
            let Some(body) = store.file(&name)? else {
                continue;
            };
            fault::reached(Fault::EditorRead).map_err(MemoryError::from)?;
            if journal_body(&body) == entry.body
                && journal
                    .live(store.scope(), &name)?
                    .is_some_and(|after| after.meta.seq == entry.meta.seq)
            {
                return Ok(NoteText {
                    note: note_view(&entry.meta, u64::from(estimate_tokens_cached(&body))),
                    body,
                });
            }
        }
        Err(AdminError::Refused(
            STALE_NOTE,
            STALE_KIND,
            StatusCode::CONFLICT,
        ))
    }

    /// Writes note `name` of collection `address` as `condition` allows,
    /// answering it and whether it is new.
    fn write_note(
        &self,
        address: &Address,
        name: &str,
        condition: NoteCondition,
        body: String,
    ) -> Result<(NoteText, bool), AdminError> {
        let journal = self.journal()?;
        let store = self.store(&journal, address)?;
        let name = note_name(name)?;
        store.reconcile()?;
        let live = journal.live(store.scope(), &name)?;
        let expected = match (condition, live) {
            (NoteCondition::Absent, None) => Holds::Absent,
            (NoteCondition::Absent, Some(entry)) => {
                return Err(AdminError::StaleNote(Some(entry.meta.seq)));
            }
            (NoteCondition::At(_), None) => return Err(AdminError::NoNote),
            (NoteCondition::At(revision), Some(entry)) if entry.meta.seq == revision => {
                Holds::Body(body_hash(&entry.body))
            }
            (NoteCondition::At(_), Some(entry)) => {
                return Err(AdminError::StaleNote(Some(entry.meta.seq)));
            }
        };
        let created = expected == Holds::Absent;
        change(&journal, &store, &name, expected, BodyChange::Write(body))?;
        Ok((self.note(address, &name)?, created))
    }

    /// Deletes note `name` of collection `address` on purpose while its
    /// live version is `expected`, so the delete syncs.
    fn delete_note(&self, address: &Address, name: &str, expected: u64) -> Result<(), AdminError> {
        let journal = self.journal()?;
        let store = self.store(&journal, address)?;
        let name = note_name(name)?;
        store.reconcile()?;
        let entry = journal
            .live(store.scope(), &name)?
            .ok_or(AdminError::NoNote)?;
        if entry.meta.seq != expected {
            return Err(AdminError::StaleNote(Some(entry.meta.seq)));
        }
        change(
            &journal,
            &store,
            &name,
            Holds::Body(body_hash(&entry.body)),
            BodyChange::Remove,
        )
    }

    /// Moves or deletes each note `bulk` names, the catalog at `expected`,
    /// answering what became of each.
    fn bulk(&self, expected: &str, bulk: Bulk) -> Result<Vec<BulkResult>, AdminError> {
        let journal = self.journal()?;
        let current = catalog_revision(&journal)?;
        if current != expected {
            return Err(AdminError::StaleCatalog(current));
        }
        let target = match &bulk.to {
            Some(to) => {
                let address = Address::parse(to).ok_or(AdminError::NoCollection)?;
                Some((self.store(&journal, &address)?, address))
            }
            None => None,
        };
        bulk
            .items
            .into_iter()
            .map(|item| {
                let (outcome, detail) =
                    match self.bulk_item(&journal, &item, target.as_ref(), bulk.review.as_ref()) {
                        Err(error @ AdminError::Refused(_, "stale_move_audience", _)) => return Err(error),
                        Ok(outcome) => (outcome, None),
                        Err(AdminError::NoCollection | AdminError::NoNote) => {
                            (Outcome::Missing, None)
                        }
                        Err(AdminError::Invalid { message, .. }) => {
                            (Outcome::Refused, Some(message))
                        }
                        Err(AdminError::StaleNote(_)) => (Outcome::Stale, None),
                        Err(error) => {
                            tracing::warn!(%error, collection = %item.collection, "a bulk memory change failed");
                            (Outcome::Refused, Some(NOT_CHANGED.to_owned()))
                        }
                    };
                if bulk.review.is_some() && outcome == Outcome::Moved {
                    fault::reached(Fault::ReviewedMoveTransferred).map_err(MemoryError::from)?;
                }
                Ok(BulkResult {
                    collection: item.collection,
                    name: item.name,
                    outcome,
                    detail,
                })
            })
            .collect()
    }

    fn bulk_item(
        &self,
        journal: &MemoryJournal,
        item: &BulkItem,
        target: Option<&(Arc<MemoryStore>, Address)>,
        review: Option<&reviewed_move::Review>,
    ) -> Result<Outcome, AdminError> {
        let address = Address::parse(&item.collection).ok_or(AdminError::NoCollection)?;
        let Some((target, to)) = target else {
            self.delete_note(&address, &item.name, item.revision)?;
            return Ok(Outcome::Deleted);
        };
        if address == *to {
            return Err(AdminError::Invalid {
                field: NAME_FIELD,
                message: SAME_COLLECTION.to_owned(),
            });
        }
        let store = self.store(journal, &address)?;
        let name = note_name(&item.name)?;
        match store.move_if(
            &name,
            target,
            &EntryOrigin::External,
            Some(item.revision),
            |locked| {
                review.is_none_or(|r| {
                    reviewed_move::token(locked, &address, to, &r.project)
                        .is_ok_and(|token| token == r.token)
                })
            },
        ) {
            Err(MemoryError::Journal(MemoryJournalError::StaleAudience)) => {
                Err(reviewed_move::changed())
            }
            Err(MemoryError::Journal(MemoryJournalError::StaleNote)) => Ok(Outcome::Stale),
            Ok(Some(_)) => Ok(Outcome::Moved),
            Ok(None) => Ok(Outcome::Missing),
            Err(MemoryError::Journal(MemoryJournalError::Taken { .. })) => Ok(Outcome::Taken),
            Err(MemoryError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                Ok(Outcome::Missing)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The store of collection `address`, which must have a row or, for a
    /// project, a notes folder: opening a global store gives it a row.
    fn store(
        &self,
        journal: &MemoryJournal,
        address: &Address,
    ) -> Result<Arc<MemoryStore>, AdminError> {
        let known = match address {
            _ if journal.collections().get(&address.scope())?.is_some() => true,
            Address::Local(project) => project_ids(&self.state)
                .map_err(MemoryError::from)?
                .contains(project),
            Address::Shared(_) => false,
        };
        if !known {
            return Err(AdminError::NoCollection);
        }
        match address {
            Address::Shared(collection) => Ok(MemoryStore::global(&self.state, collection)?),
            Address::Local(project) => {
                MemoryStore::project(&self.state, project)?.ok_or(AdminError::NoCollection)
            }
        }
    }

    fn row(
        &self,
        journal: &MemoryJournal,
        address: &Address,
    ) -> Result<CollectionMeta, AdminError> {
        if let Address::Local(_) = address {
            self.store(journal, address)?;
        }
        journal
            .collections()
            .get(&address.scope())?
            .ok_or(AdminError::NoCollection)
    }
}

/// What a view of a collection needs beyond its row.
struct Context<'a> {
    nodes: &'a Nodes,
    generations: BTreeMap<String, String>,
    members: BTreeMap<String, BTreeSet<String>>,
    mirrored: BTreeMap<String, String>,
    folders: BoundFolders,
}

impl<'a> Context<'a> {
    fn read(journal: &MemoryJournal, nodes: &'a Nodes) -> Result<Self, AdminError> {
        let mut members: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (collection, node) in journal.sync_shared()? {
            members.entry(collection).or_default().insert(node);
        }
        Ok(Self {
            nodes,
            generations: journal.collections().generations()?,
            members,
            mirrored: journal.accepted_collections()?.into_iter().collect(),
            folders: bound_folders(journal)?.0,
        })
    }

    fn view(
        &self,
        address: &Address,
        meta: CollectionMeta,
        note_count: usize,
        tokens: u64,
    ) -> CollectionView {
        let (project, members, mirrored_from) = match address {
            Address::Local(project) => (Some(project.clone()), Vec::new(), None),
            Address::Shared(collection) => (
                None,
                self.members
                    .get(collection.as_str())
                    .into_iter()
                    .flatten()
                    .map(|id| {
                        self.nodes.get(id).cloned().unwrap_or_else(|| NodeView {
                            id: id.clone(),
                            label: id.clone(),
                            online: false,
                            memory_allowed: false,
                        })
                    })
                    .collect(),
                self.mirrored.get(collection.as_str()).cloned(),
            ),
        };
        CollectionView {
            id: address.to_string(),
            generation: self.generations.get(&meta.scope).cloned(),
            project_id: project
                .as_deref()
                .and_then(|project| self.folders.keeper(project, None)),
            project,
            meta,
            note_count,
            tokens,
            members,
            mirrored_from,
        }
    }
}

/// The folders that are bound to a project, none while there is only General,
/// and the spaces.
fn bound_folders(journal: &MemoryJournal) -> Result<(BoundFolders, SpaceTree), AdminError> {
    let registry = journal.project_registry();
    BoundFolders::with_spaces(&journal.spaces(), || BoundFolders::read(&registry))
        .map_err(|error| AdminError::Storage(error.to_string()))
}

fn catalog_rows(
    journal: &MemoryJournal,
) -> Result<impl Iterator<Item = (Address, CollectionMeta)>, AdminError> {
    Ok(journal
        .collections()
        .list_shared()?
        .into_iter()
        .chain(journal.collections().list()?.into_iter().filter(is_local))
        .filter_map(|meta| Some((Address::of_scope(&meta.scope)?, meta))))
}

fn is_local(meta: &CollectionMeta) -> bool {
    meta.kind == CollectionKind::Local
}

/// Whether this machine mirrors collection `address` from a hub.
fn mirrors(journal: &MemoryJournal, address: &Address) -> Result<bool, AdminError> {
    Ok(match address {
        Address::Shared(collection) => journal.mirrors(collection.as_str())?,
        Address::Local(_) => false,
    })
}

/// A digest of every row's revision, whether this machine uses it, and
/// every membership, which moves whenever a collection comes, goes or
/// changes, or its members do.
fn catalog_revision(journal: &MemoryJournal) -> Result<String, AdminError> {
    let mut digest = Sha256::new();
    for meta in journal.collections().list()? {
        digest.update(format!(
            "{}\0{}\0{}\n",
            meta.scope, meta.revision, meta.used_here
        ));
    }
    for (collection, node) in journal.sync_shared()? {
        digest.update(format!("{collection}\0{node}\n"));
    }
    Ok(digest.finalize()[..CATALOG_DIGEST_BYTES]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn live_files(
    journal: &MemoryJournal,
    scope: &str,
    folder: &AnchoredDir,
    visit: impl FnMut() -> bool,
) -> Result<Vec<MemoryFileStat>, AdminError> {
    let mut skipped = journal.pending(scope)?;
    skipped.extend(
        journal
            .forget_intents(scope)?
            .into_iter()
            .map(|intent| intent.name),
    );
    let mut files = folder
        .list_while(visit)
        .map_err(MemoryError::from)?
        .unwrap_or_default();
    files.retain(|file| file.size <= MAX_ENTRY_BODY_BYTES as u64 && !skipped.contains(&file.name));
    Ok(files)
}

fn readable(folder: &AnchoredDir, name: &str, limit: u64) -> Result<Option<String>, AdminError> {
    #[cfg(test)]
    BODY_READS.update(|n| n + 1);
    match folder.read(name, limit.min(MAX_ENTRY_BODY_BYTES as u64)) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidData
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::PermissionDenied
                    | io::ErrorKind::FileTooLarge
                    | io::ErrorKind::IsADirectory
            ) =>
        {
            Ok(None)
        }
        result => Ok(result.map_err(MemoryError::from)?),
    }
}

fn cached(path: &Path, stat: &MemoryFileStat) -> Option<Option<u64>> {
    ESTIMATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(path)
        .filter(|e| (e.size, e.modified_ms) == (stat.size, stat.modified_ms))
        .map(|e| e.tokens)
}

fn remember(key: PathBuf, stat: &MemoryFileStat, body: Option<&str>) -> Option<u64> {
    let tokens = body.map(|s| u64::from(estimate_tokens_cached(s)));
    ESTIMATES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .put(
            key,
            Estimate {
                size: stat.size,
                modified_ms: stat.modified_ms,
                tokens,
            },
        );
    tokens
}

// A present file is a note if it is readable text or the journal already
// knows it as live. Unreadable notes have no searchable body or token estimate.
fn in_inventory(
    journal: &MemoryJournal,
    scope: &str,
    name: &str,
    readable: bool,
) -> Result<bool, AdminError> {
    Ok(readable || journal.has_live_note(scope, name)?)
}

fn note_view(meta: &EntryMeta, tokens: u64) -> NoteView {
    NoteView {
        name: meta.name.clone(),
        tokens,
        revision: meta.seq,
        updated_ms: meta.created_ms,
        origin: NoteOrigin::from(&meta.origin),
        model: meta.provenance.model.clone(),
    }
}

pub(crate) fn unknown_project(project: ProjectId) -> String {
    format!("No project `{project}` on this machine")
}

fn targets(values: Vec<Value>) -> Result<Vec<Target>, AdminError> {
    values
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()
        .map_err(|_| AdminError::Invalid {
            field: TARGETS_FIELD,
            message: INVALID_TARGETS.to_owned(),
        })
}

/// Changes note `name` of `store` as the operator, provided it still holds
/// `expected`, on disk as in the journal.
fn change(
    journal: &MemoryJournal,
    store: &MemoryStore,
    name: &str,
    expected: Holds,
    body: BodyChange,
) -> Result<(), AdminError> {
    let group = ChangeGroup {
        changes: vec![NoteChange {
            name: name.to_owned(),
            expected: Expected {
                body: expected,
                cues: None,
            },
            body,
            cues: None,
            verified: None,
        }],
        origin: EntryOrigin::External,
        provenance: Provenance::default(),
        ledger: Ledger::Silent,
        now_ms: now_ms(),
    };
    match store.apply_group(&group)? {
        Some(_) => Ok(()),
        None => Err(AdminError::StaleNote(
            journal
                .live(store.scope(), name)?
                .map(|entry| entry.meta.seq),
        )),
    }
}

pub(crate) fn parsed<T: DeserializeOwned>(body: &[u8]) -> Result<T, AdminError> {
    serde_json::from_slice(body)
        .map_err(|error| AdminError::InvalidBody(format!("{INVALID_BODY}: {error}")))
}

pub(crate) fn address(id: &str) -> Result<Address, AdminError> {
    Address::parse(id).ok_or(AdminError::NoCollection)
}

fn counter(headers: &HeaderMap, texts: (&'static str, &'static str)) -> Result<u64, AdminError> {
    if_match_counter(headers).map_err(|unmet| AdminError::Precondition { unmet, texts })
}

/// The catalog revision a write names in `If-Match`.
pub(crate) fn catalog_match(headers: &HeaderMap) -> Result<String, AdminError> {
    if_match(headers)
        .map(str::to_owned)
        .map_err(|unmet| AdminError::Precondition {
            unmet,
            texts: (CATALOG_REVISION_REQUIRED, STALE_CATALOG),
        })
}

/// The revision of a collection's row a write names in `If-Match`.
pub(crate) fn collection_match(headers: &HeaderMap) -> Result<u64, AdminError> {
    counter(headers, (COLLECTION_REVISION_REQUIRED, STALE_COLLECTION))
}

fn note_condition(headers: &HeaderMap) -> Result<NoteCondition, AdminError> {
    if let Some(value) = headers.get(IF_NONE_MATCH) {
        return match value.as_bytes() == ANY_REVISION.as_bytes() {
            true => Ok(NoteCondition::Absent),
            false => Err(AdminError::InvalidBody(INVALID_CONDITION.to_owned())),
        };
    }
    counter(headers, (NOTE_REVISION_REQUIRED, STALE_NOTE)).map(NoteCondition::At)
}

/// Runs `work` off the runtime's workers, through `guard` when a managing
/// hub let the request in.
pub(crate) async fn blocking<T: Send + 'static>(
    guard: Option<ManageGuard>,
    work: impl FnOnce() -> Result<T, AdminError> + Send + 'static,
) -> Result<T, AdminError> {
    let run = move || match guard {
        Some(guard) => guard.commit(work)?,
        None => work(),
    };
    task::spawn_blocking(run)
        .await
        .unwrap_or_else(|error| Err(AdminError::Storage(error.to_string())))
}

pub(crate) fn answered<T: Serialize>(answer: Result<T, AdminError>) -> Response {
    match answer {
        Ok(value) => Json(value).into_response(),
        Err(error) => error.into_response(),
    }
}

/// `GET …/collections`: every collection, with the catalog's revision as
/// its `ETag`.
pub(crate) async fn list(admin: MemoryAdmin, nodes: Nodes) -> Response {
    match blocking(None, move || admin.catalog(&nodes)).await {
        Ok(catalog) => with_etag(&catalog.revision.clone(), Json(catalog)),
        Err(error) => error.into_response(),
    }
}

/// `GET …/collections/{collection}`: the collection with its notes, its
/// row's revision as the `ETag`.
pub(crate) async fn read(admin: MemoryAdmin, nodes: Nodes, id: String) -> Response {
    let answer = blocking(None, move || admin.detail(&address(&id)?, &nodes)).await;
    match answer {
        Ok(detail) => with_etag(&detail.collection.meta.revision.to_string(), Json(detail)),
        Err(error) => error.into_response(),
    }
}

/// `PATCH …/collections/{collection}` at the revision `If-Match` names.
pub(crate) async fn change_collection(
    admin: MemoryAdmin,
    guard: Option<ManageGuard>,
    nodes: Nodes,
    id: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let answer = blocking(guard, move || {
        let expected = collection_match(&headers)?;
        admin.update(&address(&id)?, expected, parsed(&body)?, &nodes)
    })
    .await;
    match answer {
        Ok(view) => with_etag(&view.meta.revision.to_string(), Json(view)),
        Err(error) => error.into_response(),
    }
}

/// `GET …/notes/{name}`: the note's text, its revision as the `ETag`.
pub(crate) async fn read_note(admin: MemoryAdmin, id: String, name: String) -> Response {
    match blocking(None, move || admin.note(&address(&id)?, &name)).await {
        Ok(note) => with_etag(&note.note.revision.to_string(), Json(note)),
        Err(error) => error.into_response(),
    }
}

/// `PUT …/notes/{name}`: writes the note over the revision `If-Match`
/// names, or creates it with `If-None-Match: *`.
pub(crate) async fn write_note(
    admin: MemoryAdmin,
    guard: Option<ManageGuard>,
    id: String,
    name: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let answer = blocking(guard, move || {
        let condition = note_condition(&headers)?;
        let WrittenNote { body } = parsed(&body)?;
        admin.write_note(&address(&id)?, &name, condition, body)
    })
    .await;
    match answer {
        Ok((note, created)) => {
            let status = match created {
                true => StatusCode::CREATED,
                false => StatusCode::OK,
            };
            with_etag(&note.note.revision.to_string(), (status, Json(note)))
        }
        Err(error) => error.into_response(),
    }
}

/// `DELETE …/notes/{name}` at the revision `If-Match` names.
pub(crate) async fn delete_note(
    admin: MemoryAdmin,
    guard: Option<ManageGuard>,
    id: String,
    name: String,
    headers: HeaderMap,
) -> Response {
    let answer = blocking(guard, move || {
        let expected = counter(&headers, (NOTE_REVISION_REQUIRED, STALE_NOTE))?;
        admin.delete_note(&address(&id)?, &name, expected)
    })
    .await;
    match answer {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => error.into_response(),
    }
}

/// `POST …/bulk` at the catalog revision `If-Match` names.
pub(crate) async fn bulk(
    admin: MemoryAdmin,
    guard: Option<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let answer = blocking(guard, move || {
        let expected = catalog_match(&headers)?;
        let bulk: Bulk = parsed(&body)?;
        let names: BTreeSet<(&str, &str)> = bulk
            .items
            .iter()
            .map(|item| (item.collection.as_str(), item.name.as_str()))
            .collect();
        let valid = (1..=MAX_BULK_ITEMS).contains(&bulk.items.len())
            && names.len() == bulk.items.len()
            && (bulk.action == BulkKind::Move) == bulk.to.is_some()
            && (bulk.review.is_none() || bulk.action == BulkKind::Move);
        if !valid {
            return Err(AdminError::InvalidBody(INVALID_BULK.clone()));
        }
        admin
            .bulk(&expected, bulk)
            .map(|results| BulkReply { results })
    })
    .await;
    answered(answer)
}

/// `POST …/collections`: a new shared collection, made by the operator.
pub(crate) async fn create(admin: MemoryAdmin, nodes: Nodes, body: Bytes) -> Response {
    let answer = blocking(None, move || admin.create(parsed(&body)?, &nodes)).await;
    match answer {
        Ok(view) => with_etag(
            &view.meta.revision.to_string(),
            (StatusCode::CREATED, Json(view)),
        ),
        Err(error) => error.into_response(),
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::{Address, MemoryAdmin};
    use caudra_agent::memory::store::MemoryStore;
    use caudra_storage::StateDir;
    use caudra_storage::fault::{self, Fault};
    use caudra_storage::memory_collections::Collection;
    use caudra_storage::memory_journal::EntryOrigin;
    use std::io;
    use tempfile::tempdir;
    use test_case::test_case;

    const NOTE: &str = "note.md";
    #[test_case("first", "second" ; "concurrent_edit")]
    fn editor_reads_the_body_at_the_revision_it_returns(before: &str, after: &'static str) {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_owned());
        let key = Collection::fallback();
        let store = MemoryStore::global(&state, &key).unwrap();
        let seq = store
            .write(NOTE, before, &EntryOrigin::External)
            .unwrap()
            .unwrap();
        fault::at(Fault::EditorRead, move || {
            store
                .write(NOTE, after, &EntryOrigin::External)
                .map(drop)
                .map_err(io::Error::other)
        });
        let read = MemoryAdmin::new(state)
            .note(&Address::Shared(key), NOTE)
            .unwrap();
        assert_eq!((read.note.revision, read.body.as_str()), (seq + 1, after));
    }
}
