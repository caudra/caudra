//! `/api/hub-library`: the skills, system prompt profiles and commands the
//! hub keeps, kept by [`super::HubLibrary`], which `/api/hub-assignments`
//! gives the nodes it manages and the hub itself, beside the hub's own,
//! `own:<kind>:<name>`, read from the directories its sessions read, which
//! go to nodes only. `GET` lists every entry with who holds it,
//! `GET /api/hub-library/entries/{id}` reads one with its files,
//! `POST /api/hub-library/entries` with `If-None-Match: *` adds one, and
//! `PUT` and `DELETE` there replace or rename one and delete one, each at
//! the revision of its kind, name and files it read in `If-Match`: for an
//! own entry, its file. A delete takes the entry off every holder, and a
//! rename of an own entry moves its holders to the new id.
//! `PUT /api/hub-library/entries/{id}/all-nodes` switches whether every
//! node the hub manages holds an entry, at the library's revision.
//! `POST /api/hub-library/import` copies one of a node's own entries into
//! the library through the node's manage API, or over an entry it keeps.
//! `POST /api/hub-library/bulk` assigns, unassigns, switches or deletes
//! many entries at once, and `POST /api/library/unpack` reads an upload
//! into proposed entries.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Bytes, to_bytes};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use caudra_agent::library::notify_library_changed;
use caudra_link::LinkError;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::id::LibraryEntryId;
use futures_util::{StreamExt, stream};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use super::hub_assignments::{MAX_NAME_BYTES, NodeOutcome, Outcome, SameName, change_library};
use super::hub_credentials::{Failure, NODES_AT_ONCE, StoreError, Tenures, tenures, unreadable};
use super::hub_env::{INVALID_BODY_KIND, NAME_CONFLICT_KIND, TOO_MANY_KIND};
use super::library_store::{
    Catalog, LibraryConflict, LibraryEntry, LibraryStoreError, Listing, MAX_ENTRIES, Problem,
    SYMLINK_PROBLEM, Source, Stored, TOO_LARGE_PROBLEM, own_conflict,
};
use super::library_sync::SyncReports;
use super::{LinkHub, blocking, library_unpack};
use crate::auth::Principal;
use crate::manage::library::mirror::read_manifest;
use crate::manage::library::store::{
    self, EntryFile, Kind, LibraryError, MAX_ENTRY_ID_BYTES, MAX_SKILL_BYTES, OwnId, Precondition,
    SaveRequest, revision_of,
};
use crate::manage::library::{
    FileReply, LIBRARY_PATH, SaveBody, SentFile, decoded, file_reply, library_error_kind,
    library_refused, precondition,
};
use crate::node::{Caller, SELF_NODE};
use crate::precondition::{
    REVISION_REQUIRED_KIND, STALE_KIND, if_match, if_match_counter, refused, with_etag,
};
use crate::routes::{AppState, get_from_node};

pub(crate) const HUB_LIBRARY_PATH: &str = "/api/hub-library";
pub(crate) const HUB_LIBRARY_ENTRIES_PATH: &str = "/api/hub-library/entries";
pub(crate) const HUB_LIBRARY_ENTRY_PATH: &str = "/api/hub-library/entries/{id}";
pub(crate) const HUB_LIBRARY_ALL_NODES_PATH: &str = "/api/hub-library/entries/{id}/all-nodes";
pub(crate) const HUB_LIBRARY_IMPORT_PATH: &str = "/api/hub-library/import";
pub(crate) const HUB_LIBRARY_BULK_PATH: &str = "/api/hub-library/bulk";
/// Why a request names no entry the library keeps, or a change gives an id
/// the library keeps under another kind.
pub(crate) const UNKNOWN_ENTRY_KIND: &str = "unknown_entry";
/// Why an import read nothing usable from the node.
pub(crate) const NODE_REPLY_KIND: &str = "node_reply";
/// Why a skill and a command may not share a name: a session lists the
/// skill `hub:<name>` in place of the command `/hub:<name>`.
pub(crate) const SKILL_COMMAND_CLASH_KIND: &str = "skill_command_clash";
/// Why the hub does not hold one of its own entries as a hub entry: it
/// uses its own copy already.
pub(crate) const OWN_ENTRY_KIND: &str = "own_entry";
pub(crate) const SKILL_COMMAND_CLASH: &str = "A skill and a command in the hub library cannot share a name, because a session would offer the skill in place of the command";
/// A skill at its limit, in base64, with room for the JSON around it.
const WRITE_BODY_LIMIT: usize = 2 * MAX_SKILL_BYTES as usize;
/// How long an import waits for the node's entry.
const IMPORT_WITHIN: Duration = Duration::from_secs(20);
/// How long an assignment waits for each holder's own library, which only
/// warns.
const SAME_NAME_WITHIN: Duration = Duration::from_secs(5);
const UNKNOWN_ENTRY: &str = "The hub library keeps no entry by that id";
const NAME_CONFLICT: &str = "The hub library keeps another entry of this kind and name";
/// What a path to a node's own entry is resolved against, to encode it.
const NODE_PATH_BASE: &str = "http://node/";
const PATH_SEPARATOR: char = '/';
const TOO_MANY: &str = "The hub library keeps at most 1024 entries";
const TOO_MANY_ALL_NODES: &str = "At most 1024 entries go to every node the hub manages";
const CREATE_REQUIRED: &str = "Send If-None-Match: * to add an entry";
const REVISION_REQUIRED: &str = "Send the revision the entry was read at in If-Match";
const STALE: &str = "The entry changed since it was read. Read it again and make the change again";
const LIBRARY_REVISION_REQUIRED: &str = "Send the ETag the hub library was read with in If-Match";
const LIBRARY_STALE: &str =
    "The hub library changed since it was read, so nothing was saved. Read it again";
const INVALID_BODY: &str = "Send the fields this route takes, as JSON";
const NODE_REPLY: &str = "The node answered with an entry the hub could not read";
const INTO_ALL_NODES: &str =
    "An import into an entry keeps its All managed nodes switch, so it takes no all_nodes";
/// The most ids one bulk action names.
const MAX_BULK_IDS: usize = 1024;
/// The most entries and holders, multiplied, one bulk assign or unassign
/// names.
const MAX_BULK_ASSIGNMENTS: usize = 16_384;
const INVALID_BULK: &str = "Send {\"action\": \"assign\", \"unassign\", \"all_nodes_on\", \"all_nodes_off\" or \"delete\", \"ids\": [...]}: 1 to 1024 ids, each once, with \"holders\" to assign or unassign, at most 16384 entries and holders multiplied, and \"revisions\" with each id's revision to delete";
const BULK_REFUSED: &str = "A holder did not take the change, as holders says";

pub(crate) fn routes() -> Router<Arc<AppState>> {
    let limit = || DefaultBodyLimit::max(WRITE_BODY_LIMIT);
    Router::new()
        .route(HUB_LIBRARY_PATH, get(read_library))
        .route(HUB_LIBRARY_ENTRIES_PATH, post(create).layer(limit()))
        .route(
            HUB_LIBRARY_ENTRY_PATH,
            get(read_entry)
                .merge(put(replace).layer(limit()))
                .delete(remove),
        )
        .route(HUB_LIBRARY_ALL_NODES_PATH, put(switch_all_nodes))
        .route(HUB_LIBRARY_IMPORT_PATH, post(import))
        .route(HUB_LIBRARY_BULK_PATH, post(bulk))
        .merge(library_unpack::routes())
}

/// How far a holder is with an entry: `current` once it holds the entry's
/// revision, `failed` while it could not take it, `pending` until then,
/// `offline` while a node the hub manages has no library channel open, and
/// `withheld` while the entry has a problem, which the hub sends to none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HolderStatus {
    Current,
    Failed,
    Pending,
    Offline,
    Withheld,
}

/// Why a holder holds an entry: it was given it, or the entry goes to
/// every node the hub manages. One given it says `assigned` either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Via {
    Assigned,
    AllNodes,
}

#[derive(Debug, Serialize)]
pub(crate) struct HolderReply {
    /// A node id, or `self` for the hub.
    pub holder: String,
    pub status: HolderStatus,
    /// Why the holder could not take the entry, when it `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub via: Via,
}

#[derive(Debug, Serialize)]
pub(crate) struct ListedEntry {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub revision: String,
    pub source: Source,
    /// Every node the hub manages holds it, those that link later too.
    pub all_nodes: bool,
    /// Why the hub sends it to no node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
    pub holders: Vec<HolderReply>,
}

#[derive(Serialize)]
struct LibraryReply {
    revision: String,
    entries: Vec<ListedEntry>,
}

#[derive(Serialize)]
struct EntryReply {
    #[serde(flatten)]
    entry: ListedEntry,
    files: Vec<FileReply>,
}

#[derive(Serialize)]
struct RemovedReply {
    /// The holders it was taken off.
    withdrawn: Vec<String>,
}

#[derive(Serialize)]
struct AllNodesReply {
    #[serde(flatten)]
    entry: ListedEntry,
    /// The library's revision after the switch, also its `ETag`.
    library_revision: String,
    /// The managed nodes that keep an entry of their own of its kind and
    /// name, once it goes to every node.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    same_name_on_node: Vec<SameName>,
}

fn on() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewEntry {
    kind: Kind,
    name: String,
    files: Vec<SentFile>,
    /// Whether every node the hub manages holds it.
    #[serde(default = "on")]
    all_nodes: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    node: String,
    kind: Kind,
    /// The node's own entry's name.
    name: String,
    /// The name the library keeps it under instead.
    #[serde(default)]
    rename: Option<String>,
    /// Whether every node the hub manages holds a new entry, by default
    /// yes. An import `into` an entry keeps its switch, so it takes none.
    #[serde(default)]
    all_nodes: Option<bool>,
    /// The entry the import replaces, which keeps its id, holders and
    /// switch, and its name unless `rename` names another.
    #[serde(default)]
    into: Option<ImportTarget>,
}

/// An entry an import replaces, at the revision it was read at.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportTarget {
    id: String,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllNodes {
    on: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BulkAction {
    Assign,
    Unassign,
    AllNodesOn,
    AllNodesOff,
    Delete,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bulk {
    action: BulkAction,
    ids: Vec<String>,
    /// Node ids, or `self` for the hub, to assign or unassign.
    #[serde(default)]
    holders: Vec<String>,
    /// The revision each entry to delete was read at, by id.
    #[serde(default)]
    revisions: BTreeMap<String, String>,
}

impl Bulk {
    /// Whether it names 1 to [`MAX_BULK_IDS`] ids, each once; holders, each
    /// once, exactly when it assigns or unassigns, at most
    /// [`MAX_BULK_ASSIGNMENTS`] with the ids; and a revision for each id
    /// exactly when it deletes.
    fn is_valid(&self) -> bool {
        let assigning = matches!(self.action, BulkAction::Assign | BulkAction::Unassign);
        let deleting = self.action == BulkAction::Delete;
        let unique = |items: &[String]| items.iter().collect::<BTreeSet<_>>().len() == items.len();
        (1..=MAX_BULK_IDS).contains(&self.ids.len())
            && unique(&self.ids)
            && self.ids.iter().all(|id| id.len() <= MAX_ENTRY_ID_BYTES)
            && assigning != self.holders.is_empty()
            && unique(&self.holders)
            && self
                .holders
                .iter()
                .all(|holder| holder.len() <= MAX_NAME_BYTES)
            && self.ids.len() * self.holders.len() <= MAX_BULK_ASSIGNMENTS
            && match deleting {
                true => {
                    self.revisions.len() == self.ids.len()
                        && self.ids.iter().all(|id| self.revisions.contains_key(id))
                }
                false => self.revisions.is_empty(),
            }
    }
}

#[derive(Serialize)]
struct BulkReply {
    results: Vec<BulkResult>,
    /// Each entry assigned or switched to every node, with the holders it
    /// reached that keep an entry of their own of its kind and name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    same_name_on_node: Vec<SameName>,
    /// The library's revision after, also its `ETag`.
    library_revision: String,
}

/// What a bulk action did for one id.
#[derive(Serialize)]
struct BulkResult {
    id: String,
    ok: bool,
    /// Why it failed: the code a holder refused it with, for an assignment.
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// What an assign or unassign did for each holder.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    holders: Vec<HolderOutcome>,
    /// The holders a delete took it off.
    #[serde(skip_serializing_if = "Option::is_none")]
    withdrawn: Option<Vec<String>>,
    /// A delete of one of the hub's own entries deleted its file on the hub.
    #[serde(skip_serializing_if = "is_false")]
    file_deleted: bool,
}

#[derive(Serialize)]
struct HolderOutcome {
    holder: String,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}

impl BulkResult {
    fn done(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            ok: true,
            kind: None,
            error: None,
            holders: Vec::new(),
            withdrawn: None,
            file_deleted: false,
        }
    }

    fn failed(id: &str, kind: &str, error: &str) -> Self {
        Self {
            ok: false,
            kind: Some(kind.to_owned()),
            error: Some(error.to_owned()),
            ..Self::done(id)
        }
    }

    /// `failure` as the result of id `id`, or the failure itself when the
    /// hub could not read what it keeps, which fails the whole action.
    fn refused(id: &str, failure: LibraryFailure) -> Result<Self, LibraryFailure> {
        let (kind, error) = match &failure {
            LibraryFailure::Refused(_, kind, message) => (*kind, (*message).to_owned()),
            LibraryFailure::Entry(error) => (library_error_kind(error).1, error.to_string()),
            LibraryFailure::NameConflict(_) => (NAME_CONFLICT_KIND, NAME_CONFLICT.to_owned()),
            LibraryFailure::SkillCommandClash(_) => {
                (SKILL_COMMAND_CLASH_KIND, SKILL_COMMAND_CLASH.to_owned())
            }
            LibraryFailure::Problem(problem) => (problem.kind, problem.message.clone()),
            LibraryFailure::Unreadable(_) | LibraryFailure::Assignments(_) => return Err(failure),
        };
        Ok(Self::failed(id, kind, &error))
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

/// The files of one entry as a node's `manage/library` reads it.
#[derive(Deserialize)]
struct NodeEntry {
    files: Vec<NodeFile>,
}

#[derive(Deserialize)]
struct NodeFile {
    path: String,
    content: String,
    binary: bool,
    executable: bool,
}

/// The names of a node's own entries, as its `manage/library` lists them.
#[derive(Deserialize)]
struct NodeLibrary {
    skills: NodeListing,
    profiles: NodeListing,
    commands: NodeListing,
}

#[derive(Deserialize)]
struct NodeListing {
    own: Vec<NodeEntryName>,
}

#[derive(Deserialize)]
struct NodeEntryName {
    name: String,
}

enum LibraryFailure {
    Refused(StatusCode, &'static str, &'static str),
    Entry(LibraryError),
    /// The entry of the kind and name that holds it.
    NameConflict(String),
    /// The skill or command of the name that holds it.
    SkillCommandClash(String),
    /// Why the hub sends the entry to no node.
    Problem(Problem),
    Unreadable(String),
    /// A change of the hub's assignments that did not apply.
    Assignments(Failure),
}

impl IntoResponse for LibraryFailure {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(status, kind, message) => refused(status, message, kind),
            Self::Entry(error) => library_refused(&error),
            Self::NameConflict(id) => conflict(NAME_CONFLICT, NAME_CONFLICT_KIND, &id),
            Self::SkillCommandClash(id) => {
                conflict(SKILL_COMMAND_CLASH, SKILL_COMMAND_CLASH_KIND, &id)
            }
            Self::Problem(problem) => (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": problem.message,
                    "kind": problem.kind,
                    "id": problem.id,
                })),
            )
                .into_response(),
            Self::Unreadable(error) => unreadable(&error),
            Self::Assignments(failure) => failure.into_response(),
        }
    }
}

fn conflict(message: &str, kind: &str, id: &str) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({ "error": message, "kind": kind, "id": id })),
    )
        .into_response()
}

impl From<LibraryError> for LibraryFailure {
    fn from(error: LibraryError) -> Self {
        Self::Entry(error)
    }
}

impl From<LibraryStoreError> for LibraryFailure {
    fn from(error: LibraryStoreError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<StoreError> for LibraryFailure {
    fn from(error: StoreError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl From<LinkError> for LibraryFailure {
    fn from(error: LinkError) -> Self {
        Self::Unreadable(error.to_string())
    }
}

fn unknown() -> LibraryFailure {
    LibraryFailure::Refused(StatusCode::NOT_FOUND, UNKNOWN_ENTRY_KIND, UNKNOWN_ENTRY)
}

fn stale() -> LibraryFailure {
    LibraryFailure::Refused(StatusCode::PRECONDITION_FAILED, STALE_KIND, STALE)
}

fn library_stale() -> LibraryFailure {
    LibraryFailure::Refused(StatusCode::PRECONDITION_FAILED, STALE_KIND, LIBRARY_STALE)
}

fn invalid_body() -> Response {
    refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND)
}

/// Refuses a name `conflict` says another entry holds.
fn free(conflict: Option<LibraryConflict>) -> Result<(), LibraryFailure> {
    match conflict {
        None => Ok(()),
        Some(LibraryConflict::Name(id)) => Err(LibraryFailure::NameConflict(id)),
        Some(LibraryConflict::SkillCommandClash(id)) => Err(LibraryFailure::SkillCommandClash(id)),
    }
}

/// Has every node the hub manages hold entry `id`, refused once
/// [`MAX_ENTRIES`] do.
fn give_all_nodes(stored: &mut Stored, id: &str) -> Result<(), LibraryFailure> {
    if !stored.all_nodes.contains(id) && stored.all_nodes.len() >= MAX_ENTRIES {
        return Err(LibraryFailure::Refused(
            StatusCode::CONFLICT,
            TOO_MANY_KIND,
            TOO_MANY_ALL_NODES,
        ));
    }
    stored.all_nodes.insert(id.to_owned());
    Ok(())
}

/// Runs `answer` off the runtime's workers with the hub's links.
async fn answered(
    state: &AppState,
    answer: impl FnOnce(&LinkHub) -> Result<Response, LibraryFailure> + Send + 'static,
) -> Response {
    let links = match super::api::links(state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    match blocking(move || answer(&links)).await {
        Ok(Ok(response)) => response,
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

/// The library as it reads now, once each own entry no longer read, as
/// one renamed or deleted outside Caudra, is taken off its holders and
/// every node: they see it withdrawn.
pub(super) fn library_catalog(links: &LinkHub) -> Result<Catalog, LibraryStoreError> {
    let catalog = links.hub_library.catalog()?;
    if gone(links, &catalog)?.is_empty() {
        return Ok(catalog);
    }
    let _own = links.hub_library.own_edits();
    let catalog = links.hub_library.catalog()?;
    let gone = gone(links, &catalog)?;
    if gone.is_empty() {
        return Ok(catalog);
    }
    for id in &gone {
        links.hub_credentials.withdraw_library(id)?;
    }
    links.hub_library.save(|stored| {
        stored.all_nodes.retain(|id| !gone.contains(id));
        Ok::<(), LibraryStoreError>(())
    })?;
    tracing::info!(entries = ?gone, "took the hub's own entries that are gone off every holder");
    links.hub_library.announce();
    links.hub_library.catalog()
}

/// The ids of the hub's own entries a holder holds, or every node, that
/// `catalog` no longer lists.
fn gone(links: &LinkHub, catalog: &Catalog) -> Result<BTreeSet<String>, LibraryStoreError> {
    Ok(links
        .hub_credentials
        .library_held()?
        .into_iter()
        .chain(catalog.stored.all_nodes.iter().cloned())
        .filter(|id| OwnId::parse(id).is_some() && catalog.own_entry(id).is_none())
        .collect())
}

/// `GET /api/hub-library`, with the library's revision in `ETag`.
async fn read_library(State(state): State<Arc<AppState>>) -> Response {
    answered(&state, |links| {
        let catalog = library_catalog(links)?;
        let holding = Holding::read(links)?;
        let reply = LibraryReply {
            revision: catalog.stored.revision.to_string(),
            entries: catalog
                .entries()
                .map(|listing| holding.listed(&catalog, listing))
                .collect(),
        };
        Ok(with_etag(&reply.revision.clone(), Json(reply)))
    })
    .await
}

/// `GET /api/hub-library/entries/{id}`, with the entry's revision in `ETag`.
/// An own entry that is or holds a symbolic link, or is past its limits,
/// is refused with its problem.
async fn read_entry(State(state): State<Arc<AppState>>, UrlPath(id): UrlPath<String>) -> Response {
    answered(&state, move |links| {
        let catalog = library_catalog(links)?;
        let listing = catalog.entry(&id).ok_or_else(unknown)?;
        let files = match catalog.own_entry(&id) {
            Some(own) => match &own.problem {
                Some(problem) if [SYMLINK_PROBLEM, TOO_LARGE_PROBLEM].contains(&problem.kind) => {
                    return Err(LibraryFailure::Problem(problem.clone()));
                }
                _ => own.files.clone(),
            },
            None => links.hub_library.files(listing.entry)?,
        };
        let reply = EntryReply {
            entry: Holding::read(links)?.listed(&catalog, listing),
            files: files.iter().map(|file| file_reply(file, true)).collect(),
        };
        Ok(with_etag(&listing.entry.revision, Json(reply)))
    })
    .await
}

/// `POST /api/hub-library/entries` with `If-None-Match: *`.
async fn create(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match precondition(&headers) {
        Ok(Precondition::Absent) => {}
        Ok(Precondition::Revision(_)) => {
            return refused(
                StatusCode::PRECONDITION_REQUIRED,
                CREATE_REQUIRED,
                REVISION_REQUIRED_KIND,
            );
        }
        Err(refusal) => return *refusal,
    }
    let Ok(NewEntry {
        kind,
        name,
        files,
        all_nodes,
    }) = serde_json::from_slice(&body)
    else {
        return invalid_body();
    };
    let Some(files) = decoded(files) else {
        return invalid_body();
    };
    answered(&state, move |links| {
        let entry = add(links, kind, name, files, all_nodes)?;
        tracing::info!(acting = ?principal.acting(), id = %entry.id, kind = kind.manifest_kind(), name = %entry.name, all_nodes, "added an entry to the hub library");
        created_reply(links, &entry)
    })
    .await
}

/// `POST /api/hub-library/import`: reads `name` of `kind` from `node`'s own
/// library, through the node's manage API as `principal`, and adds it.
async fn import(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let Ok(import) = serde_json::from_slice::<Import>(&body) else {
        return invalid_body();
    };
    if import.into.is_some() && import.all_nodes.is_some() {
        return refused(StatusCode::BAD_REQUEST, INTO_ALL_NODES, INVALID_BODY_KIND);
    }
    if let Err(error) = store::checked_name(import.kind, &import.name) {
        return library_refused(&error);
    }
    let Some(path) = node_entry_path(import.kind, &import.name) else {
        return library_refused(&LibraryError::InvalidName);
    };
    let caller = Caller {
        principal: Some(principal.clone()),
        same_origin: true,
    };
    let reply = get_from_node(&state.nodes, caller, &import.node, &path, IMPORT_WITHIN).await;
    if reply.status() != StatusCode::OK {
        return reply;
    }
    let files = to_bytes(reply.into_body(), WRITE_BODY_LIMIT)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<NodeEntry>(&bytes).ok())
        .and_then(|read| {
            decoded(
                read.files
                    .into_iter()
                    .map(|file| SentFile {
                        path: file.path,
                        content: file.content,
                        binary: file.binary,
                        executable: file.executable,
                    })
                    .collect(),
            )
        });
    let Some(files) = files else {
        return refused(StatusCode::BAD_GATEWAY, NODE_REPLY, NODE_REPLY_KIND);
    };
    answered(&state, move |links| {
        let Import {
            node,
            kind,
            name: from,
            rename,
            all_nodes,
            into,
        } = import;
        if let Some(target) = into {
            tracing::info!(acting = ?principal.acting(), id = %target.id, %node, kind = kind.manifest_kind(), %from, "importing a node's entry over an entry of the hub library");
            let change = Replacing {
                expected: target.revision,
                files,
                rename,
                principal,
            };
            return import_into(links, kind, &target.id, change);
        }
        let all_nodes = all_nodes.unwrap_or(true);
        let name = rename.unwrap_or_else(|| from.clone());
        let files = store::renamed_files(kind, &from, &name, files);
        let entry = add(links, kind, name, files, all_nodes)?;
        tracing::info!(acting = ?principal.acting(), id = %entry.id, %node, kind = kind.manifest_kind(), %from, name = %entry.name, all_nodes, "imported a node's entry into the hub library");
        created_reply(links, &entry)
    })
    .await
}

/// Replaces entry `id`, of `kind`, with what `change` carries, as a
/// replace through the library does.
fn import_into(
    links: &LinkHub,
    kind: Kind,
    id: &str,
    change: Replacing,
) -> Result<Response, LibraryFailure> {
    match OwnId::parse(id) {
        Some(own) if own.kind == kind => replace_own(links, own, change),
        Some(_) => Err(unknown()),
        None if links.hub_library.read()?.entry(id).map(|entry| entry.kind) == Some(kind) => {
            replace_stored(links, id, change)
        }
        None => Err(unknown()),
    }
}

/// The path of a node's own entry `name` of `kind` in its manage API, each
/// segment percent-encoded.
fn node_entry_path(kind: Kind, name: &str) -> Option<String> {
    let mut url = Url::parse(NODE_PATH_BASE).ok()?;
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(
            LIBRARY_PATH
                .split(PATH_SEPARATOR)
                .filter(|segment| !segment.is_empty()),
        )
        .extend([kind.segment(), name]);
    Some(url.path().to_owned())
}

/// Entry `id` the library keeps as listed, with its revision.
fn stored_listed(links: &LinkHub, id: &str) -> Result<(ListedEntry, String), LibraryFailure> {
    let catalog = Catalog::stored_only(links.hub_library.read()?);
    let listing = catalog.entry(id).ok_or_else(unknown)?;
    Ok((
        Holding::read(links)?.listed(&catalog, listing),
        listing.entry.revision.clone(),
    ))
}

fn created_reply(links: &LinkHub, entry: &LibraryEntry) -> Result<Response, LibraryFailure> {
    let (reply, revision) = stored_listed(links, &entry.id)?;
    Ok(with_etag(&revision, (StatusCode::CREATED, Json(reply))))
}

/// Adds `files` as the entry `name` of `kind`, unless the library keeps,
/// or the hub has of its own, another of that kind and name, or a skill and
/// a command would share it. With `all_nodes`, every node the hub manages
/// holds it.
fn add(
    links: &LinkHub,
    kind: Kind,
    name: String,
    files: Vec<EntryFile>,
    all_nodes: bool,
) -> Result<LibraryEntry, LibraryFailure> {
    store::checked_name(kind, &name)?;
    let files = store::checked_files(kind, &name, files)?;
    let entry = LibraryEntry {
        id: LibraryEntryId::generate().to_string(),
        kind,
        description: store::describe(kind, &name, &files)?,
        revision: revision_of(kind, &name, &files),
        name,
    };
    free(own_conflict(
        &links.hub_library.own_ids(),
        kind,
        &entry.name,
        &entry.id,
    ))?;
    links
        .hub_library
        .edit(&entry.id, Some((&entry.revision, &files)), |stored| {
            if stored.entries.len() >= MAX_ENTRIES {
                return Err(LibraryFailure::Refused(
                    StatusCode::CONFLICT,
                    TOO_MANY_KIND,
                    TOO_MANY,
                ));
            }
            free(stored.conflict(kind, &entry.name, &entry.id))?;
            if all_nodes {
                give_all_nodes(stored, &entry.id)?;
            }
            stored.entries.push(entry.clone());
            Ok(())
        })?;
    links.hub_library.announce();
    Ok(entry)
}

/// `PUT /api/hub-library/entries/{id}` with `If-Match`: replaces the entry's
/// files, and renames it when the body names another name, and has every
/// holder take it up.
async fn replace(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(SaveBody { files, rename }) = serde_json::from_slice(&body) else {
        return invalid_body();
    };
    let Some(files) = decoded(files) else {
        return invalid_body();
    };
    answered(&state, move |links| {
        let change = Replacing {
            expected,
            files,
            rename,
            principal,
        };
        match OwnId::parse(&id) {
            Some(own) => replace_own(links, own, change),
            None => replace_stored(links, &id, change),
        }
    })
    .await
}

/// What a replace asks of an entry.
struct Replacing {
    expected: String,
    files: Vec<EntryFile>,
    rename: Option<String>,
    principal: Principal,
}

fn replace_stored(
    links: &LinkHub,
    id: &str,
    change: Replacing,
) -> Result<Response, LibraryFailure> {
    let Replacing {
        expected,
        files,
        rename,
        principal,
    } = change;
    let current = links
        .hub_library
        .read()?
        .entry(id)
        .cloned()
        .ok_or_else(unknown)?;
    let name = rename.unwrap_or_else(|| current.name.clone());
    store::checked_name(current.kind, &name)?;
    let files = store::checked_files(current.kind, &name, files)?;
    let description = store::describe(current.kind, &name, &files)?;
    let revision = revision_of(current.kind, &name, &files);
    let renamed = name != current.name;
    if renamed {
        free(own_conflict(
            &links.hub_library.own_ids(),
            current.kind,
            &name,
            id,
        ))?;
    }
    links
        .hub_library
        .edit(id, Some((&revision, &files)), |stored| {
            free(stored.conflict(current.kind, &name, id))?;
            let entry = stored
                .entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(unknown)?;
            if entry.revision != expected {
                return Err(stale());
            }
            entry.name.clone_from(&name);
            entry.description.clone_from(&description);
            entry.revision.clone_from(&revision);
            Ok(())
        })?;
    tracing::info!(acting = ?principal.acting(), %id, kind = current.kind.manifest_kind(), %name, renamed, "replaced an entry of the hub library");
    links.library_changed();
    let (reply, revision) = stored_listed(links, id)?;
    Ok(with_etag(&revision, Json(reply)))
}

/// Replaces the hub's own entry `own` in its own directory, renaming its
/// file and moving its holders and its All managed nodes switch to the new
/// id when the change renames it, refused onto a name another entry holds.
fn replace_own(links: &LinkHub, own: OwnId, change: Replacing) -> Result<Response, LibraryFailure> {
    let Replacing {
        expected,
        files,
        rename,
        principal,
    } = change;
    let id = own.to_string();
    let moved = OwnId {
        kind: own.kind,
        name: rename.clone().unwrap_or_else(|| own.name.clone()),
    };
    let moved_id = moved.to_string();
    let renamed = moved_id != id;
    if renamed {
        store::checked_name(moved.kind, &moved.name)?;
        free(
            links
                .hub_library
                .read()?
                .conflict(moved.kind, &moved.name, &id),
        )?;
        free(own_conflict(
            &links.hub_library.own_ids(),
            moved.kind,
            &moved.name,
            &id,
        ))?;
    }
    {
        let _own = links.hub_library.own_edits();
        store::save(
            links.hub_library.own_roots(),
            SaveRequest {
                kind: own.kind,
                name: own.name.clone(),
                rename,
                files,
                precondition: Precondition::Revision(expected),
            },
        )?;
        if renamed {
            links.hub_credentials.move_library(&id, &moved_id)?;
            if links.hub_library.read()?.all_nodes.contains(&id) {
                links.hub_library.save(|stored| {
                    if stored.all_nodes.remove(&id) {
                        stored.all_nodes.insert(moved_id.clone());
                    }
                    Ok::<(), LibraryStoreError>(())
                })?;
            }
        }
    }
    tracing::info!(acting = ?principal.acting(), %id, kind = own.kind.manifest_kind(), name = %moved.name, renamed, "replaced one of the hub's own library entries");
    notify_library_changed();
    links.hub_library.announce();
    let catalog = library_catalog(links)?;
    let listing = catalog.entry(&moved_id).ok_or_else(unknown)?;
    let reply = Holding::read(links)?.listed(&catalog, listing);
    Ok(with_etag(&listing.entry.revision, Json(reply)))
}

/// `DELETE /api/hub-library/entries/{id}` with `If-Match`: deletes the entry,
/// for an own entry its file, and takes it off every holder.
async fn remove(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    answered(&state, move |links| {
        let withdrawn = removed(links, &principal, &id, &expected)?;
        links.library_changed();
        Ok(Json(RemovedReply { withdrawn }).into_response())
    })
    .await
}

/// Deletes entry `id` while it reads at `expected`, for an own entry its
/// file, and answers the holders it was taken off.
fn removed(
    links: &LinkHub,
    principal: &Principal,
    id: &str,
    expected: &str,
) -> Result<Vec<String>, LibraryFailure> {
    let withdrawn = match OwnId::parse(id) {
        Some(own) => remove_own(links, &own, expected)?,
        None => {
            links.hub_library.edit(id, None, |stored| {
                let entry = stored.entry(id).ok_or_else(unknown)?;
                if entry.revision != expected {
                    return Err(stale());
                }
                stored.entries.retain(|entry| entry.id != id);
                stored.all_nodes.remove(id);
                Ok(())
            })?;
            links.hub_credentials.withdraw_library(id)?
        }
    };
    tracing::info!(acting = ?principal.acting(), %id, holders = withdrawn.len(), "deleted an entry of the hub library");
    Ok(withdrawn)
}

/// Deletes the file of the hub's own entry `own` while it reads at
/// `expected`, and takes the entry off every holder and every node.
fn remove_own(links: &LinkHub, own: &OwnId, expected: &str) -> Result<Vec<String>, LibraryFailure> {
    let id = own.to_string();
    let _own = links.hub_library.own_edits();
    store::delete(links.hub_library.own_roots(), own.kind, &own.name, expected)?;
    let withdrawn = links.hub_credentials.withdraw_library(&id)?;
    if links.hub_library.read()?.all_nodes.contains(&id) {
        links.hub_library.save(|stored| {
            stored.all_nodes.remove(&id);
            Ok::<(), LibraryStoreError>(())
        })?;
    }
    notify_library_changed();
    Ok(withdrawn)
}

/// `PUT /api/hub-library/entries/{id}/all-nodes` with `If-Match` on the
/// library's revision: `{"on": true}` has every node the hub manages hold
/// the entry, those that link later too, unless it has a problem, and
/// `{"on": false}` leaves it with the nodes it was given. Answers the entry
/// and, switched on, the managed nodes that keep an entry of their own of
/// its kind and name.
async fn switch_all_nodes(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match_counter(&headers) {
        Ok(expected) => expected,
        Err(unmet) => return unmet.refusal(LIBRARY_REVISION_REQUIRED, LIBRARY_STALE),
    };
    let Ok(AllNodes { on }) = serde_json::from_slice(&body) else {
        return invalid_body();
    };
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let acting = principal.clone();
    let switched = blocking(move || switched(&links, &acting, &id, expected, on)).await;
    let (entry, revision, given) = match switched {
        Ok(Ok(switched)) => switched,
        Ok(Err(failure)) => return failure.into_response(),
        Err(error) => return unreadable(&error),
    };
    let same_name_on_node = match given {
        Some(given) => same_names(&state, principal, vec![given]).await,
        None => Vec::new(),
    };
    let library_revision = revision.to_string();
    with_etag(
        &library_revision.clone(),
        Json(AllNodesReply {
            entry,
            library_revision,
            same_name_on_node,
        }),
    )
}

/// Switches whether every node the hub manages holds entry `id`, at the
/// library's revision `expected`, answering the entry as listed after, the
/// revision saved, and, switched on, the entry with every managed node for
/// [`same_names`] to narrow.
fn switched(
    links: &LinkHub,
    principal: &Principal,
    id: &str,
    expected: u64,
    on: bool,
) -> Result<(ListedEntry, u64, Option<SameName>), LibraryFailure> {
    let catalog = library_catalog(links)?;
    let listing = catalog.entry(id).ok_or_else(unknown)?;
    if let (true, Some(problem)) = (on, listing.problem) {
        return Err(LibraryFailure::Problem(problem.clone()));
    }
    let (kind, name) = (listing.entry.kind, listing.entry.name.clone());
    let revision = {
        let _own = links.hub_library.own_edits();
        if OwnId::parse(id).is_some_and(|own| !links.hub_library.own_ids().contains(&own)) {
            return Err(unknown());
        }
        links.hub_library.save(|stored| {
            if stored.revision != expected {
                return Err(library_stale());
            }
            match on {
                true => give_all_nodes(stored, id),
                false => {
                    stored.all_nodes.remove(id);
                    Ok(())
                }
            }
        })?
    };
    tracing::info!(acting = ?principal.acting(), %id, on, "switched whether every node the hub manages holds a hub library entry");
    links.hub_library.announce();
    let catalog = links.hub_library.catalog()?;
    let listing = catalog.entry(id).ok_or_else(unknown)?;
    let holding = Holding::read(links)?;
    let given = on.then(|| SameName {
        id: id.to_owned(),
        kind,
        name,
        nodes: holding.tenures.keys().cloned().collect(),
    });
    Ok((holding.listed(&catalog, listing), revision, given))
}

/// Who holds each entry, and the revision of each the hub's own
/// hub-managed directory holds.
struct Holding {
    /// The holders each entry was given, by entry id: the nodes the hub
    /// manages and the hub itself, as [`SELF_NODE`].
    holders: BTreeMap<String, Vec<String>>,
    own: BTreeMap<String, String>,
    /// The nodes the hub manages, with their tenures.
    tenures: Tenures,
    synced: SyncReports,
}

impl Holding {
    fn read(links: &LinkHub) -> Result<Self, LibraryFailure> {
        let tenures = tenures(links)?;
        let (_, held) = links.hub_credentials.held(&tenures)?;
        let mut holders: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (holder, held) in held {
            for id in held.library {
                holders.entry(id).or_default().push(holder.clone());
            }
        }
        let own = read_manifest(&hub_managed_dir(links.store.persistent_path()))
            .current()
            .into_iter()
            .flat_map(|manifest| manifest.entries)
            .map(|entry| (entry.id, entry.revision))
            .collect();
        Ok(Self {
            holders,
            own,
            tenures,
            synced: links.library_sync.reports_now(),
        })
    }

    /// `listing` of `catalog` as listed: the holders it was given, then,
    /// while it goes to every node, each other node the hub manages.
    fn listed(&self, catalog: &Catalog, listing: Listing<'_>) -> ListedEntry {
        let entry = listing.entry;
        let all_nodes = catalog.all_nodes(&entry.id);
        let assigned: Vec<&String> = self.holders.get(&entry.id).into_iter().flatten().collect();
        let implied = self
            .tenures
            .keys()
            .filter(|node| all_nodes && !assigned.contains(node));
        let holders = assigned
            .iter()
            .map(|holder| (*holder, Via::Assigned))
            .chain(implied.map(|node| (node, Via::AllNodes)))
            .map(|(holder, via)| {
                let (status, error) = self.status(holder, listing);
                HolderReply {
                    holder: holder.clone(),
                    status,
                    error,
                    via,
                }
            })
            .collect();
        ListedEntry {
            id: entry.id.clone(),
            kind: entry.kind,
            name: entry.name.clone(),
            description: entry.description.clone(),
            revision: entry.revision.clone(),
            source: listing.source,
            all_nodes,
            problem: listing.problem.cloned(),
            holders,
        }
    }

    fn status(&self, holder: &str, listing: Listing<'_>) -> (HolderStatus, Option<String>) {
        let entry = listing.entry;
        if listing.problem.is_some() {
            return (HolderStatus::Withheld, None);
        }
        if holder != SELF_NODE {
            return self.synced.of(holder, self.tenures.get(holder), entry);
        }
        match self.own.get(&entry.id) == Some(&entry.revision) {
            true => (HolderStatus::Current, None),
            false => (HolderStatus::Pending, None),
        }
    }
}

/// `given` with each holder that keeps an entry of its own of the same
/// kind and name, asked through its manage API as `principal`: a holder
/// that does not answer in time is taken to keep none.
pub(super) async fn same_names(
    state: &AppState,
    principal: Principal,
    given: Vec<SameName>,
) -> Vec<SameName> {
    let holders: BTreeSet<String> = given
        .iter()
        .flat_map(|given| given.nodes.iter().cloned())
        .collect();
    let caller = Caller {
        principal: Some(principal),
        same_origin: true,
    };
    let owned: BTreeMap<String, BTreeSet<(Kind, String)>> = stream::iter(holders)
        .map(|holder| {
            let caller = caller.clone();
            async move {
                let names = own_names(state, caller, &holder).await;
                (holder, names)
            }
        })
        .buffer_unordered(NODES_AT_ONCE)
        .filter_map(|(holder, names)| async move { names.map(|names| (holder, names)) })
        .collect()
        .await;
    given
        .into_iter()
        .filter_map(|mut given| {
            let named = (given.kind, given.name.clone());
            given.nodes.retain(|holder| {
                owned
                    .get(holder)
                    .is_some_and(|names| names.contains(&named))
            });
            (!given.nodes.is_empty()).then_some(given)
        })
        .collect()
}

/// The kinds and names of `holder`'s own entries, `None` when it does not
/// answer with them.
async fn own_names(
    state: &AppState,
    caller: Caller,
    holder: &str,
) -> Option<BTreeSet<(Kind, String)>> {
    let reply = get_from_node(&state.nodes, caller, holder, LIBRARY_PATH, SAME_NAME_WITHIN).await;
    if reply.status() != StatusCode::OK {
        tracing::debug!(%holder, status = %reply.status(), "did not read a holder's own library to warn of names it shares");
        return None;
    }
    let bytes = to_bytes(reply.into_body(), WRITE_BODY_LIMIT).await.ok()?;
    let library: NodeLibrary = serde_json::from_slice(&bytes).ok()?;
    let named = |kind: Kind, listing: NodeListing| {
        listing.own.into_iter().map(move |entry| (kind, entry.name))
    };
    Some(
        named(Kind::Skill, library.skills)
            .chain(named(Kind::Profile, library.profiles))
            .chain(named(Kind::Command, library.commands))
            .collect(),
    )
}

/// `POST /api/hub-library/bulk` with `If-Match` on the library's revision:
/// does one action to many entries and answers what it did for each id, in
/// the order sent. Assign and unassign go through the hub's assignments in
/// one save, the All managed nodes switch in one save of the library at
/// the revision read, and each delete at the revision its entry was read
/// at, sent in `revisions`, since the hub's own entries move no library
/// revision.
async fn bulk(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match if_match_counter(&headers) {
        Ok(expected) => expected,
        Err(unmet) => return unmet.refusal(LIBRARY_REVISION_REQUIRED, LIBRARY_STALE),
    };
    let request = match serde_json::from_slice::<Bulk>(&body) {
        Ok(request) if request.is_valid() => request,
        _ => return refused(StatusCode::BAD_REQUEST, INVALID_BULK, INVALID_BODY_KIND),
    };
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let acting = principal.clone();
    let (results, given, revision) =
        match blocking(move || bulk_applied(&links, &acting, expected, request)).await {
            Ok(Ok(applied)) => applied,
            Ok(Err(failure)) => return failure.into_response(),
            Err(error) => return unreadable(&error),
        };
    let same_name_on_node = match given.is_empty() {
        true => Vec::new(),
        false => same_names(&state, principal, given).await,
    };
    let library_revision = revision.to_string();
    with_etag(
        &library_revision.clone(),
        Json(BulkReply {
            results,
            same_name_on_node,
            library_revision,
        }),
    )
}

/// Applies `request` at the library's revision `expected`, answering what
/// it did for each id, each entry given with the holders it reached for
/// [`same_names`] to narrow, and the library's revision after.
fn bulk_applied(
    links: &LinkHub,
    principal: &Principal,
    expected: u64,
    request: Bulk,
) -> Result<(Vec<BulkResult>, Vec<SameName>, u64), LibraryFailure> {
    let catalog = library_catalog(links)?;
    if catalog.stored.revision != expected {
        return Err(library_stale());
    }
    let Bulk {
        action,
        ids,
        holders,
        revisions,
    } = request;
    let (results, given) = match action {
        BulkAction::Assign | BulkAction::Unassign => {
            let adding = action == BulkAction::Assign;
            bulk_assigned(links, principal, &catalog, &ids, &holders, adding)?
        }
        BulkAction::AllNodesOn | BulkAction::AllNodesOff => {
            let on = action == BulkAction::AllNodesOn;
            bulk_switched(links, principal, &catalog, expected, &ids, on)?
        }
        BulkAction::Delete => (
            bulk_removed(links, principal, &ids, &revisions)?,
            Vec::new(),
        ),
    };
    Ok((results, given, links.hub_library.read()?.revision))
}

/// Gives each entry of `ids` to `holders`, or takes it off them, in one
/// change of the hub's assignments. An id the library lists not is refused
/// alone, and an entry any holder refused answers why, with what the
/// change did for each holder.
fn bulk_assigned(
    links: &LinkHub,
    principal: &Principal,
    catalog: &Catalog,
    ids: &[String],
    holders: &[String],
    adding: bool,
) -> Result<(Vec<BulkResult>, Vec<SameName>), LibraryFailure> {
    let entries: Vec<(Kind, String)> = ids
        .iter()
        .filter_map(|id| Some((catalog.entry(id)?.entry.kind, id.clone())))
        .collect();
    let (outcomes, given) = change_library(links, principal, &entries, holders, adding)
        .map_err(LibraryFailure::Assignments)?;
    let mut by_id: BTreeMap<&str, Vec<&NodeOutcome>> = BTreeMap::new();
    for outcome in &outcomes {
        if let Some((_, id)) = outcome.resource.library() {
            by_id.entry(id).or_default().push(outcome);
        }
    }
    let results = ids
        .iter()
        .map(|id| {
            let Some(outcomes) = by_id.get(id.as_str()) else {
                return BulkResult::failed(id, UNKNOWN_ENTRY_KIND, UNKNOWN_ENTRY);
            };
            let refused = outcomes
                .iter()
                .find(|outcome| matches!(outcome.outcome, Outcome::Refused | Outcome::Conflict))
                .map(|outcome| outcome.code.clone().unwrap_or_default());
            let holders = outcomes
                .iter()
                .map(|outcome| HolderOutcome {
                    holder: outcome.node.clone(),
                    outcome: outcome.outcome,
                    code: outcome.code.clone(),
                })
                .collect();
            let result = match refused {
                Some(code) => BulkResult::failed(id, &code, BULK_REFUSED),
                None => BulkResult::done(id),
            };
            BulkResult { holders, ..result }
        })
        .collect();
    Ok((results, given))
}

/// Switches whether every node the hub manages holds each entry of `ids`
/// in one save at the library's revision `expected`, refusing alone an id
/// the library lists not and, switched on, an entry with a problem or one
/// past the limit.
fn bulk_switched(
    links: &LinkHub,
    principal: &Principal,
    catalog: &Catalog,
    expected: u64,
    ids: &[String],
    on: bool,
) -> Result<(Vec<BulkResult>, Vec<SameName>), LibraryFailure> {
    let checked = |id: &String, own_ids: &[OwnId]| -> Result<(), LibraryFailure> {
        let listing = catalog.entry(id).ok_or_else(unknown)?;
        if OwnId::parse(id).is_some_and(|own| !own_ids.contains(&own)) {
            return Err(unknown());
        }
        match (on, listing.problem) {
            (true, Some(problem)) => Err(LibraryFailure::Problem(problem.clone())),
            _ => Ok(()),
        }
    };
    let mut switched = Vec::new();
    {
        let _own = links.hub_library.own_edits();
        let own_ids = links.hub_library.own_ids();
        let eligible = ids.iter().any(|id| checked(id, &own_ids).is_ok());
        if eligible {
            links.hub_library.save(|stored| {
                if stored.revision != expected {
                    return Err(library_stale());
                }
                switched = ids
                    .iter()
                    .map(|id| {
                        checked(id, &own_ids)?;
                        match on {
                            true => give_all_nodes(stored, id),
                            false => {
                                stored.all_nodes.remove(id);
                                Ok(())
                            }
                        }
                    })
                    .collect();
                Ok(())
            })?;
        } else {
            switched = ids.iter().map(|id| checked(id, &own_ids)).collect();
        }
    }
    let nodes: Vec<String> = match on {
        true => tenures(links)?.into_keys().collect(),
        false => Vec::new(),
    };
    let mut given = Vec::new();
    let mut results = Vec::new();
    for (id, switched) in ids.iter().zip(switched) {
        match switched {
            Ok(()) => {
                tracing::info!(acting = ?principal.acting(), %id, on, "switched whether every node the hub manages holds a hub library entry");
                if let (true, Some(listing)) = (on, catalog.entry(id)) {
                    given.push(SameName {
                        id: id.clone(),
                        kind: listing.entry.kind,
                        name: listing.entry.name.clone(),
                        nodes: nodes.clone(),
                    });
                }
                results.push(BulkResult::done(id));
            }
            Err(failure) => results.push(BulkResult::refused(id, failure)?),
        }
    }
    links.hub_library.announce();
    Ok((results, given))
}

/// Deletes each entry of `ids` at the revision `revisions` names for it,
/// for an own entry its file, and takes it off every holder.
fn bulk_removed(
    links: &LinkHub,
    principal: &Principal,
    ids: &[String],
    revisions: &BTreeMap<String, String>,
) -> Result<Vec<BulkResult>, LibraryFailure> {
    let mut results = Vec::new();
    for id in ids {
        let expected = revisions.get(id).map(String::as_str).unwrap_or_default();
        results.push(match removed(links, principal, id, expected) {
            Ok(withdrawn) => BulkResult {
                withdrawn: Some(withdrawn),
                file_deleted: OwnId::parse(id).is_some(),
                ..BulkResult::done(id)
            },
            Err(failure) => BulkResult::refused(id, failure)?,
        });
    }
    links.library_changed();
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::{
        INVALID_BULK, MAX_BULK_ASSIGNMENTS, MAX_BULK_IDS, MAX_ENTRIES, TOO_MANY,
        TOO_MANY_ALL_NODES, node_entry_path,
    };
    use crate::manage::library::store::Kind;

    const AWKWARD_NAME: &str = "a b%#?";
    const ENCODED_PATH: &str = "/manage/library/skills/a%20b%25%23%3F";

    #[test_case::test_case(TOO_MANY ; "kept")]
    #[test_case::test_case(TOO_MANY_ALL_NODES ; "all_nodes")]
    fn the_limit_message_names_its_limit(message: &str) {
        assert!(message.contains(&MAX_ENTRIES.to_string()), "{message}");
    }

    #[test_case::test_case(MAX_BULK_IDS ; "ids")]
    #[test_case::test_case(MAX_BULK_ASSIGNMENTS ; "assignments")]
    fn the_bulk_message_names_its_limits(limit: usize) {
        assert!(INVALID_BULK.contains(&limit.to_string()), "{INVALID_BULK}");
    }

    #[test]
    fn an_imported_name_is_encoded_as_one_path_segment() {
        assert_eq!(
            node_entry_path(Kind::Skill, AWKWARD_NAME).as_deref(),
            Some(ENCODED_PATH)
        );
    }
}
