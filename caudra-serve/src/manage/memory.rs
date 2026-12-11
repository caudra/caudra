//! `manage/memory`: the node's own memory, which the hub that manages it
//! audits and edits as [`crate::memory_admin`] describes: its project
//! memories and its global collections, shared ones it mirrors from a hub
//! included. `GET manage/memory/collections` lists them, `GET` and `PATCH
//! manage/memory/collections/{collection}` read one and change what it says,
//! `GET`, `PUT` and `DELETE …/notes/{name}` read and change its notes, and
//! `POST manage/memory/bulk` moves or deletes many. Only the hub a
//! collection is mirrored from changes what it says; its notes change here
//! and sync.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use http::HeaderMap;

use super::ManageGuard;
use crate::memory_admin::{self, MemoryAdmin, Nodes};
use crate::node::NodeState;

pub(crate) const COLLECTIONS_PATH: &str = "/manage/memory/collections";
pub(crate) const PROJECTS_PATH: &str = "/manage/memory/projects";
pub(crate) const ACTIVITY_PATH: &str = "/manage/memory/activity";
pub(crate) const SEARCH_PATH: &str = "/manage/memory/search";
pub(crate) const COLLECTION_PATH: &str = "/manage/memory/collections/{collection}";
pub(crate) const PLACEMENT_PATH: &str = "/manage/memory/collections/{collection}/placement-review";
pub(crate) const NOTE_PATH: &str = "/manage/memory/collections/{collection}/notes/{name}";
pub(crate) const BULK_PATH: &str = "/manage/memory/bulk";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "memory.read";
pub(super) const WRITE_OPERATION: &str = "memory.write";

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(PROJECTS_PATH, get(projects))
        .route(ACTIVITY_PATH, get(activity))
        .route(SEARCH_PATH, get(search))
        .route(COLLECTIONS_PATH, get(list))
        .route(COLLECTION_PATH, get(read).patch(change))
        .route(
            NOTE_PATH,
            get(read_note).put(write_note).delete(delete_note),
        )
        .route(BULK_PATH, post(bulk))
        .route(PLACEMENT_PATH, get(placement).post(start_placement))
}

fn admin(state: &NodeState) -> MemoryAdmin {
    MemoryAdmin::new(state.state_dir.clone())
}

async fn list(State(state): State<Arc<NodeState>>) -> Response {
    memory_admin::list(admin(&state), Nodes::new()).await
}

async fn activity(
    State(state): State<Arc<NodeState>>,
    Query(query): Query<memory_admin::activity::ActivityQuery>,
) -> Response {
    memory_admin::activity::get(admin(&state), query).await
}

async fn search(
    State(state): State<Arc<NodeState>>,
    Query(query): Query<memory_admin::search::SearchQuery>,
) -> Response {
    memory_admin::search::get(admin(&state), query).await
}

async fn placement(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(q): Query<memory_admin::placement::QueryProject>,
) -> Response {
    memory_admin::placement::get(admin(&state), id, q).await
}

async fn start_placement(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    memory_admin::placement::start(admin(&state), id, Nodes::new(), Some(guard), headers, body)
        .await
}

async fn projects(State(state): State<Arc<NodeState>>) -> Response {
    memory_admin::answered(
        memory_admin::blocking(None, move || admin(&state).target_projects()).await,
    )
}

async fn read(State(state): State<Arc<NodeState>>, Path(id): Path<String>) -> Response {
    memory_admin::read(admin(&state), Nodes::new(), id).await
}

async fn change(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    memory_admin::change_collection(admin(&state), Some(guard), Nodes::new(), id, headers, body)
        .await
}

async fn read_note(
    State(state): State<Arc<NodeState>>,
    Path((id, name)): Path<(String, String)>,
) -> Response {
    memory_admin::read_note(admin(&state), id, name).await
}

async fn write_note(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    memory_admin::write_note(admin(&state), Some(guard), id, name, headers, body).await
}

async fn delete_note(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    memory_admin::delete_note(admin(&state), Some(guard), id, name, headers).await
}

async fn bulk(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    memory_admin::bulk(admin(&state), Some(guard), headers, body).await
}
