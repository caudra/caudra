//! Hub agents: permanent `agt_` identities pinned to a node, the aliases that
//! name them, the definitions persistent agents wake with, and the
//! conversation each persistent agent is bound to.
//!
//! An alias binds one agent per generation. Retiring it leaves a tombstone
//! that keeps the old agent id forever, so a recycled name never receives
//! someone else's mail. Only an explicit reclaim naming the old and the new
//! agent binds the name again, and mail to a reclaimed name must name the
//! agent id. An agent that moves to another space keeps its name there, and
//! the tombstones of that name step aside under a new one.

use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::{AgentId, SessionId, SpaceId};
use crate::sessions::{
    SessionDatabase, SessionError, deserialize_json, from_i64, from_i64_usize, to_i64,
};
use crate::spaces::limits::{Limits, LimitsError};
use crate::spaces::{
    self, GENERAL, HUB_ACTOR, ItemKind, SpaceError, Spaces, limit_agent, scoped, split_scoped,
};
use crate::topics::{MAX_PATTERNS, parse_pattern};
use crate::{StateDir, StorageError};

/// Schema 58: identities split from their aliases, definition revisions with
/// the topics, consumer groups and broadcasts a persistent agent subscribes
/// to, so its mail for them is durable, and conversation bindings.
pub(crate) const TABLES: &str = r#"
CREATE TABLE agents (
    agent_id   TEXT PRIMARY KEY,
    node       TEXT NOT NULL,
    origin_hub TEXT NOT NULL,
    persistent INTEGER NOT NULL CHECK (persistent IN (0, 1)),
    generated  INTEGER NOT NULL CHECK (generated IN (0, 1)),
    lifecycle  TEXT NOT NULL CHECK (lifecycle IN ('active', 'paused', 'retired')),
    created_ms INTEGER NOT NULL,
    seen_ms    INTEGER NOT NULL
) STRICT;
CREATE INDEX agents_persistent ON agents(created_ms, agent_id) WHERE persistent = 1;
CREATE TABLE agent_aliases (
    alias             TEXT NOT NULL,
    generation        INTEGER NOT NULL CHECK (generation >= 1),
    agent_id          TEXT NOT NULL REFERENCES agents(agent_id),
    requires_agent_id INTEGER NOT NULL CHECK (requires_agent_id IN (0, 1)),
    bound_ms          INTEGER NOT NULL,
    retired_ms        INTEGER,
    PRIMARY KEY (alias, generation)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX agent_aliases_live ON agent_aliases(alias) WHERE retired_ms IS NULL;
CREATE UNIQUE INDEX agent_aliases_live_agent ON agent_aliases(agent_id) WHERE retired_ms IS NULL;
CREATE INDEX agent_aliases_tombstones ON agent_aliases(agent_id) WHERE retired_ms IS NOT NULL;
CREATE TABLE agent_revisions (
    agent_id           TEXT NOT NULL REFERENCES agents(agent_id),
    revision           INTEGER NOT NULL CHECK (revision >= 1),
    cwd                TEXT NOT NULL,
    model              TEXT,
    profile            TEXT,
    mode               TEXT NOT NULL,
    inbound_policy     TEXT NOT NULL,
    permission_ceiling TEXT NOT NULL,
    enabled            INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    max_concurrent     INTEGER NOT NULL CHECK (max_concurrent >= 1),
    wakes_per_hour     INTEGER NOT NULL CHECK (wakes_per_hour >= 1),
    budget             TEXT,
    created_ms         INTEGER NOT NULL,
    topics             TEXT NOT NULL DEFAULT '[]',
    groups             TEXT NOT NULL DEFAULT '[]',
    broadcasts         INTEGER NOT NULL DEFAULT 0 CHECK (broadcasts IN (0, 1)),
    PRIMARY KEY (agent_id, revision)
) STRICT, WITHOUT ROWID;
CREATE TABLE agent_conversations (
    agent_id   TEXT PRIMARY KEY REFERENCES agents(agent_id),
    session_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK (generation >= 1),
    bound_ms   INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
"#;

/// Schema 88: the session that last held an agent's alias. Mail queued for a
/// generated name waits for that session alone.
pub(crate) const HOLDER_SESSION: &str = "ALTER TABLE agents ADD COLUMN holder_session TEXT;\n";

pub const MAX_ALIAS_BYTES: usize = 64;
/// Persistent agents that are not retired. Retired ones keep their records.
pub const MAX_PERSISTENT_AGENTS: usize = 256;
/// Revisions kept per agent; older ones are dropped as new ones land.
pub const MAX_REVISIONS: u32 = 50;
pub const MAX_CWD_BYTES: usize = 4096;
/// Bound on every short definition field: model, profile, mode, inbound
/// policy, permission ceiling.
pub const MAX_DEFINITION_FIELD_BYTES: usize = 256;
pub const MAX_SUBSCRIBED_TOPICS: usize = MAX_PATTERNS;
pub const MAX_SUBSCRIBED_GROUPS: usize = 16;
pub const MAX_GROUP_NAME_BYTES: usize = 64;
/// Forwards a message may take from its chain's root before the hub refuses
/// the next one, unless the agent's budget sets another.
pub const DEFAULT_MAX_HOPS: u32 = 8;
pub const MAX_HOPS: u32 = 64;

const AGENT_COLUMNS: &str =
    "agent_id, node, origin_hub, persistent, generated, lifecycle, created_ms, seen_ms";
const ALIAS_COLUMNS: &str = "alias, generation, agent_id, requires_agent_id, bound_ms, retired_ms";
const REVISION_COLUMNS: &str = "agent_id, revision, cwd, model, profile, mode, inbound_policy, \
     permission_ceiling, enabled, max_concurrent, wakes_per_hour, budget, created_ms, topics, groups, \
     broadcasts, limits";
const AGENT_ID_FIELD: &str = "agent_id";
const LIFECYCLE_FIELD: &str = "agents.lifecycle";
const TIME_FIELD: &str = "agent time";
const GENERATION_FIELD: &str = "agent generation";
const WAKE_FIELD: &str = "agent_revisions wake limit";
const BUDGET_FIELD: &str = "agent_revisions.budget";
pub(crate) const AGENT_LIMITS_FIELD: &str = "agent_revisions.limits";
const TOPICS_FIELD: &str = "agent_revisions.topics";
const GROUPS_FIELD: &str = "agent_revisions.groups";
const SESSION_FIELD: &str = "agent_conversations.session_id";
const PERSISTENT_FIELD: &str = "persistent agent count";
const EMPTY_ALIAS: &str = "alias is empty";
const SCOPED_ALIAS: &str = "An alias cannot contain a slash.";
const LONG_ALIAS: &str = "alias is too long";
const RELATIVE_CWD: &str = "cwd must be an absolute path on the agent's node";
const LONG_CWD: &str = "cwd is too long";
const LONG_FIELD: &str = "a definition field is too long";
const EMPTY_FIELD: &str = "mode, inbound policy and permission ceiling must be set";
const INVALID_USD: &str = "budget amounts must be finite and not negative";
const INVALID_HOPS: &str = "max hops must be 1 to 64";
const ZERO_CHAIN_TURNS: &str = "chain turns must be at least 1";
const TOO_MANY_TOPICS: &str = "an agent subscribes to at most 16 topic patterns";
const INVALID_TOPIC_PATTERN: &str = "a subscribed topic pattern is invalid";
const TOO_MANY_GROUPS: &str = "an agent joins at most 16 consumer groups";
const INVALID_GROUP_NAME: &str = "a consumer group name is empty or too long";
/// Such a budget would start over at every wake, so it would limit nothing.
pub const LIMITS_WITH_BUDGET: &str = "limits of an agent cannot hold a budget. Set `budget.daily_usd` in its definition, or give its space a budget";

// `paused` stops wakes while mail still queues. `retired` is terminal: the
// agent never wakes or changes again and its alias is a tombstone.
text_enum! {
    Lifecycle as "agent lifecycle" {
        Active = "active",
        Paused = "paused",
        Retired = "retired",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Space(#[from] SpaceError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Limits(#[from] LimitsError),
    #[error("agent {0} is not registered")]
    UnknownAgent(AgentId),
    #[error("agent {0} is already registered")]
    AgentExists(AgentId),
    #[error("agent {0} is retired")]
    AgentRetired(AgentId),
    #[error("agent {0} is not persistent")]
    NotPersistent(AgentId),
    #[error("agent {0} is already persistent")]
    AlreadyPersistent(AgentId),
    #[error("{maximum} persistent agents exist already")]
    TooManyAgents { maximum: usize },
    #[error("alias {0:?} is bound to another agent")]
    AliasTaken(String),
    #[error("alias {0:?} is retired; reclaim it with the id of its last agent")]
    AliasRetired(String),
    #[error("alias {0:?} is live; retire it before reclaiming it")]
    AliasLive(String),
    #[error("alias {0:?} is not bound")]
    UnknownAlias(String),
    #[error("alias {alias:?} was last bound to {actual}, not {expected}")]
    ReclaimMismatch {
        alias: String,
        expected: AgentId,
        actual: AgentId,
    },
    #[error("agent {0} already answers to a live alias")]
    AgentHasAlias(AgentId),
    #[error("invalid alias: {0}")]
    InvalidAlias(&'static str),
    #[error("invalid agent definition: {0}")]
    InvalidDefinition(&'static str),
    #[error("definition revision {current} is current, not {expected}")]
    RevisionConflict { expected: u32, current: u32 },
    #[error("conversation binding generation {current:?} is current, not {expected:?}")]
    StaleGeneration {
        expected: Option<u64>,
        current: Option<ConversationBinding>,
    },
}

impl From<rusqlite::Error> for AgentError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Session(error.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub id: AgentId,
    /// The node id the hub attests for the machine this agent runs on.
    pub node: String,
    pub origin_hub: String,
    /// Persistent agents have a definition and wake on mail; the others are
    /// registrations of a live session's name.
    pub persistent: bool,
    pub generated: bool,
    pub lifecycle: Lifecycle,
    pub created_ms: u64,
    pub seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgent {
    pub id: AgentId,
    pub node: String,
    pub origin_hub: String,
    pub generated: bool,
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AliasBinding {
    pub alias: String,
    pub generation: u32,
    pub agent: AgentId,
    /// Set on a reclaimed alias: mail must name the agent id, never only the
    /// bare alias, since senders may still mean the retired agent.
    pub requires_agent_id: bool,
    pub bound_ms: u64,
    /// When the binding became a tombstone.
    pub retired_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Agent {
        agent: Agent,
        binding: AliasBinding,
    },
    /// The alias, or the named agent's binding of it, is a tombstone.
    Retired {
        agent: AgentId,
    },
    /// A bare alias that was reclaimed: the sender must name the agent id.
    RequiresAgentId,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeLimits {
    pub max_concurrent: NonZeroU32,
    pub per_hour: NonZeroU32,
}

/// What a persistent agent wakes as. Policy fields are the names the agent
/// crate parses; storage only bounds them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentDefinition {
    /// Absolute on the agent's node, which may run another OS than the hub.
    pub cwd: String,
    /// `None` takes the node's default model.
    pub model: Option<String>,
    pub profile: Option<String>,
    pub mode: String,
    pub inbound_policy: String,
    pub permission_ceiling: String,
    pub enabled: bool,
    pub wake: WakeLimits,
    /// `None` spends without a limit of its own.
    pub budget: Option<AgentBudget>,
    /// What the agent may use of what its space allows.
    #[serde(default, skip_serializing_if = "Limits::is_empty")]
    pub limits: Limits,
    #[serde(flatten)]
    pub subscriptions: AgentSubscriptions,
}

/// What an agent may spend, in US dollars at list price, and how far mail
/// may travel from its chain's root to wake it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentBudget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_usd: Option<f64>,
    /// Spend one chain may cause across every agent it wakes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_usd: Option<f64>,
    #[serde(default = "default_max_hops")]
    pub max_hops: u32,
    /// Turns one chain may cause, which also bounds unpriced models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_turns: Option<u32>,
}

impl Default for AgentBudget {
    fn default() -> Self {
        Self {
            daily_usd: None,
            chain_usd: None,
            max_hops: DEFAULT_MAX_HOPS,
            chain_turns: None,
        }
    }
}

impl AgentBudget {
    fn validate(&self) -> Result<(), AgentError> {
        let invalid_usd = |usd: Option<f64>| usd.is_some_and(|usd| !usd.is_finite() || usd < 0.0);
        if invalid_usd(self.daily_usd) || invalid_usd(self.chain_usd) {
            return Err(AgentError::InvalidDefinition(INVALID_USD));
        }
        if !(1..=MAX_HOPS).contains(&self.max_hops) {
            return Err(AgentError::InvalidDefinition(INVALID_HOPS));
        }
        if self.chain_turns == Some(0) {
            return Err(AgentError::InvalidDefinition(ZERO_CHAIN_TURNS));
        }
        Ok(())
    }
}

fn default_max_hops() -> u32 {
    DEFAULT_MAX_HOPS
}

/// The mail a persistent agent receives durably, waking it, besides what
/// is sent to it by name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSubscriptions {
    /// Topic patterns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    /// Consumer groups it takes work from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broadcasts: bool,
}

impl AgentSubscriptions {
    fn validate(&self) -> Result<(), AgentError> {
        if self.topics.len() > MAX_SUBSCRIBED_TOPICS {
            return Err(AgentError::InvalidDefinition(TOO_MANY_TOPICS));
        }
        if self
            .topics
            .iter()
            .any(|pattern| parse_pattern(pattern).is_err())
        {
            return Err(AgentError::InvalidDefinition(INVALID_TOPIC_PATTERN));
        }
        if self.groups.len() > MAX_SUBSCRIBED_GROUPS {
            return Err(AgentError::InvalidDefinition(TOO_MANY_GROUPS));
        }
        if self
            .groups
            .iter()
            .any(|group| group.is_empty() || group.len() > MAX_GROUP_NAME_BYTES)
        {
            return Err(AgentError::InvalidDefinition(INVALID_GROUP_NAME));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Revision {
    pub agent: AgentId,
    pub revision: u32,
    pub definition: AgentDefinition,
    pub created_ms: u64,
}

/// The conversation a persistent agent wakes into. Every bind raises the
/// generation, which fences any instance opened under an older one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationBinding {
    pub agent: AgentId,
    pub session: SessionId,
    pub generation: u64,
    pub bound_ms: u64,
}

/// Synchronous operations; callers must keep database work off async executors.
pub struct AgentRegistry {
    database: SessionDatabase,
}

impl AgentRegistry {
    pub fn open(state: &StateDir) -> Result<Self, AgentError> {
        Ok(Self {
            database: SessionDatabase::open_state(state)?,
        })
    }

    /// Registers a non-persistent agent with no alias.
    pub fn register(&mut self, agent: &NewAgent) -> Result<(), AgentError> {
        let transaction = self.immediate()?;
        register_on(&transaction, agent)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn agent(&self, id: &AgentId) -> Result<Option<Agent>, AgentError> {
        agent_on(self.database.connection(), id)
    }

    /// Persistent agents that are not retired, oldest first.
    pub fn persistent_agents(&self) -> Result<Vec<Agent>, AgentError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {AGENT_COLUMNS} FROM agents
             WHERE persistent = 1 AND lifecycle <> 'retired' ORDER BY created_ms, agent_id"
        ))?;
        let mut rows = statement.query([])?;
        let mut agents = Vec::new();
        while let Some(row) = rows.next()? {
            agents.push(agent_row(row)?);
        }
        Ok(agents)
    }

    /// Retiring is terminal and turns the agent's live alias into a tombstone.
    pub fn set_lifecycle(
        &mut self,
        id: &AgentId,
        lifecycle: Lifecycle,
        now_ms: u64,
    ) -> Result<(), AgentError> {
        let transaction = self.immediate()?;
        live_agent(&transaction, id)?;
        transaction.execute(
            "UPDATE agents SET lifecycle = ?2 WHERE agent_id = ?1",
            params![id.to_string(), lifecycle.as_str()],
        )?;
        if lifecycle == Lifecycle::Retired {
            transaction.execute(
                "UPDATE agent_aliases SET retired_ms = ?2 WHERE agent_id = ?1 AND retired_ms IS NULL",
                params![id.to_string(), to_i64(now_ms, TIME_FIELD)?],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn spaces(&self) -> Spaces<'_> {
        self.database.spaces()
    }

    pub fn home(&self, id: &AgentId) -> Result<SpaceId, AgentError> {
        Ok(spaces::home(
            self.database.connection(),
            ItemKind::Agent,
            &id.to_string(),
        )?)
    }

    /// Registers a persistent agent of `space` with `definition` as revision 1,
    /// all or nothing, under `alias` unless it takes one later, as by
    /// reclaiming.
    pub fn create(
        &mut self,
        space: SpaceId,
        agent: &NewAgent,
        alias: Option<&str>,
        definition: &AgentDefinition,
        now_ms: u64,
    ) -> Result<Revision, AgentError> {
        validate(definition)?;
        let transaction = self.immediate()?;
        register_on(&transaction, agent)?;
        if let Some(alias) = alias {
            validate_alias(alias)?;
            bind_on(&transaction, &scoped(space, alias), &agent.id, now_ms)?;
        }
        let revision = promote_on(&transaction, &agent.id, space, definition, now_ms)?;
        transaction.commit()?;
        Ok(revision)
    }

    /// Makes a registered agent persistent with `definition` as revision 1.
    pub fn promote(
        &mut self,
        id: &AgentId,
        definition: &AgentDefinition,
        now_ms: u64,
    ) -> Result<Revision, AgentError> {
        validate(definition)?;
        let transaction = self.immediate()?;
        live_agent(&transaction, id)?;
        let alias: Option<String> = transaction
            .query_row(
                "SELECT alias FROM agent_aliases WHERE agent_id = ?1 AND retired_ms IS NULL",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let space = alias.as_deref().map_or(GENERAL, |key| split_scoped(key).0);
        let revision = promote_on(&transaction, id, space, definition, now_ms)?;
        transaction.commit()?;
        Ok(revision)
    }

    /// Stores `definition` as the revision after `expected`, refusing with
    /// [`AgentError::RevisionConflict`] when another write landed first. Its
    /// limits hold at once in a conversation that runs on this machine.
    pub fn update(
        &mut self,
        id: &AgentId,
        expected: u32,
        definition: &AgentDefinition,
        now_ms: u64,
    ) -> Result<Revision, AgentError> {
        validate(definition)?;
        let transaction = self.immediate()?;
        if !live_agent(&transaction, id)?.persistent {
            return Err(AgentError::NotPersistent(*id));
        }
        let current = current_revision(&transaction, id)?.unwrap_or_default();
        if current != expected {
            return Err(AgentError::RevisionConflict { expected, current });
        }
        let revision = insert_revision(&transaction, id, current + 1, definition, now_ms)?;
        let home = spaces::home(&transaction, ItemKind::Agent, &id.to_string())?;
        limit_agent(&transaction, id, &definition.limits, home, HUB_ACTOR)?;
        transaction.commit()?;
        Ok(revision)
    }

    pub fn current(&self, id: &AgentId) -> Result<Option<Revision>, AgentError> {
        Ok(self.history(id, 1)?.pop())
    }

    /// Up to `limit` of the kept revisions, newest first.
    pub fn history(&self, id: &AgentId, limit: usize) -> Result<Vec<Revision>, AgentError> {
        Ok(revisions(self.database.connection(), id, limit)?)
    }

    /// Binds a never-used alias. A live or retired alias refuses.
    pub fn bind_alias(
        &mut self,
        alias: &str,
        agent: &AgentId,
        now_ms: u64,
    ) -> Result<AliasBinding, AgentError> {
        let transaction = self.immediate()?;
        validate_alias(alias)?;
        live_agent(&transaction, agent)?;
        let home = spaces::home(&transaction, ItemKind::Agent, &agent.to_string())?;
        let binding = bind_on(&transaction, &scoped(home, alias), agent, now_ms)?;
        transaction.commit()?;
        Ok(binding)
    }

    /// Turns `alias`'s live binding into a permanent tombstone.
    pub fn retire_alias(&mut self, alias: &str, now_ms: u64) -> Result<AliasBinding, AgentError> {
        let transaction = self.immediate()?;
        let binding = match latest_binding(&transaction, alias)? {
            Some(binding) if binding.retired_ms.is_none() => binding,
            Some(_) => return Err(AgentError::AliasRetired(alias.to_owned())),
            None => return Err(AgentError::UnknownAlias(alias.to_owned())),
        };
        transaction.execute(
            "UPDATE agent_aliases SET retired_ms = ?3 WHERE alias = ?1 AND generation = ?2",
            params![alias, binding.generation, to_i64(now_ms, TIME_FIELD)?],
        )?;
        transaction.commit()?;
        Ok(AliasBinding {
            retired_ms: Some(now_ms),
            ..binding
        })
    }

    /// Binds a retired alias to `new`, as the owner's explicit choice. The
    /// tombstone must name `old`. The new generation takes mail only when
    /// the sender names `new`'s id.
    pub fn reclaim_alias(
        &mut self,
        alias: &str,
        old: &AgentId,
        new: &AgentId,
        now_ms: u64,
    ) -> Result<AliasBinding, AgentError> {
        let transaction = self.immediate()?;
        validate_alias(alias)?;
        let home = spaces::home(&transaction, ItemKind::Agent, &new.to_string())?;
        let alias = scoped(home, alias);
        let alias = alias.as_str();
        let tombstone = match latest_binding(&transaction, alias)? {
            Some(binding) if binding.retired_ms.is_none() => {
                return Err(AgentError::AliasLive(alias.to_owned()));
            }
            Some(binding) => binding,
            None => return Err(AgentError::UnknownAlias(alias.to_owned())),
        };
        if tombstone.agent != *old || old == new {
            return Err(AgentError::ReclaimMismatch {
                alias: alias.to_owned(),
                expected: *old,
                actual: tombstone.agent,
            });
        }
        live_agent(&transaction, new)?;
        let binding = AliasBinding {
            alias: alias.to_owned(),
            generation: tombstone.generation + 1,
            agent: *new,
            requires_agent_id: true,
            bound_ms: now_ms,
            retired_ms: None,
        };
        insert_binding(&transaction, &binding)?;
        transaction.commit()?;
        Ok(binding)
    }

    /// What mail to `alias` reaches, optionally naming the agent id the
    /// sender means.
    pub fn resolve(&self, alias: &str, agent: Option<&AgentId>) -> Result<Resolution, AgentError> {
        let connection = self.database.connection();
        let binding = match agent {
            Some(agent) => connection
                .query_row(
                    &format!(
                        "SELECT {ALIAS_COLUMNS} FROM agent_aliases
                         WHERE alias = ?1 AND agent_id = ?2 ORDER BY generation DESC LIMIT 1"
                    ),
                    params![alias, agent.to_string()],
                    |row| Ok(alias_row(row)),
                )
                .optional()?
                .transpose()?,
            None => latest_binding(connection, alias)?,
        };
        let Some(binding) = binding else {
            return Ok(Resolution::Unknown);
        };
        if binding.retired_ms.is_some() {
            return Ok(Resolution::Retired {
                agent: binding.agent,
            });
        }
        if binding.requires_agent_id && agent.is_none() {
            return Ok(Resolution::RequiresAgentId);
        }
        let agent =
            agent_on(connection, &binding.agent)?.ok_or(AgentError::UnknownAgent(binding.agent))?;
        Ok(Resolution::Agent { agent, binding })
    }

    /// `agent`'s live alias.
    pub fn alias_of(&self, agent: &AgentId) -> Result<Option<AliasBinding>, AgentError> {
        self.database
            .connection()
            .query_row(
                &format!(
                    "SELECT {ALIAS_COLUMNS} FROM agent_aliases
                     WHERE agent_id = ?1 AND retired_ms IS NULL"
                ),
                [agent.to_string()],
                |row| Ok(alias_row(row)),
            )
            .optional()?
            .transpose()
            .map_err(AgentError::from)
    }

    /// Binds `agent` to `session` when the current generation is `expected`
    /// (`None`: never bound), answering the binding with the next generation.
    /// Rebinding the same session still raises it, fencing the instance that
    /// held the older one.
    pub fn bind_conversation(
        &mut self,
        agent: &AgentId,
        session: &SessionId,
        expected: Option<u64>,
        now_ms: u64,
    ) -> Result<ConversationBinding, AgentError> {
        let transaction = self.immediate()?;
        if !live_agent(&transaction, agent)?.persistent {
            return Err(AgentError::NotPersistent(*agent));
        }
        let current = conversation_on(&transaction, agent)?;
        if current.as_ref().map(|binding| binding.generation) != expected {
            return Err(AgentError::StaleGeneration { expected, current });
        }
        let binding = ConversationBinding {
            agent: *agent,
            session: *session,
            generation: expected.map_or(1, |generation| generation + 1),
            bound_ms: now_ms,
        };
        transaction.execute(
            "INSERT INTO agent_conversations (agent_id, session_id, generation, bound_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (agent_id) DO UPDATE SET session_id = excluded.session_id,
                 generation = excluded.generation, bound_ms = excluded.bound_ms",
            params![
                agent.to_string(),
                session.to_string(),
                to_i64(binding.generation, GENERATION_FIELD)?,
                to_i64(now_ms, TIME_FIELD)?,
            ],
        )?;
        transaction.commit()?;
        Ok(binding)
    }

    pub fn conversation(&self, agent: &AgentId) -> Result<Option<ConversationBinding>, AgentError> {
        conversation_on(self.database.connection(), agent)
    }

    fn immediate(&mut self) -> Result<Transaction<'_>, AgentError> {
        Ok(self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

pub(crate) fn register_on(connection: &Connection, agent: &NewAgent) -> Result<(), AgentError> {
    let inserted = connection.execute(
        "INSERT INTO agents
         (agent_id, node, origin_hub, persistent, generated, lifecycle, created_ms, seen_ms)
         VALUES (?1, ?2, ?3, 0, ?4, 'active', ?5, ?5) ON CONFLICT (agent_id) DO NOTHING",
        params![
            agent.id.to_string(),
            agent.node,
            agent.origin_hub,
            agent.generated,
            to_i64(agent.created_ms, TIME_FIELD)?,
        ],
    )?;
    if inserted == 0 {
        return Err(AgentError::AgentExists(agent.id));
    }
    Ok(())
}

/// Binds an alias no generation ever used to `agent`.
pub(crate) fn bind_on(
    connection: &Connection,
    alias: &str,
    agent: &AgentId,
    now_ms: u64,
) -> Result<AliasBinding, AgentError> {
    validate_alias(split_scoped(alias).1)?;
    match latest_binding(connection, alias)? {
        Some(binding) if binding.retired_ms.is_none() => {
            return Err(AgentError::AliasTaken(alias.to_owned()));
        }
        Some(_) => return Err(AgentError::AliasRetired(alias.to_owned())),
        None => {}
    }
    let binding = AliasBinding {
        alias: alias.to_owned(),
        generation: 1,
        agent: *agent,
        requires_agent_id: false,
        bound_ms: now_ms,
        retired_ms: None,
    };
    insert_binding(connection, &binding)?;
    Ok(binding)
}

/// The newest generation of `alias`, live or a tombstone.
pub(crate) fn latest_binding(
    connection: &Connection,
    alias: &str,
) -> Result<Option<AliasBinding>, AgentError> {
    connection
        .query_row(
            &format!(
                "SELECT {ALIAS_COLUMNS} FROM agent_aliases
                 WHERE alias = ?1 ORDER BY generation DESC LIMIT 1"
            ),
            [alias],
            |row| Ok(alias_row(row)),
        )
        .optional()?
        .transpose()
        .map_err(AgentError::from)
}

pub(crate) fn agent_id(row: &Row<'_>, column: usize) -> Result<AgentId, SessionError> {
    let value: String = row.get(column)?;
    value
        .parse()
        .map_err(|error| SessionError::CorruptDatabaseValue {
            field: AGENT_ID_FIELD,
            reason: format!("{error}"),
        })
}

fn validate_alias(alias: &str) -> Result<(), AgentError> {
    if alias.contains('/') {
        return Err(AgentError::InvalidAlias(SCOPED_ALIAS));
    }
    if alias.is_empty() {
        return Err(AgentError::InvalidAlias(EMPTY_ALIAS));
    }
    if alias.len() > MAX_ALIAS_BYTES {
        return Err(AgentError::InvalidAlias(LONG_ALIAS));
    }
    Ok(())
}

fn insert_binding(connection: &Connection, binding: &AliasBinding) -> Result<(), AgentError> {
    let has_alias = connection
        .query_row(
            "SELECT 1 FROM agent_aliases WHERE agent_id = ?1 AND retired_ms IS NULL",
            [binding.agent.to_string()],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if has_alias {
        return Err(AgentError::AgentHasAlias(binding.agent));
    }
    connection.execute(
        "INSERT INTO agent_aliases
         (alias, generation, agent_id, requires_agent_id, bound_ms, retired_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
        params![
            binding.alias,
            binding.generation,
            binding.agent.to_string(),
            binding.requires_agent_id,
            to_i64(binding.bound_ms, TIME_FIELD)?,
        ],
    )?;
    Ok(())
}

fn agent_on(connection: &Connection, id: &AgentId) -> Result<Option<Agent>, AgentError> {
    connection
        .query_row(
            &format!("SELECT {AGENT_COLUMNS} FROM agents WHERE agent_id = ?1"),
            [id.to_string()],
            |row| Ok(agent_row(row)),
        )
        .optional()?
        .transpose()
        .map_err(AgentError::from)
}

/// `id`'s record, refusing an unknown or retired agent.
fn live_agent(connection: &Connection, id: &AgentId) -> Result<Agent, AgentError> {
    match agent_on(connection, id)? {
        None => Err(AgentError::UnknownAgent(*id)),
        Some(agent) if agent.lifecycle == Lifecycle::Retired => Err(AgentError::AgentRetired(*id)),
        Some(agent) => Ok(agent),
    }
}

fn promote_on(
    connection: &Connection,
    id: &AgentId,
    space: SpaceId,
    definition: &AgentDefinition,
    now_ms: u64,
) -> Result<Revision, AgentError> {
    if current_revision(connection, id)?.is_some() {
        return Err(AgentError::AlreadyPersistent(*id));
    }
    let persistent = connection.query_row(
        "SELECT count(*) FROM agents WHERE persistent = 1 AND lifecycle <> 'retired'",
        [],
        |row| row.get(0),
    )?;
    if from_i64_usize(persistent, PERSISTENT_FIELD)? >= MAX_PERSISTENT_AGENTS {
        return Err(AgentError::TooManyAgents {
            maximum: MAX_PERSISTENT_AGENTS,
        });
    }
    connection.execute(
        "UPDATE agents SET persistent = 1 WHERE agent_id = ?1",
        [id.to_string()],
    )?;
    spaces::place(connection, ItemKind::Agent, &id.to_string(), space, "agent")?;
    insert_revision(connection, id, 1, definition, now_ms)
}

/// Up to `limit` of the kept revisions of agent `id`, newest first.
pub(crate) fn revisions(
    connection: &Connection,
    id: &AgentId,
    limit: usize,
) -> Result<Vec<Revision>, SessionError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {REVISION_COLUMNS} FROM agent_revisions
         WHERE agent_id = ?1 ORDER BY revision DESC LIMIT ?2"
    ))?;
    let limit = u32::try_from(limit).map_or(MAX_REVISIONS, |limit| limit.min(MAX_REVISIONS));
    let mut rows = statement.query(params![id.to_string(), limit])?;
    let mut revisions = Vec::new();
    while let Some(row) = rows.next()? {
        revisions.push(revision_row(row)?);
    }
    Ok(revisions)
}

fn current_revision(connection: &Connection, id: &AgentId) -> Result<Option<u32>, AgentError> {
    Ok(connection.query_row(
        "SELECT max(revision) FROM agent_revisions WHERE agent_id = ?1",
        [id.to_string()],
        |row| row.get(0),
    )?)
}

fn insert_revision(
    connection: &Connection,
    id: &AgentId,
    revision: u32,
    definition: &AgentDefinition,
    now_ms: u64,
) -> Result<Revision, AgentError> {
    let limits = (!definition.limits.is_empty()).then_some(&definition.limits);
    connection.execute(
        &format!(
            "INSERT INTO agent_revisions ({REVISION_COLUMNS})
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)"
        ),
        params![
            id.to_string(),
            revision,
            definition.cwd,
            definition.model,
            definition.profile,
            definition.mode,
            definition.inbound_policy,
            definition.permission_ceiling,
            definition.enabled,
            definition.wake.max_concurrent.get(),
            definition.wake.per_hour.get(),
            definition.budget.as_ref().map(json_text).transpose()?,
            to_i64(now_ms, TIME_FIELD)?,
            json_text(&definition.subscriptions.topics)?,
            json_text(&definition.subscriptions.groups)?,
            definition.subscriptions.broadcasts,
            limits.map(json_text).transpose()?,
        ],
    )?;
    if let Some(dropped) = revision.checked_sub(MAX_REVISIONS) {
        connection.execute(
            "DELETE FROM agent_revisions WHERE agent_id = ?1 AND revision <= ?2",
            params![id.to_string(), dropped],
        )?;
    }
    Ok(Revision {
        agent: *id,
        revision,
        definition: definition.clone(),
        created_ms: now_ms,
    })
}

fn conversation_on(
    connection: &Connection,
    agent: &AgentId,
) -> Result<Option<ConversationBinding>, AgentError> {
    connection
        .query_row(
            "SELECT agent_id, session_id, generation, bound_ms FROM agent_conversations
             WHERE agent_id = ?1",
            [agent.to_string()],
            |row| Ok(conversation_row(row)),
        )
        .optional()?
        .transpose()
        .map_err(AgentError::from)
}

fn validate(definition: &AgentDefinition) -> Result<(), AgentError> {
    if !is_absolute(&definition.cwd) {
        return Err(AgentError::InvalidDefinition(RELATIVE_CWD));
    }
    if definition.cwd.len() > MAX_CWD_BYTES {
        return Err(AgentError::InvalidDefinition(LONG_CWD));
    }
    let required = [
        definition.mode.as_str(),
        &definition.inbound_policy,
        &definition.permission_ceiling,
    ];
    if required.iter().any(|field| field.is_empty()) {
        return Err(AgentError::InvalidDefinition(EMPTY_FIELD));
    }
    let optional = [&definition.model, &definition.profile];
    if required
        .into_iter()
        .chain(optional.into_iter().flatten().map(String::as_str))
        .any(|field| field.len() > MAX_DEFINITION_FIELD_BYTES)
    {
        return Err(AgentError::InvalidDefinition(LONG_FIELD));
    }
    if let Some(budget) = &definition.budget {
        budget.validate()?;
    }
    if definition.limits.budget.is_some() {
        return Err(AgentError::InvalidDefinition(LIMITS_WITH_BUDGET));
    }
    definition.limits.validate()?;
    definition.subscriptions.validate()
}

fn json_text(value: &impl Serialize) -> Result<String, AgentError> {
    serde_json::to_string(value)
        .map_err(|error| AgentError::Session(StorageError::from(error).into()))
}

/// Absolute on a Unix or a Windows node: the hub cannot ask its own OS.
fn is_absolute(path: &str) -> bool {
    match path.as_bytes() {
        [b'/', ..] | [b'\\', b'\\', ..] => true,
        [drive, b':', b'\\' | b'/', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

fn agent_row(row: &Row<'_>) -> Result<Agent, SessionError> {
    Ok(Agent {
        id: agent_id(row, 0)?,
        node: row.get(1)?,
        origin_hub: row.get(2)?,
        persistent: row.get(3)?,
        generated: row.get(4)?,
        lifecycle: parse_column(row, 5, LIFECYCLE_FIELD)?,
        created_ms: from_i64(row.get(6)?, TIME_FIELD)?,
        seen_ms: from_i64(row.get(7)?, TIME_FIELD)?,
    })
}

fn alias_row(row: &Row<'_>) -> Result<AliasBinding, SessionError> {
    Ok(AliasBinding {
        alias: row.get(0)?,
        generation: row.get(1)?,
        agent: agent_id(row, 2)?,
        requires_agent_id: row.get(3)?,
        bound_ms: from_i64(row.get(4)?, TIME_FIELD)?,
        retired_ms: row
            .get::<_, Option<i64>>(5)?
            .map(|ms| from_i64(ms, TIME_FIELD))
            .transpose()?,
    })
}

pub(crate) fn conversation_row(row: &Row<'_>) -> Result<ConversationBinding, SessionError> {
    let session: String = row.get(1)?;
    Ok(ConversationBinding {
        agent: agent_id(row, 0)?,
        session: session
            .parse()
            .map_err(|error| SessionError::CorruptDatabaseValue {
                field: SESSION_FIELD,
                reason: format!("{error}"),
            })?,
        generation: from_i64(row.get(2)?, GENERATION_FIELD)?,
        bound_ms: from_i64(row.get(3)?, TIME_FIELD)?,
    })
}

fn revision_row(row: &Row<'_>) -> Result<Revision, SessionError> {
    let wake = |index| -> Result<NonZeroU32, SessionError> {
        NonZeroU32::new(row.get(index)?).ok_or_else(|| SessionError::CorruptDatabaseValue {
            field: WAKE_FIELD,
            reason: "zero".into(),
        })
    };
    let budget = row
        .get::<_, Option<String>>(11)?
        .map(|budget| deserialize_json(&budget, BUDGET_FIELD))
        .transpose()?;
    let limits = row
        .get::<_, Option<String>>(16)?
        .map(|limits| deserialize_json(&limits, AGENT_LIMITS_FIELD))
        .transpose()?
        .unwrap_or_default();
    Ok(Revision {
        agent: agent_id(row, 0)?,
        revision: row.get(1)?,
        definition: AgentDefinition {
            cwd: row.get(2)?,
            model: row.get(3)?,
            profile: row.get(4)?,
            mode: row.get(5)?,
            inbound_policy: row.get(6)?,
            permission_ceiling: row.get(7)?,
            enabled: row.get(8)?,
            wake: WakeLimits {
                max_concurrent: wake(9)?,
                per_hour: wake(10)?,
            },
            budget,
            limits,
            subscriptions: AgentSubscriptions {
                topics: deserialize_json(&row.get::<_, String>(13)?, TOPICS_FIELD)?,
                groups: deserialize_json(&row.get::<_, String>(14)?, GROUPS_FIELD)?,
                broadcasts: row.get(15)?,
            },
        },
        created_ms: from_i64(row.get(12)?, TIME_FIELD)?,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroU32;
    use std::sync::{Arc, Barrier};
    use std::thread;

    use rusqlite::params;
    use serde_json::Value;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        AgentBudget, AgentDefinition, AgentError, AgentRegistry, AgentSubscriptions,
        DEFAULT_MAX_HOPS, EMPTY_FIELD, INVALID_GROUP_NAME, INVALID_HOPS, INVALID_TOPIC_PATTERN,
        INVALID_USD, LIMITS_WITH_BUDGET, LONG_ALIAS, Lifecycle, MAX_ALIAS_BYTES,
        MAX_PERSISTENT_AGENTS, MAX_REVISIONS, NewAgent, RELATIVE_CWD, Resolution, WakeLimits,
    };
    use crate::StateDir;
    use crate::id::{AgentId, PeerName, SessionId, SpaceId, canonical_slug};
    use crate::mail_journal::{MailJournal, WokenAgent};
    use crate::sessions::Session;
    use crate::spaces::limits::{Budget, BudgetPeriod, Limits};
    use crate::spaces::{self, Access, GENERAL, ItemKind, SpaceError, scoped};

    const ALIAS: &str = "ci-watcher";
    const OTHER_ALIAS: &str = "release-watcher";
    const NODE: &str = "laptop";
    const HUB: &str = "hub";
    const USER: &str = "user";
    const CWD: &str = "/home/user/project";
    const WINDOWS_CWD: &str = r"C:\Users\user\project";
    const MODE: &str = "build";
    const POLICY: &str = "ask";
    const CEILING: &str = "default";
    const OTHER_MODEL: &str = "anthropic/claude-sonnet";
    const NOW: u64 = 1_800_000_000_000;
    const BINDERS: usize = 4;
    const DAILY_USD: f64 = 5.0;
    const EFFORT: &str = "high";
    const OTHER_EFFORT: &str = "low";
    const TOPIC_PATTERN: &str = "ci.*";
    const INVALID_PATTERN: &str = "CI";
    const GROUP: &str = "reviewers";
    const LEGACY_BUDGET: &str = r#"{"daily_usd":5}"#;

    enum History {
        NeverBound,
        Live,
        Retired,
        Reclaimed,
    }

    enum Expected {
        Agent(Who),
        Retired(Who),
        RequiresAgentId,
        Unknown,
    }

    enum Who {
        Old,
        New,
    }

    fn fixture() -> (TempDir, StateDir, AgentRegistry) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let registry = AgentRegistry::open(&state).unwrap();
        (temp, state, registry)
    }

    /// The space `agent` belongs to, and its name.
    fn placed(registry: &AgentRegistry, agent: &AgentId) -> (SpaceId, String) {
        let binding = registry.alias_of(agent).unwrap().unwrap();
        (registry.home(agent).unwrap(), binding.alias)
    }

    fn newest_batch(registry: &AgentRegistry) -> u64 {
        registry.spaces().history(None, None, 1).unwrap()[0].batch
    }

    fn private_space(registry: &AgentRegistry) -> SpaceId {
        space(registry, ALIAS)
    }

    /// Creates the space `name` in General.
    fn space(registry: &AgentRegistry, name: &str) -> SpaceId {
        let spaces = registry.spaces();
        let space = spaces.made(name);
        spaces.changed(space, |space| space.parent = Some(GENERAL));
        space
    }

    /// A session saved in General.
    fn saved_session(registry: &mut AgentRegistry) -> SessionId {
        let mut session = Session::<Value, Value, Value>::new("test/model", CWD);
        session.set_space(Some(GENERAL));
        registry.database.save(&session, None).unwrap();
        session.id
    }

    /// Records that `session` held the alias of `agent`.
    fn hold(registry: &AgentRegistry, agent: &AgentId, session: SessionId) {
        registry
            .database
            .connection()
            .execute(
                "UPDATE agents SET holder_session = ?2 WHERE agent_id = ?1",
                params![agent.to_string(), session.to_string()],
            )
            .unwrap();
    }

    #[test]
    fn move_preserves_pins_and_rolls_back_clashes() {
        let (_temp, _, mut registry) = fixture();
        let space = private_space(&registry);
        let session = saved_session(&mut registry);
        let agent = persistent(&mut registry, ALIAS);
        let binding = registry
            .bind_conversation(&agent, &session, None, NOW)
            .unwrap();
        let pin = new_agent(HUB);
        registry.register(&pin).unwrap();
        registry.bind_alias(OTHER_ALIAS, &pin.id, NOW).unwrap();
        hold(&registry, &pin.id, session);
        registry
            .database
            .spaces()
            .move_sessions(&[session], space, HUB)
            .unwrap();
        assert_eq!(registry.home(&agent).unwrap(), space);
        assert_eq!(registry.conversation(&agent).unwrap(), Some(binding));
        assert_eq!(
            registry.alias_of(&pin.id).unwrap().unwrap().alias,
            scoped(space, OTHER_ALIAS)
        );
        persistent(&mut registry, ALIAS);
        assert!(matches!(
            registry
                .database
                .spaces()
                .move_sessions(&[session], GENERAL, USER),
            Err(SpaceError::AliasConflict { .. })
        ));
        assert_eq!(
            registry.database.spaces().session_space(session).unwrap(),
            Some(space)
        );
        assert_eq!(placed(&registry, &agent), (space, scoped(space, ALIAS)));

        registry
            .spaces()
            .move_sessions(&[session], GENERAL, HUB)
            .unwrap();
        assert_eq!(placed(&registry, &agent), (GENERAL, format!("{ALIAS}-2")));
    }

    #[test_case(NODE, NODE, false, true; "of_its_own_session")]
    #[test_case(NODE, NODE, true, true; "of_its_own_session_that_is_a_copy_of_one_of_the_hub")]
    #[test_case(NODE, HUB, false, false; "of_a_session_elsewhere")]
    #[test_case(HUB, HUB, false, true; "of_a_session_the_hub_has_yet_to_save")]
    #[test_case(HUB, HUB, true, false; "of_a_session_the_hub_saved")]
    fn a_machine_moves_only_the_name(holder: &str, node: &str, saved: bool, moves: bool) {
        let (_temp, _, mut registry) = fixture();
        let space = private_space(&registry);
        let session = match saved {
            true => saved_session(&mut registry),
            false => SessionId::generate(),
        };
        let pin = new_agent(holder);
        registry.register(&pin).unwrap();
        registry.bind_alias(ALIAS, &pin.id, NOW).unwrap();
        hold(&registry, &pin.id, session);

        registry
            .spaces()
            .follow_session(node, session, space)
            .unwrap();

        let holder = if moves { space } else { GENERAL };
        let alias = registry.alias_of(&pin.id).unwrap().unwrap().alias;
        assert_eq!(alias, scoped(holder, ALIAS));
    }

    #[test]
    fn a_saved_session_moves_without_the_names_its_copy_has_on_another_machine() {
        let (_temp, _, mut registry) = fixture();
        let space = private_space(&registry);
        let session = saved_session(&mut registry);
        let agent = new_agent(NODE);
        registry
            .create(GENERAL, &agent, Some(ALIAS), &definition(), NOW)
            .unwrap();
        registry
            .bind_conversation(&agent.id, &session, None, NOW)
            .unwrap();
        let pin = new_agent(NODE);
        registry.register(&pin).unwrap();
        registry.bind_alias(OTHER_ALIAS, &pin.id, NOW).unwrap();
        hold(&registry, &pin.id, session);

        registry
            .spaces()
            .move_sessions(&[session], space, HUB)
            .unwrap();

        assert_eq!(placed(&registry, &agent.id), (GENERAL, ALIAS.to_owned()));
        assert_eq!(
            placed(&registry, &pin.id),
            (GENERAL, OTHER_ALIAS.to_owned())
        );
    }

    #[test]
    fn a_generated_alias_steps_aside_without_losing_its_pin() {
        let (_temp, _, mut registry) = fixture();
        let private = private_space(&registry);
        let existing = NewAgent {
            generated: true,
            ..new_agent(HUB)
        };
        registry.register(&existing).unwrap();
        let binding = registry.bind_alias(ALIAS, &existing.id, NOW).unwrap();
        let incoming = new_agent(HUB);
        registry
            .create(private, &incoming, Some(ALIAS), &definition(), NOW)
            .unwrap();
        registry
            .spaces()
            .set_home(ItemKind::Agent, &incoming.id.to_string(), GENERAL, HUB)
            .unwrap();
        let moved = registry.alias_of(&existing.id).unwrap().unwrap();
        assert_eq!(moved.alias, format!("{ALIAS}-2"));
        assert_eq!(moved.generation, binding.generation);
        assert_eq!(
            registry.alias_of(&incoming.id).unwrap().unwrap().alias,
            ALIAS
        );
    }

    #[test_case(true, None; "with_its_session")]
    #[test_case(false, None; "alone")]
    #[test_case(true, Some(Access::Use); "with_its_session_while_shared")]
    #[test_case(false, Some(Access::Use); "alone_while_shared")]
    fn an_undone_move_returns_an_agent_with_its_alias(bound: bool, shared: Option<Access>) {
        let (_temp, _, mut registry) = fixture();
        let space = private_space(&registry);
        let session = saved_session(&mut registry);
        let agent = persistent(&mut registry, ALIAS);
        let key = agent.to_string();
        registry
            .spaces()
            .share(ItemKind::Agent, &key, space, shared, HUB)
            .unwrap();
        if bound {
            registry
                .bind_conversation(&agent, &session, None, NOW)
                .unwrap();
            registry
                .spaces()
                .move_sessions(&[session], space, HUB)
                .unwrap();
        } else {
            registry
                .spaces()
                .set_home(ItemKind::Agent, &key, space, HUB)
                .unwrap();
        }
        assert_eq!(registry.home(&agent).unwrap(), space);
        let returning = [(session, GENERAL)].into();
        registry
            .spaces()
            .undo(newest_batch(&registry), &returning, HUB)
            .unwrap();
        let tree = registry.spaces().tree().unwrap();
        assert_eq!(tree.home(ItemKind::Agent, &key), GENERAL);
        assert_eq!(tree.access(space, ItemKind::Agent, &key), shared);
        assert_eq!(registry.alias_of(&agent).unwrap().unwrap().alias, ALIAS);
    }

    #[test]
    fn an_undone_move_leaves_an_agent_with_the_conversation_that_stays() {
        let (_temp, _, mut registry) = fixture();
        let space = private_space(&registry);
        let session = saved_session(&mut registry);
        let agent = persistent(&mut registry, ALIAS);
        registry
            .bind_conversation(&agent, &session, None, NOW)
            .unwrap();
        registry
            .spaces()
            .move_sessions(&[session], space, HUB)
            .unwrap();

        registry
            .spaces()
            .undo(newest_batch(&registry), &BTreeMap::new(), HUB)
            .unwrap();

        assert_eq!(
            registry.spaces().session_space(session).unwrap(),
            Some(space)
        );
        assert_eq!(registry.home(&agent).unwrap(), space);
    }

    #[test_case(false; "one_it_got_since")]
    #[test_case(true; "one_it_followed")]
    fn the_move_of_an_agent_alone_has_no_undo_against_its_conversation(followed: bool) {
        let (_temp, _, mut registry) = fixture();
        let space = private_space(&registry);
        let (agent, session) = if followed {
            let (agent, session) = with_conversation(&mut registry, GENERAL, NODE, ALIAS);
            let reported = [(session, space)].into();
            registry.spaces().follow_sessions(NODE, &reported).unwrap();
            (agent, session)
        } else {
            let (agent, session) = (persistent(&mut registry, ALIAS), SessionId::generate());
            registry.spaces().move_agent(agent, space, USER).unwrap();
            registry
                .bind_conversation(&agent, &session, None, NOW)
                .unwrap();
            (agent, session)
        };
        hold(&registry, &agent, session);

        let undone = registry
            .spaces()
            .undo(newest_batch(&registry), &BTreeMap::new(), USER);

        assert!(matches!(undone, Err(SpaceError::Changed)), "{undone:?}");
        assert_eq!(registry.home(&agent).unwrap(), space);
    }

    #[test]
    fn the_move_of_a_retired_agent_has_no_undo() {
        let (_temp, _, mut registry) = fixture();
        let space = private_space(&registry);
        let agent = persistent(&mut registry, ALIAS);
        registry
            .spaces()
            .set_home(ItemKind::Agent, &agent.to_string(), space, HUB)
            .unwrap();
        registry
            .set_lifecycle(&agent, Lifecycle::Retired, NOW)
            .unwrap();
        assert!(matches!(
            registry
                .spaces()
                .undo(newest_batch(&registry), &BTreeMap::new(), HUB),
            Err(SpaceError::Changed)
        ));
    }

    #[test]
    fn a_moved_agent_displaces_every_generation_of_a_retired_name() {
        let (_temp, _, mut registry) = fixture();
        let private = private_space(&registry);
        let retired = [(); 2].map(|()| new_agent(HUB));
        for agent in &retired {
            registry.register(agent).unwrap();
        }
        let [first, second] = retired.map(|agent| agent.id);
        registry.bind_alias(ALIAS, &first, NOW).unwrap();
        registry.retire_alias(ALIAS, NOW).unwrap();
        registry.reclaim_alias(ALIAS, &first, &second, NOW).unwrap();
        registry.retire_alias(ALIAS, NOW).unwrap();
        let moved = new_agent(HUB);
        registry
            .create(private, &moved, Some(ALIAS), &definition(), NOW)
            .unwrap();

        registry
            .spaces()
            .move_agent(moved.id, GENERAL, USER)
            .unwrap();

        assert_eq!(registry.alias_of(&moved.id).unwrap().unwrap().alias, ALIAS);
        for old in [first, second] {
            let resolved = registry.resolve(&format!("{ALIAS}-2"), Some(&old)).unwrap();
            assert!(
                matches!(resolved, Resolution::Retired { agent, .. } if agent == old),
                "{resolved:?}"
            );
        }
    }

    #[test]
    fn a_user_cannot_move_an_agent_to_another_of_its_name() {
        let (_temp, _, mut registry) = fixture();
        let private = private_space(&registry);
        let [kept, moved] = [GENERAL, private].map(|space| {
            let agent = new_agent(HUB);
            registry
                .create(space, &agent, Some(ALIAS), &definition(), NOW)
                .unwrap();
            agent.id
        });

        let result = registry.spaces().move_agent(moved, GENERAL, USER);

        let Err(SpaceError::AliasConflict { first, second, .. }) = result else {
            panic!("{result:?}");
        };
        let tree = registry.spaces().tree().unwrap();
        let full = [private, GENERAL].map(|space| format!("{}/{ALIAS}", tree.path(space)));
        assert_eq!([first, second], full);
        assert_eq!(placed(&registry, &kept), (GENERAL, ALIAS.to_owned()));
        assert_eq!(placed(&registry, &moved), (private, scoped(private, ALIAS)));
    }

    /// A machine may refuse to open the conversation that the hub bound.
    #[test_case(|_, _, _| {}, true ; "that_no_machine_opened")]
    #[test_case(|registry, agent, session| hold(registry, agent, session), false ; "that_a_machine_opened")]
    #[test_case(|registry, _, session| {
        let mut stored = Session::<Value, Value, Value>::new("test/model", CWD);
        stored.id = session;
        registry.database.save(&stored, None).unwrap();
    }, false ; "that_is_stored_here")]
    fn a_conversation_keeps_its_agent_in_its_space(
        open: fn(&mut AgentRegistry, &AgentId, SessionId),
        moves: bool,
    ) {
        let (_temp, _, mut registry) = fixture();
        let private = private_space(&registry);
        let (agent, session) = with_conversation(&mut registry, GENERAL, NODE, ALIAS);
        open(&mut registry, &agent, session);

        let moved = registry.spaces().move_agent(agent, private, USER);

        assert!(
            matches!(moved, Err(SpaceError::Bound)) != moves,
            "{moved:?}"
        );
        assert_eq!(registry.home(&agent).unwrap() == private, moves);
    }

    #[test]
    fn the_tree_of_a_hub_arrives_where_two_agents_have_one_name() {
        let (_hub_temp, _, hub) = fixture();
        let (_temp, _, mut machine) = fixture();
        let doomed = private_space(&hub);
        let install = |machine: &AgentRegistry| {
            let tree = hub.spaces().tree_for(NODE).unwrap();
            machine.spaces().install(HUB, &tree).unwrap();
        };
        install(&machine);
        let [kept, moved] = [GENERAL, doomed].map(|space| {
            let agent = new_agent(HUB);
            machine
                .create(space, &agent, Some(ALIAS), &definition(), NOW)
                .unwrap();
            agent.id
        });

        hub.spaces().delete(doomed, GENERAL, USER).unwrap();
        install(&machine);

        assert!(machine.spaces().tree().unwrap().get(doomed).is_none());
        assert_eq!(machine.home(&moved).unwrap(), GENERAL);
        assert_eq!(
            [kept, moved].map(|id| machine.alias_of(&id).unwrap().unwrap().alias),
            [ALIAS.to_owned(), format!("{ALIAS}-2")]
        );
    }

    /// An agent of `space` on the machine `node` with a conversation there.
    fn with_conversation(
        registry: &mut AgentRegistry,
        space: SpaceId,
        node: &str,
        alias: &str,
    ) -> (AgentId, SessionId) {
        let agent = new_agent(node);
        registry
            .create(space, &agent, Some(alias), &definition(), NOW)
            .unwrap();
        let session = SessionId::generate();
        registry
            .bind_conversation(&agent.id, &session, None, NOW)
            .unwrap();
        (agent.id, session)
    }

    #[test]
    fn an_agent_follows_its_conversation_to_a_space_where_its_name_is_used() {
        let (_temp, _, mut registry) = fixture();
        let private = private_space(&registry);
        let holder = new_agent(HUB);
        registry
            .create(private, &holder, Some(ALIAS), &definition(), NOW)
            .unwrap();
        let (agent, session) = with_conversation(&mut registry, GENERAL, NODE, ALIAS);

        registry
            .spaces()
            .follow_sessions(NODE, &[(session, private)].into())
            .unwrap();

        let name = scoped(private, ALIAS);
        assert_eq!(placed(&registry, &agent), (private, format!("{name}-2")));
        assert_eq!(placed(&registry, &holder.id), (private, name));
    }

    #[test]
    fn agents_of_one_name_may_swap_their_spaces() {
        let (_temp, _, mut registry) = fixture();
        let private = private_space(&registry);
        let agents =
            [GENERAL, private].map(|space| with_conversation(&mut registry, space, NODE, ALIAS));
        let [(_, first), (_, second)] = agents;

        registry
            .spaces()
            .follow_sessions(NODE, &[(first, private), (second, GENERAL)].into())
            .unwrap();

        assert_eq!(
            agents.map(|(id, _)| placed(&registry, &id)),
            [
                (private, format!("{}-2", scoped(private, ALIAS))),
                (GENERAL, ALIAS.to_owned())
            ]
        );
    }

    #[test]
    fn a_machine_moves_only_its_own_agents() {
        let (_temp, _, mut registry) = fixture();
        let private = private_space(&registry);
        let agents = [(NODE, ALIAS), (HUB, OTHER_ALIAS)]
            .map(|(node, alias)| with_conversation(&mut registry, GENERAL, node, alias));
        let reported = BTreeMap::from(agents.map(|(_, session)| (session, private)));

        registry.spaces().follow_sessions(NODE, &reported).unwrap();

        let homes = agents.map(|(id, _)| registry.home(&id).unwrap());
        assert_eq!(homes, [private, GENERAL]);
    }

    #[test]
    fn an_agent_follows_its_conversation_to_the_heir_of_a_deleted_space() {
        let (_temp, _, mut registry) = fixture();
        let [deleted, heir] = [ALIAS, OTHER_ALIAS].map(|name| space(&registry, name));
        registry.spaces().delete(deleted, heir, USER).unwrap();
        let (agent, session) = with_conversation(&mut registry, GENERAL, NODE, ALIAS);

        registry
            .spaces()
            .follow_sessions(NODE, &[(session, deleted)].into())
            .unwrap();

        assert_eq!(registry.home(&agent).unwrap(), heir);
    }

    #[test]
    fn an_owner_names_an_agent_in_full_or_by_a_name_only_one_space_has() {
        let (_temp, _, mut registry) = fixture();
        let private = private_space(&registry);
        let [alias, other] = [ALIAS, OTHER_ALIAS].map(canonical_slug::<PeerName>);
        let named = |registry: &AgentRegistry, name: &str, persistent| {
            registry.spaces().owner_alias(name, persistent)
        };
        registry
            .create(private, &new_agent(HUB), Some(&alias), &definition(), NOW)
            .unwrap();
        let key = scoped(private, &alias);
        let path = registry.spaces().tree().unwrap().path(private);
        let in_full = format!("{path}/{ALIAS}");

        assert_eq!(named(&registry, &in_full, true).unwrap(), key);
        assert_eq!(named(&registry, ALIAS, true).unwrap(), key);
        assert_eq!(named(&registry, OTHER_ALIAS, true).unwrap(), other);
        assert!(matches!(
            named(&registry, &format!("{OTHER_ALIAS}/{ALIAS}"), true),
            Err(SpaceError::Unknown(_))
        ));

        let session = new_agent(HUB);
        registry.register(&session).unwrap();
        registry.bind_alias(&alias, &session.id, NOW).unwrap();
        assert_eq!(named(&registry, ALIAS, true).unwrap(), key);
        assert_eq!(named(&registry, ALIAS, false).unwrap(), alias);

        registry.retire_alias(&alias, NOW).unwrap();
        let elsewhere = space(&registry, OTHER_ALIAS);
        registry
            .create(elsewhere, &new_agent(HUB), Some(&alias), &definition(), NOW)
            .unwrap();
        let Err(SpaceError::AmbiguousAlias { names, .. }) = named(&registry, ALIAS, true) else {
            panic!("two spaces have an agent of this name");
        };
        for space in [private, elsewhere] {
            let tree = registry.spaces().tree().unwrap();
            assert!(names.contains(&tree.name(&scoped(space, &alias))));
        }
        assert_eq!(named(&registry, &in_full, true).unwrap(), key);
    }

    #[test]
    fn agent_home_before_first_wake() {
        let (_temp, _, mut registry) = fixture();
        let space = private_space(&registry);
        let agent = new_agent(HUB);
        registry
            .create(space, &agent, Some(ALIAS), &definition(), NOW)
            .unwrap();
        let tree = registry.database.spaces().tree().unwrap();
        assert_eq!(
            tree.access(GENERAL, ItemKind::Agent, &agent.id.to_string()),
            None
        );
        assert_eq!(registry.home(&agent.id).unwrap(), space);
        assert!(registry.conversation(&agent.id).unwrap().is_none());
        assert!(matches!(
            registry.resolve(ALIAS, None).unwrap(),
            Resolution::Unknown
        ));
        let key = scoped(space, ALIAS);
        assert!(matches!(
            registry.resolve(&key, None).unwrap(),
            Resolution::Agent { .. }
        ));
        let other = new_agent(HUB);
        assert!(
            registry
                .create(GENERAL, &other, Some(&key), &definition(), NOW)
                .is_err()
        );
        registry
            .create(GENERAL, &other, Some(ALIAS), &definition(), NOW)
            .unwrap();
        registry.retire_alias(&key, NOW).unwrap();
        let new = new_agent(HUB);
        registry
            .create(space, &new, None, &definition(), NOW)
            .unwrap();
        registry
            .reclaim_alias(ALIAS, &agent.id, &new.id, NOW)
            .unwrap();
        assert_eq!(
            registry.resolve(&key, None).unwrap(),
            Resolution::RequiresAgentId
        );
    }

    /// An agent on the machine `node`.
    fn new_agent(node: &str) -> NewAgent {
        NewAgent {
            id: AgentId::generate(),
            node: node.into(),
            origin_hub: HUB.into(),
            generated: false,
            created_ms: NOW,
        }
    }

    fn definition() -> AgentDefinition {
        AgentDefinition {
            cwd: CWD.into(),
            model: None,
            profile: None,
            mode: MODE.into(),
            inbound_policy: POLICY.into(),
            permission_ceiling: CEILING.into(),
            enabled: true,
            wake: WakeLimits {
                max_concurrent: NonZeroU32::MIN,
                per_hour: NonZeroU32::MIN,
            },
            budget: None,
            limits: Default::default(),
            subscriptions: Default::default(),
        }
    }

    fn limits(effort: &str) -> Limits {
        Limits {
            effort: Some(effort.into()),
            ..Limits::default()
        }
    }

    fn budget(daily_usd: f64) -> AgentBudget {
        AgentBudget {
            daily_usd: Some(daily_usd),
            ..AgentBudget::default()
        }
    }

    fn persistent(registry: &mut AgentRegistry, alias: &str) -> AgentId {
        let agent = new_agent(HUB);
        registry
            .create(GENERAL, &agent, Some(alias), &definition(), NOW)
            .unwrap();
        agent.id
    }

    #[test]
    fn a_stale_revision_conflicts_and_keeps_the_current_one() {
        let (_temp, _state, mut registry) = fixture();
        let agent = persistent(&mut registry, ALIAS);
        let changed = AgentDefinition {
            model: Some(OTHER_MODEL.into()),
            budget: Some(budget(DAILY_USD)),
            limits: limits(EFFORT),
            subscriptions: AgentSubscriptions {
                topics: vec![TOPIC_PATTERN.into()],
                groups: vec![GROUP.into()],
                broadcasts: true,
            },
            ..definition()
        };
        assert_eq!(
            registry.update(&agent, 1, &changed, NOW).unwrap().revision,
            2
        );
        let conflict = registry.update(&agent, 1, &definition(), NOW);
        assert!(matches!(
            conflict,
            Err(AgentError::RevisionConflict {
                expected: 1,
                current: 2
            })
        ));
        let current = registry.current(&agent).unwrap().unwrap();
        assert_eq!((current.revision, current.definition), (2, changed));
        let history = registry.history(&agent, usize::MAX).unwrap();
        assert_eq!(
            history
                .iter()
                .map(|revision| revision.revision)
                .collect::<Vec<_>>(),
            [2, 1]
        );
    }

    #[test]
    fn a_change_of_limits_reaches_every_agent() {
        let (_temp, _state, mut registry) = fixture();
        let agent = persistent(&mut registry, ALIAS);
        let held_to = |effort| AgentDefinition {
            limits: limits(effort),
            ..definition()
        };
        registry.update(&agent, 1, &held_to(EFFORT), NOW).unwrap();

        let changed = spaces::rewrite_limits(registry.database.connection(), POLICY, |given| {
            let held = given.effort.is_some();
            if held {
                *given = limits(OTHER_EFFORT);
            }
            held
        })
        .unwrap();

        assert_eq!(changed, 1);
        let current = registry.current(&agent).unwrap().unwrap();
        assert_eq!(current.definition, held_to(OTHER_EFFORT));
    }

    #[test]
    fn new_limits_hold_in_the_conversation_this_machine_has() {
        let (_temp, _state, mut registry) = fixture();
        let agent = persistent(&mut registry, ALIAS);
        let session = SessionId::generate();
        let bind = "INSERT INTO agent_sessions (agent_id, session_id, generation, bound_ms)
                    VALUES (?1, ?2, 1, 0)";
        registry
            .database
            .connection()
            .execute(bind, [agent.to_string(), session.to_string()])
            .unwrap();
        let limited = AgentDefinition {
            limits: limits(EFFORT),
            ..definition()
        };

        let held = [(1, limited), (2, definition())].map(|(expected, definition)| {
            registry.update(&agent, expected, &definition, NOW).unwrap();
            registry.spaces().agent_limits(session).unwrap()
        });

        assert_eq!(held, [Some((agent.to_string(), limits(EFFORT))), None]);
    }

    #[test]
    fn a_wake_older_than_the_definition_does_not_loosen_the_limits() {
        let (_temp, state, mut registry) = fixture();
        let agent = persistent(&mut registry, ALIAS);
        let limited = AgentDefinition {
            limits: limits(EFFORT),
            ..definition()
        };
        registry.update(&agent, 1, &limited, NOW).unwrap();
        let session = SessionId::generate();
        let woken = WokenAgent {
            id: &agent,
            generation: 1,
            name: ALIAS,
            space: GENERAL,
            limits: &definition().limits,
        };

        let mut journal = MailJournal::open(&state).unwrap();
        journal.bind_session(&woken, &session, NOW).unwrap();

        let held = registry.spaces().agent_limits(session).unwrap();
        assert_eq!(held, Some((ALIAS.to_owned(), limits(EFFORT))));
    }

    #[test]
    fn revisions_past_the_cap_drop_the_oldest() {
        let (_temp, _state, mut registry) = fixture();
        let agent = persistent(&mut registry, ALIAS);
        for expected in 1..=MAX_REVISIONS {
            registry
                .update(&agent, expected, &definition(), NOW)
                .unwrap();
        }
        let history = registry.history(&agent, usize::MAX).unwrap();
        assert_eq!(history.len(), MAX_REVISIONS as usize);
        assert_eq!(history[0].revision, MAX_REVISIONS + 1);
        assert_eq!(history.last().unwrap().revision, 2);
    }

    #[test]
    fn a_tombstone_is_permanent_and_only_an_explicit_reclaim_binds_it() {
        let (_temp, _state, mut registry) = fixture();
        let old = persistent(&mut registry, ALIAS);
        let new = new_agent(HUB);
        registry.register(&new).unwrap();
        assert!(matches!(
            registry.bind_alias(ALIAS, &new.id, NOW),
            Err(AgentError::AliasTaken(_))
        ));
        assert!(matches!(
            registry.reclaim_alias(ALIAS, &old, &new.id, NOW),
            Err(AgentError::AliasLive(_))
        ));
        let tombstone = registry.retire_alias(ALIAS, NOW).unwrap();
        assert_eq!((tombstone.agent, tombstone.retired_ms), (old, Some(NOW)));
        assert!(matches!(
            registry.bind_alias(ALIAS, &new.id, NOW),
            Err(AgentError::AliasRetired(_))
        ));
        assert!(matches!(
            registry.reclaim_alias(ALIAS, &new.id, &new.id, NOW),
            Err(AgentError::ReclaimMismatch { .. })
        ));
        let reclaimed = registry.reclaim_alias(ALIAS, &old, &new.id, NOW).unwrap();
        assert_eq!((reclaimed.generation, reclaimed.agent), (2, new.id));
        assert!(reclaimed.requires_agent_id);
        assert_eq!(registry.alias_of(&new.id).unwrap(), Some(reclaimed));
        assert_eq!(registry.alias_of(&old).unwrap(), None);
    }

    #[test_case(History::NeverBound, None, Expected::Unknown; "never_bound")]
    #[test_case(History::Live, None, Expected::Agent(Who::Old); "live_bare")]
    #[test_case(History::Live, Some(Who::Old), Expected::Agent(Who::Old); "live_named")]
    #[test_case(History::Retired, None, Expected::Retired(Who::Old); "retired_bare")]
    #[test_case(History::Retired, Some(Who::Old), Expected::Retired(Who::Old); "retired_named")]
    #[test_case(History::Reclaimed, None, Expected::RequiresAgentId; "reclaimed_bare")]
    #[test_case(History::Reclaimed, Some(Who::New), Expected::Agent(Who::New); "reclaimed_naming_the_new_agent")]
    #[test_case(History::Reclaimed, Some(Who::Old), Expected::Retired(Who::Old); "reclaimed_naming_the_old_agent")]
    fn resolution_follows_the_alias_history(
        history: History,
        named: Option<Who>,
        expected: Expected,
    ) {
        let (_temp, _state, mut registry) = fixture();
        let old = new_agent(HUB);
        let new = new_agent(HUB);
        registry.register(&old).unwrap();
        registry.register(&new).unwrap();
        if !matches!(history, History::NeverBound) {
            registry.bind_alias(ALIAS, &old.id, NOW).unwrap();
        }
        if matches!(history, History::Retired | History::Reclaimed) {
            registry.retire_alias(ALIAS, NOW).unwrap();
        }
        if matches!(history, History::Reclaimed) {
            registry
                .reclaim_alias(ALIAS, &old.id, &new.id, NOW)
                .unwrap();
        }
        let id = |who: &Who| match who {
            Who::Old => old.id,
            Who::New => new.id,
        };
        let named = named.as_ref().map(id);
        match (&expected, registry.resolve(ALIAS, named.as_ref()).unwrap()) {
            (Expected::Agent(who), Resolution::Agent { agent, binding }) => {
                assert_eq!((agent.id, binding.agent), (id(who), id(who)));
            }
            (Expected::Retired(who), Resolution::Retired { agent }) => assert_eq!(agent, id(who)),
            (Expected::RequiresAgentId, Resolution::RequiresAgentId)
            | (Expected::Unknown, Resolution::Unknown) => {}
            (_, resolved) => panic!("unexpected resolution {resolved:?}"),
        }
    }

    #[test]
    fn naming_an_agent_the_alias_never_bound_is_unknown() {
        let (_temp, _state, mut registry) = fixture();
        persistent(&mut registry, ALIAS);
        let stranger = persistent(&mut registry, OTHER_ALIAS);
        assert_eq!(
            registry.resolve(ALIAS, Some(&stranger)).unwrap(),
            Resolution::Unknown
        );
    }

    #[test]
    fn retiring_an_agent_tombstones_its_alias_for_good() {
        let (_temp, _state, mut registry) = fixture();
        let agent = persistent(&mut registry, ALIAS);
        registry
            .set_lifecycle(&agent, Lifecycle::Retired, NOW)
            .unwrap();
        assert_eq!(
            registry.resolve(ALIAS, None).unwrap(),
            Resolution::Retired { agent }
        );
        assert!(matches!(
            registry.set_lifecycle(&agent, Lifecycle::Active, NOW),
            Err(AgentError::AgentRetired(_))
        ));
        assert!(matches!(
            registry.update(&agent, 1, &definition(), NOW),
            Err(AgentError::AgentRetired(_))
        ));
        assert!(registry.persistent_agents().unwrap().is_empty());
    }

    #[test]
    fn concurrent_binders_fence_each_other() {
        let (_temp, state, mut first) = fixture();
        let agent = persistent(&mut first, ALIAS);
        let mut second = AgentRegistry::open(&state).unwrap();
        let session = SessionId::generate();
        let bound = first
            .bind_conversation(&agent, &session, None, NOW)
            .unwrap();
        assert_eq!(bound.generation, 1);
        let refused = second.bind_conversation(&agent, &session, None, NOW);
        assert!(matches!(
            refused,
            Err(AgentError::StaleGeneration { expected: None, current: Some(ref current) })
                if *current == bound
        ));
        let rebound = second
            .bind_conversation(&agent, &session, Some(1), NOW)
            .unwrap();
        assert_eq!(rebound.generation, 2);
        assert!(matches!(
            first.bind_conversation(&agent, &session, Some(1), NOW),
            Err(AgentError::StaleGeneration { .. })
        ));
        assert_eq!(first.conversation(&agent).unwrap(), Some(rebound));
    }

    #[test]
    fn racing_first_binds_admit_exactly_one() {
        let (_temp, state, mut registry) = fixture();
        let agent = persistent(&mut registry, ALIAS);
        let barrier = Arc::new(Barrier::new(BINDERS));
        let binders: Vec<_> = (0..BINDERS)
            .map(|_| {
                let state = state.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let mut registry = AgentRegistry::open(&state).unwrap();
                    barrier.wait();
                    registry
                        .bind_conversation(&agent, &SessionId::generate(), None, NOW)
                        .is_ok()
                })
            })
            .collect();
        let bound = binders
            .into_iter()
            .map(|binder| binder.join().unwrap())
            .filter(|bound| *bound)
            .count();
        assert_eq!(bound, 1);
    }

    #[test]
    fn persistent_agents_are_capped_and_retiring_frees_a_place() {
        let (_temp, _state, mut registry) = fixture();
        registry
            .database
            .connection()
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT INTO agents (agent_id, node, origin_hub, persistent, generated,
                     lifecycle, created_ms, seen_ms)
                 SELECT 'seeded-' || i, ?2, ?3, 1, 0, 'active', ?4, ?4 FROM n",
                params![
                    i64::try_from(MAX_PERSISTENT_AGENTS - 1).unwrap(),
                    NODE,
                    HUB,
                    NOW as i64
                ],
            )
            .unwrap();
        let last = persistent(&mut registry, OTHER_ALIAS);
        let over = new_agent(HUB);
        assert!(matches!(
            registry.create(GENERAL, &over, Some(ALIAS), &definition(), NOW),
            Err(AgentError::TooManyAgents { .. })
        ));
        assert!(registry.agent(&over.id).unwrap().is_none());
        registry
            .set_lifecycle(&last, Lifecycle::Retired, NOW)
            .unwrap();
        registry
            .create(GENERAL, &over, Some(ALIAS), &definition(), NOW)
            .unwrap();
    }

    #[test]
    fn promotion_makes_a_registration_persistent_once() {
        let (_temp, _state, mut registry) = fixture();
        let agent = new_agent(HUB);
        registry.register(&agent).unwrap();
        registry.bind_alias(ALIAS, &agent.id, NOW).unwrap();
        assert!(matches!(
            registry.bind_conversation(&agent.id, &SessionId::generate(), None, NOW),
            Err(AgentError::NotPersistent(_))
        ));
        assert_eq!(
            registry
                .promote(&agent.id, &definition(), NOW)
                .unwrap()
                .revision,
            1
        );
        assert!(registry.agent(&agent.id).unwrap().unwrap().persistent);
        assert!(matches!(
            registry.promote(&agent.id, &definition(), NOW),
            Err(AgentError::AlreadyPersistent(_))
        ));
    }

    #[test_case(|definition| definition.cwd = "project".into(), RELATIVE_CWD; "relative_cwd")]
    #[test_case(|definition| definition.mode = String::new(), EMPTY_FIELD; "empty_mode")]
    #[test_case(|definition| definition.budget = Some(budget(-1.0)), INVALID_USD; "negative_budget")]
    #[test_case(|definition| definition.budget = Some(AgentBudget { max_hops: 0, ..budget(1.0) }), INVALID_HOPS; "zero_hops")]
    #[test_case(|definition| definition.limits.budget = Some(Budget { usd: None, tokens: Some(1), per: BudgetPeriod::Day }), LIMITS_WITH_BUDGET; "a_budget_in_its_limits")]
    #[test_case(|definition| definition.subscriptions.topics = vec![INVALID_PATTERN.into()], INVALID_TOPIC_PATTERN; "invalid_topic")]
    #[test_case(|definition| definition.subscriptions.groups = vec![String::new()], INVALID_GROUP_NAME; "empty_group")]
    fn invalid_definitions_are_refused(change: fn(&mut AgentDefinition), reason: &str) {
        let (_temp, _state, mut registry) = fixture();
        let mut invalid = definition();
        change(&mut invalid);
        let agent = new_agent(HUB);
        assert!(matches!(
            registry.create(GENERAL, &agent, Some(ALIAS), &invalid, NOW),
            Err(AgentError::InvalidDefinition(refused)) if refused == reason
        ));
        assert!(registry.agent(&agent.id).unwrap().is_none());
    }

    #[test]
    fn a_windows_cwd_is_absolute() {
        let (_temp, _state, mut registry) = fixture();
        let windows = AgentDefinition {
            cwd: WINDOWS_CWD.into(),
            ..definition()
        };
        registry
            .create(GENERAL, &new_agent(HUB), Some(ALIAS), &windows, NOW)
            .unwrap();
    }

    #[test]
    fn an_alias_past_the_bound_is_refused() {
        let (_temp, _state, mut registry) = fixture();
        let agent = new_agent(HUB);
        registry.register(&agent).unwrap();
        assert!(matches!(
            registry.bind_alias(&"a".repeat(MAX_ALIAS_BYTES + 1), &agent.id, NOW),
            Err(AgentError::InvalidAlias(LONG_ALIAS))
        ));
    }

    #[test]
    fn a_stored_budget_from_before_typed_budgets_still_loads() {
        let (_temp, _state, mut registry) = fixture();
        let agent = persistent(&mut registry, ALIAS);
        registry
            .database
            .connection()
            .execute(
                "UPDATE agent_revisions SET budget = ?2 WHERE agent_id = ?1",
                params![agent.to_string(), LEGACY_BUDGET],
            )
            .unwrap();
        let stored = registry.current(&agent).unwrap().unwrap().definition.budget;
        assert_eq!(stored, Some(budget(DAILY_USD)));
        assert_eq!(stored.unwrap().max_hops, DEFAULT_MAX_HOPS);
    }
}
