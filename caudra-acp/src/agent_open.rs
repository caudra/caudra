//! `_caudra/agent/open`: the hub's agent host opens the conversation a
//! persistent agent runs in, creating it or resuming it under the agent's
//! current revision. It never prompts the session: mail reaches it through
//! its inbox once the agent's peer registers.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_client_protocol_schema::v1::Error as AcpError;
use caudra_agent::peers::{PeerAgent, parse_handle};
use caudra_agent::spaces::{self, EnterError};
use caudra_config::limits::Level;
use caudra_storage::id::{AgentId, SessionRef, SpaceId};
use caudra_storage::mail_journal::{MailJournal, SessionBind, WokenAgent};
use caudra_storage::sessions::{
    PermissionMode, SessionDatabase, SessionError, StoredInboundPolicy, StoredMode,
};
use caudra_storage::spaces::GENERAL;
use caudra_storage::spaces::limits::Limits;
use caudra_storage::{StateDir, StorageError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use crate::errors::{internal, invalid_params, invalid_request, parse_params};
use crate::policy::capped_mode;

pub(crate) const AGENT_OPEN: &str = "_caudra/agent/open";
const MAIL_CONTROLLER: &str = "mail:";
const MAX_CONTROLLER_BYTES: usize = 256;
pub(crate) const UNTRUSTED_CONNECTION: &str = "Only the hub's agent host may open an agent";
pub(crate) const UNATTESTED_CONTROLLER: &str =
    "The agent host names its controller mail:<sender>, up to 256 bytes";
pub(crate) const INVALID_AGENT_ID: &str = "agentId is not an agent ID";
pub(crate) const INVALID_CONVERSATION_ID: &str = "conversationId is not a session ID";
pub(crate) const INVALID_ALIAS: &str = "alias is not a messaging name";
pub(crate) const NO_GENERATION: &str = "An agent opens under a fencing generation of 1 or more";
pub(crate) const RELATIVE_AGENT_CWD: &str = "An agent's working directory must be absolute";
pub(crate) const PLAN_MODE: &str = "An agent runs in build mode";
pub(crate) const STALE_GENERATION: &str =
    "A newer generation, or another conversation, holds this agent";
pub(crate) const NOT_THIS_AGENT: &str = "This conversation runs as another agent, or as none";
/// Says no more, because whoever wrote to the agent reads it.
pub(crate) const FOLDER_NOT_OPEN: &str =
    "The agent's folder is not open to its space; start a session of that space there to see why";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AgentOpenRequest {
    space: Option<SpaceId>,
    agent_id: String,
    conversation_id: String,
    generation: u64,
    /// The hub's live alias for the agent, which its conversation answers to.
    #[serde(default)]
    alias: Option<String>,
    revision: AgentRevision,
}

/// What the agent's current definition revision says its conversation runs with.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentRevision {
    pub(crate) cwd: PathBuf,
    /// A model spec; the host's default when absent. A resumed conversation
    /// keeps the model it was saved with.
    #[serde(default)]
    pub(crate) model: Option<String>,
    /// The system prompt profile a new conversation opens with.
    #[serde(default)]
    pub(crate) profile: Option<String>,
    #[serde(default)]
    pub(crate) mode: Option<StoredMode>,
    #[serde(default)]
    pub(crate) inbound_policy: Option<StoredInboundPolicy>,
    #[serde(default)]
    pub(crate) permission_ceiling: Option<PermissionMode>,
    /// What the agent may use of what its space allows.
    #[serde(default)]
    pub(crate) limits: Limits,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentOpened {
    session_id: String,
    generation: u64,
    /// Whether the conversation was stored or running before this open.
    resumed: bool,
}

/// A checked open: the agent, the generation fencing it, and its revision.
#[derive(Debug, Clone)]
pub(crate) struct AgentOpen {
    pub(crate) space: SpaceId,
    pub(crate) agent: AgentId,
    pub(crate) generation: u64,
    pub(crate) alias: Option<String>,
    pub(crate) revision: AgentRevision,
}

/// Checks an open that the connection holding `controller` asked for, where
/// only the hub's agent host holds one, and answers the conversation it opens.
pub(crate) fn parse(
    raw: &Value,
    controller: Option<&str>,
) -> Result<(SessionRef, AgentOpen), AcpError> {
    let controller = controller.ok_or_else(|| invalid_request(UNTRUSTED_CONNECTION))?;
    let attested = controller.len() <= MAX_CONTROLLER_BYTES
        && controller
            .strip_prefix(MAIL_CONTROLLER)
            .is_some_and(|sender| !sender.trim().is_empty());
    if !attested {
        return Err(invalid_request(UNATTESTED_CONTROLLER));
    }
    let request: AgentOpenRequest = parse_params(raw)?;
    let agent = request
        .agent_id
        .parse()
        .map_err(|_| invalid_params(INVALID_AGENT_ID))?;
    let session = request
        .conversation_id
        .parse()
        .map_err(|_| invalid_params(INVALID_CONVERSATION_ID))?;
    if request.generation == 0 {
        return Err(invalid_params(NO_GENERATION));
    }
    if !request.revision.cwd.is_absolute() {
        return Err(invalid_params(RELATIVE_AGENT_CWD));
    }
    if request.revision.mode == Some(StoredMode::Plan) {
        return Err(invalid_params(PLAN_MODE));
    }
    Level::check(&request.revision.limits).map_err(|error| invalid_params(&error))?;
    let alias = request
        .alias
        .map(|alias| parse_handle(&alias).map_err(|_| invalid_params(INVALID_ALIAS)))
        .transpose()?;
    Ok((
        session,
        AgentOpen {
            space: request.space.unwrap_or(GENERAL),
            agent,
            generation: request.generation,
            alias,
            revision: request.revision,
        },
    ))
}

impl AgentOpen {
    pub(crate) fn peer(&self) -> PeerAgent {
        PeerAgent {
            id: self.agent,
            alias: self.alias.clone(),
            inbound: self.revision.inbound_policy.clone(),
        }
    }

    /// `mode` held to the revision's permission ceiling. With no mode set,
    /// the session would ask, which no ceiling lowers.
    pub(crate) fn seed_mode(&self, mode: Option<PermissionMode>) -> Option<PermissionMode> {
        match &self.revision.permission_ceiling {
            Some(ceiling) => Some(capped_mode(mode.unwrap_or_default(), ceiling)),
            None => mode,
        }
    }

    pub(crate) fn session_mode(&self, mode: Option<PermissionMode>) -> Option<PermissionMode> {
        let ceiling = self.revision.permission_ceiling.as_ref();
        mode.map(|mode| ceiling.map_or(mode.clone(), |ceiling| capped_mode(mode, ceiling)))
    }

    pub(crate) fn opened(&self, session: &SessionRef, resumed: bool) -> AgentOpened {
        AgentOpened {
            session_id: session.to_string(),
            generation: self.generation,
            resumed,
        }
    }

    /// Binds the agent to `session` under its generation, unless a newer
    /// generation or another conversation holds it, before anything opens.
    /// From then on the agent's limits hold there, also while the conversation
    /// runs. Binding the same conversation under the same generation again
    /// changes nothing, so a retried open answers as the first did. A stored
    /// conversation stays in its space, which the agent follows on its hub.
    /// Blocks on storage.
    pub(crate) fn bind(&self, storage: &StateDir, session: &SessionRef) -> Result<(), AcpError> {
        let entered = spaces::reenter(storage, session.id(), Some(self.space), &self.revision.cwd)
            .map_err(|error| match error {
                EnterError::NotShared { .. } | EnterError::Unconfirmed(_) => {
                    warn!(agent = %self.agent, %error, "an agent's folder is not open to its space");
                    invalid_params(FOLDER_NOT_OPEN)
                }
                error => invalid_params(&error),
            })?;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        let id = self.agent.to_string();
        let agent = WokenAgent {
            id: &self.agent,
            generation: self.generation,
            name: self.alias.as_deref().unwrap_or(&id),
            space: entered.held().space(),
            limits: &self.revision.limits,
        };
        let bound = MailJournal::open(storage)
            .and_then(|mut journal| journal.bind_session(&agent, &session.id(), now_ms))
            .map_err(|error| internal(&error))?;
        match bound {
            SessionBind::Bound(_) => Ok(()),
            SessionBind::Fenced(_) => Err(invalid_request(STALE_GENERATION)),
        }
    }
}

/// Whether storage holds `session`, so an open resumes it rather than
/// creating it. Blocks on storage.
pub(crate) fn stored(storage: &StateDir, session: &SessionRef) -> Result<bool, AcpError> {
    match SessionDatabase::open_state(storage)
        .and_then(|database| database.logical_bytes(session.id()))
    {
        Ok(_) => Ok(true),
        Err(SessionError::Storage(StorageError::NotFound(_))) => Ok(false),
        Err(error) => Err(internal(&error)),
    }
}
