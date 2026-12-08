//! `/api/hub-library`: the skills, system prompt profiles and commands the
//! hub keeps, kept by [`super::HubLibrary`], which `/api/hub-assignments`
//! gives the nodes it manages and the hub itself. `GET` lists every entry
//! with who holds it, `GET /api/hub-library/entries/{id}` reads one with its
//! files, `POST /api/hub-library/entries` with `If-None-Match: *` adds one,
//! and `PUT` and `DELETE` there replace or rename one and delete one, each at
//! the revision of its kind, name and files it read in `If-Match`. A delete takes the entry
//! off every holder. `POST /api/hub-library/import` copies one of a node's
//! own entries into the library through the node's manage API.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Bytes, to_bytes};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use caudra_link::LinkError;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::id::LibraryEntryId;
use futures_util::{StreamExt, stream};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use super::hub_assignments::SameName;
use super::hub_credentials::{NODES_AT_ONCE, StoreError, Tenures, tenures, unreadable};
use super::hub_env::{INVALID_BODY_KIND, NAME_CONFLICT_KIND, TOO_MANY_KIND};
use super::library_store::{LibraryEntry, LibraryStoreError, MAX_ENTRIES, Stored};
use super::library_sync::SyncReports;
use super::{LinkHub, blocking};
use crate::auth::Principal;
use crate::manage::library::mirror::read_manifest;
use crate::manage::library::store::{
    self, EntryFile, Kind, LibraryError, MAX_SKILL_BYTES, Precondition, revision_of,
};
use crate::manage::library::{
    FileReply, LIBRARY_PATH, SaveBody, SentFile, decoded, file_reply, library_refused, precondition,
};
use crate::node::{Caller, SELF_NODE};
use crate::precondition::{REVISION_REQUIRED_KIND, STALE_KIND, if_match, refused, with_etag};
use crate::routes::{AppState, get_from_node};

pub(crate) const HUB_LIBRARY_PATH: &str = "/api/hub-library";
pub(crate) const HUB_LIBRARY_ENTRIES_PATH: &str = "/api/hub-library/entries";
pub(crate) const HUB_LIBRARY_ENTRY_PATH: &str = "/api/hub-library/entries/{id}";
pub(crate) const HUB_LIBRARY_IMPORT_PATH: &str = "/api/hub-library/import";
/// Why a request names no entry the library keeps, or a change gives an id
/// the library keeps under another kind.
pub(crate) const UNKNOWN_ENTRY_KIND: &str = "unknown_entry";
/// Why an import read nothing usable from the node.
pub(crate) const NODE_REPLY_KIND: &str = "node_reply";
/// Why a skill and a command may not share a name: a session lists the
/// skill `hub:<name>` in place of the command `/hub:<name>`.
pub(crate) const SKILL_COMMAND_CLASH_KIND: &str = "skill_command_clash";
/// A skill at its limit, in base64, with room for the JSON around it.
const WRITE_BODY_LIMIT: usize = 2 * MAX_SKILL_BYTES as usize;
/// How long an import waits for the node's entry.
const IMPORT_WITHIN: Duration = Duration::from_secs(20);
/// How long an assignment waits for each holder's own library, which only
/// warns.
const SAME_NAME_WITHIN: Duration = Duration::from_secs(5);
const UNKNOWN_ENTRY: &str = "The hub library keeps no entry by that id";
const NAME_CONFLICT: &str = "The hub library keeps another entry of this kind and name";
const SKILL_COMMAND_CLASH: &str = "A skill and a command in the hub library cannot share a name, because a session would offer the skill in place of the command";
/// What a path to a node's own entry is resolved against, to encode it.
const NODE_PATH_BASE: &str = "http://node/";
const PATH_SEPARATOR: char = '/';
const TOO_MANY: &str = "The hub library keeps at most 1024 entries";
const CREATE_REQUIRED: &str = "Send If-None-Match: * to add an entry";
const REVISION_REQUIRED: &str = "Send the revision the entry was read at in If-Match";
const STALE: &str = "The entry changed since it was read. Read it again and make the change again";
const INVALID_BODY: &str = "Send the fields this route takes, as JSON";
const NODE_REPLY: &str = "The node answered with an entry the hub could not read";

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
        .route(HUB_LIBRARY_IMPORT_PATH, post(import))
}

/// How far a holder is with an entry: `current` once it holds the entry's
/// revision, `failed` while it could not take it, `pending` until then, and
/// `offline` while a node the hub manages has no library channel open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HolderStatus {
    Current,
    Failed,
    Pending,
    Offline,
}

#[derive(Debug, Serialize)]
pub(crate) struct HolderReply {
    /// A node id, or `self` for the hub.
    pub holder: String,
    pub status: HolderStatus,
    /// Why the holder could not take the entry, when it `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ListedEntry {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub revision: String,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewEntry {
    kind: Kind,
    name: String,
    files: Vec<SentFile>,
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
    Unreadable(String),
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
            Self::Unreadable(error) => unreadable(&error),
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

fn invalid_body() -> Response {
    refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND)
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

/// `GET /api/hub-library`, with the library's revision in `ETag`.
async fn read_library(State(state): State<Arc<AppState>>) -> Response {
    answered(&state, |links| {
        let stored = links.hub_library.read()?;
        let holding = Holding::read(links)?;
        let reply = LibraryReply {
            revision: stored.revision.to_string(),
            entries: stored
                .entries
                .iter()
                .map(|entry| holding.listed(entry))
                .collect(),
        };
        Ok(with_etag(&reply.revision.clone(), Json(reply)))
    })
    .await
}

/// `GET /api/hub-library/entries/{id}`, with the entry's revision in `ETag`.
async fn read_entry(State(state): State<Arc<AppState>>, UrlPath(id): UrlPath<String>) -> Response {
    answered(&state, move |links| {
        let stored = links.hub_library.read()?;
        let entry = stored.entry(&id).ok_or_else(unknown)?;
        let files = links.hub_library.files(entry)?;
        let reply = EntryReply {
            entry: Holding::read(links)?.listed(entry),
            files: files.iter().map(|file| file_reply(file, true)).collect(),
        };
        Ok(with_etag(&entry.revision, Json(reply)))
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
    let Ok(NewEntry { kind, name, files }) = serde_json::from_slice(&body) else {
        return invalid_body();
    };
    let Some(files) = decoded(files) else {
        return invalid_body();
    };
    answered(&state, move |links| {
        let entry = add(links, kind, name, files)?;
        tracing::info!(acting = ?principal.acting(), id = %entry.id, kind = kind.manifest_kind(), name = %entry.name, "added an entry to the hub library");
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
        let name = import.rename.unwrap_or_else(|| import.name.clone());
        let entry = add(links, import.kind, name, files)?;
        tracing::info!(acting = ?principal.acting(), id = %entry.id, node = %import.node, kind = import.kind.manifest_kind(), from = %import.name, name = %entry.name, "imported a node's entry into the hub library");
        created_reply(links, &entry)
    })
    .await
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

fn created_reply(links: &LinkHub, entry: &LibraryEntry) -> Result<Response, LibraryFailure> {
    let reply = Holding::read(links)?.listed(entry);
    Ok(with_etag(
        &entry.revision,
        (StatusCode::CREATED, Json(reply)),
    ))
}

/// Refuses `name` for entry `id` of `kind` while the library keeps another
/// of that kind and name, or a skill and a command would share it.
fn name_free(stored: &Stored, kind: Kind, name: &str, id: &str) -> Result<(), LibraryFailure> {
    if let Some(taken) = stored.named(kind, name, Some(id)) {
        return Err(LibraryFailure::NameConflict(taken.id.clone()));
    }
    let clashing = match kind {
        Kind::Skill => Some(Kind::Command),
        Kind::Command => Some(Kind::Skill),
        Kind::Profile => None,
    };
    match clashing.and_then(|clashing| stored.named(clashing, name, Some(id))) {
        Some(taken) => Err(LibraryFailure::SkillCommandClash(taken.id.clone())),
        None => Ok(()),
    }
}

/// Adds `files` as the entry `name` of `kind`, unless the library keeps
/// another of that kind and name.
fn add(
    links: &LinkHub,
    kind: Kind,
    name: String,
    files: Vec<EntryFile>,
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
            name_free(stored, kind, &entry.name, &entry.id)?;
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
        let current = links
            .hub_library
            .read()?
            .entry(&id)
            .cloned()
            .ok_or_else(unknown)?;
        let name = rename.unwrap_or_else(|| current.name.clone());
        store::checked_name(current.kind, &name)?;
        let files = store::checked_files(current.kind, &name, files)?;
        let description = store::describe(current.kind, &name, &files)?;
        let revision = revision_of(current.kind, &name, &files);
        links.hub_library.edit(&id, Some((&revision, &files)), |stored| {
            name_free(stored, current.kind, &name, &id)?;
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
        tracing::info!(acting = ?principal.acting(), %id, kind = current.kind.manifest_kind(), %name, renamed = name != current.name, "replaced an entry of the hub library");
        links.library_changed();
        let stored = links.hub_library.read()?;
        let entry = stored.entry(&id).ok_or_else(unknown)?;
        let reply = Holding::read(links)?.listed(entry);
        Ok(with_etag(&entry.revision, Json(reply)))
    })
    .await
}

/// `DELETE /api/hub-library/entries/{id}` with `If-Match`: deletes the entry
/// and takes it off every holder.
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
        links.hub_library.edit(&id, None, |stored| {
            let entry = stored.entry(&id).ok_or_else(unknown)?;
            if entry.revision != expected {
                return Err(stale());
            }
            stored.entries.retain(|entry| entry.id != id);
            Ok(())
        })?;
        let withdrawn = links.hub_credentials.withdraw_library(&id)?;
        tracing::info!(acting = ?principal.acting(), %id, holders = withdrawn.len(), "deleted an entry of the hub library");
        links.library_changed();
        Ok(Json(RemovedReply { withdrawn }).into_response())
    })
    .await
}

/// Who holds each entry, and the revision of each the hub's own
/// hub-managed directory holds.
struct Holding {
    /// The holders of each entry, by entry id: the nodes the hub manages
    /// and the hub itself, as [`SELF_NODE`].
    holders: BTreeMap<String, Vec<String>>,
    own: BTreeMap<String, String>,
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

    fn listed(&self, entry: &LibraryEntry) -> ListedEntry {
        let mirrored = self.own.get(&entry.id) == Some(&entry.revision);
        ListedEntry {
            id: entry.id.clone(),
            kind: entry.kind,
            name: entry.name.clone(),
            description: entry.description.clone(),
            revision: entry.revision.clone(),
            holders: self
                .holders
                .get(&entry.id)
                .into_iter()
                .flatten()
                .map(|holder| {
                    let (status, error) = match holder == SELF_NODE {
                        true if mirrored => (HolderStatus::Current, None),
                        true => (HolderStatus::Pending, None),
                        false => self.synced.of(holder, self.tenures.get(holder), entry),
                    };
                    HolderReply {
                        holder: holder.clone(),
                        status,
                        error,
                    }
                })
                .collect(),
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

#[cfg(test)]
mod tests {
    use super::{MAX_ENTRIES, TOO_MANY, node_entry_path};
    use crate::manage::library::store::Kind;

    const AWKWARD_NAME: &str = "a b%#?";
    const ENCODED_PATH: &str = "/manage/library/skills/a%20b%25%23%3F";

    #[test]
    fn the_limit_message_names_its_limit() {
        assert!(TOO_MANY.contains(&MAX_ENTRIES.to_string()), "{TOO_MANY}");
    }

    #[test]
    fn an_imported_name_is_encoded_as_one_path_segment() {
        assert_eq!(
            node_entry_path(Kind::Skill, AWKWARD_NAME).as_deref(),
            Some(ENCODED_PATH)
        );
    }
}
