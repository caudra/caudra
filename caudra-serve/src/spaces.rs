//! The spaces of this machine and their limits, for the signed-in browsers and
//! phones of its owner. The secret of the command line opens none of this, the
//! reads included, because an agent's shell may hold it.
//!
//! - `GET /api/spaces` lists the spaces, `GET /api/spaces/items` everything a
//!   space can hold, `GET /api/spaces/choices` what limits can name, `POST
//!   /api/spaces/access` where they block the items it lists, `GET
//!   /api/spaces/history?space=&before=` a page of what changed, and `GET
//!   /api/spaces/{id}/activity` what sessions used and were refused.
//! - `POST /api/spaces`, `PATCH` and `DELETE /api/spaces/{id}`, `PUT
//!   /api/spaces/{id}/items`, `POST /api/spaces/{id}/allow` and `POST
//!   /api/spaces/history/{change}/undo` make one [`Edit`] each. They name the
//!   revision they were made from in `If-Match`, and with `?preview=true` they
//!   only say what they would do.
//!
//! A refusal is `{"error", "kind", "field"}`, the field only where a control
//! holds the refused value.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::iter;
use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{FromRequestParts, Path as RoutePath, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Extension, Json, Router};
use caudra_agent::mcp::config::{McpConfigSource, RawTransport, read_config};
use caudra_agent::secrets::scope;
use caudra_agent::spaces::activity;
use caudra_agent::spaces::owner::{
    self, Edit, OwnerError, SpaceChange, Spent, SpentIn, Written, sentence,
};
use caudra_agent::spaces::{COMPUTERS_ONLY_BLOCKS, changes_files, open, tool_names};
use caudra_agent::tools::SHELL_TOOL_NAME;
use caudra_config::limits::{Allowance, LevelOwner, LimitPart, ModelUse};
use caudra_config::mcp::MCP_FILE;
use caudra_config::spaces::SpaceView;
use caudra_providers::spending::handed_on;
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::chains::day_of;
use caudra_storage::id::SpaceId;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::sessions::PermissionMode;
use caudra_storage::spaces::limits::{BlockedCall, ItemSet, Limits};
use caudra_storage::spaces::{Access, ItemKind, SpaceError};
use caudra_storage::thinking::EFFORT_LEVELS;
use http::StatusCode;
use http::request::Parts;
use serde::{Deserialize, Serialize};
use tokio::task;

use crate::auth::Principal;
use crate::devices::{DeviceId, off_workers};
use crate::lifetime::Lifetime;
#[cfg(caudra_computers)]
use crate::link::Selection;
use crate::link::Unfit;
use crate::manage::settings::NO_CONFIG_DIRECTORY;
use crate::memory_admin::{INVALID_BODY_KIND, INVALID_KIND};
#[cfg(caudra_computers)]
use crate::node::{NodeLookup, SELF_NODE};
use crate::precondition::{STALE_KIND, if_match_counter, with_etag};
use crate::routes::AppState;

pub(crate) const SPACES_PATH: &str = "/api/spaces";
pub(crate) const ITEMS_PATH: &str = "/api/spaces/items";
pub(crate) const HISTORY_PATH: &str = "/api/spaces/history";
pub(crate) const CHOICES_PATH: &str = "/api/spaces/choices";
pub(crate) const ACCESS_PATH: &str = "/api/spaces/access";
pub(crate) const UNDO_PATH: &str = "/api/spaces/history/{change}/undo";
pub(crate) const SPACE_PATH: &str = "/api/spaces/{id}";
pub(crate) const SPACE_ITEMS_PATH: &str = "/api/spaces/{id}/items";
pub(crate) const ALLOW_PATH: &str = "/api/spaces/{id}/allow";
pub(crate) const BLOCK_PATH: &str = "/api/spaces/{id}/block";
pub(crate) const ACTIVITY_PATH: &str = "/api/spaces/{id}/activity";

const DEVICES_ONLY: &str = "Only you can change spaces, from a signed-in browser or phone, or with `caudra space` in your own terminal.";
const REVISION_REQUIRED: &str = "Send the revision you read the spaces at in If-Match.";
const UNKNOWN_SPACE: &str = "This machine does not know this space. A linked machine gets its spaces from the hub that manages it.";
const ONLY_AS_TRUE: &str = "Send read_only_commands only as true.";
const DEVICES_ONLY_KIND: &str = "devices_only";
pub(crate) const UNKNOWN_SPACE_KIND: &str = "unknown_space";
const FIXED_KIND: &str = "fixed";
const NAME_CLASH_KIND: &str = "name_clash";
const UNDO_REFUSED_KIND: &str = "undo_refused";
const MANAGED_KIND: &str = "managed";
const UNREADABLE_KIND: &str = "unreadable";

const NAME_FIELD: &str = "name";
const PARENT_FIELD: &str = "parent";
const PROJECTS_FIELD: &str = "projects";
const INTO_FIELD: &str = "into";
const ITEMS_FIELD: &str = "items";

/// Starts the name of a device in the history.
const DEVICE_ACTOR: &str = "web:";
/// Stands between a module and its call in the name of a tool.
const CALL_SEPARATOR: char = ':';

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(SPACES_PATH, get(spaces).post(create))
        .route(ITEMS_PATH, get(items))
        .route(HISTORY_PATH, get(history))
        .route(CHOICES_PATH, get(choices))
        .route(ACCESS_PATH, post(access))
        .route(UNDO_PATH, post(undo))
        .route(SPACE_PATH, patch(change).delete(remove))
        .route(SPACE_ITEMS_PATH, put(hold))
        .route(ALLOW_PATH, post(allow))
        .route(BLOCK_PATH, post(block))
        .route(ACTIVITY_PATH, get(activity))
}

/// Moves the secrets that deleted spaces still have to the heirs of these
/// spaces, for a server that starts. `config` is the global configuration file.
pub(crate) fn hand_over_leftovers(state: &StateDir, config: &Path) {
    match open(state) {
        Ok(database) => scope::hand_over_leftovers(&database, config),
        Err(error) => tracing::warn!(%error, "could not look for secrets of deleted spaces"),
    }
}

type Answer = Result<Response, Refusal>;

#[derive(Debug, Serialize)]
pub(crate) struct Refusal {
    #[serde(skip)]
    status: StatusCode,
    error: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
}

impl Refusal {
    fn new(status: StatusCode, kind: &'static str, error: &impl Display) -> Self {
        Self {
            status,
            error: sentence(error),
            kind,
            field: None,
        }
    }

    fn unreadable(error: impl Display) -> Self {
        tracing::error!(%error, "could not read or change the spaces");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, UNREADABLE_KIND, &error)
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.status, Json(self)).into_response()
    }
}

impl From<QueryRejection> for Refusal {
    fn from(rejection: QueryRejection) -> Self {
        let error = rejection.body_text();
        Self::new(StatusCode::BAD_REQUEST, INVALID_BODY_KIND, &error)
    }
}

impl From<serde_json::Error> for Refusal {
    fn from(error: serde_json::Error) -> Self {
        Self::new(StatusCode::BAD_REQUEST, INVALID_BODY_KIND, &error)
    }
}

/// Why nothing new can go to the space that a request names, if `error` says that.
pub(crate) fn unknown_space(error: &SpaceError) -> Option<String> {
    match error {
        SpaceError::NotFound(_) => Some(UNKNOWN_SPACE.to_owned()),
        SpaceError::Baseline => Some(sentence(error)),
        _ => None,
    }
}

/// The signed-in device that sent a request.
pub(crate) struct Owner(pub(crate) DeviceId);

impl<S: Sync> FromRequestParts<S> for Owner {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Refusal> {
        match parts.extensions.get::<Principal>() {
            Some(Principal::Device(device)) => Ok(Self(device.clone())),
            _ => Err(Refusal::new(
                StatusCode::FORBIDDEN,
                DEVICES_ONLY_KIND,
                &DEVICES_ONLY,
            )),
        }
    }
}

/// A change that its owner sends from the tree at the revision `expected`.
struct Write {
    state: Arc<AppState>,
    device: DeviceId,
    lifetime: Lifetime,
    expected: u64,
}

impl FromRequestParts<Arc<AppState>> for Write {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Response> {
        let Owner(device) = Owner::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let expected = if_match_counter(&parts.headers)
            .map_err(|unmet| unmet.refusal(REVISION_REQUIRED, &sentence(&OwnerError::Stale)))?;
        let Extension(lifetime) = Extension::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        Ok(Self {
            state: Arc::clone(state),
            device,
            lifetime,
            expected,
        })
    }
}

/// What a write did, or would do.
#[derive(Serialize)]
struct Changed {
    #[serde(flatten)]
    written: Written,
    /// The linked machines that hold no more sessions, when this change is the
    /// one that brings spaces into use.
    machines: BTreeSet<Unfit>,
}

impl Write {
    /// Makes `edit`, or answers what it would do. A client that leaves
    /// meanwhile keeps no saved change from waking the work that waits for it
    /// or from reaching the linked machines.
    async fn make(self, edit: Edit, preview: bool) -> Answer {
        let Self {
            state,
            device,
            lifetime,
            expected,
        } = self;
        let fields = Fields::of(&edit);
        let creates = matches!(edit, Edit::Create { .. });
        let made = off_workers(&lifetime, move || {
            let Some(config) = &state.config_path else {
                return Err(Refusal::unreadable(NO_CONFIG_DIRECTORY));
            };
            let device = state.auth.attribution(&Principal::Device(device));
            let actor = format!("{DEVICE_ACTOR}{device}");
            let written = owner::edit(&state.state_dir, config, expected, edit, &actor, !preview)
                .map_err(|error| fields.refusal(&error))?;
            let links = state.nodes.links();
            if written.change.is_some() {
                state.triggers.wake();
                if let Ok(links) = links {
                    links.spaces().look();
                }
            }
            let machines = match links {
                Ok(links) if written.first_use => links.unfit(),
                _ => BTreeSet::new(),
            };
            Ok(Changed { written, machines })
        });
        let changed = made.await.map_err(Refusal::unreadable)??;
        let status = if creates && !preview {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        let revision = changed.written.revision.to_string();
        Ok(with_etag(&revision, (status, Json(changed))))
    }
}

/// What the request of an edit calls the values that can be refused.
struct Fields {
    /// The space in its path.
    space: Option<SpaceId>,
    name: &'static str,
    /// The other space it names.
    other: &'static str,
    items: &'static str,
}

impl Fields {
    fn of(edit: &Edit) -> Self {
        let (space, name, other, items) = match edit {
            Edit::Create { .. } => (None, NAME_FIELD, PARENT_FIELD, PROJECTS_FIELD),
            Edit::Undo { .. } => (None, NAME_FIELD, PARENT_FIELD, ITEMS_FIELD),
            Edit::Change { space, .. } | Edit::Allow { space, .. } | Edit::Block { space, .. } => {
                (Some(space), NAME_FIELD, PARENT_FIELD, ITEMS_FIELD)
            }
            // The spaces inside a deleted one move to its heir, where their
            // names may be taken.
            Edit::Delete { space, .. } => (Some(space), INTO_FIELD, INTO_FIELD, INTO_FIELD),
            Edit::Hold { space, .. } => (Some(space), ITEMS_FIELD, ITEMS_FIELD, ITEMS_FIELD),
        };
        Self {
            space: space.copied(),
            name,
            other,
            items,
        }
    }

    fn refusal(&self, error: &OwnerError) -> Refusal {
        let invalid = |field: &str| Refusal {
            field: Some(field.to_owned()),
            ..Refusal::new(StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND, error)
        };
        let conflict = |kind| Refusal::new(StatusCode::CONFLICT, kind, error);
        let space_error = match error {
            OwnerError::Stale => {
                return Refusal::new(StatusCode::PRECONDITION_FAILED, STALE_KIND, error);
            }
            OwnerError::Limits(refused) => return invalid(&refused.field()),
            OwnerError::Unknown { .. } => return invalid(self.items),
            OwnerError::Unreadable(_) => return Refusal::unreadable(error),
            OwnerError::Space(refused) => refused,
        };
        match space_error {
            SpaceError::NotFound(space) if self.space == Some(*space) => {
                Refusal::new(StatusCode::NOT_FOUND, UNKNOWN_SPACE_KIND, error)
            }
            SpaceError::NotFound(_)
            | SpaceError::Cycle
            | SpaceError::TooDeep
            | SpaceError::Baseline => invalid(self.other),
            SpaceError::Name | SpaceError::NameTaken(_) => invalid(self.name),
            SpaceError::Named(_) | SpaceError::Bound | SpaceError::NoAgent | SpaceError::Topic => {
                invalid(self.items)
            }
            SpaceError::Fixed(_) => conflict(FIXED_KIND),
            SpaceError::AliasConflict { .. } | SpaceError::Taken(_) => conflict(NAME_CLASH_KIND),
            SpaceError::Changed | SpaceError::NoUndo | SpaceError::Limits(_) => {
                conflict(UNDO_REFUSED_KIND)
            }
            SpaceError::Managed => conflict(MANAGED_KIND),
            _ => Refusal::unreadable(error),
        }
    }
}

/// Runs `read` off the runtime's workers.
async fn blocking<T: Send + 'static>(
    read: impl FnOnce() -> Result<T, OwnerError> + Send + 'static,
) -> Result<T, Refusal> {
    let read = task::spawn_blocking(read).await;
    read.map_err(Refusal::unreadable)?
        .map_err(Refusal::unreadable)
}

#[derive(Serialize)]
struct SpacesView {
    revision: u64,
    used: bool,
    managed_by: Option<String>,
    spaces: Vec<SpaceRow>,
}

#[derive(Serialize)]
struct SpaceRow {
    id: SpaceId,
    parent: Option<SpaceId>,
    name: String,
    path: String,
    depth: usize,
    limits: Limits,
    default_mode: Option<PermissionMode>,
    paused: bool,
    /// The revision of the tree that last changed this space.
    revision: u64,
    /// Whether its limits and those of the spaces around it allow commands on
    /// this machine.
    shell: bool,
    /// Whether they allow another tool that changes files on this machine.
    writes: bool,
    spent: Spent,
    spent_in: SpentIn,
}

async fn spaces(State(state): State<Arc<AppState>>, _: Owner) -> Answer {
    let view = blocking(move || view(&state.state_dir)).await?;
    Ok(with_etag(&view.revision.to_string(), Json(view)))
}

fn view(state: &StateDir) -> Result<SpacesView, OwnerError> {
    let today = day_of(now_millis());
    let view = open(state)?.spaces().at_once(|spaces| {
        let tree = Arc::new(spaces.tree()?);
        let mut rows = Vec::new();
        for (depth, space) in tree.outline() {
            let view = SpaceView::of(space.id, Arc::clone(&tree));
            let limits = view.as_ref().map(SpaceView::limits);
            let spent_in = owner::spent_in(spaces, &tree, space.id, today)?;
            rows.push(SpaceRow {
                id: space.id,
                parent: space.parent,
                name: space.name.clone(),
                path: tree.path(space.id),
                depth,
                limits: space.limits.clone(),
                default_mode: space.default_mode.clone(),
                paused: space.paused,
                revision: space.revision,
                shell: limits.is_ok_and(|limits| limits.allows(LimitPart::Tool, SHELL_TOOL_NAME)),
                writes: limits.is_ok_and(changes_files),
                spent: spent_in.against(space.limits.budget.as_ref()),
                spent_in,
            });
        }
        Ok(SpacesView {
            revision: tree.revision(),
            used: tree.is_used(),
            managed_by: spaces.managed_by()?,
            spaces: rows,
        })
    })?;
    Ok(view)
}

#[derive(Serialize)]
struct ItemsView {
    revision: u64,
    items: Vec<owner::Item>,
}

async fn items(State(state): State<Arc<AppState>>, _: Owner) -> Answer {
    let view = blocking(move || {
        Ok(ItemsView {
            // Read first, so that an item that moves meanwhile makes the next
            // write from here stale.
            revision: open(&state.state_dir)?.spaces().revision()?,
            items: owner::items(&state.state_dir)?,
        })
    });
    let view = view.await?;
    Ok(with_etag(&view.revision.to_string(), Json(view)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    space: Option<SpaceId>,
    before: Option<u64>,
}

async fn history(
    State(state): State<Arc<AppState>>,
    _: Owner,
    asked: Result<Query<Page>, QueryRejection>,
) -> Answer {
    let Query(Page { space, before }) = asked?;
    let history = blocking(move || owner::history(&state.state_dir, space, before)).await?;
    Ok(Json(history).into_response())
}

/// What sessions did in a space. Linked machines keep to themselves what
/// theirs did, so the answer only names the machines.
async fn activity(
    State(state): State<Arc<AppState>>,
    _: Owner,
    RoutePath(id): RoutePath<String>,
) -> Answer {
    let space = named(id)?;
    let Some(config) = state.config_path.clone() else {
        return Err(Refusal::unreadable(NO_CONFIG_DIRECTORY));
    };
    let linked = match state.nodes.links() {
        Ok(links) => {
            let nodes = links.views().await.map_err(Refusal::unreadable)?;
            let trusted = nodes.into_iter().filter(|node| node.revoked_at.is_none());
            Some(trusted.map(|node| node.id).collect())
        }
        Err(_) => None,
    };
    let read = move || activity::activity(&state.state_dir, &config, space, linked.as_ref());
    let activity = blocking(read).await?.ok_or_else(|| {
        let gone = SpaceError::NotFound(space);
        Refusal::new(StatusCode::NOT_FOUND, UNKNOWN_SPACE_KIND, &gone)
    })?;
    Ok(Json(activity).into_response())
}

#[derive(Serialize)]
struct Choices {
    tools: Vec<ToolGroup>,
    efforts: [&'static str; EFFORT_LEVELS.len()],
    /// The limits that leave commands to computers, `None` where this machine
    /// runs none.
    computers_only: Option<Limits>,
}

#[derive(Serialize)]
struct ToolGroup {
    group: String,
    names: BTreeSet<String>,
}

async fn choices(State(state): State<Arc<AppState>>, _: Owner) -> Answer {
    let computers = runs_computers(&state).await;
    let choices = blocking(move || {
        Ok(Choices {
            tools: tool_groups(),
            efforts: EFFORT_LEVELS,
            computers_only: computers.then(|| computers_only(state.config_path.as_deref())),
        })
    });
    Ok(Json(choices.await?).into_response())
}

/// The tools that limits can name. The calls of a module follow its own name,
/// which stands for all of them, and the other tools are the group without a
/// name.
fn tool_groups() -> Vec<ToolGroup> {
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for tool in tool_names() {
        let module = tool.split_once(CALL_SEPARATOR);
        let module = module.map(|(module, _)| module.to_owned());
        let names = groups
            .entry(module.clone().unwrap_or_default())
            .or_default();
        names.extend(module);
        names.insert(tool);
    }
    groups
        .into_iter()
        .map(|(group, names)| ToolGroup { group, names })
        .collect()
}

/// Limits under which commands run only in computers. They allow the MCP
/// servers of the machine by name, so that one which is added later and starts
/// a process here stays blocked.
fn computers_only(config: Option<&Path>) -> Limits {
    let servers = config.and_then(|config| {
        let file = config.with_file_name(MCP_FILE);
        read_config(&file, McpConfigSource::Global).ok().flatten()
    });
    let remote = servers
        .into_iter()
        .flat_map(|servers| servers.mcp)
        .filter(|(_, server)| server.enabled && matches!(server.transport, RawTransport::Http(_)))
        .map(|(name, _)| name);
    Limits {
        tools: Some(ItemSet::Except(
            COMPUTERS_ONLY_BLOCKS.map(str::to_owned).into(),
        )),
        mcp_servers: Some(ItemSet::Only(remote.collect())),
        ..Limits::default()
    }
}

#[cfg(caudra_computers)]
async fn runs_computers(state: &AppState) -> bool {
    let own = state.nodes.lookup(SELF_NODE, &Selection::default()).await;
    let NodeLookup::Found(node, _) = own else {
        return false;
    };
    match node.computers() {
        Some(computers) => matches!(computers.with_templates().await, Ok(Some(_))),
        None => false,
    }
}

#[cfg(not(caudra_computers))]
async fn runs_computers(_: &AppState) -> bool {
    false
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToCheck {
    part: LimitPart,
    items: Vec<String>,
}

#[derive(Serialize)]
struct Checked {
    /// The spaces that may not use an item, each with the one whose limits
    /// block it there. An item that every space may use is left out.
    blocked: BTreeMap<String, BTreeMap<SpaceId, SpaceId>>,
}

async fn access(State(state): State<Arc<AppState>>, _: Owner, body: Bytes) -> Answer {
    let asked = serde_json::from_slice(&body)?;
    let checked = blocking(move || check(&state.state_dir, asked)).await?;
    Ok(Json(checked).into_response())
}

fn check(state: &StateDir, ToCheck { part, items }: ToCheck) -> Result<Checked, OwnerError> {
    let answering: Vec<_> = items
        .iter()
        .map(|item| match part {
            LimitPart::Model(ModelUse::Chat) => handed_on(item),
            _ => None,
        })
        .collect();
    let tree = Arc::new(open(state)?.spaces().tree()?);
    let mut blocked: BTreeMap<String, BTreeMap<SpaceId, SpaceId>> = BTreeMap::new();
    for space in tree.spaces() {
        let view = SpaceView::of(space.id, Arc::clone(&tree))
            .map_err(|refusal| OwnerError::Unreadable(refusal.to_string()))?;
        for (item, answers) in items.iter().zip(&answering) {
            let refused = iter::once(item)
                .chain(answers)
                .find_map(|name| view.limits().check(part, name).err());
            if let Some(LevelOwner::Space { id, .. }) = refused.map(|refused| refused.by) {
                let blocked_in = blocked.entry(item.clone()).or_default();
                blocked_in.insert(space.id, id);
            }
        }
    }
    Ok(Checked { blocked })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asked {
    #[serde(default)]
    preview: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewSpace {
    name: String,
    parent: SpaceId,
    #[serde(default)]
    projects: Vec<ProjectId>,
    #[serde(default)]
    limits: Limits,
    #[serde(default = "without_asking")]
    default_mode: Option<PermissionMode>,
    #[serde(default)]
    preferences: bool,
}

/// The mode of a new space, whose limits already say what its agents may do.
const fn without_asking() -> Option<PermissionMode> {
    Some(PermissionMode::Yolo)
}

async fn create(write: Write, asked: Result<Query<Asked>, QueryRejection>, body: Bytes) -> Answer {
    let Query(Asked { preview }) = asked?;
    let new: NewSpace = serde_json::from_slice(&body)?;
    let edit = Edit::Create {
        name: new.name,
        parent: new.parent,
        limits: new.limits,
        default_mode: new.default_mode,
        projects: new.projects,
        preferences: new.preferences,
    };
    write.make(edit, preview).await
}

fn named(id: String) -> Result<SpaceId, Refusal> {
    id.parse().map_err(|_| {
        let unknown = SpaceError::Unknown(id);
        Refusal::new(StatusCode::NOT_FOUND, UNKNOWN_SPACE_KIND, &unknown)
    })
}

async fn change(
    write: Write,
    asked: Result<Query<Asked>, QueryRejection>,
    RoutePath(id): RoutePath<String>,
    body: Bytes,
) -> Answer {
    let Query(Asked { preview }) = asked?;
    let space = named(id)?;
    let change: SpaceChange = serde_json::from_slice(&body)?;
    write.make(Edit::Change { space, change }, preview).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    into: SpaceId,
    #[serde(default)]
    preview: bool,
}

async fn remove(
    write: Write,
    asked: Result<Query<Removal>, QueryRejection>,
    RoutePath(id): RoutePath<String>,
) -> Answer {
    let Query(Removal { into, preview }) = asked?;
    let space = named(id)?;
    write.make(Edit::Delete { space, into }, preview).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Holding {
    items: Vec<HeldItem>,
    /// `null` takes the items away from the space, so leaving it out is an
    /// error.
    #[serde(deserialize_with = "Option::deserialize")]
    access: Option<Access>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeldItem {
    kind: ItemKind,
    item: String,
}

async fn hold(
    write: Write,
    asked: Result<Query<Asked>, QueryRejection>,
    RoutePath(id): RoutePath<String>,
    body: Bytes,
) -> Answer {
    let Query(Asked { preview }) = asked?;
    let space = named(id)?;
    let Holding { items, access } = serde_json::from_slice(&body)?;
    let edit = Edit::Hold {
        space,
        items: items
            .into_iter()
            .map(|held| (held.kind, held.item))
            .collect(),
        access,
    };
    write.make(edit, preview).await
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Allowed {
    Item { part: LimitPart, item: String },
    Call { call: BlockedCall },
    ReadOnlyCommands { read_only_commands: bool },
}

async fn allow(
    write: Write,
    asked: Result<Query<Asked>, QueryRejection>,
    RoutePath(id): RoutePath<String>,
    body: Bytes,
) -> Answer {
    let Query(Asked { preview }) = asked?;
    let space = named(id)?;
    let what = match serde_json::from_slice::<Allowed>(&body)? {
        Allowed::Item { part, item } => Allowance::Item { part, item },
        Allowed::Call { call } => Allowance::Call(call),
        Allowed::ReadOnlyCommands {
            read_only_commands: true,
        } => Allowance::ReadOnlyCommands,
        Allowed::ReadOnlyCommands { .. } => {
            let status = StatusCode::BAD_REQUEST;
            return Err(Refusal::new(status, INVALID_BODY_KIND, &ONLY_AS_TRUE));
        }
    };
    write.make(Edit::Allow { space, what }, preview).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToBlock {
    part: LimitPart,
    item: String,
}

async fn block(
    write: Write,
    asked: Result<Query<Asked>, QueryRejection>,
    RoutePath(id): RoutePath<String>,
    body: Bytes,
) -> Answer {
    let Query(Asked { preview }) = asked?;
    let space = named(id)?;
    let ToBlock { part, item } = serde_json::from_slice(&body)?;
    write.make(Edit::Block { space, part, item }, preview).await
}

async fn undo(
    write: Write,
    asked: Result<Query<Asked>, QueryRejection>,
    RoutePath(change): RoutePath<String>,
) -> Answer {
    let Query(Asked { preview }) = asked?;
    let change = change.parse().map_err(|_| {
        let error = SpaceError::NoUndo;
        Refusal::new(StatusCode::CONFLICT, UNDO_REFUSED_KIND, &error)
    })?;
    write.make(Edit::Undo { change }, preview).await
}

#[cfg(test)]
mod tests {
    use std::array;
    use std::fs;
    #[cfg(debug_assertions)]
    use std::io;

    use caudra_agent::projects::sync::changed;
    use caudra_agent::tools::{FILE_EDIT_TOOL_NAME, FILE_WRITE_TOOL_NAME};
    use caudra_config::config_file::CONFIG_FILE;
    #[cfg(debug_assertions)]
    use caudra_storage::fault::{self, Fault};
    use caudra_storage::id::SessionId;
    use caudra_storage::project_registry::{
        Binding, BindingState, DecidedBy, Decision, LOCAL_NODE, ProjectKind,
    };
    use caudra_storage::secrets::{load_remembered_secret, save_remembered_secret};
    use caudra_storage::sessions::{
        ItemUse, RuntimeRetry, Session, SessionDatabase, SessionLease, StoredTokenUsage,
    };
    use caudra_storage::shell_history::{ShellExecutionOwner, ShellExecutionState};
    use caudra_storage::spaces::limits::READ_ONLY_COMMANDS;
    use caudra_storage::spaces::{ALL_SPACES, DaySpend, GENERAL, SpaceSpend, scoped};
    use caudra_storage::tool_ledger::ToolOutcome;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use futures_util::FutureExt;
    use http::Method;
    use http::header::{ETAG, IF_MATCH};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::Access as ServerAccess;
    use crate::link::{
        INVITATIONS_PATH, LinkStore, node_path, node_remove_path, own_node_id, pair_unless_paired,
    };
    use crate::precondition::REVISION_REQUIRED_KIND;
    use crate::sessions::tests::Message;
    use crate::test_server::{Reply, TestServer, private_dir, web_fixture};

    const OUTER: &str = "Caudra";
    const INNER: &str = "Release";
    const OTHER: &str = "Client";
    const BASELINE: &str = "All spaces";
    const HOME: &str = "General";
    const APP: &str = "builds";
    const OTHER_APP: &str = "beacons";
    const GONE: &str = "spc_01k8zpx2scfn79y451pb1x9sfp";
    const STALE: &str = "This space changed. Review it again before saving.";
    const OLD_TAG: &str = "\"1\"";
    const REMOTE_SERVER: &str = "docs";
    /// One server that starts here, and two that are reached over HTTP, of
    /// which one is off.
    const MCP_SERVERS: &str = r#"
        [mcp.files]
        command = ["files-server"]
        [mcp.docs]
        url = "https://docs.example.com/mcp"
        [mcp.old]
        enabled = false
        url = "https://old.example.com/mcp"
    "#;

    /// Where the web client's tests read these answers.
    const WEB_FIXTURES: &str = "web/client/src/spaces/fixtures";
    const PROJECT: &str = "caudra";
    const FOLDER: &str = "/work/caudra";
    const TITLE: &str = "Fix the build";
    const MODEL: &str = "openai/gpt-5";
    const NATIVE: &str = "native:workcell";
    const COMMAND: &str = "cargo build --release";
    const SECRET: &str = "GH_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const MILLIS_PER_SECOND: u64 = 1_000;
    const FIXTURE_TIME: u64 = 1_793_000_000_000;
    /// The tools of the fixture, which stays the same when another one comes.
    const FIXTURE_TOOLS: [&str; 3] = ["shell", "browser", "browser:open"];
    /// How many sessions with the same tools it takes for an offer.
    const SESSIONS: usize = 6;
    /// More models than any provider or gateway lists.
    const MODELS: usize = 5_000;

    /// A change to send: its method, its path and its body, `null` for none.
    type Sent = (Method, String, Value);
    type StoredSession = Session<Message, Value, Value>;

    fn create(space: Value) -> Sent {
        (Method::POST, SPACES_PATH.to_owned(), space)
    }

    fn at(path: &str, space: impl Display) -> String {
        path.replace("{id}", &space.to_string())
    }

    fn change(space: impl Display, change: Value) -> Sent {
        (Method::PATCH, at(SPACE_PATH, space), change)
    }

    fn remove(space: SpaceId, into: SpaceId) -> Sent {
        let path = format!("{}?into={into}", at(SPACE_PATH, space));
        (Method::DELETE, path, Value::Null)
    }

    fn hold(space: SpaceId, apps: &[&str], access: &str) -> Sent {
        let held = |app| json!({"kind": ItemKind::App, "item": app});
        let items: Vec<Value> = apps.iter().map(held).collect();
        let body = json!({"items": items, "access": access});
        (Method::PUT, at(SPACE_ITEMS_PATH, space), body)
    }

    fn allow(space: SpaceId, what: Value) -> Sent {
        (Method::POST, at(ALLOW_PATH, space), what)
    }

    fn block(space: SpaceId, tool: &str) -> Sent {
        let what = json!({"part": "tool", "item": tool});
        (Method::POST, at(BLOCK_PATH, space), what)
    }

    fn check(part: Value, items: &[&str]) -> Sent {
        let asked = json!({"part": part, "items": items});
        (Method::POST, ACCESS_PATH.to_owned(), asked)
    }

    fn undo(change: &str) -> Sent {
        let path = UNDO_PATH.replace("{change}", change);
        (Method::POST, path, Value::Null)
    }

    fn preview((method, path, body): &Sent) -> Sent {
        let joined = if path.contains('?') { '&' } else { '?' };
        let path = format!("{path}{joined}preview=true");
        (method.clone(), path, body.clone())
    }

    fn body(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap()
    }

    /// A signed-in browser of the owner, on a server that has a configuration
    /// of its own and runs no scheduler, so that what woke it stays to be seen.
    struct Browser {
        server: TestServer,
        token: String,
        config: TempDir,
    }

    impl Browser {
        fn open() -> Self {
            let config = TempDir::new().unwrap();
            let server = TestServer::start_with_access(ServerAccess {
                idle: true,
                config_path: Some(config.path().join(CONFIG_FILE)),
                ..ServerAccess::default()
            });
            let token = server.device_token();
            Self {
                server,
                token,
                config,
            }
        }

        fn database(&self) -> SessionDatabase {
            open(&self.server.state_dir).unwrap()
        }

        fn read(&self, path: &str) -> Value {
            let reply = self.send(&(Method::GET, path.to_owned(), Value::Null), None);
            assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
            body(&reply)
        }

        /// The spaces, what they hold and what changed about them.
        fn everything(&self) -> [Value; 3] {
            [SPACES_PATH, ITEMS_PATH, HISTORY_PATH].map(|path| self.read(path))
        }

        fn row(&self, space: SpaceId) -> Value {
            let view = self.read(SPACES_PATH);
            let mut rows = view["spaces"].as_array().unwrap().iter();
            rows.find(|row| row["id"] == json!(space)).unwrap().clone()
        }

        fn send(&self, (method, path, body): &Sent, tag: Option<&str>) -> Reply {
            self.server.send(method.clone(), path, |mut request| {
                request = request.bearer_auth(&self.token);
                if let Some(tag) = tag {
                    request = request.header(IF_MATCH, tag);
                }
                match body {
                    Value::Null => request,
                    body => request.json(body),
                }
            })
        }

        /// Sends `sent` as made from the tree as it is now.
        fn send_now(&self, sent: &Sent) -> Reply {
            let revision = &self.read(SPACES_PATH)["revision"];
            self.send(sent, Some(&format!("\"{revision}\"")))
        }

        /// What `sent` did, which carries the tag for the next change.
        fn done(&self, sent: &Sent) -> Value {
            let reply = self.send_now(sent);
            assert!(reply.status.is_success(), "{sent:?}: {}", reply.body);
            let done = body(&reply);
            let tag = format!("\"{}\"", done["revision"]);
            assert_eq!(reply.headers[ETAG], tag, "{sent:?}");
            done
        }

        /// Creates `space` and answers its id.
        fn created(&self, space: Value) -> SpaceId {
            let created = self.done(&create(space));
            SpaceId::deserialize(&created["space"]).unwrap()
        }

        fn space(&self, name: &str, parent: SpaceId) -> SpaceId {
            self.created(json!({"name": name, "parent": parent}))
        }

        /// Saves as many sessions of `space` as an offer takes. All of them
        /// use the shell, and the first also does `work`.
        fn work_in(
            &self,
            space: SpaceId,
            work: impl FnOnce(&mut StoredSession),
        ) -> [SessionId; SESSIONS] {
            let mut database = self.database();
            let mut work = Some(work);
            array::from_fn(|index| {
                let mut session = StoredSession::new(MODEL, FOLDER);
                session.set_space(Some(space));
                session.set_title(TITLE.to_owned());
                session.add_tool_usage(SHELL_TOOL_NAME, NATIVE, ToolOutcome::Ok, 1, 1);
                if let Some(work) = work.take() {
                    work(&mut session);
                }
                session.created_at = FIXTURE_TIME / MILLIS_PER_SECOND + index as u64;
                session.updated_at = session.created_at;
                database.save(&session, None).unwrap();
                session.id
            })
        }

        /// One write for every route that takes one, each of which would change
        /// something.
        fn every_write(&self) -> [Sent; 7] {
            let space = self.space(OUTER, ALL_SPACES);
            self.database().install_app(APP).unwrap();
            let limits = json!({"limits": {"tools": {"except": [SHELL_TOOL_NAME]}}});
            let limited = self.done(&change(space, limits));
            [
                create(json!({"name": INNER, "parent": space})),
                change(space, json!({"paused": true})),
                remove(space, GENERAL),
                hold(space, &[APP], "home"),
                allow(space, json!({"part": "tool", "item": SHELL_TOOL_NAME})),
                block(space, "browser"),
                undo(&limited["change"].to_string()),
            ]
        }
    }

    #[test]
    fn only_a_device_reaches_spaces() {
        let mut browser = Browser::open();
        let activity = at(ACTIVITY_PATH, GENERAL);
        let reads = [
            SPACES_PATH,
            ITEMS_PATH,
            HISTORY_PATH,
            CHOICES_PATH,
            &activity,
        ];
        for path in reads {
            browser.read(path);
        }
        let writes = browser.every_write();
        let reads = reads.map(|path| (Method::GET, path.to_owned(), Value::Null));
        let access = check(json!("tool"), &[SHELL_TOOL_NAME]);

        browser.token = browser.server.server.secret().expose().to_owned();
        for sent in reads.into_iter().chain([access]).chain(writes) {
            let reply = browser.send(&sent, Some(OLD_TAG));
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{sent:?}");
            let expected = json!({"error": DEVICES_ONLY, "kind": DEVICES_ONLY_KIND});
            assert_eq!(body(&reply), expected, "{sent:?}");
        }
    }

    #[test]
    fn every_write_needs_the_current_revision() {
        let browser = Browser::open();
        let writes = browser.every_write();
        let before = browser.everything();
        let missing = json!({"error": REVISION_REQUIRED, "kind": REVISION_REQUIRED_KIND});
        let stale = json!({"error": STALE, "kind": STALE_KIND});
        for sent in writes.iter().flat_map(|sent| [preview(sent), sent.clone()]) {
            for (tag, status, expected) in [
                (None, StatusCode::PRECONDITION_REQUIRED, &missing),
                (Some(OLD_TAG), StatusCode::PRECONDITION_FAILED, &stale),
                (Some("*"), StatusCode::PRECONDITION_FAILED, &stale),
            ] {
                let reply = browser.send(&sent, tag);
                assert_eq!(reply.status, status, "{tag:?} {sent:?}");
                assert_eq!(body(&reply), *expected, "{tag:?} {sent:?}");
            }
        }
        assert_eq!(browser.everything(), before);
    }

    #[test]
    fn a_preview_leaves_the_tree_alone() {
        let browser = Browser::open();
        let writes = browser.every_write();
        let before = browser.everything();
        for sent in &writes {
            let previewed = browser.done(&preview(sent));
            assert_eq!(previewed["revision"], before[0]["revision"], "{sent:?}");
            assert_eq!(previewed["change"], Value::Null, "{sent:?}");
            assert_eq!(browser.everything(), before, "{sent:?}");
        }
    }

    #[test]
    fn a_start_moves_what_a_deleted_space_still_remembers() {
        let browser = Browser::open();
        let space = browser.space(OUTER, ALL_SPACES);
        browser.done(&remove(space, GENERAL));
        let Browser { server, config, .. } = browser;
        save_remembered_secret(&server.state_dir, &scoped(space, SECRET), VALUE).unwrap();

        let server = server.restart_with_access(ServerAccess {
            config_path: Some(config.path().join(CONFIG_FILE)),
            ..ServerAccess::default()
        });

        let moved = load_remembered_secret(&server.state_dir, SECRET).unwrap();
        assert_eq!(moved.as_deref(), Some(VALUE));
    }

    #[test]
    fn a_saved_change_wakes_waiting_work_and_reaches_the_machines() {
        let browser = Browser::open();
        let sent = create(json!({"name": OUTER, "parent": ALL_SPACES}));
        let triggers = browser.server.server.triggers();
        let mut told = changed();
        assert_eq!(browser.send_now(&preview(&sent)).status, StatusCode::OK);
        assert!(!triggers.was_woken());
        assert!((&mut told).now_or_never().is_none());
        assert_eq!(browser.send_now(&sent).status, StatusCode::CREATED);
        assert!(triggers.was_woken());
        assert!(told.now_or_never().is_some());
    }

    #[test]
    fn a_refused_value_names_its_field() {
        let browser = Browser::open();
        let space = browser.space(OUTER, ALL_SPACES);
        let inner = browser.space(INNER, space);
        let limited = |limits: Value| change(space, json!({ "limits": limits }));
        let only = json!({"limits": {"tools": {"only": ["computer"]}}});
        browser.done(&change(inner, only));
        let project =
            json!({"name": OTHER, "parent": ALL_SPACES, "projects": [ProjectId::generate()]});
        for (sent, field) in [
            (create(json!({"name": "", "parent": ALL_SPACES})), "name"),
            (create(json!({"name": OUTER, "parent": ALL_SPACES})), "name"),
            (create(json!({"name": OTHER, "parent": GONE})), "parent"),
            (create(project), "projects"),
            (change(space, json!({"parent": inner})), "parent"),
            (limited(json!({"effort": "loud"})), "limits.effort"),
            (limited(json!({"budget": {"per": "day"}})), "limits.budget"),
            (limited(json!({"skills": {"only": ["["]}})), "limits.skills"),
            (
                limited(json!({"models": {"chat": {"only": ["["]}}})),
                "limits.models.chat",
            ),
            (
                limited(json!({"blocked": [{"tool": "", "scope": "*"}]})),
                "limits.blocked",
            ),
            (block(inner, "computer:exec"), "limits.tools"),
            (remove(space, inner), "into"),
            (hold(space, &[APP], "home"), "items"),
        ] {
            let reply = browser.send_now(&sent);
            assert_eq!(
                reply.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{sent:?}: {}",
                reply.body
            );
            let refused = body(&reply);
            let named = (&refused["kind"], &refused["field"]);
            assert_eq!(named, (&json!(INVALID_KIND), &json!(field)), "{sent:?}");
        }
    }

    #[test]
    fn a_request_that_cannot_be_met_says_why() {
        let browser = Browser::open();
        let space = browser.space(OUTER, ALL_SPACES);
        let pause = json!({"paused": true});
        let without_heir = (Method::DELETE, at(SPACE_PATH, space), Value::Null);
        for (sent, status, kind) in [
            (
                change(GONE, pause.clone()),
                StatusCode::NOT_FOUND,
                UNKNOWN_SPACE_KIND,
            ),
            (
                change(OUTER, pause.clone()),
                StatusCode::NOT_FOUND,
                UNKNOWN_SPACE_KIND,
            ),
            (
                change(space, json!({"pause": true})),
                StatusCode::BAD_REQUEST,
                INVALID_BODY_KIND,
            ),
            (without_heir, StatusCode::BAD_REQUEST, INVALID_BODY_KIND),
            (
                allow(space, json!({READ_ONLY_COMMANDS: false})),
                StatusCode::BAD_REQUEST,
                INVALID_BODY_KIND,
            ),
            (
                change(GENERAL, json!({"name": OTHER})),
                StatusCode::CONFLICT,
                FIXED_KIND,
            ),
            (undo("99"), StatusCode::CONFLICT, UNDO_REFUSED_KIND),
            (undo("first"), StatusCode::CONFLICT, UNDO_REFUSED_KIND),
        ] {
            let reply = browser.send_now(&sent);
            let refused = body(&reply);
            assert_eq!(
                (reply.status, &refused["kind"]),
                (status, &json!(kind)),
                "{sent:?}"
            );
            assert_eq!(refused.get("field"), None, "{sent:?}");
        }
    }

    #[test_case(SpaceError::Managed, MANAGED_KIND; "a_managed_machine")]
    #[test_case(SpaceError::Taken(APP.to_owned()), NAME_CLASH_KIND; "a_name_that_is_taken")]
    #[test_case(SpaceError::Changed, UNDO_REFUSED_KIND; "a_change_that_changed_again")]
    fn a_conflict_names_its_kind(error: SpaceError, kind: &str) {
        let refused = Fields::of(&Edit::Undo { change: 1 }).refusal(&error.into());
        assert_eq!((refused.status, refused.kind), (StatusCode::CONFLICT, kind));
    }

    #[test]
    fn sharing_with_nobody_needs_a_null() {
        let sent = |body: &str| serde_json::from_str::<Holding>(body).is_ok();
        assert!(sent(r#"{"items": [], "access": null}"#));
        assert!(!sent(r#"{"items": []}"#));
    }

    #[test_case(json!({}), Some(PermissionMode::Yolo); "without_a_mode")]
    #[test_case(json!({"default_mode": "ask"}), Some(PermissionMode::Ask); "with_a_mode")]
    #[test_case(json!({"default_mode": null}), None; "with_the_mode_of_the_machine")]
    fn a_new_space_asks_only_when_told_to(sent: Value, mode: Option<PermissionMode>) {
        let mut space = json!({"name": OUTER, "parent": ALL_SPACES});
        space
            .as_object_mut()
            .unwrap()
            .extend(sent.as_object().unwrap().clone());
        let new: NewSpace = serde_json::from_value(space).unwrap();
        assert_eq!(new.default_mode, mode);
    }

    #[test]
    fn several_items_move_in_one_change() {
        let browser = Browser::open();
        let space = browser.space(OUTER, ALL_SPACES);
        for app in [APP, OTHER_APP] {
            browser.database().install_app(app).unwrap();
        }
        let homes = || {
            let view = browser.read(ITEMS_PATH);
            let mut items = view["items"].as_array().unwrap().clone();
            items.retain(|item| item["kind"] == json!(ItemKind::App));
            items
                .iter()
                .map(|app| app["home"].clone())
                .collect::<Vec<_>>()
        };

        let moved = browser.done(&hold(space, &[APP, OTHER_APP], "home"));
        assert_eq!(homes(), [json!(space), json!(space)]);
        let newest = &browser.read(HISTORY_PATH)["changes"][0];
        assert_eq!(newest["change"], moved["change"]);
        assert_eq!(newest["lines"].as_array().unwrap().len(), 2);

        browser.done(&undo(&moved["change"].to_string()));
        assert_eq!(homes(), [json!(GENERAL), json!(GENERAL)]);
    }

    #[test]
    fn spending_counts_inner_spaces() {
        let browser = Browser::open();
        let space = browser.space(OUTER, ALL_SPACES);
        let inner = browser.space(INNER, space);
        let budget = json!({"limits": {"budget": {"usd": 50.0, "per": "day"}}});
        browser.done(&change(space, budget));
        let database = browser.database();
        for (space, usd) in [(space, 1.5), (inner, 0.25)] {
            let spend = SpaceSpend::new(usd, 100);
            database.spaces().charge(space, spend).unwrap();
        }

        let spent = |space| browser.row(space)["spent"].clone();
        assert_eq!(
            spent(space),
            json!({"usd": 1.75, "tokens": 200, "per": "day"})
        );
        assert_eq!(
            spent(inner),
            json!({"usd": 0.25, "tokens": 100, "per": "month"})
        );
        assert_eq!(
            spent(GENERAL),
            json!({"usd": 0.0, "tokens": 0, "per": "month"})
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_charge_while_spending_is_read_shows_in_every_amount_or_in_none() {
        let browser = Browser::open();
        let space = browser.space(OUTER, ALL_SPACES);
        let database = browser.database();
        let spend = SpaceSpend::new(1.5, 100);
        fault::at(Fault::SpendRead, move || {
            let charged = database.spaces().charge(space, spend);
            charged.map_err(io::Error::other)
        });

        let view = view(&browser.server.state_dir).unwrap();

        for row in json!(view)["spaces"].as_array().unwrap() {
            let amount = json!({"usd": row["spent"]["usd"], "tokens": row["spent"]["tokens"]});
            let amounts = json!({"day": amount, "week": amount, "month": amount});
            assert_eq!(row["spent_in"], amounts, "{}", row["path"]);
        }
        assert_eq!(browser.row(space)["spent"]["tokens"], spend.tokens);
    }

    #[test_case(INNER, json!({"tools": {"except": ["browser"]}}), json!("tool"), ["browser:open", "shell"], &[INNER]; "by_the_space_itself")]
    #[test_case(OUTER, json!({"skills": {"except": ["deploy*"]}}), json!("skill"), ["deploy-site", "typst"], &[OUTER, INNER]; "by_one_around_it")]
    #[test_case(BASELINE, json!({"websites": {"except": ["example.com"]}}), json!("website"), ["docs.example.com", "docs.rs"], &[BASELINE, HOME, OUTER, INNER, OTHER]; "by_the_baseline")]
    #[test_case(OUTER, json!({"models": {"chat": {"except": ["openai/gpt-5.6-sol"]}}}), json!({"model": "chat"}), ["openai/gpt-5.6", "openai/gpt-5.6-terra"], &[OUTER, INNER]; "by_the_other_name_of_a_model")]
    #[test_case(OUTER, json!({"models": {"chat": {"only": ["opencode/*"]}}}), json!({"model": "chat"}), ["opencode/openai/gpt-5.6-sol", "opencode/gpt-5.6-sol"], &[OUTER, INNER]; "by_the_model_that_answers")]
    #[test_case(OUTER, json!({"models": {"chat": {"only": ["openai/*"]}}}), json!({"model": "chat"}), ["opencode/openai/gpt-5.6-sol", "openai/gpt-5.6-sol"], &[OUTER, INNER]; "by_the_model_that_hands_on")]
    #[test_case(OUTER, json!({"models": {"chat": {"only": ["openai/*"]}}}), json!({"model": "chat"}), ["nobody/knows", "openai/nobody-knows"], &[OUTER, INNER]; "by_the_bare_name_of_an_unknown_model")]
    #[test_case(HOME, json!({"mcp_servers": {"only": ["docs"]}}), json!("mcp_server"), ["files", "docs"], &[HOME]; "by_a_list_of_the_only_ones")]
    fn a_blocked_item_names_the_space_that_blocks_it(
        limited: &str,
        limits: Value,
        part: Value,
        [blocked, free]: [&str; 2],
        blocked_in: &[&str],
    ) {
        let browser = Browser::open();
        let outer = browser.space(OUTER, ALL_SPACES);
        let spaces = BTreeMap::from([
            (BASELINE, ALL_SPACES),
            (HOME, GENERAL),
            (OUTER, outer),
            (INNER, browser.space(INNER, outer)),
            (OTHER, browser.space(OTHER, ALL_SPACES)),
        ]);
        browser.done(&change(spaces[limited], json!({ "limits": limits })));

        let answer = browser.send(&check(part, &[blocked, free]), None);

        let expected: BTreeMap<SpaceId, SpaceId> = blocked_in
            .iter()
            .map(|space| (spaces[space], spaces[limited]))
            .collect();
        assert_eq!(body(&answer), json!({"blocked": {blocked: expected}}));
    }

    #[test]
    fn a_page_of_models_that_nothing_limits_is_blocked_nowhere() {
        let browser = Browser::open();
        browser.space(OUTER, ALL_SPACES);
        let models: Vec<String> = (0..MODELS)
            .map(|model| format!("{MODEL}-{model}"))
            .collect();
        let models: Vec<&str> = models.iter().map(String::as_str).collect();
        let answer = browser.send(&check(json!({"model": "chat"}), &models), None);
        assert_eq!(body(&answer), json!({"blocked": {}}));
    }

    #[test_case(GONE; "a_deleted_one")]
    #[test_case(OUTER; "a_name")]
    fn activity_of_an_unknown_space_is_not_found(space: &str) {
        let browser = Browser::open();
        let sent = (Method::GET, at(ACTIVITY_PATH, space), Value::Null);
        let reply = browser.send(&sent, None);
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(body(&reply)["kind"], UNKNOWN_SPACE_KIND);
    }

    /// What the machine spent in the space stays on record.
    #[test_case(|node| (Method::POST, node_remove_path(node), Value::Null); "removed")]
    #[test_case(|node| (Method::DELETE, node_path(node), Value::Null); "revoked")]
    fn a_removed_machine_does_not_withhold_the_offer(unlink: fn(&str) -> Sent) {
        let browser = Browser::open();
        browser.space(OUTER, ALL_SPACES);
        browser.work_in(GENERAL, |_| {});
        let invite = (Method::POST, INVITATIONS_PATH.to_owned(), Value::Null);
        let invitation = body(&browser.send(&invite, None));
        let directory = private_dir();
        let store = LinkStore::open(directory.path()).unwrap();
        pair_unless_paired(&store, invitation["urls"][0].as_str().unwrap()).unwrap();
        let machine = own_node_id(&StateDir::from_path(directory.path().to_owned())).unwrap();
        let spent = DaySpend {
            space: GENERAL,
            day: 0,
            micros: 1,
            tokens: 1,
        };
        let database = browser.database();
        database.spaces().take_spend(&machine, &[spent]).unwrap();
        let withheld = || {
            let activity = browser.read(&at(ACTIVITY_PATH, GENERAL));
            (activity["nodes"].clone(), activity["offer"].is_null())
        };
        assert_eq!(withheld(), (json!([machine]), true));

        let unlinked = browser.send(&unlink(&machine), None);

        assert_eq!(unlinked.status, StatusCode::NO_CONTENT);
        assert_eq!(withheld(), (json!([]), false));
    }

    #[test]
    fn computers_only_keeps_local_servers_blocked() {
        let browser = Browser::open();
        fs::write(browser.config.path().join(MCP_FILE), MCP_SERVERS).unwrap();
        let limits = json!({
            "tools": {"except": COMPUTERS_ONLY_BLOCKS},
            "mcp_servers": {"only": [REMOTE_SERVER]},
        });
        let offered = if cfg!(caudra_computers) {
            &limits
        } else {
            &Value::Null
        };
        assert_eq!(browser.read(CHOICES_PATH)["computers_only"], *offered);

        let space = browser.space(OUTER, ALL_SPACES);
        let works_here = || ["shell", "writes"].map(|does| browser.row(space)[does] == true);
        assert_eq!(works_here(), [true, true]);
        let limited = browser.done(&change(space, json!({ "limits": limits })));
        assert_eq!(limited["warnings"], json!([]));
        assert_eq!(works_here(), [false, false]);
    }

    #[test]
    fn commands_that_read_are_allowed_where_the_shell_is_blocked() {
        let browser = Browser::open();
        let blocks = json!({"tools": {"except": [SHELL_TOOL_NAME]}});
        let space = json!({"name": OUTER, "parent": ALL_SPACES, "limits": blocks});
        let space = browser.created(space);
        let limits = || browser.row(space)["limits"].clone();
        let works_here = || ["shell", "writes"].map(|does| browser.row(space)[does] == true);
        assert_eq!((limits(), works_here()), (blocks.clone(), [false, true]));

        let only_reading = json!({READ_ONLY_COMMANDS: true});
        let allowed = browser.done(&allow(space, only_reading.clone()));
        assert_eq!(
            (limits(), works_here()),
            (only_reading.clone(), [true, true])
        );
        let again = browser.done(&allow(space, only_reading));
        assert_eq!(again["revision"], allowed["revision"]);

        browser.done(&undo(&allowed["change"].to_string()));
        assert_eq!(limits(), blocks);
    }

    /// Each of the two spaces allows another tool that changes files.
    #[test]
    fn a_space_changes_files_only_with_what_every_level_allows() {
        let browser = Browser::open();
        let mut space = ALL_SPACES;
        let levels = [(OUTER, FILE_WRITE_TOOL_NAME), (INNER, FILE_EDIT_TOOL_NAME)];
        let writes = levels.map(|(name, tool)| {
            let tools = json!({"only": [SHELL_TOOL_NAME, tool]});
            let limits = json!({READ_ONLY_COMMANDS: true, "tools": tools});
            space = browser.created(json!({"name": name, "parent": space, "limits": limits}));
            browser.row(space)["writes"].clone()
        });
        assert_eq!(writes, [true, false]);
    }

    #[test]
    fn the_calls_of_a_module_follow_its_name() {
        let groups = tool_groups();
        let named = |group: &str| groups.iter().find(|named| named.group == group).unwrap();
        assert!(named("").names.contains(SHELL_TOOL_NAME));
        let browser: Vec<&str> = named("browser").names.iter().map(String::as_str).collect();
        assert_eq!(browser[0], "browser");
        assert!(browser[1..].iter().all(|call| call.starts_with("browser:")));
    }

    #[test]
    fn the_web_client_reads_these_answers() {
        let browser = Browser::open();
        let database = browser.database();
        let registry = database.project_registry();
        let project = registry
            .create(PROJECT, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        let folder = Binding {
            local_id: PROJECT.to_owned(),
            decision: Decision {
                state: BindingState::Bound,
                project: Some(project),
                decided_by: Some(DecidedBy::Operator),
                candidates: Vec::new(),
            },
            fingerprint: String::new(),
            root: FOLDER.to_owned(),
            fingerprinted_ms: 0,
            bound_ms: None,
            last_seen_ms: 0,
        };
        registry.upsert_binding(&folder).unwrap();
        database.install_app(APP).unwrap();

        let limits =
            json!({"tools": {"except": ["browser"]}, "budget": {"usd": 50.0, "per": "day"}});
        let outer = browser.created(json!({
            "name": OUTER, "parent": ALL_SPACES, "projects": [project], "limits": limits, "preferences": true,
        }));
        let inner = browser.space(INNER, outer);
        browser.done(&change(
            inner,
            json!({"paused": true, "default_mode": null}),
        ));
        browser.done(&hold(inner, &[APP], "use"));
        let spend = SpaceSpend::new(1.5, 2000);
        database.spaces().charge(inner, spend).unwrap();
        let mut session = Session::<Message, Value, Value>::new(MODEL, FOLDER);
        session.set_space(Some(outer));
        session.set_title(TITLE.to_owned());
        session.add_tool_usage(SHELL_TOOL_NAME, NATIVE, ToolOutcome::Ok, 1, 1);
        browser.database().save(&session, None).unwrap();
        let _open = SessionLease::acquire(&browser.server.state_dir, session.id).unwrap();

        let [first, .., last] = browser.work_in(inner, |session| {
            for (part, item, blocked_by) in [
                (LimitPart::Website, "docs.rs", None),
                (LimitPart::Connection, "github:octo on github.com", None),
                (LimitPart::ProviderAccount, "openai:work", None),
                (LimitPart::Tool, "browser:open", Some(outer)),
            ] {
                session.add_use(ItemUse {
                    kind: part.path().to_owned(),
                    item: item.to_owned(),
                    blocked_by,
                });
            }
            for model in [
                MODEL,
                "decisions:openai/gpt-5-mini",
                "embeddings:openai/text-embedding-3-small",
                "images:openai/gpt-image-2",
            ] {
                let usage = StoredTokenUsage::default();
                session.add_model_usage(model, LedgerPurpose::Chat, usage);
            }
        });
        let ran = serde_json::from_value(json!({
            "execution_id": "1", "call_id": "1", "owner": ShellExecutionOwner::default(),
            "command": COMMAND, "workdir": FOLDER, "created_at_ms": FIXTURE_TIME,
            "state": ShellExecutionState::Succeeded,
        }));
        let retry = RuntimeRetry::new(None, &|| false);
        database
            .save_shell_execution_runtime(last, &ran.unwrap(), None, &retry)
            .unwrap();
        let known = |name: &Value| FIXTURE_TOOLS.iter().any(|tool| name == tool);
        let mut activity = browser.read(&at(ACTIVITY_PATH, inner));
        let offered = activity["offer"]["tools"].as_array_mut().unwrap();
        offered.retain(known);

        let access = check(json!("tool"), &["browser:open", SHELL_TOOL_NAME]);
        let access = body(&browser.send(&access, None));

        let written = browser.done(&allow(
            outer,
            json!({"part": "tool", "item": "browser:open"}),
        ));
        let blocks = json!({"limits": {"tools": {"except": [SHELL_TOOL_NAME, "bash"]}}});
        let previewed = browser.done(&preview(&change(outer, blocks)));
        let refused = change(outer, json!({"limits": {"effort": "loud"}}));
        let refused = body(&browser.send_now(&refused));
        let mut history = browser.read(HISTORY_PATH);
        for change in history["changes"].as_array_mut().unwrap() {
            change["at_ms"] = json!(FIXTURE_TIME);
        }
        let mut choices = browser.read(CHOICES_PATH);
        choices["computers_only"] = json!(computers_only(None));
        let groups = choices["tools"].as_array_mut().unwrap();
        for group in groups.iter_mut() {
            group["names"].as_array_mut().unwrap().retain(known);
        }
        groups.retain(|group| group["names"] != json!([]));

        let ids = [
            (outer.to_string(), "spc_01kd0000000000000000000001"),
            (inner.to_string(), "spc_01kd0000000000000000000002"),
            (project.to_string(), "prj_01kd0000000000000000000003"),
            (session.id.to_string(), "ses_01kd0000000000000000000004"),
            (first.to_string(), "ses_01kd0000000000000000000005"),
        ];
        for (name, answer) in [
            ("spaces", browser.read(SPACES_PATH)),
            ("items", browser.read(ITEMS_PATH)),
            ("history", history),
            ("choices", choices),
            ("access", access),
            ("activity", activity),
            ("written", written),
            ("preview", previewed),
            ("refused", refused),
        ] {
            let text = ids.iter().fold(answer.to_string(), |text, (id, fixed)| {
                text.replace(id, fixed)
            });
            web_fixture(WEB_FIXTURES, name, &serde_json::from_str(&text).unwrap());
        }
    }
}
