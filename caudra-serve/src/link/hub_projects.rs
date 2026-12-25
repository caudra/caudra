//! `/api/hub-projects`: the hub's project registry, as a signed-in browser
//! or phone reads and decides it. `GET` lists every project with its
//! evidence, aliases and the folders bound to it, on this machine and on
//! each node, and the folders refused every project; `GET .../review` the
//! folders waiting for a decision and the projects that may merge.
//! `PATCH` and `DELETE` on a project rename or describe it and delete it,
//! each at the revision it was read at, and `merge` folds one project into
//! another. `bind`, `unbind` and `split` decide one folder: on this
//! machine at once, and on a node the hub manages over its projects
//! channel, which the hub shows at once until the node reports it back. A
//! `bind` or `unbind` that answers a question names the `guess` it was about,
//! and changes nothing once that is outdated.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Display;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use caudra_agent::projects::operator::{self, FolderOverview, Overview};
use caudra_agent::projects::sync::{self, ProjectsSyncError};
use caudra_agent::projects::{ProjectsError, merge};
use caudra_storage::id::{Node, canonical_id};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{
    BindingState, DecidedBy, ProjectEdit, ProjectKind, ProjectRegistryError,
};
use http::StatusCode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::api::links;
use super::hub_env::INVALID_BODY_KIND;
use super::{LinkHub, blocking};
use crate::access::{self, Action, Requester, Resource, Scope, Target, authorize};
use crate::agents::REVISION_CONFLICT;
use crate::auth::Principal;
use crate::precondition::refused;
use crate::routes::AppState;

pub(crate) const HUB_PROJECTS_PATH: &str = "/api/hub-projects";
pub(crate) const HUB_PROJECT_PATH: &str = "/api/hub-projects/{id}";
pub(crate) const HUB_PROJECTS_REVIEW_PATH: &str = "/api/hub-projects/review";
pub(crate) const HUB_PROJECTS_MERGE_PATH: &str = "/api/hub-projects/merge";
pub(crate) const HUB_PROJECTS_BIND_PATH: &str = "/api/hub-projects/bind";
pub(crate) const HUB_PROJECTS_UNBIND_PATH: &str = "/api/hub-projects/unbind";
pub(crate) const HUB_PROJECTS_SPLIT_PATH: &str = "/api/hub-projects/split";
pub(crate) const UNKNOWN_PROJECT_KIND: &str = "unknown_project";
pub(crate) const UNKNOWN_FOLDER_KIND: &str = "unknown_folder";
pub(crate) const UNKNOWN_NODE_KIND: &str = "unknown_node";
pub(crate) const NODE_OFFLINE_KIND: &str = "node_offline";
pub(crate) const GUESS_OUTDATED_KIND: &str = "guess_outdated";
const SPACES_APART_KIND: &str = "spaces_apart";
const UNREADABLE_KIND: &str = "unreadable";
const UNKNOWN_PROJECT: &str = "The hub knows no project by this id. Read the projects again";
const UNKNOWN_FOLDER: &str = "The hub knows no such folder. Read the projects again";
const UNKNOWN_NODE: &str = "No node with this id is paired with this server";
const STALE: &str =
    "The project changed since it was read. Read it again and make the change again";
const SPACES_APART: &str =
    "The projects belong to different spaces. Move one of them to the other's space first";
const NODE_OFFLINE: &str = "The node is not syncing its projects with the hub now, so nothing changed. Try again once it is online";
const GUESS_OUTDATED: &str = "Caudra now sees another project in this folder. Try again.";
const INVALID_BODY: &str = "Send the fields this route takes, as JSON";
const NO_NAME: &str = "A project needs a name";
const UNREADABLE: &str = "The hub could not read its projects; see the server's log";

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(HUB_PROJECTS_PATH, get(list))
        .route(HUB_PROJECTS_REVIEW_PATH, get(review))
        .route(HUB_PROJECT_PATH, patch(change).delete(remove))
        .route(HUB_PROJECTS_MERGE_PATH, post(merged))
        .route(HUB_PROJECTS_BIND_PATH, post(bind))
        .route(HUB_PROJECTS_UNBIND_PATH, post(unbind))
        .route(HUB_PROJECTS_SPLIT_PATH, post(split))
}

#[derive(Serialize)]
struct ProjectRef {
    id: ProjectId,
    name: String,
}

#[derive(Serialize)]
struct EvidenceView {
    remotes: BTreeSet<String>,
    /// How many first commits tie folders to it.
    roots: usize,
    names: BTreeSet<String>,
    packages: BTreeSet<String>,
}

/// A folder, `node` `None` on this machine, whose `path` is the whole path
/// there and the folder's name on a node.
#[derive(Serialize)]
struct FolderView {
    node: Option<String>,
    /// What the hub lists the node as.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    /// Whether the hub's operator may decide it: always on this machine, and
    /// on a node while the hub manages it.
    managed: bool,
    local_id: String,
    path: String,
    state: BindingState,
    #[serde(skip_serializing_if = "Option::is_none")]
    decided_by: Option<DecidedBy>,
    candidates: Vec<ProjectRef>,
}

#[derive(Serialize)]
struct ProjectView {
    id: ProjectId,
    name: String,
    description: String,
    kind: ProjectKind,
    issued_by: String,
    revision: u64,
    created_ms: u64,
    aliases: Vec<ProjectId>,
    evidence: EvidenceView,
    folders: Vec<FolderView>,
}

#[derive(Serialize)]
struct ProjectsReply {
    projects: Vec<ProjectView>,
    /// The folders refused every project.
    unbound: Vec<FolderView>,
}

#[derive(Serialize)]
struct MergeView {
    from: ProjectRef,
    into: ProjectRef,
}

#[derive(Serialize)]
struct ReviewReply {
    /// Suggested and pending folders, with the projects suggested for each.
    folders: Vec<FolderView>,
    /// Projects whose evidence ties them to another, each pair once.
    merges: Vec<MergeView>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectChange {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Merge {
    from: ProjectId,
    into: ProjectId,
}

/// A folder of this machine, `node` `None`, or of a node.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Folder {
    #[serde(default)]
    node: Option<String>,
    local_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bind {
    #[serde(default)]
    node: Option<String>,
    local_id: String,
    project: ProjectId,
    #[serde(default)]
    guess: Option<ProjectId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unbind {
    #[serde(default)]
    node: Option<String>,
    local_id: String,
    #[serde(default)]
    guess: Option<ProjectId>,
}

#[derive(Serialize)]
struct Decided {
    /// The project the folder is bound to now, `None` once refused.
    project: Option<ProjectId>,
}

/// What the operator decided for a folder.
enum Choice {
    Bind(ProjectId),
    Unbind,
    /// A new project of the folder's own.
    Split,
    /// Whether the folder `belongs` to the project Caudra matched it to by
    /// itself, which counts only while that match stands.
    Answer {
        guess: ProjectId,
        belongs: bool,
    },
}

enum Failure {
    Refused(StatusCode, &'static str, &'static str),
    Access(access::Refusal),
    Unreadable(String),
}

impl Failure {
    fn unreadable(error: impl Display) -> Self {
        Self::Unreadable(error.to_string())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(status, kind, message) => refused(status, message, kind),
            Self::Access(refusal) => refusal.into_response(),
            Self::Unreadable(error) => {
                tracing::error!(%error, "could not read or change the hub's projects");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    UNREADABLE,
                    UNREADABLE_KIND,
                )
            }
        }
    }
}

impl From<ProjectsError> for Failure {
    fn from(error: ProjectsError) -> Self {
        match error {
            ProjectsError::Registry(error) => error.into(),
            ProjectsError::UnknownFolder(_) => unknown_folder(),
            error => Self::unreadable(error),
        }
    }
}

impl From<ProjectRegistryError> for Failure {
    fn from(error: ProjectRegistryError) -> Self {
        match error {
            ProjectRegistryError::NotFound(_) => unknown_project(),
            ProjectRegistryError::Conflict { .. } => {
                Self::Refused(StatusCode::CONFLICT, REVISION_CONFLICT, STALE)
            }
            ProjectRegistryError::Apart { .. } => {
                Self::Refused(StatusCode::CONFLICT, SPACES_APART_KIND, SPACES_APART)
            }
            error => Self::unreadable(error),
        }
    }
}

impl From<ProjectsSyncError> for Failure {
    fn from(error: ProjectsSyncError) -> Self {
        match error {
            ProjectsSyncError::Registry(error) => error.into(),
            error => Self::unreadable(error),
        }
    }
}

fn unknown_project() -> Failure {
    Failure::Refused(StatusCode::NOT_FOUND, UNKNOWN_PROJECT_KIND, UNKNOWN_PROJECT)
}

fn unknown_folder() -> Failure {
    Failure::Refused(StatusCode::NOT_FOUND, UNKNOWN_FOLDER_KIND, UNKNOWN_FOLDER)
}

fn guess_outdated() -> Failure {
    Failure::Refused(StatusCode::CONFLICT, GUESS_OUTDATED_KIND, GUESS_OUTDATED)
}

fn invalid_body() -> Failure {
    Failure::Refused(StatusCode::BAD_REQUEST, INVALID_BODY_KIND, INVALID_BODY)
}

fn parsed<T: DeserializeOwned>(body: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(body).map_err(|_| invalid_body())
}

/// Runs `answer` off the runtime's workers with the hub's links.
async fn answered(
    state: &AppState,
    answer: impl FnOnce(&LinkHub) -> Result<Response, Failure> + Send + 'static,
) -> Response {
    let links = match links(state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    match blocking(move || answer(&links)).await {
        Ok(Ok(response)) => response,
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => Failure::unreadable(error).into_response(),
    }
}

/// What the hub lists each paired node as, and whether it manages it.
type Nodes = HashMap<String, (String, bool)>;

impl LinkHub {
    fn project_nodes(&self) -> Result<Nodes, Failure> {
        Ok(self
            .pairing
            .registry
            .list()
            .map_err(Failure::unreadable)?
            .into_iter()
            .filter(|record| record.revoked_at.is_none())
            .map(|record| {
                let managed = record.managed_in().is_some();
                (record.id.clone(), (record.label().to_owned(), managed))
            })
            .collect())
    }

    /// Whether `principal` may decide node `node`'s folders: the hub
    /// manages it.
    fn decides_folders_of(&self, principal: &Principal, node: &str) -> Result<(), Failure> {
        let records = self.pairing.registry.list().map_err(Failure::unreadable)?;
        let record = records
            .iter()
            .find(|record| record.id == node && record.revoked_at.is_none())
            .ok_or(Failure::Refused(
                StatusCode::NOT_FOUND,
                UNKNOWN_NODE_KIND,
                UNKNOWN_NODE,
            ))?;
        let scopes = Scope::held(record.scopes.clone(), record.managed_in().is_some());
        let target = Target {
            id: node,
            scopes: &scopes,
        };
        authorize(
            Requester::of(principal),
            target,
            Resource::Projects,
            Action::Change,
        )
        .map_err(Failure::Access)
    }
}

/// Every name by id, to name candidates.
fn names(overview: &Overview) -> HashMap<ProjectId, String> {
    overview
        .projects
        .iter()
        .map(|project| (project.record.id, project.record.name.clone()))
        .collect()
}

fn project_ref(names: &HashMap<ProjectId, String>, id: ProjectId) -> Option<ProjectRef> {
    names.get(&id).map(|name| ProjectRef {
        id,
        name: name.clone(),
    })
}

fn folder_view(
    folder: FolderOverview,
    nodes: &Nodes,
    names: &HashMap<ProjectId, String>,
) -> FolderView {
    let (label, managed) = match &folder.node {
        Some(node) => nodes
            .get(node)
            .map_or((Some(node.clone()), false), |(label, managed)| {
                (Some(label.clone()), *managed)
            }),
        None => (None, true),
    };
    let decision = folder.decision;
    FolderView {
        node: folder.node,
        label,
        managed,
        local_id: folder.local_id,
        path: folder.path,
        state: decision.state,
        decided_by: decision.decided_by,
        candidates: decision
            .candidates
            .into_iter()
            .filter_map(|id| project_ref(names, id))
            .collect(),
    }
}

/// The project a folder counts toward: the one it is bound to, or was
/// before it went stale or absent.
fn held_by(folder: &FolderOverview) -> Option<ProjectId> {
    folder.decision.project.filter(|_| {
        matches!(
            folder.decision.state,
            BindingState::Bound | BindingState::Stale | BindingState::Absent
        )
    })
}

/// `GET /api/hub-projects`.
async fn list(State(state): State<Arc<AppState>>) -> Response {
    answered(&state, |links| {
        let overview = operator::overview(&links.store)?;
        let nodes = links.project_nodes()?;
        let names = names(&overview);
        let mut held = HashMap::<ProjectId, Vec<FolderView>>::new();
        let mut unbound = Vec::new();
        for folder in overview.folders {
            match (held_by(&folder), folder.decision.state) {
                (Some(project), _) => held
                    .entry(project)
                    .or_default()
                    .push(folder_view(folder, &nodes, &names)),
                (None, BindingState::Refused) => unbound.push(folder_view(folder, &nodes, &names)),
                _ => {}
            }
        }
        let projects = overview
            .projects
            .into_iter()
            .map(|project| {
                let record = project.record;
                let evidence = project.evidence;
                ProjectView {
                    folders: held.remove(&record.id).unwrap_or_default(),
                    id: record.id,
                    name: record.name,
                    description: record.description,
                    kind: record.kind,
                    issued_by: record.issued_by,
                    revision: record.revision,
                    created_ms: record.created_ms,
                    aliases: project.aliases,
                    evidence: EvidenceView {
                        remotes: evidence.remotes,
                        roots: evidence.roots,
                        names: evidence.names,
                        packages: evidence.packages,
                    },
                }
            })
            .collect();
        Ok(Json(ProjectsReply { projects, unbound }).into_response())
    })
    .await
}

/// `GET /api/hub-projects/review`.
async fn review(State(state): State<Arc<AppState>>) -> Response {
    answered(&state, |links| {
        let overview = operator::overview(&links.store)?;
        let nodes = links.project_nodes()?;
        let names = names(&overview);
        let mut paired = BTreeSet::new();
        let mut merges = Vec::new();
        for project in overview.projects.iter().rev() {
            let from = project.record.id;
            for &into in &project.merge_candidates {
                if !paired.insert((from.min(into), from.max(into))) {
                    continue;
                }
                if let (Some(from), Some(into)) =
                    (project_ref(&names, from), project_ref(&names, into))
                {
                    merges.push(MergeView { from, into });
                }
            }
        }
        let folders = overview
            .folders
            .into_iter()
            .filter(|folder| {
                matches!(
                    folder.decision.state,
                    BindingState::Suggested | BindingState::Pending
                )
            })
            .map(|folder| folder_view(folder, &nodes, &names))
            .collect();
        Ok(Json(ReviewReply { folders, merges }).into_response())
    })
    .await
}

fn project_id(id: &str) -> Result<ProjectId, Failure> {
    id.parse().map_err(|_| unknown_project())
}

/// `PATCH /api/hub-projects/{id}`: renames or describes the project at the
/// revision it was read at.
async fn change(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    answered(&state, move |links| {
        let project = project_id(&id)?;
        let change: ProjectChange = parsed(&body)?;
        let name = change.name.as_deref().map(str::trim);
        if name.is_some_and(str::is_empty) {
            return Err(Failure::Refused(
                StatusCode::BAD_REQUEST,
                INVALID_BODY_KIND,
                NO_NAME,
            ));
        }
        let edit = ProjectEdit {
            name,
            description: change.description.as_deref().map(str::trim),
        };
        operator::edit(&links.store, project, edit, change.revision)?;
        sync::tell_changed();
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

/// `DELETE /api/hub-projects/{id}`: deletes the project at the revision it
/// was read at. Its folders become refused.
async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    answered(&state, move |links| {
        let project = project_id(&id)?;
        let Revision { revision } = parsed(&body)?;
        operator::delete(&links.store, project, revision)?;
        sync::tell_changed();
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

/// `POST /api/hub-projects/merge`: folds `from` into `into`, which takes
/// its folders, evidence and id as an alias.
async fn merged(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    answered(&state, move |links| {
        let Merge { from, into } = parsed(&body)?;
        merge(&links.store, from, into)?;
        sync::tell_changed();
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

/// `POST /api/hub-projects/bind`.
async fn bind(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    answered(&state, move |links| {
        let Bind {
            node,
            local_id,
            project,
            guess,
        } = parsed(&body)?;
        let choice = match guess {
            None => Choice::Bind(project),
            Some(guess) if guess == project => Choice::Answer {
                guess,
                belongs: true,
            },
            Some(_) => return Err(invalid_body()),
        };
        decide(links, &principal, Folder { node, local_id }, choice)
    })
    .await
}

/// `POST /api/hub-projects/unbind`: refuses every project for the folder.
async fn unbind(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    answered(&state, move |links| {
        let Unbind {
            node,
            local_id,
            guess,
        } = parsed(&body)?;
        let choice = match guess {
            None => Choice::Unbind,
            Some(guess) => Choice::Answer {
                guess,
                belongs: false,
            },
        };
        decide(links, &principal, Folder { node, local_id }, choice)
    })
    .await
}

/// `POST /api/hub-projects/split`: binds the folder to a new project of
/// its own, named after it.
async fn split(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    answered(&state, move |links| {
        decide(links, &principal, parsed(&body)?, Choice::Split)
    })
    .await
}

fn decide(
    links: &LinkHub,
    principal: &Principal,
    folder: Folder,
    choice: Choice,
) -> Result<Response, Failure> {
    let store = &links.store;
    let local_id = folder.local_id.as_str();
    let project = match folder.node {
        None => match choice {
            Choice::Bind(project) => {
                operator::bind_folder(store, local_id, project)?;
                Some(project)
            }
            Choice::Unbind => {
                operator::unbind_folder(store, local_id)?;
                None
            }
            Choice::Split => Some(operator::split_folder(store, local_id)?.id),
            Choice::Answer { guess, belongs } => {
                if !operator::answer_folder(store, local_id, guess, belongs)? {
                    return Err(guess_outdated());
                }
                belongs.then_some(guess)
            }
        },
        Some(node) => {
            let node = canonical_id::<Node>(&node);
            links.decides_folders_of(principal, &node)?;
            operator::node_folder(store, &node, local_id)?;
            decide_on_node(links, &node, local_id, choice)?
        }
    };
    Ok(Json(Decided { project }).into_response())
}

/// Sends the operator's `choice` for node `node`'s folder `local_id` on the
/// node's projects channel, and shows it at once.
fn decide_on_node(
    links: &LinkHub,
    node: &str,
    local_id: &str,
    choice: Choice,
) -> Result<Option<ProjectId>, Failure> {
    let store = &links.store;
    let (project, created) = match choice {
        Choice::Bind(project) => (Some(project), None),
        Choice::Unbind => (None, None),
        Choice::Split => {
            let record = operator::project_for_node_folder(store, node, local_id)?;
            (Some(record.id), Some(record))
        }
        Choice::Answer { guess, belongs } => {
            if !operator::node_folder_guessed(store, node, local_id, guess)? {
                return Err(guess_outdated());
            }
            (belongs.then_some(guess), None)
        }
    };
    let sent = match project {
        Some(project) => links.bind_node_folder(node, local_id, project)?,
        None => links.unbind_node_folder(node, local_id),
    };
    if !sent {
        if let Some(record) = created
            && let Err(error) = operator::delete(store, record.id, record.revision)
        {
            tracing::warn!(%error, project = %record.id, "could not take back a project made for a node's folder");
        }
        return Err(Failure::Refused(
            StatusCode::CONFLICT,
            NODE_OFFLINE_KIND,
            NODE_OFFLINE,
        ));
    }
    operator::settle_node_folder(store, node, local_id, project)?;
    Ok(project)
}
