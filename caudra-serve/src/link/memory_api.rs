//! `/api/memory`: what a signed-in browser or phone reads and changes of
//! the memory the hub holds, as [`crate::memory_admin`] describes it, and
//! which nodes each shared collection goes to.
//!
//! `GET /api/memory/collections` lists every collection with the catalog's
//! revision, and `POST` there with `If-None-Match: *` creates a shared one.
//! `GET`, `PATCH` and `DELETE /api/memory/collections/{collection}` read,
//! change and delete one, `?with_notes=true` deleting its notes too, and
//! `GET`, `PUT` and `DELETE …/notes/{name}` do the same to a note.
//! `POST /api/memory/bulk` moves or deletes many notes. `GET` and `POST
//! /api/memory/assignments` read and change which nodes each shared
//! collection goes to, and whether the hub's own sessions use it, as the
//! holder [`SELF_NODE`], which takes effect at once.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use caudra_agent::memory::sync::{HubSync, Kept, SyncError};
use caudra_storage::id::{Node, canonical_id};
use caudra_storage::memory_collections::{Collection, CollectionStoreError};
use http::header::IF_NONE_MATCH;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use super::hub_credentials::Pause;
use super::{LinkHub, NodeKind};
use crate::access::Scope;
use crate::auth::Principal;
use crate::memory_admin::{
    self, ANY_REVISION, Address, AdminError, LOCAL_COLLECTION_KIND, LOCAL_NOT_DELETED,
    MAX_BULK_ITEMS, MemoryAdmin, NodeView, Nodes, READ_ONLY_KIND, address, answered, blocking,
    catalog_match, collection_match, parsed,
};
use crate::node::SELF_NODE;
use crate::precondition::{REVISION_REQUIRED_KIND, refused};
use crate::routes::AppState;

pub(crate) const COLLECTIONS_PATH: &str = "/api/memory/collections";
pub(crate) const ACTIVITY_PATH: &str = "/api/memory/activity";
pub(crate) const COLLECTION_PATH: &str = "/api/memory/collections/{collection}";
const PLACEMENT_PATH: &str = "/api/memory/collections/{collection}/placement-review";
pub(crate) const NOTE_PATH: &str = "/api/memory/collections/{collection}/notes/{name}";
pub(crate) const BULK_PATH: &str = "/api/memory/bulk";
pub(crate) const ASSIGNMENTS_PATH: &str = "/api/memory/assignments";
pub(crate) const MEMORY_OFF_KIND: &str = "memory_off";
pub(crate) const UNDELETABLE_KIND: &str = "undeletable";
pub(crate) const NOT_EMPTY_KIND: &str = "not_empty";
const MEMORY_OFF: &str = "This server shares no memory collections";
const CREATE_REQUIRED: &str = "Send If-None-Match: * to create a collection";
const FALLBACK: &str = "Every project falls back to the default collection, so it stays";
const HOLDS_NOTES: &str =
    "The collection holds notes. Delete with ?with_notes=true to delete them too";
const MIRRORED: &str =
    "This machine mirrors the collection from its hub, so only that hub deletes it";
const INVALID_CHANGES: &str = "Send {\"changes\": [{\"collection\": …, \"add\": [node, …], \"remove\": [node, …]}]}, at most 1024 nodes in all";
pub(crate) const ASSIGNMENT_CHANGED: &str = "changed which machines use a shared memory collection";
const ADDED_CHANGE: &str = "added";
const REMOVED_CHANGE: &str = "removed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    #[serde(default)]
    with_notes: bool,
}

/// Which nodes each shared collection goes to, and every node it may.
/// [`SELF_NODE`] holds each collection the hub's own sessions use.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Assignments {
    pub revision: String,
    pub assignments: Vec<Assignment>,
    pub nodes: Vec<NodeView>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Assignment {
    pub collection: String,
    pub nodes: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    changes: Vec<Change>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    collection: String,
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemberOutcome {
    Added,
    Removed,
    Unchanged,
    Refused,
}

/// Why a change of members was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemberRefusal {
    UnknownCollection,
    /// A project's own memory never leaves its machine.
    LocalCollection,
    /// No node with the id is paired, or it is revoked.
    UnknownNode,
    /// The hub does not grant the node the `memory` scope.
    NoMemoryGrant,
    /// This machine mirrors the collection from a hub of its own.
    Mirrored,
    /// Memory sync runs on Linux and macOS only.
    Unsupported,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct MemberResult {
    pub collection: String,
    pub node: String,
    pub outcome: MemberOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<MemberRefusal>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Assigned {
    /// The catalog's revision after the change.
    pub revision: String,
    pub results: Vec<MemberResult>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(COLLECTIONS_PATH, get(list).post(create))
        .route(ACTIVITY_PATH, get(activity))
        .route(
            COLLECTION_PATH,
            get(read).patch(change_collection).delete(remove),
        )
        .route(
            NOTE_PATH,
            get(read_note).put(write_note).delete(delete_note),
        )
        .route(BULK_PATH, post(bulk))
        .route("/api/memory/move-review", get(review_move))
        .route(PLACEMENT_PATH, get(placement).post(start_placement))
        .route(ASSIGNMENTS_PATH, get(assignments).post(assign))
}

/// The hub, its sync and its memory, `503` while it shares no memory.
fn hub_sync(state: &AppState) -> Result<(Arc<LinkHub>, Arc<HubSync>, MemoryAdmin), Box<Response>> {
    let links = super::api::links(state)?;
    let sync = links.memory_sync().ok_or_else(|| {
        Box::new(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            MEMORY_OFF,
            MEMORY_OFF_KIND,
        ))
    })?;
    let admin = MemoryAdmin::new(links.store.clone());
    Ok((Arc::clone(links), sync, admin))
}

/// The hub's memory with the nodes it pairs with, `503` while it shares no
/// memory.
async fn hub_memory(state: &AppState) -> Result<(MemoryAdmin, Nodes), Box<Response>> {
    let (links, _, admin) = hub_sync(state)?;
    Ok((admin, links.memory_nodes().await))
}

macro_rules! or_refused {
    ($answer:expr) => {
        match $answer {
            Ok(value) => value,
            Err(refusal) => return *refusal,
        }
    };
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    let (admin, nodes) = or_refused!(hub_memory(&state).await);
    memory_admin::list(admin, nodes).await
}

async fn activity(
    State(state): State<Arc<AppState>>,
    Query(query): Query<memory_admin::activity::ActivityQuery>,
) -> Response {
    let (_, _, admin) = or_refused!(hub_sync(&state));
    memory_admin::activity::get(admin, query).await
}

async fn placement(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<memory_admin::placement::QueryProject>,
) -> Response {
    let (admin, _) = or_refused!(hub_memory(&state).await);
    memory_admin::placement::get(admin, id, q).await
}

async fn start_placement(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (admin, nodes) = or_refused!(hub_memory(&state).await);
    memory_admin::placement::start(admin, id, nodes, None, headers, body).await
}

/// `POST /api/memory/collections` with `If-None-Match: *`.
async fn create(State(state): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    let (admin, nodes) = or_refused!(hub_memory(&state).await);
    if headers.get(IF_NONE_MATCH).map(|value| value.as_bytes()) != Some(ANY_REVISION.as_bytes()) {
        return refused(
            StatusCode::PRECONDITION_REQUIRED,
            CREATE_REQUIRED,
            REVISION_REQUIRED_KIND,
        );
    }
    memory_admin::create(admin, nodes, body).await
}

async fn read(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let (admin, nodes) = or_refused!(hub_memory(&state).await);
    memory_admin::read(admin, nodes, id).await
}

async fn change_collection(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (admin, nodes) = or_refused!(hub_memory(&state).await);
    memory_admin::change_collection(admin, None, nodes, id, headers, body).await
}

/// `DELETE /api/memory/collections/{collection}` at the revision
/// `If-Match` names: refused for the default collection, for one holding
/// notes unless `with_notes`, and for a project's own memory.
async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(Removal { with_notes }): Query<Removal>,
    headers: HeaderMap,
) -> Response {
    let (links, sync, admin) = or_refused!(hub_sync(&state));
    let nodes = links.memory_nodes().await;
    let answer = blocking(None, move || {
        let address = address(&id)?;
        let Address::Shared(collection) = &address else {
            return Err(AdminError::Refused(
                LOCAL_NOT_DELETED,
                LOCAL_COLLECTION_KIND,
                StatusCode::CONFLICT,
            ));
        };
        let expected = collection_match(&headers)?;
        if *collection == caudra_storage::memory_collections::Collection::fallback() {
            return Err(AdminError::Refused(
                FALLBACK,
                UNDELETABLE_KIND,
                StatusCode::CONFLICT,
            ));
        }
        let generation = headers
            .get("if-collection-generation")
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
            .ok_or(AdminError::Refused(
                "Send the generation read with this collection.",
                REVISION_REQUIRED_KIND,
                StatusCode::PRECONDITION_REQUIRED,
            ))?;
        match sync.delete_incarnation(collection, expected, Some(generation), with_notes) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(kept)) => Err(match kept {
                Kept::Fallback => {
                    AdminError::Refused(FALLBACK, UNDELETABLE_KIND, StatusCode::CONFLICT)
                }
                Kept::HoldsNotes => {
                    AdminError::Refused(HOLDS_NOTES, NOT_EMPTY_KIND, StatusCode::CONFLICT)
                }
                Kept::Mirrored => {
                    AdminError::Refused(MIRRORED, READ_ONLY_KIND, StatusCode::CONFLICT)
                }
            }),
            Err(SyncError::Collections(error))
                if matches!(*error, CollectionStoreError::Stale { .. }) =>
            {
                Err(admin.stale(&address, &nodes))
            }
            Err(error) => Err(sync_error(error)),
        }
    })
    .await;
    match answer {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => error.into_response(),
    }
}

async fn read_note(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Path<(String, String)>,
) -> Response {
    let (admin, _) = or_refused!(hub_memory(&state).await);
    memory_admin::read_note(admin, id, name).await
}

async fn write_note(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (_, _, admin) = or_refused!(hub_sync(&state));
    memory_admin::write_note(admin, None, id, name, headers, body).await
}

async fn delete_note(
    State(state): State<Arc<AppState>>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let (_, _, admin) = or_refused!(hub_sync(&state));
    memory_admin::delete_note(admin, None, id, name, headers).await
}

async fn bulk(State(state): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    let (_, _, admin) = or_refused!(hub_sync(&state));
    memory_admin::bulk(admin, None, headers, body).await
}

async fn review_move(
    State(state): State<Arc<AppState>>,
    Query(selection): Query<memory_admin::reviewed_move::Selection>,
) -> Response {
    let (admin, nodes) = or_refused!(hub_memory(&state).await);
    answered(blocking(None, move || admin.review_move(selection, &nodes)).await)
}

/// `GET /api/memory/assignments`: the nodes each shared collection goes
/// to, with the catalog's revision.
async fn assignments(State(state): State<Arc<AppState>>) -> Response {
    let (admin, nodes) = or_refused!(hub_memory(&state).await);
    let answer = blocking(None, move || {
        let catalog = admin.catalog(&nodes)?;
        Ok(Assignments {
            revision: catalog.revision,
            assignments: catalog
                .collections
                .into_iter()
                .filter(|view| view.project.is_none())
                .map(|view| Assignment {
                    nodes: view
                        .members
                        .into_iter()
                        .map(|member| member.id)
                        .chain(view.meta.used_here.then(|| SELF_NODE.to_owned()))
                        .collect(),
                    collection: view.id,
                })
                .collect(),
            nodes: nodes.into_values().collect(),
        })
    })
    .await;
    answered(answer)
}

/// `POST /api/memory/assignments` at the catalog revision `If-Match`
/// names: adds and removes nodes of shared collections at once, refusing
/// each node no change may name. [`SELF_NODE`] has the hub's own sessions
/// use the collection or stop, while its nodes keep it.
async fn assign(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (links, sync, admin) = or_refused!(hub_sync(&state));
    let answer = blocking(None, move || {
        let expected = catalog_match(&headers)?;
        let Changes { changes } = parsed(&body)?;
        let named: usize = changes
            .iter()
            .map(|change| change.add.len() + change.remove.len())
            .sum();
        if changes.is_empty() || named > MAX_BULK_ITEMS {
            return Err(AdminError::InvalidBody(INVALID_CHANGES.to_owned()));
        }
        let _turn = links.granting();
        let current = admin.revision()?;
        if current != expected {
            return Err(AdminError::StaleCatalog(current));
        }
        let mut results = Vec::new();
        for change in changes {
            let target = match Address::parse(&change.collection) {
                Some(Address::Local(_)) => Err(MemberRefusal::LocalCollection),
                Some(Address::Shared(collection)) if admin.holds(&collection)? => Ok(collection),
                _ => Err(MemberRefusal::UnknownCollection),
            };
            for (node, adding) in change
                .add
                .iter()
                .map(|node| (node, true))
                .chain(change.remove.iter().map(|node| (node, false)))
            {
                let node = canonical_id::<Node>(node);
                let (outcome, reason) = match &target {
                    Ok(collection) if node == SELF_NODE => used_here(&admin, collection, adding)?,
                    Ok(collection) => links.change_member(&sync, collection, &node, adding)?,
                    Err(refusal) => (MemberOutcome::Refused, Some(*refusal)),
                };
                results.push(MemberResult {
                    collection: change.collection.clone(),
                    node,
                    outcome,
                    reason,
                });
            }
        }
        audit(&principal, &results);
        Ok(Assigned {
            revision: admin.revision()?,
            results,
        })
    })
    .await;
    answered(answer)
}

/// Has the hub's own sessions use shared `collection`, or stop, as
/// `adding` says. Its nodes never hear of it.
fn used_here(
    admin: &MemoryAdmin,
    collection: &Collection,
    adding: bool,
) -> Result<(MemberOutcome, Option<MemberRefusal>), AdminError> {
    let refusal = |reason| Ok((MemberOutcome::Refused, Some(reason)));
    match admin.set_used_here(collection, adding) {
        Ok(changed) => Ok((outcome(changed, adding), None)),
        Err(CollectionStoreError::Mirrored(_)) => refusal(MemberRefusal::Mirrored),
        Err(CollectionStoreError::NotFound(_)) => refusal(MemberRefusal::UnknownCollection),
        Err(CollectionStoreError::LocalAlwaysUsed) => refusal(MemberRefusal::LocalCollection),
        Err(error) => Err(error.into()),
    }
}

fn outcome(changed: bool, adding: bool) -> MemberOutcome {
    match (changed, adding) {
        (false, _) => MemberOutcome::Unchanged,
        (true, true) => MemberOutcome::Added,
        (true, false) => MemberOutcome::Removed,
    }
}

/// The hub's audit line for each holder a change added or removed: who
/// asked, of which collection, and for which holder.
fn audit(principal: &Principal, results: &[MemberResult]) {
    let acting = principal.acting();
    for result in results {
        let change = match result.outcome {
            MemberOutcome::Added => ADDED_CHANGE,
            MemberOutcome::Removed => REMOVED_CHANGE,
            MemberOutcome::Unchanged | MemberOutcome::Refused => continue,
        };
        tracing::info!(
            ?acting,
            collection = %result.collection,
            node = %result.node,
            change,
            "{ASSIGNMENT_CHANGED}"
        );
    }
}

fn sync_error(error: SyncError) -> AdminError {
    match error {
        SyncError::Collections(error) => AdminError::from(*error),
        SyncError::Memory(error) => AdminError::from(error),
        error => AdminError::Storage(error.to_string()),
    }
}

impl LinkHub {
    /// Every node paired and not revoked, by id.
    pub(super) async fn memory_nodes(&self) -> Nodes {
        let views = match self.views().await {
            Ok(views) => views,
            Err(error) => {
                tracing::warn!(%error, "could not read the paired nodes for the memory routes");
                return Nodes::new();
            }
        };
        views
            .into_iter()
            .filter(|view| view.kind == NodeKind::Remote && view.revoked_at.is_none())
            .map(|view| {
                let node = NodeView {
                    memory_allowed: view.scopes.contains(&Scope::Memory),
                    id: view.id,
                    label: view.label,
                    online: view.online,
                };
                (node.id.clone(), node)
            })
            .collect()
    }

    /// Adds node `node` to shared `collection`'s members or removes it, as
    /// `adding` says. Only a paired node the hub grants `memory` is added.
    /// Runs on its turn of [`Self::granting`], which the caller holds.
    fn change_member(
        &self,
        sync: &HubSync,
        collection: &Collection,
        node: &str,
        adding: bool,
    ) -> Result<(MemberOutcome, Option<MemberRefusal>), AdminError> {
        if adding {
            match self.memory_grant(node) {
                None => return Ok((MemberOutcome::Refused, Some(MemberRefusal::UnknownNode))),
                Some(false) => {
                    return Ok((MemberOutcome::Refused, Some(MemberRefusal::NoMemoryGrant)));
                }
                Some(true) => {}
            }
            #[cfg(test)]
            self.hub_credentials.paused(Pause::Checked);
        }
        let changed = match adding {
            true => sync.share(collection, node),
            false => sync.unshare(collection, node),
        };
        Ok(match changed {
            Ok(changed) => (outcome(changed, adding), None),
            Err(SyncError::Accepted(_)) => (MemberOutcome::Refused, Some(MemberRefusal::Mirrored)),
            Err(SyncError::Unsupported) => {
                (MemberOutcome::Refused, Some(MemberRefusal::Unsupported))
            }
            Err(error) => return Err(sync_error(error)),
        })
    }

    /// Whether node `id`, paired with this hub and not revoked, has the
    /// `memory` scope; `None` when no such node is paired.
    fn memory_grant(&self, id: &str) -> Option<bool> {
        let records = self.pairing.registry.list().ok()?;
        records
            .into_iter()
            .find(|record| record.id == id && record.revoked_at.is_none())
            .map(|record| record.scopes.contains(&Scope::Memory))
    }
}
