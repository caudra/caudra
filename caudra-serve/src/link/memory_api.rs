//! `/api/memory/collections`: what a signed-in browser or phone reads of the
//! global memory collections the hub holds, without keeping a copy, and
//! where the hub's owner shares a collection with a node or stops.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, put};
use axum::{Json, Router};
use caudra_agent::memory::store::MemoryError;
use caudra_agent::memory::sync::{HubSync, SyncError};
use caudra_storage::id::{Node, canonical_id};
use caudra_storage::memory_collections::Collection;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::task;

use super::LinkHub;
#[cfg(test)]
use super::hub_credentials::Pause;
use crate::routes::AppState;

pub(crate) const COLLECTIONS_PATH: &str = "/api/memory/collections";
pub(crate) const COLLECTION_PATH: &str = "/api/memory/collections/{collection}";
pub(crate) const NOTE_PATH: &str = "/api/memory/collections/{collection}/notes/{name}";
pub(crate) const MEMBER_PATH: &str = "/api/memory/collections/{collection}/members/{node}";
const MEMORY_OFF: &str = "This server shares no memory collections\n";
const NO_COLLECTION: &str = "No collection has this name\n";
const NO_NOTE: &str = "The collection has no note of this name\n";
const NO_NODE: &str = "No node with this id is paired with this server\n";
const ACCEPTED_HERE: &str =
    "This server accepted the collection from another hub, so it cannot share it\n";
const UNSUPPORTED: &str = "Memory sync runs on Linux and macOS only\n";
const NOT_READ: &str = "The server could not read its memory; see the server's log\n";

/// A collection as `GET /api/memory/collections` lists it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CollectionView {
    pub name: String,
    /// The nodes it is shared with.
    pub members: BTreeSet<String>,
}

/// A collection's notes, `None` while its folder is missing.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CollectionNotes {
    pub name: String,
    pub members: BTreeSet<String>,
    pub notes: Option<Vec<NoteView>>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NoteView {
    pub name: String,
    pub bytes: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NoteText {
    pub name: String,
    pub body: String,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(COLLECTIONS_PATH, get(list))
        .route(COLLECTION_PATH, get(notes))
        .route(NOTE_PATH, get(note))
        .route(MEMBER_PATH, put(share).delete(unshare))
}

/// Why a request was refused, answered as its status and a line of text.
type Refusal = (StatusCode, String);

fn refusal(status: StatusCode, line: &str) -> Refusal {
    (status, line.to_owned())
}

fn hub_sync(state: &AppState) -> Result<(Arc<LinkHub>, Arc<HubSync>), Refusal> {
    let links = state
        .nodes
        .links()
        .map_err(|unavailable| (StatusCode::SERVICE_UNAVAILABLE, format!("{unavailable}\n")))?;
    let sync = links
        .memory_sync()
        .ok_or_else(|| refusal(StatusCode::SERVICE_UNAVAILABLE, MEMORY_OFF))?;
    Ok((Arc::clone(links), sync))
}

fn named(collection: &str) -> Result<Collection, Refusal> {
    Collection::new(collection).map_err(|_| refusal(StatusCode::NOT_FOUND, NO_COLLECTION))
}

/// Runs `read` on a blocking thread, answering its error as the server's.
async fn read<T: Send + 'static>(
    read: impl FnOnce() -> Result<T, SyncError> + Send + 'static,
) -> Result<T, Refusal> {
    match task::spawn_blocking(read).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => {
            tracing::error!(%error, "could not read the memory collections");
            Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, NOT_READ))
        }
        Err(error) => {
            tracing::error!(%error, "a memory read did not finish");
            Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, NOT_READ))
        }
    }
}

/// `GET /api/memory/collections`: every collection the hub holds or shares.
async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<CollectionView>>, Refusal> {
    let (_, sync) = hub_sync(&state)?;
    let collections = read(move || sync.collections()).await?;
    Ok(Json(
        collections
            .into_iter()
            .map(|(collection, members)| CollectionView {
                name: collection.to_string(),
                members,
            })
            .collect(),
    ))
}

/// `GET /api/memory/collections/{collection}`: its notes by name and size.
async fn notes(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Result<Json<CollectionNotes>, Refusal> {
    let (_, sync) = hub_sync(&state)?;
    let collection = named(&name)?;
    let found = read(move || {
        let Some(members) = sync.collections()?.remove(&collection) else {
            return Ok(None);
        };
        Ok(Some((members, sync.notes(&collection)?)))
    })
    .await?;
    let (members, notes) = found.ok_or_else(|| refusal(StatusCode::NOT_FOUND, NO_COLLECTION))?;
    Ok(Json(CollectionNotes {
        name,
        members,
        notes: notes.map(|notes| {
            notes
                .into_iter()
                .map(|(name, bytes)| NoteView { name, bytes })
                .collect()
        }),
    }))
}

/// `GET /api/memory/collections/{collection}/notes/{name}`: the note's text
/// as its file on the hub holds it.
async fn note(
    State(state): State<Arc<AppState>>,
    Path((collection, name)): Path<(String, String)>,
) -> Result<Json<NoteText>, Refusal> {
    let (_, sync) = hub_sync(&state)?;
    let collection = named(&collection)?;
    let wanted = name.clone();
    let body = read(move || match sync.note(&collection, &wanted) {
        Err(SyncError::Memory(MemoryError::InvalidName { .. })) => Ok(None),
        read => read,
    })
    .await?
    .ok_or_else(|| refusal(StatusCode::NOT_FOUND, NO_NOTE))?;
    Ok(Json(NoteText { name, body }))
}

/// `PUT /api/memory/collections/{collection}/members/{node}`: shares the
/// collection with paired node `node`, which syncs it once it accepts it.
async fn share(
    State(state): State<Arc<AppState>>,
    Path((collection, node)): Path<(String, String)>,
) -> Result<StatusCode, Refusal> {
    change(&state, &collection, canonical_id::<Node>(&node), true).await
}

/// `DELETE /api/memory/collections/{collection}/members/{node}`: stops
/// sharing it. The node keeps its copy.
async fn unshare(
    State(state): State<Arc<AppState>>,
    Path((collection, node)): Path<(String, String)>,
) -> Result<StatusCode, Refusal> {
    change(&state, &collection, canonical_id::<Node>(&node), false).await
}

async fn change(
    state: &AppState,
    collection: &str,
    node: String,
    member: bool,
) -> Result<StatusCode, Refusal> {
    let (links, sync) = hub_sync(state)?;
    let collection = named(collection)?;
    read(move || {
        let _turn = links.granting();
        if member && !links.pairs(&node) {
            return Ok(Err(refusal(StatusCode::NOT_FOUND, NO_NODE)));
        }
        #[cfg(test)]
        links.hub_credentials.paused(Pause::Checked);
        let changed = match member {
            true => sync.share(&collection, &node),
            false => sync.unshare(&collection, &node),
        };
        match changed {
            Err(SyncError::Accepted(_)) => Ok(Err(refusal(StatusCode::CONFLICT, ACCEPTED_HERE))),
            Err(SyncError::Unsupported) => {
                Ok(Err(refusal(StatusCode::NOT_IMPLEMENTED, UNSUPPORTED)))
            }
            changed => changed.map(|_| Ok(StatusCode::NO_CONTENT)),
        }
    })
    .await?
}

impl LinkHub {
    /// Whether node `id` is paired with this hub and not revoked.
    fn pairs(&self, id: &str) -> bool {
        self.pairing.registry.list().is_ok_and(|records| {
            records
                .iter()
                .any(|record| record.id == id && record.revoked_at.is_none())
        })
    }
}
