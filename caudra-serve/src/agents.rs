//! `/api/agents`: the owner's persistent agents on the hub, with their
//! definitions, lifecycle and aliases, and the client `caudra agents` reaches
//! them with, and `/api/messaging/status`, the setup check as the hub sees
//! it. Refusals answer `{"reason"}` as the mail endpoints do.

use std::mem;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use caudra_agent::peers::parse_handle;
use caudra_agent::peers::setup::{HubReach, SetupFacts, SetupReport};
use caudra_agent::projects::operator;
use caudra_agent::spaces;
use caudra_config::limits::Level;
use caudra_storage::StateDir;
use caudra_storage::agents::{
    Agent, AgentDefinition, AgentError, AgentRegistry, AliasBinding, ConversationBinding,
    Lifecycle, NewAgent, Resolution, Revision,
};
use caudra_storage::id::{AgentId, Node, PeerName, SpaceId, canonical_id, canonical_slug};
use caudra_storage::project_registry::ProjectRegistryError;
use caudra_storage::sessions::{PermissionMode, SessionDatabase, StoredInboundPolicy, StoredMode};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{GENERAL, SpaceError, scoped, split_scoped};
use http::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::Client;
use crate::link::{MAIL_OFF, local_hub, now_ms};
use crate::mail_ingress::{MailError, MailIngress, service};
use crate::routes::AppState;
use crate::spaces::{UNKNOWN_SPACE_KIND, unknown_space};
use crate::workbench::page::encoded;
use crate::{ServeError, ServeRecord};

pub(crate) const AGENTS_PATH: &str = "/api/agents";
pub(crate) const AGENT_PATH: &str = "/api/agents/{id}";
pub(crate) const PAUSE_PATH: &str = "/api/agents/{id}/pause";
pub(crate) const RESUME_PATH: &str = "/api/agents/{id}/resume";
const RETIRE_PATH: &str = "/api/agents/{id}/retire";
const RECLAIM_PATH: &str = "/api/agents/{id}/reclaim";
pub(crate) const MESSAGING_STATUS_PATH: &str = "/api/messaging/status";
const ID_PLACEHOLDER: &str = "{id}";
const AGENTS_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const AGENT_NOT_FOUND: &str = "agent_not_found";
pub(crate) const REVISION_CONFLICT: &str = "revision_conflict";
pub(crate) const ALIAS_RETIRED: &str = "alias_retired";
pub(crate) const RECLAIM_MISMATCH: &str = "reclaim_mismatch";
const AGENT_EXISTS: &str = "agent_exists";
const AGENT_RETIRED: &str = "agent_retired";
const NOT_PERSISTENT: &str = "not_persistent";
const ALREADY_PERSISTENT: &str = "already_persistent";
const TOO_MANY_AGENTS: &str = "too_many_agents";
const ALIAS_TAKEN: &str = "alias_taken";
const ALIAS_LIVE: &str = "alias_live";
const ALIAS_NOT_FOUND: &str = "alias_not_found";
const AGENT_HAS_ALIAS: &str = "agent_has_alias";
const INVALID_ALIAS: &str = "invalid_alias";
const INVALID_DEFINITION: &str = "invalid_definition";
const STALE_GENERATION: &str = "stale_generation";
const UNKNOWN_NODE: &str = "unknown_node";
pub(crate) const SPACE_REFUSED: &str = "space_refused";
pub const NO_AGENT_HUB: &str = "Persistent agents live on the hub, and no Caudra server runs on this machine. Start caudra serve here, or run the command on the hub's machine";

/// A persistent agent as the hub holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentView {
    pub agent: Agent,
    /// The space it works in, which a server from before spaces leaves out.
    #[serde(default = "general")]
    pub space: SpaceId,
    /// Its live alias within `space`, which a retired agent no longer holds.
    pub alias: Option<AliasBinding>,
    pub revision: Option<Revision>,
    pub conversation: Option<ConversationBinding>,
}

fn general() -> SpaceId {
    GENERAL
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceId>,
    /// None leaves the agent without an alias until it reclaims one.
    pub alias: Option<String>,
    /// The node the agent runs on; the hub's own when absent.
    pub node: Option<String>,
    pub definition: AgentDefinition,
}

/// A definition that replaces the one at `revision`, refused once another
/// write landed first.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditAgent {
    pub revision: u32,
    pub definition: EditedDefinition,
}

/// Limits left out keep those the agent has, because a program from before
/// limits drops what it cannot read. Empty ones lift them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditedDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limits: Option<Limits>,
    #[serde(flatten)]
    rest: AgentDefinition,
}

impl From<AgentDefinition> for EditedDefinition {
    fn from(mut definition: AgentDefinition) -> Self {
        Self {
            limits: Some(mem::take(&mut definition.limits)),
            rest: definition,
        }
    }
}

/// Binds the retired `alias`, whose tombstone names `old`, to the agent the
/// path names.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReclaimAlias {
    pub alias: String,
    pub old: AgentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleChange {
    Pause,
    Resume,
    Retire,
}

impl LifecycleChange {
    fn path(self) -> &'static str {
        match self {
            Self::Pause => PAUSE_PATH,
            Self::Resume => RESUME_PATH,
            Self::Retire => RETIRE_PATH,
        }
    }

    fn lifecycle(self) -> Lifecycle {
        match self {
            Self::Pause => Lifecycle::Paused,
            Self::Resume => Lifecycle::Active,
            Self::Retire => Lifecycle::Retired,
        }
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(AGENTS_PATH, get(list).post(create))
        .route(AGENT_PATH, get(show).patch(edit))
        .route(PAUSE_PATH, post(pause))
        .route(RESUME_PATH, post(resume))
        .route(RETIRE_PATH, post(retire))
        .route(RECLAIM_PATH, post(reclaim))
        .route(MESSAGING_STATUS_PATH, get(messaging_status))
}

/// The setup check as this server sees it: whether it routes mail, the
/// persistent agents of every machine and whether each wakes, and push.
/// Screening is each session's machine's, so the check there reports it.
async fn messaging_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<SetupReport>, MailError> {
    let hub = match state.mail.clone() {
        Some(mail) => HubReach::Local {
            status: tokio::task::spawn_blocking(move || mail.router.status(None))
                .await
                .map_err(MailError::internal)?,
        },
        None => HubReach::Failed {
            reason: MAIL_OFF.to_owned(),
        },
    };
    Ok(Json(SetupReport::of(SetupFacts {
        messaging: state.mail.is_some(),
        mail_service: None,
        hub,
        screening: None,
        push: Some(state.push.is_ok()),
    })))
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<AgentView>>, MailError> {
    let agents = registry(&service(&state)?, |registry| {
        registry
            .persistent_agents()?
            .iter()
            .map(|agent| view(registry, &agent.id))
            .collect()
    })
    .await?;
    Ok(Json(agents))
}

async fn show(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<AgentView>, MailError> {
    let view = registry(&service(&state)?, move |registry| {
        let agent = named(registry, &id)?;
        view(registry, &agent)
    })
    .await?;
    Ok(Json(view))
}

async fn create(
    State(state): State<Arc<AppState>>,
    Json(request): Json<CreateAgent>,
) -> Result<impl IntoResponse, MailError> {
    let mail = service(&state)?;
    let definition = checked(request.definition)?;
    let alias = request
        .alias
        .as_deref()
        .map(|alias| parse_handle(alias).map_err(|_| MailError::bad(INVALID_ALIAS)))
        .transpose()?;
    let hub = mail.node.id.clone();
    let node = request
        .node
        .map_or_else(|| hub.clone(), |node| canonical_id::<Node>(&node));
    let pinnable = match state.nodes.links() {
        Ok(links) => links.pins_agents_to(&node).await,
        Err(_) => node == hub,
    };
    if !pinnable {
        return Err(MailError::bad(UNKNOWN_NODE));
    }
    let (state, cwd) = (mail.state.clone(), definition.cwd.clone());
    let space = match request.space {
        Some(space) => space,
        None if node == hub => {
            tokio::task::spawn_blocking(move || spaces::enter(&state, None, None, cwd.as_ref()))
                .await
                .map_err(MailError::internal)?
                .map_err(|_| MailError::bad(INVALID_DEFINITION))?
                .shown()
                .space()
        }
        None => {
            let node = node.clone();
            tokio::task::spawn_blocking(move || space_on(&state, &node, &cwd))
                .await
                .map_err(MailError::internal)?
                .map_err(MailError::internal)?
        }
    };
    let agent = NewAgent {
        id: AgentId::generate(),
        node,
        origin_hub: hub,
        generated: false,
        created_ms: now_ms(),
    };
    let view = registry(&mail, move |registry| {
        registry.create(
            space,
            &agent,
            alias.as_deref(),
            &definition,
            agent.created_ms,
        )?;
        view(registry, &agent.id)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// The space of the project that the folder `cwd` is in on the linked machine
/// `node`, or General when the machine told the hub of none. Blocks.
fn space_on(state: &StateDir, node: &str, cwd: &str) -> Result<SpaceId, ProjectRegistryError> {
    let database = SessionDatabase::open_state(state)?;
    let registry = database.project_registry();
    operator::node_keeper(&registry, node, cwd)?
        .map_or(Ok(GENERAL), |project| registry.home(project))
}

async fn edit(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<EditAgent>,
) -> Result<Json<AgentView>, MailError> {
    let EditedDefinition { limits, rest } = request.definition;
    let keeps_limits = limits.is_none();
    let mut definition = checked(AgentDefinition {
        limits: limits.unwrap_or_default(),
        ..rest
    })?;
    let view = registry(&service(&state)?, move |registry| {
        let agent = named(registry, &id)?;
        if keeps_limits && let Some(current) = registry.current(&agent)? {
            definition.limits = current.definition.limits;
        }
        registry.update(&agent, request.revision, &definition, now_ms())?;
        view(registry, &agent)
    })
    .await?;
    Ok(Json(view))
}

async fn pause(
    state: State<Arc<AppState>>,
    id: Path<String>,
) -> Result<Json<AgentView>, MailError> {
    change_lifecycle(state, id, LifecycleChange::Pause).await
}

async fn resume(
    state: State<Arc<AppState>>,
    id: Path<String>,
) -> Result<Json<AgentView>, MailError> {
    change_lifecycle(state, id, LifecycleChange::Resume).await
}

async fn retire(
    state: State<Arc<AppState>>,
    id: Path<String>,
) -> Result<Json<AgentView>, MailError> {
    change_lifecycle(state, id, LifecycleChange::Retire).await
}

/// Resuming offers the agent's queued mail again, which wakes it.
async fn change_lifecycle(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    change: LifecycleChange,
) -> Result<Json<AgentView>, MailError> {
    let mail = service(&state)?;
    let view = registry(&mail, move |registry| {
        let agent = named(registry, &id)?;
        registry.set_lifecycle(&agent, change.lifecycle(), now_ms())?;
        view(registry, &agent)
    })
    .await?;
    if change == LifecycleChange::Resume
        && let Some(alias) = &view.alias
        && let Some(drain) = mail
            .router
            .wake(&scoped(view.space, &alias.alias), &view.agent.id)
    {
        tokio::spawn(drain);
    }
    Ok(Json(view))
}

async fn reclaim(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<ReclaimAlias>,
) -> Result<Json<AgentView>, MailError> {
    let view = registry(&service(&state)?, move |registry| {
        let new = named(registry, &id)?;
        let alias = canonical_slug::<PeerName>(&request.alias);
        registry.reclaim_alias(&alias, &request.old, &new, now_ms())?;
        view(registry, &new)
    })
    .await?;
    Ok(Json(view))
}

/// Runs `action` on the hub's agent registry off the runtime, to its end
/// even when the caller disconnects.
async fn registry<T: Send + 'static>(
    mail: &Arc<MailIngress>,
    action: impl FnOnce(&mut AgentRegistry) -> Result<T, AgentError> + Send + 'static,
) -> Result<T, MailError> {
    let state = mail.state.clone();
    tokio::task::spawn_blocking(move || {
        AgentRegistry::open(&state).and_then(|mut registry| action(&mut registry))
    })
    .await
    .map_err(MailError::internal)?
    .map_err(refusal)
}

/// The agent `name` names: its id, or the alias it answers to or last did,
/// after `Space/` for an agent outside General. The owner reaches a reclaimed
/// alias's agent by the alias alone, which senders may not.
pub(crate) fn named(registry: &AgentRegistry, name: &str) -> Result<AgentId, AgentError> {
    if let Ok(id) = name.parse::<AgentId>() {
        return Ok(id);
    }
    let name = &registry.spaces().owner_alias(name, true)?;
    match registry.resolve(name, None)? {
        Resolution::Agent { agent, .. } => Ok(agent.id),
        Resolution::Retired { agent } => Ok(agent),
        Resolution::RequiresAgentId => {
            for agent in registry.persistent_agents()? {
                if registry
                    .alias_of(&agent.id)?
                    .is_some_and(|binding| &binding.alias == name)
                {
                    return Ok(agent.id);
                }
            }
            Err(AgentError::UnknownAlias(name.to_owned()))
        }
        Resolution::Unknown => Err(AgentError::UnknownAlias(name.to_owned())),
    }
}

fn view(registry: &AgentRegistry, id: &AgentId) -> Result<AgentView, AgentError> {
    let agent = registry
        .agent(id)?
        .filter(|agent| agent.persistent)
        .ok_or(AgentError::UnknownAgent(*id))?;
    Ok(AgentView {
        space: registry.home(id)?,
        alias: registry.alias_of(id)?.map(|mut binding| {
            binding.alias = split_scoped(&binding.alias).1.to_owned();
            binding
        }),
        revision: registry.current(id)?,
        conversation: registry.conversation(id)?,
        agent,
    })
}

/// `definition` once its policy names and its limits parse as the agent's
/// conversation reads them, in build mode. Storage bounds the rest.
fn checked(definition: AgentDefinition) -> Result<AgentDefinition, MailError> {
    let mode = parsed::<StoredMode>(&definition.mode)?;
    parsed::<StoredInboundPolicy>(&definition.inbound_policy)?;
    parsed::<PermissionMode>(&definition.permission_ceiling)?;
    if mode == StoredMode::Plan || Level::check(&definition.limits).is_err() {
        return Err(MailError::bad(INVALID_DEFINITION));
    }
    Ok(definition)
}

fn parsed<T: DeserializeOwned>(name: &str) -> Result<T, MailError> {
    serde_json::from_value(Value::String(name.to_owned()))
        .map_err(|_| MailError::bad(INVALID_DEFINITION))
}

pub(crate) fn space_refusal(error: SpaceError) -> MailError {
    if let SpaceError::Storage(error) = error {
        return MailError::internal(error);
    }
    match unknown_space(&error) {
        Some(refusal) => {
            MailError::new(StatusCode::NOT_FOUND, UNKNOWN_SPACE_KIND).with_detail(refusal)
        }
        None => MailError::bad(SPACE_REFUSED).with_detail(error.to_string()),
    }
}

pub(crate) fn refusal(error: AgentError) -> MailError {
    let (status, reason) = match error {
        AgentError::Session(error) => return MailError::internal(error),
        AgentError::Space(error) => return space_refusal(error),
        AgentError::UnknownAgent(_) => (StatusCode::NOT_FOUND, AGENT_NOT_FOUND),
        AgentError::UnknownAlias(_) => (StatusCode::NOT_FOUND, ALIAS_NOT_FOUND),
        AgentError::InvalidAlias(_) => (StatusCode::BAD_REQUEST, INVALID_ALIAS),
        AgentError::InvalidDefinition(_) | AgentError::Limits(_) => {
            (StatusCode::BAD_REQUEST, INVALID_DEFINITION)
        }
        AgentError::AgentExists(_) => (StatusCode::CONFLICT, AGENT_EXISTS),
        AgentError::AgentRetired(_) => (StatusCode::CONFLICT, AGENT_RETIRED),
        AgentError::NotPersistent(_) => (StatusCode::CONFLICT, NOT_PERSISTENT),
        AgentError::AlreadyPersistent(_) => (StatusCode::CONFLICT, ALREADY_PERSISTENT),
        AgentError::TooManyAgents { .. } => (StatusCode::CONFLICT, TOO_MANY_AGENTS),
        AgentError::AliasTaken(_) => (StatusCode::CONFLICT, ALIAS_TAKEN),
        AgentError::AliasRetired(_) => (StatusCode::CONFLICT, ALIAS_RETIRED),
        AgentError::AliasLive(_) => (StatusCode::CONFLICT, ALIAS_LIVE),
        AgentError::ReclaimMismatch { .. } => (StatusCode::CONFLICT, RECLAIM_MISMATCH),
        AgentError::AgentHasAlias(_) => (StatusCode::CONFLICT, AGENT_HAS_ALIAS),
        AgentError::RevisionConflict { .. } => (StatusCode::CONFLICT, REVISION_CONFLICT),
        AgentError::StaleGeneration { .. } => (StatusCode::CONFLICT, STALE_GENERATION),
    };
    MailError::new(status, reason)
}

/// Why `caudra agents` reached no hub, or what the hub refused.
#[derive(Debug, thiserror::Error)]
pub enum AgentsError {
    #[error("{NO_AGENT_HUB}")]
    NotTheHub,
    #[error("{MAIL_OFF}")]
    MailOff,
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Serve(ServeError),
}

impl From<ServeError> for AgentsError {
    fn from(error: ServeError) -> Self {
        #[derive(Deserialize)]
        struct Said {
            reason: String,
            detail: Option<String>,
        }
        match error {
            ServeError::Refused { status, .. } if status == StatusCode::SERVICE_UNAVAILABLE => {
                Self::MailOff
            }
            ServeError::Refused { pid, status, said } => {
                match serde_json::from_str::<Said>(&said) {
                    Ok(Said { reason, detail }) => Self::Refused(describe(&reason, detail)),
                    Err(_) => Self::Serve(ServeError::Refused { pid, status, said }),
                }
            }
            error => Self::Serve(error),
        }
    }
}

fn describe(reason: &str, detail: Option<String>) -> String {
    let text = match reason {
        AGENT_NOT_FOUND => "The hub has no persistent agent by that name or id",
        ALIAS_NOT_FOUND => "No agent ever answered to that messaging name",
        INVALID_ALIAS => "That is not a messaging name",
        INVALID_DEFINITION => {
            "The definition is invalid: the directory must be absolute, the mode build, every field within its bounds, and the limits readable and without a budget"
        }
        UNKNOWN_NODE => "That node is neither the hub's own nor paired with it",
        AGENT_EXISTS => "An agent with that id exists already",
        AGENT_RETIRED => "The agent is retired, which is final",
        NOT_PERSISTENT => "That agent is not persistent",
        ALREADY_PERSISTENT => "That agent is persistent already",
        TOO_MANY_AGENTS => "The hub holds as many persistent agents as it may; retire one first",
        ALIAS_TAKEN => "Another agent answers to that messaging name",
        ALIAS_RETIRED => {
            "That messaging name is retired; name the agent by its id, or reclaim the name with the id of its last agent"
        }
        ALIAS_LIVE => "That messaging name is live; retire its agent before reclaiming it",
        RECLAIM_MISMATCH => {
            "The retired name's last agent is another, or the old and new agents are the same"
        }
        AGENT_HAS_ALIAS => "The new agent already answers to a messaging name",
        REVISION_CONFLICT => {
            "The agent's definition changed since it was read; show it again and retry the edit"
        }
        STALE_GENERATION => "The agent's conversation was bound again meanwhile; retry",
        other => return detail.unwrap_or_else(|| format!("The hub refused: {other}")),
    };
    text.to_owned()
}

/// The server of `state_dir`, which keeps its hub's agents, while it runs.
fn agent_hub(state_dir: &StateDir) -> Result<ServeRecord, AgentsError> {
    local_hub(state_dir)?.ok_or(AgentsError::NotTheHub)
}

fn call<T: DeserializeOwned, B: Serialize>(
    state_dir: &StateDir,
    method: Method,
    path: &str,
    body: Option<&B>,
) -> Result<T, AgentsError> {
    let record = agent_hub(state_dir)?;
    Ok(Client::new()?.json(&record, method, path, body, AGENTS_TIMEOUT)?)
}

fn at(template: &str, agent: &str) -> String {
    template.replace(ID_PLACEHOLDER, &encoded(agent))
}

/// The hub's persistent agents that are not retired, oldest first.
pub fn list_agents(state_dir: &StateDir) -> Result<Vec<AgentView>, AgentsError> {
    call(state_dir, Method::GET, AGENTS_PATH, None::<&()>)
}

/// The agent `agent`, its id or alias, names.
pub fn show_agent(state_dir: &StateDir, agent: &str) -> Result<AgentView, AgentsError> {
    call(state_dir, Method::GET, &at(AGENT_PATH, agent), None::<&()>)
}

pub fn create_agent(state_dir: &StateDir, request: &CreateAgent) -> Result<AgentView, AgentsError> {
    call(state_dir, Method::POST, AGENTS_PATH, Some(request))
}

pub fn edit_agent(
    state_dir: &StateDir,
    agent: &str,
    request: &EditAgent,
) -> Result<AgentView, AgentsError> {
    call(
        state_dir,
        Method::PATCH,
        &at(AGENT_PATH, agent),
        Some(request),
    )
}

pub fn change_agent(
    state_dir: &StateDir,
    agent: &str,
    change: LifecycleChange,
) -> Result<AgentView, AgentsError> {
    call(
        state_dir,
        Method::POST,
        &at(change.path(), agent),
        None::<&()>,
    )
}

/// Gives the retired alias `request` names to `new`.
pub fn reclaim_alias(
    state_dir: &StateDir,
    new: &str,
    request: &ReclaimAlias,
) -> Result<AgentView, AgentsError> {
    call(
        state_dir,
        Method::POST,
        &at(RECLAIM_PATH, new),
        Some(request),
    )
}

#[cfg(test)]
mod tests {
    use caudra_storage::project_registry::{
        BindingState, DecidedBy, Decision, NodeBinding, ProjectKind,
    };
    use caudra_storage::spaces::ItemKind;
    use test_case::test_case;

    use super::*;
    use crate::test_server::private_dir;

    const ACTOR: &str = "test";
    const SPACE: &str = "Release";
    const NODE: &str = "studio";
    const OUTER: &str = "/work";
    const INNER: &str = "/work/app";
    const WINDOWS_OUTER: &str = "C:\\work";
    const WINDOWS_INNER: &str = "C:\\work\\app";
    const WINDOWS_FOLDER: &str = "C:\\work\\app\\src";

    /// The registry lists the folders by their IDs, so either may come last.
    #[test_case([OUTER, INNER], INNER, INNER; "listed_last")]
    #[test_case([INNER, OUTER], INNER, INNER; "listed_first")]
    #[test_case([WINDOWS_OUTER, WINDOWS_INNER], WINDOWS_INNER, WINDOWS_FOLDER; "on_windows")]
    fn an_agent_works_in_the_space_of_the_nearest_project(
        folders: [&str; 2],
        nearest: &str,
        cwd: &str,
    ) {
        let directory = private_dir();
        let state = StateDir::from_path(directory.path().to_owned());
        let database = SessionDatabase::open_state(&state).unwrap();
        let space = database.spaces().made(SPACE);
        let registry = database.project_registry();
        for (id, folder) in folders.into_iter().enumerate() {
            let project = registry.create(folder, ProjectKind::Git, NODE, true);
            let project = project.unwrap().id;
            let bound = NodeBinding {
                node: NODE.into(),
                local_id: id.to_string(),
                decision: Decision {
                    state: BindingState::Bound,
                    project: Some(project),
                    decided_by: Some(DecidedBy::Operator),
                    candidates: Vec::new(),
                },
                display_path: folder.into(),
                updated_ms: 0,
            };
            registry.upsert_node_binding(&bound).unwrap();
            if folder == nearest {
                (database.spaces())
                    .set_home(ItemKind::Project, &project.to_string(), space, ACTOR)
                    .unwrap();
            }
        }

        assert_eq!(space_on(&state, NODE, cwd).unwrap(), space);
    }
}
