//! The hub's mail router: it attests senders, keeps the directory of every
//! linked instance's sessions, pins aliases to machines, grants each live
//! alias to one session, and keeps durable mail for `@alias` sends until the
//! alias is reachable. It never applies inbound policy; the receiving node
//! does. Storage sits behind [`MailStore`], and transports drive a
//! [`MailConnection`] per channel. Senders outside every session reach it
//! through [`MailRouter::admit_external`] and [`MailCommand`]s.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
#[cfg(debug_assertions)]
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
#[cfg(debug_assertions)]
use std::sync::{OnceLock, Weak};
use std::time::Duration;

use async_io::Timer;
use caudra_providers::PeerAudience;
use caudra_storage::agents::{
    Agent, AgentSubscriptions, AliasBinding, ConversationBinding, DEFAULT_MAX_HOPS, Lifecycle,
    Resolution, Revision,
};
use caudra_storage::chains::{
    CHAIN_RETENTION_MS, Chain, ChainStamp, Charge, LINK_RETENTION_MS, LinkRecipient, MailLink,
    Spend, SpendReport,
};
use caudra_storage::fault::{self, Fault};
use caudra_storage::id::{AgentId, CommissionId, SessionId, SpaceId};
use caudra_storage::mail::{
    Admission as StoredAdmission, AdmissionStatus, InboxPage, InboxQuery, MailOutcome, OutcomeKind,
    Settlement,
};
use caudra_storage::messages::process_run;
use caudra_storage::spaces::{
    ALL_SPACES, Access, GENERAL, ItemKind, SpaceError, SpaceTree, Spaces, is_numbered_name, scoped,
    split_scoped,
};
use event_listener::Event;
use futures_lite::future;
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::permissions::hex_encode;

pub use super::hub_store::{InboxChanged, SqliteMailStore};
pub use caudra_storage::mail::{AgentPin, MailCounts, NewMail, QueuedMail};
pub use command::{ExternalSender, HubHistory, OWNER_ONLY};

use super::mail::{
    MAIL_BACKLOG, MailClient, MailError, MailFrame, MailFuture, MailSettlement, SenderNode,
    SettlementOutcome, SettlementToken,
};

mod budget;
mod command;
mod commission;
mod control;
mod directory;
mod inbox;
mod ledger;
mod memory;
mod owner;
mod requests;
mod wake;
use super::commission::agent_address;
use super::{
    CLOSED, Delivery, HANDLE_PREFIX, INVALID_HANDLE, INVALID_TARGET, MAX_SESSIONS, MessageKey,
    PeerHost, PeerInfo, Route, STALE_TARGET, STATUS_DELIVERED, STATUS_HELD, STATUS_QUEUED,
    STATUS_RATE_LIMITED, STATUS_REFUSED, STATUS_UNAVAILABLE, STATUS_UNKNOWN, SendReceipt,
    UNKNOWN_HANDLE, lock, parse_handle, split_agent, token, valid_handle, valid_token, wall_ms,
};
pub use budget::{Budgets, usd_micros};
pub use commission::{AWAITING_APPROVAL, CANCELLED_BY_OWNER, NO_AGENT, OwnerRefusal};
pub use control::{
    CONTROL_NOT_GRANTED, CONTROL_UNANSWERED, CONTROL_UNREACHABLE, ControlApplied, ControlGate,
    ControlOp, ControlSave, ControlSaver, ControlSaving, INVALID_MEMBERSHIP, MembershipChange,
    MembershipResult, Participant, STALE_REVISION, UNKNOWN_INSTANCE,
};
pub use directory::{AGENT_DISABLED, AGENT_PAUSED, HUB_PAUSED, NO_WAKER, NODE_UNLINKED};
pub use inbox::{HubReview, InboxRefusal, WorkReview};
pub use owner::{OwnerPost, OwnerPreview};
pub use requests::{
    INVALID_REQUEST_KEY, MAX_REQUEST_KEY_BYTES, REQUEST_CONFLICT, REQUEST_IN_FLIGHT,
    REQUEST_UNREADABLE, REQUESTS_FULL,
};
pub use wake::{
    AdmissionRefusal, AdmissionRequest, LIMITS_UNREAD, Stage, WakeAdmission, WakeHost, WakeRequest,
    WakeSender,
};

pub const FORWARD_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a drain waits before it offers queued mail again to a recipient
/// that could not take it yet.
const DRAIN_RETRY_DELAY: Duration = Duration::from_secs(30);
/// Offers in a row a drain makes before it leaves the mail for the next
/// send to the alias or the next time it links.
const MAX_DRAIN_RETRIES: usize = 10;
const MAX_MAIL_ATTEMPTS: u32 = 32;
pub const ALIAS_RETIRED: &str = "This messaging name was retired";
pub const ALIAS_AGENT_REQUIRED: &str = "This messaging name was reclaimed; send to @name#agt_id";
pub const AGENT_BINDING_REQUIRED: &str =
    "This messaging name belongs to a persistent agent's bound conversation";
pub const ALIAS_KEPT_FOR_HOLDER: &str =
    "Mail waits under this messaging name for the session that held it before";
/// Precedes the name that the session has instead.
pub const ALIAS_NUMBERED: &str = "After a move between spaces another session has this messaging name. This session now has the name";
pub const INVALID_SETTLEMENT: &str = "The settlement does not belong to this endpoint or delivery";
const DEAD_LETTER: &str =
    "The recipient did not admit the message within the delivery attempt limit";
pub const MAIL_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const PIN_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const MAX_AGENT_MAIL: usize = 1_000;
pub const MAX_HUB_MAIL: usize = 10_000;
pub const MAX_SENDS_PER_MINUTE: usize = 64;
/// Sends a minute from every channel of one machine together.
pub const MAX_NODE_SENDS_PER_MINUTE: usize = 256;
/// Sends a minute to one agent, or one session that is none, from everyone.
pub const MAX_RECIPIENT_SENDS_PER_MINUTE: usize = 128;
/// Senders and recipients the hub keeps send times for before it drops
/// those with none in the last minute.
const MAX_RATE_KEYS: usize = 4_096;
/// The sessions the directory lists.
pub const MAX_DIRECTORY: usize = 128;
const SEND_WINDOW: Duration = Duration::from_secs(60);
pub const QUEUED_AT_HUB: &str =
    "Accepted by the hub, which delivers it when the recipient is reachable";
pub const HUB_FULL: &str =
    "The hub holds as much undelivered mail as it may; send again once the recipient reads some";
pub const HUB_RATE_LIMITED: &str =
    "This instance sent 64 messages in the last minute; send again shortly";
pub const NODE_RATE_LIMITED: &str =
    "This machine sent 256 messages in the last minute; send again shortly";
pub const RECIPIENT_RATE_LIMITED: &str =
    "The recipient was sent 128 messages in the last minute; send again shortly";
pub const MAIL_PAUSED: &str = "The hub's owner paused mail; the hub delivers it once they resume";
const SPENT_ELSEWHERE: &str = "A node reports spend only for agents pinned to it";
pub const NOT_ATTESTED: &str =
    "The hub accepts messages only from sessions the sending instance lists";
pub const INVALID_MAIL: &str = "The hub refused a message with invalid metadata or text bounds";
pub const NO_ANSWER: &str =
    "The recipient's machine did not answer in time; it may have taken the message";
pub const RECIPIENT_BACKLOG: &str = "The recipient's machine is not reading its mail";
/// Precedes why the machine may run no session.
pub const RECIPIENT_BLOCKED: &str = "The recipient's machine takes no mail now.";
pub const HUB_STORE: &str = "The hub could not store the message";
pub const ALIAS_HELD: &str = "The hub granted this messaging name to a live session on";
pub const INVALID_CAUSE: &str =
    "The hub never gave this session the message it says it is answering";
pub const HOP_LIMIT: &str =
    "Agents passed this chain of messages along more times than the recipient allows";
pub const CHAIN_STOPPED: &str = "This message belongs to a chain of agent turns that was stopped";
/// A root chain's id: this prefix, then the start of its first message's digest.
const CHAIN_PREFIX: &str = "chn_";
const CHAIN_DIGEST_BYTES: usize = 16;
/// A live registration's opaque id: this prefix, then the start of its
/// route's digest.
const INSTANCE_PREFIX: &str = "ins_";
const INSTANCE_DIGEST_BYTES: usize = 16;
pub const TOO_MANY_CLAIMS: &str =
    "This instance claimed as many messaging names as it may before its sessions list them";
const HELLO_FIRST: &str = "A node says hello before anything else";
const HELLO_TWICE: &str = "A node says hello once";
const INVALID_HOST: &str = "A node's hello names an invalid host token";
const HOST_LINKED: &str = "Another mail channel already speaks for this host";
const HUB_FRAME: &str = "A node sent a frame only the hub sends";
const NODE_BACKLOG: &str = "The node is not reading its mail channel";
#[cfg(debug_assertions)]
pub(super) const LOOPBACK_NODE: &str = "loopback";
#[cfg(debug_assertions)]
pub(super) const LOOPBACK_LABEL: &str = "this machine";
#[cfg(debug_assertions)]
static LOOPBACKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Router<MemoryMailStore>>>>> =
    OnceLock::new();

pub type MailTask = MailFuture<'static, ()>;
/// The wall clock in milliseconds.
pub type MailClock = Arc<dyn Fn() -> u64 + Send + Sync>;
/// Resolves once a wait the router makes is over.
pub type MailTimer = Arc<dyn Fn() -> MailTask + Send + Sync>;
/// Resolves once the hub's clock reaches the given millisecond.
pub type MailDeadline = Arc<dyn Fn(u64) -> MailTask + Send + Sync>;
/// The current roster of an instance in this process, read whenever the
/// directory is, so it is never stale; `None` once the instance is gone.
pub type RosterSource = Arc<dyn Fn() -> Option<Vec<PeerInfo>> + Send + Sync>;

/// Alias pins and the durable `@alias` queue. The router serializes every
/// call, so an implementation needs no locking of its own.
pub trait MailStore: Send + 'static {
    fn spaces(&self) -> Option<Spaces<'_>> {
        None
    }
    fn resolve(&mut self, alias: &str, agent: Option<&AgentId>) -> Result<Resolution, String>;
    fn agent(&mut self, agent: &AgentId) -> Result<Option<Agent>, String>;
    /// The alias `agent` holds now, unless it holds none.
    fn alias(&mut self, agent: &AgentId) -> Result<Option<String>, String>;
    fn conversation(&mut self, agent: &AgentId) -> Result<Option<ConversationBinding>, String>;
    fn revision(&mut self, agent: &AgentId) -> Result<Option<Revision>, String>;
    fn pin(&mut self, alias: &str) -> Result<Option<AgentPin>, String>;
    fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), String>;
    fn touch(&mut self, agent: &AgentId, seen_ms: u64) -> Result<(), String>;
    /// The session that last held `agent`'s alias, when one was recorded.
    fn holder(&mut self, agent: &AgentId) -> Result<Option<SessionId>, String>;
    fn hold(&mut self, agent: &AgentId, session: SessionId) -> Result<(), String>;
    /// The agents whose live alias `session` last held.
    fn held_by(&mut self, session: SessionId) -> Result<Vec<AgentPin>, String>;
    /// Drops pins of generated names last seen before `seen_before_ms` that
    /// hold no mail, answering how many.
    fn prune(&mut self, seen_before_ms: u64) -> Result<usize, String>;
    fn queued_id(
        &mut self,
        agent: &AgentId,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<i64>, String>;
    /// Queues `mail` unless its agent already has its sender route and
    /// message id queued, answering the row either way.
    fn enqueue(&mut self, mail: &NewMail) -> Result<i64, String>;
    /// Puts the message `message_id` with `delivery` in place of row `id`
    /// while no receiver admitted it, linked to the row's chain. Answers
    /// whether it did.
    fn replace(&mut self, id: i64, message_id: &str, delivery: &str) -> Result<bool, String>;
    /// `agent`'s mail, oldest row first.
    fn queued(&mut self, agent: &AgentId) -> Result<Vec<QueuedMail>, String>;
    fn queued_row(&mut self, id: i64) -> Result<Option<QueuedMail>, String>;
    fn attempted(&mut self, id: i64) -> Result<(), String>;
    /// Takes back an attempt [`Self::attempted`] counted.
    fn unattempted(&mut self, id: i64) -> Result<(), String>;
    fn mark_admitted(&mut self, id: i64, admission: &StoredAdmission) -> Result<bool, String>;
    fn settle(&mut self, token: &SettlementToken, now_ms: u64) -> Result<Settlement, String>;
    fn reject(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, String>;
    fn dead_letter(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, String>;
    fn note_problem(&mut self, id: i64, reason: &str) -> Result<bool, String>;
    fn outcome(&mut self, id: i64) -> Result<Option<MailOutcome>, String>;
    fn inbox(&mut self, query: &InboxQuery) -> Result<InboxPage, String>;
    #[cfg(debug_assertions)]
    fn delete(&mut self, id: i64) -> Result<(), String>;
    /// Drops mail that expired by `now_ms`, answering how much.
    fn expire(&mut self, now_ms: u64) -> Result<usize, String>;
    /// Drops the links, chains and spend records past their retention or
    /// caps as of `now_ms`.
    fn prune_chains(&mut self, now_ms: u64) -> Result<(), String>;
    fn counts(&mut self, agent: &AgentId) -> Result<MailCounts, String>;
    /// Records `link` unless its recipient has the message already, whose
    /// first link holds.
    fn link(&mut self, link: &MailLink) -> Result<(), String>;
    fn linked(
        &mut self,
        recipient: &LinkRecipient,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<MailLink>, String>;
    /// Whether the hub gave the message to any recipient it still links.
    fn delivered(&mut self, sender_route: &str, message_id: &str) -> Result<bool, String>;
    fn chain(&mut self, chain_id: &str) -> Result<Option<Chain>, String>;
    /// Why the chain was stopped, unless it runs.
    fn stopped(&mut self, chain_id: &str) -> Result<Option<String>, String> {
        Ok(self.chain(chain_id)?.and_then(|chain| chain.stopped))
    }
    /// Stops a linked chain, keeping the first reason. Answers whether it ran.
    fn stop_chain(&mut self, chain_id: &str, reason: &str) -> Result<bool, String>;
    /// Records that the ingress token `token` started `chain_id`.
    fn root_token(&mut self, chain_id: &str, token: &str, now_ms: u64) -> Result<(), String>;
    /// Charges `report` to its agent, chain and root token, once per turn key.
    fn report(&mut self, report: &SpendReport, now_ms: u64) -> Result<Charge, String>;
    /// What `agent` spent on the UTC day `day`.
    fn agent_spend(&mut self, agent: &AgentId, day: u64) -> Result<Spend, String>;
    /// What the chains `token` started spent on the UTC day `day`.
    fn token_spend(&mut self, token: &str, day: u64) -> Result<Spend, String>;
    /// What the chains `token` starts may spend a day, in micro-USD.
    fn token_limit(&mut self, token: &str) -> Result<Option<u64>, String>;
    /// Dead-letters every row of `chain_id` no receiver admitted, answering
    /// their ids.
    fn dead_letter_chain(
        &mut self,
        chain_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<Vec<i64>, String>;
    /// The agents with mail no receiver admitted, under their live alias.
    fn waiting(&mut self) -> Result<Vec<AgentPin>, String>;
    fn paused(&mut self) -> Result<bool, String>;
    fn set_paused(&mut self, paused: bool) -> Result<(), String>;
    /// Every persistent agent that is not retired and holds a live alias,
    /// with what its current definition subscribes it to.
    fn subscribers(&mut self) -> Result<Vec<Subscriber>, String>;
    /// Told after the hub's history changed a commission or a work item,
    /// which the owner's inbox may list.
    fn inbox_changed(&self) {}
}

/// A persistent agent whose topic and broadcast mail the hub queues for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscriber {
    pub agent: AgentId,
    pub alias: String,
    pub subscriptions: AgentSubscriptions,
}

#[derive(Default)]
pub struct MemoryMailStore {
    queue: BTreeMap<i64, QueuedMail>,
    next_id: i64,
    agents: HashMap<AgentId, Agent>,
    holders: HashMap<AgentId, SessionId>,
    aliases: HashMap<String, Vec<AliasBinding>>,
    revisions: HashMap<AgentId, Revision>,
    conversations: HashMap<AgentId, ConversationBinding>,
    outcomes: BTreeMap<i64, MailOutcome>,
    links: HashMap<(LinkRecipient, String, String), MailLink>,
    chains: HashMap<String, Chain>,
    reports: HashSet<String>,
    agent_spend: HashMap<(AgentId, u64), Spend>,
    token_spend: HashMap<(String, u64), Spend>,
    token_limits: HashMap<String, u64>,
    paused: bool,
    /// Refuses every new row while set, as a full disk would.
    #[cfg(test)]
    full: bool,
}

impl MailStore for MemoryMailStore {
    fn resolve(&mut self, alias: &str, agent: Option<&AgentId>) -> Result<Resolution, String> {
        self.resolve_alias(alias, agent)
    }
    fn agent(&mut self, agent: &AgentId) -> Result<Option<Agent>, String> {
        Ok(self.agents.get(agent).cloned())
    }
    fn alias(&mut self, agent: &AgentId) -> Result<Option<String>, String> {
        Ok(self
            .aliases
            .values()
            .filter_map(|bindings| bindings.last())
            .find(|binding| binding.agent == *agent && binding.retired_ms.is_none())
            .map(|binding| binding.alias.clone()))
    }
    fn conversation(&mut self, agent: &AgentId) -> Result<Option<ConversationBinding>, String> {
        Ok(self.conversations.get(agent).cloned())
    }
    fn revision(&mut self, agent: &AgentId) -> Result<Option<Revision>, String> {
        Ok(self.revisions.get(agent).cloned())
    }
    fn pin(&mut self, alias: &str) -> Result<Option<AgentPin>, String> {
        let Some(binding) = self.aliases.get(alias).and_then(|bindings| bindings.last()) else {
            return Ok(None);
        };
        if binding.retired_ms.is_some() {
            return Ok(None);
        }
        let agent = self.agents.get(&binding.agent).ok_or(HUB_STORE)?;
        Ok(Some(AgentPin {
            agent: agent.id,
            alias: alias.into(),
            node: agent.node.clone(),
            origin_hub: agent.origin_hub.clone(),
            generated: agent.generated,
            created_ms: agent.created_ms,
            seen_ms: agent.seen_ms,
        }))
    }

    fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), String> {
        match self.resolve(pin.alias.as_str(), None)? {
            Resolution::Retired { .. } => return Err(ALIAS_RETIRED.into()),
            Resolution::Unknown => {}
            _ => return Ok(()),
        }
        self.agents.insert(
            pin.agent,
            Agent {
                id: pin.agent,
                node: pin.node.clone(),
                origin_hub: pin.origin_hub.clone(),
                persistent: false,
                generated: pin.generated,
                lifecycle: Lifecycle::Active,
                created_ms: pin.created_ms,
                seen_ms: pin.seen_ms,
            },
        );
        self.aliases.insert(
            pin.alias.clone(),
            vec![AliasBinding {
                alias: pin.alias.clone(),
                generation: 1,
                agent: pin.agent,
                requires_agent_id: false,
                bound_ms: pin.created_ms,
                retired_ms: None,
            }],
        );
        Ok(())
    }

    fn touch(&mut self, agent: &AgentId, seen_ms: u64) -> Result<(), String> {
        if let Some(agent) = self.agents.get_mut(agent) {
            agent.seen_ms = seen_ms;
        }
        Ok(())
    }

    fn holder(&mut self, agent: &AgentId) -> Result<Option<SessionId>, String> {
        Ok(self.holders.get(agent).copied())
    }

    fn hold(&mut self, agent: &AgentId, session: SessionId) -> Result<(), String> {
        if self.agents.contains_key(agent) {
            self.holders.insert(*agent, session);
        }
        Ok(())
    }

    fn held_by(&mut self, session: SessionId) -> Result<Vec<AgentPin>, String> {
        let agents: Vec<AgentId> = self
            .holders
            .iter()
            .filter_map(|(agent, holder)| (*holder == session).then_some(*agent))
            .collect();
        let mut pins = Vec::new();
        for agent in agents {
            if let Some(alias) = self.alias(&agent)? {
                pins.extend(self.pin(&alias)?);
            }
        }
        Ok(pins)
    }

    fn prune(&mut self, seen_before_ms: u64) -> Result<usize, String> {
        let before = self.agents.len();
        let queue = &self.queue;
        self.agents.retain(|id, agent| {
            agent.persistent
                || !agent.generated
                || agent.seen_ms >= seen_before_ms
                || queue.values().any(|queued| queued.mail.agent == *id)
                || self
                    .aliases
                    .values()
                    .flatten()
                    .any(|binding| binding.agent == *id && binding.retired_ms.is_some())
        });
        self.aliases.retain(|_, bindings| {
            bindings.retain(|binding| self.agents.contains_key(&binding.agent));
            !bindings.is_empty()
        });
        self.holders
            .retain(|agent, _| self.agents.contains_key(agent));
        Ok(before - self.agents.len())
    }

    fn queued_id(
        &mut self,
        agent: &AgentId,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<i64>, String> {
        Ok(self.queue.values().find_map(|queued| {
            (queued.mail.agent == *agent
                && queued.mail.sender_route == sender_route
                && queued.mail.message_id == message_id)
                .then_some(queued.id)
        }))
    }

    fn enqueue(&mut self, mail: &NewMail) -> Result<i64, String> {
        if let Some(id) = self.queued_id(&mail.agent, &mail.sender_route, &mail.message_id)? {
            return Ok(id);
        }
        #[cfg(test)]
        if self.full {
            return Err(HUB_STORE.into());
        }
        if let Some(stamp) = &mail.chain {
            self.link(&MailLink {
                recipient: LinkRecipient::Agent(mail.agent),
                sender_route: mail.sender_route.clone(),
                message_id: mail.message_id.clone(),
                stamp: stamp.clone(),
                created_ms: mail.created_ms,
            })?;
        }
        self.next_id += 1;
        self.queue.insert(
            self.next_id,
            QueuedMail {
                id: self.next_id,
                mail: mail.clone(),
                attempts: 0,
                admission: None,
                problem: None,
            },
        );
        Ok(self.next_id)
    }

    fn replace(&mut self, id: i64, message_id: &str, delivery: &str) -> Result<bool, String> {
        let Some(row) = self
            .queue
            .get_mut(&id)
            .filter(|row| row.admission.is_none())
        else {
            return Ok(false);
        };
        row.mail.message_id = message_id.to_owned();
        row.mail.delivery = delivery.to_owned();
        row.attempts = 0;
        row.problem = None;
        let mail = row.mail.clone();
        if let Some(stamp) = mail.chain {
            self.link(&MailLink {
                recipient: LinkRecipient::Agent(mail.agent),
                sender_route: mail.sender_route,
                message_id: mail.message_id,
                stamp,
                created_ms: mail.created_ms,
            })?;
        }
        Ok(true)
    }

    fn queued(&mut self, agent: &AgentId) -> Result<Vec<QueuedMail>, String> {
        Ok(self
            .queue
            .values()
            .filter(|queued| queued.mail.agent == *agent)
            .cloned()
            .collect())
    }

    fn queued_row(&mut self, id: i64) -> Result<Option<QueuedMail>, String> {
        Ok(self.queue.get(&id).cloned())
    }

    fn attempted(&mut self, id: i64) -> Result<(), String> {
        if let Some(queued) = self.queue.get_mut(&id) {
            queued.attempts += 1;
        }
        Ok(())
    }

    fn unattempted(&mut self, id: i64) -> Result<(), String> {
        if let Some(queued) = self.queue.get_mut(&id) {
            queued.attempts = queued.attempts.saturating_sub(1);
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn delete(&mut self, id: i64) -> Result<(), String> {
        self.queue.remove(&id);
        Ok(())
    }

    fn mark_admitted(&mut self, id: i64, admission: &StoredAdmission) -> Result<bool, String> {
        let Some(row) = self.queue.get_mut(&id) else {
            return Ok(false);
        };
        row.admission = Some(admission.clone());
        row.problem = None;
        Ok(true)
    }

    fn settle(&mut self, token: &SettlementToken, now_ms: u64) -> Result<Settlement, String> {
        match self.queue.get(&token.row) {
            None => {
                return Ok(
                    if self.outcomes.get(&token.row).is_some_and(|outcome| {
                        outcome.agent == token.agent && outcome.kind == OutcomeKind::Settled
                    }) {
                        Settlement::AlreadySettled
                    } else {
                        Settlement::Unknown
                    },
                );
            }
            Some(row) if row.mail.agent != token.agent => return Ok(Settlement::Mismatch),
            Some(row) if row.admission.is_none() => return Ok(Settlement::NotAdmitted),
            Some(row)
                if row
                    .admission
                    .as_ref()
                    .is_some_and(|admission| admission.token != token.nonce) =>
            {
                return Ok(Settlement::Mismatch);
            }
            Some(_) => {}
        }
        self.finish(token.row, OutcomeKind::Settled, None, now_ms);
        Ok(Settlement::Settled)
    }

    fn reject(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, String> {
        Ok(self.finish(id, OutcomeKind::Rejected, Some(reason), now_ms))
    }

    fn dead_letter(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, String> {
        Ok(self.finish(id, OutcomeKind::DeadLettered, Some(reason), now_ms))
    }

    fn note_problem(&mut self, id: i64, reason: &str) -> Result<bool, String> {
        let Some(row) = self
            .queue
            .get_mut(&id)
            .filter(|row| row.admission.is_none())
        else {
            return Ok(false);
        };
        let news = row.problem.as_deref() != Some(reason);
        row.problem = Some(reason.into());
        Ok(news)
    }

    fn outcome(&mut self, id: i64) -> Result<Option<MailOutcome>, String> {
        Ok(self.outcomes.get(&id).cloned())
    }

    fn inbox(&mut self, query: &InboxQuery) -> Result<InboxPage, String> {
        Ok(self.inbox_page(query))
    }

    fn expire(&mut self, now_ms: u64) -> Result<usize, String> {
        Ok(self.expire_rows(now_ms))
    }

    fn prune_chains(&mut self, now_ms: u64) -> Result<(), String> {
        let links_from = now_ms.saturating_sub(LINK_RETENTION_MS);
        self.links.retain(|_, link| link.created_ms >= links_from);
        let chains_from = now_ms.saturating_sub(CHAIN_RETENTION_MS);
        self.chains.retain(|_, chain| chain.root_ms >= chains_from);
        Ok(())
    }

    fn counts(&mut self, agent: &AgentId) -> Result<MailCounts, String> {
        Ok(MailCounts {
            agent: self
                .queue
                .values()
                .filter(|queued| queued.mail.agent == *agent)
                .count(),
            total: self.queue.len(),
        })
    }

    fn link(&mut self, link: &MailLink) -> Result<(), String> {
        self.open_chain(&link.stamp.chain_id, link.created_ms);
        self.links
            .entry((
                link.recipient.clone(),
                link.sender_route.clone(),
                link.message_id.clone(),
            ))
            .or_insert_with(|| link.clone());
        Ok(())
    }

    fn linked(
        &mut self,
        recipient: &LinkRecipient,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<MailLink>, String> {
        Ok(self
            .links
            .get(&(recipient.clone(), sender_route.into(), message_id.into()))
            .cloned())
    }

    fn delivered(&mut self, sender_route: &str, message_id: &str) -> Result<bool, String> {
        Ok(self
            .links
            .values()
            .any(|link| link.sender_route == sender_route && link.message_id == message_id))
    }

    fn chain(&mut self, chain_id: &str) -> Result<Option<Chain>, String> {
        Ok(self.chains.get(chain_id).cloned())
    }

    fn stop_chain(&mut self, chain_id: &str, reason: &str) -> Result<bool, String> {
        let Some(Chain {
            stopped: stopped @ None,
            ..
        }) = self.chains.get_mut(chain_id)
        else {
            return Ok(false);
        };
        *stopped = Some(reason.into());
        Ok(true)
    }

    fn root_token(&mut self, chain_id: &str, token: &str, now_ms: u64) -> Result<(), String> {
        self.open_chain(chain_id, now_ms)
            .root_token
            .get_or_insert_with(|| token.to_owned());
        Ok(())
    }

    fn report(&mut self, report: &SpendReport, now_ms: u64) -> Result<Charge, String> {
        Ok(self.charge(report, now_ms))
    }

    fn agent_spend(&mut self, agent: &AgentId, day: u64) -> Result<Spend, String> {
        Ok(self
            .agent_spend
            .get(&(*agent, day))
            .cloned()
            .unwrap_or_default())
    }

    fn token_spend(&mut self, token: &str, day: u64) -> Result<Spend, String> {
        Ok(self
            .token_spend
            .get(&(token.to_owned(), day))
            .cloned()
            .unwrap_or_default())
    }

    fn token_limit(&mut self, token: &str) -> Result<Option<u64>, String> {
        Ok(self.token_limits.get(token).copied())
    }

    fn dead_letter_chain(
        &mut self,
        chain_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<Vec<i64>, String> {
        let ids: Vec<i64> = self
            .queue
            .values()
            .filter(|row| {
                row.admission.is_none()
                    && row
                        .mail
                        .chain
                        .as_ref()
                        .is_some_and(|chain| chain.chain_id == chain_id)
            })
            .map(|row| row.id)
            .collect();
        for id in &ids {
            self.finish(*id, OutcomeKind::DeadLettered, Some(reason), now_ms);
        }
        Ok(ids)
    }

    fn waiting(&mut self) -> Result<Vec<AgentPin>, String> {
        Ok(self.waiting_pins())
    }

    fn paused(&mut self) -> Result<bool, String> {
        Ok(self.paused)
    }

    fn set_paused(&mut self, paused: bool) -> Result<(), String> {
        self.paused = paused;
        Ok(())
    }
    fn subscribers(&mut self) -> Result<Vec<Subscriber>, String> {
        Ok(self
            .agents
            .values()
            .filter(|agent| agent.persistent && agent.lifecycle != Lifecycle::Retired)
            .filter_map(|agent| {
                let binding =
                    self.aliases.values().flatten().find(|binding| {
                        binding.agent == agent.id && binding.retired_ms.is_none()
                    })?;
                Some(Subscriber {
                    agent: agent.id,
                    alias: binding.alias.clone(),
                    subscriptions: self
                        .revisions
                        .get(&agent.id)?
                        .definition
                        .subscriptions
                        .clone(),
                })
            })
            .collect())
    }
}

#[derive(Clone)]
pub struct RouterOptions {
    pub clock: MailClock,
    pub forward_timeout: MailTimer,
    pub drain_retry: MailTimer,
    pub until: MailDeadline,
    pub max_sends_per_minute: usize,
    pub max_node_sends_per_minute: usize,
    pub max_recipient_sends_per_minute: usize,
    /// This hub run, which owns the retry keys its attempts reserve.
    pub run: Arc<str>,
}

impl Default for RouterOptions {
    fn default() -> Self {
        Self {
            clock: Arc::new(wall_ms),
            forward_timeout: timer(FORWARD_TIMEOUT),
            drain_retry: timer(DRAIN_RETRY_DELAY),
            until: Arc::new(|deadline| {
                let after = Duration::from_millis(deadline.saturating_sub(wall_ms()));
                Box::pin(async move {
                    Timer::after(after).await;
                })
            }),
            max_sends_per_minute: MAX_SENDS_PER_MINUTE,
            max_node_sends_per_minute: MAX_NODE_SENDS_PER_MINUTE,
            max_recipient_sends_per_minute: MAX_RECIPIENT_SENDS_PER_MINUTE,
            run: process_run().into(),
        }
    }
}

/// Counts a send at `now` against `limit` sends a minute, unless `sends`
/// holds that many already.
fn take_send(sends: &mut VecDeque<u64>, now: u64, limit: usize) -> bool {
    let window = now.saturating_sub(SEND_WINDOW.as_millis() as u64);
    while sends.front().is_some_and(|&sent| sent <= window) {
        sends.pop_front();
    }
    if sends.len() >= limit {
        return false;
    }
    sends.push_back(now);
    true
}

/// [`take_send`] for `key` in `rates`, which drops keys with no send in the
/// last minute once it holds too many.
fn take_keyed_send(
    rates: &mut HashMap<String, VecDeque<u64>>,
    key: &str,
    now: u64,
    limit: usize,
) -> bool {
    if rates.len() >= MAX_RATE_KEYS {
        let window = now.saturating_sub(SEND_WINDOW.as_millis() as u64);
        rates.retain(|_, sends| sends.back().is_some_and(|&sent| sent > window));
    }
    take_send(rates.entry(key.to_owned()).or_default(), now, limit)
}

fn timer(after: Duration) -> MailTimer {
    Arc::new(move || {
        Box::pin(async move {
            Timer::after(after).await;
        })
    })
}

pub struct MailRouter<S: MailStore>(Arc<Router<S>>);

/// The one live session the hub grants an alias to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owner {
    endpoint: u64,
    session: SessionId,
    /// The endpoint's roster shows it; until then a claim reserved it.
    listed: bool,
}

/// Why the hub did not grant an alias.
enum Refusal {
    /// Pinned to another machine or held by another live session there,
    /// whose label it names.
    Held(String),
    /// Another session has it since a move between spaces. This one has the
    /// name it holds instead.
    Numbered(String),
    Store(String),
    Policy(&'static str),
}

impl Refusal {
    fn reason(self) -> String {
        match self {
            Self::Policy(reason) => reason.into(),
            Self::Held(holder) => format!("{ALIAS_HELD} {holder}"),
            Self::Numbered(name) => format!("{ALIAS_NUMBERED} {name}"),
            Self::Store(error) => {
                warn!(%error, "messaging name not claimed");
                HUB_STORE.into()
            }
        }
    }
}

impl<S: MailStore> Clone for MailRouter<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

struct Router<S> {
    hub: SenderNode,
    options: RouterOptions,
    history: Option<HubHistory>,
    state: Mutex<RouterState<S>>,
    /// Notified when a commission gains a deadline or may have lost its
    /// request, or the router goes.
    deadlines: Arc<Event>,
}

impl<S> Drop for Router<S> {
    fn drop(&mut self) {
        self.deadlines.notify(usize::MAX);
    }
}

struct RouterState<S> {
    store: S,
    /// The router's own.
    deadlines: Arc<Event>,
    /// The space tree as last read, current while the store names its revision.
    tree: Arc<SpaceTree>,
    endpoints: BTreeMap<u64, Endpoint>,
    next_endpoint: u64,
    /// Agents whose queue a task forwards.
    draining: HashSet<AgentId>,
    /// Senders waiting on a queued row, by row.
    waiters: HashMap<i64, (AgentId, flume::Sender<SendReceipt>)>,
    /// The session each live alias is granted to.
    owners: HashMap<String, Owner>,
    offered: HashMap<i64, Owner>,
    wakes: wake::Wakes,
    /// The owner paused mail: the hub queues it, and wakes and drains nothing.
    paused: bool,
    /// Send times by sending machine.
    node_sends: HashMap<String, VecDeque<u64>>,
    /// Send times by recipient agent, or route for a session that is none.
    recipient_sends: HashMap<String, VecDeque<u64>>,
    /// When guidance last interrupted the assignee of each unfinished commission.
    interrupts: HashMap<CommissionId, u64>,
}

struct Endpoint {
    node: SenderNode,
    /// Whether it runs on this machine, whose sessions the hub's database keeps.
    own: bool,
    host: Option<String>,
    /// The roster as the instance told it.
    reported: Vec<PeerInfo>,
    /// The reported sessions the hub knows a space for, each with that space.
    roster: Vec<PeerInfo>,
    /// The revision of the space tree `roster` follows.
    space_revision: Option<u64>,
    /// Handles in the roster the hub granted to another session, as last told.
    conflicts: HashSet<String>,
    source: Option<RosterSource>,
    /// Whether the hub lets its owner change the memberships of this
    /// instance's sessions, asked each time it would.
    control: Option<ControlGate>,
    outbound: flume::Sender<MailFrame>,
    forwards: HashMap<u64, PendingForward>,
    /// The owner's reviews, decisions and membership changes asked of the
    /// node, by frame id.
    asks: HashMap<u64, flume::Sender<MailFrame>>,
    next_forward: u64,
    sends: VecDeque<u64>,
}

/// One instance's mail channel at the hub. Dropping it unlinks the instance.
pub struct MailConnection<S: MailStore> {
    router: MailRouter<S>,
    endpoint: u64,
}

/// A delivery handed to an endpoint, awaiting its receipt.
struct Forward {
    endpoint: u64,
    id: u64,
    message_id: String,
    answer: flume::Receiver<SendReceipt>,
}

struct PendingForward {
    answer: flume::Sender<SendReceipt>,
    message_id: String,
    settlement: Option<SettlementToken>,
}

/// Where a drain's next step through an alias's queue left it.
enum Next {
    /// `row`, which `sender` sent, went to the alias's holder.
    Offered {
        row: i64,
        sender: String,
        forward: Forward,
    },
    /// What is left waits for senders the holder could not take mail from.
    Deferred,
    /// The drain ended: nothing is left, or nothing reaches the holder.
    Ended,
}

enum QueueRefusal {
    Full,
    Store(String),
    Policy(&'static str),
    RateLimited(&'static str),
    Refused(String),
}

impl From<&'static str> for QueueRefusal {
    fn from(reason: &'static str) -> Self {
        Self::Policy(reason)
    }
}

impl From<SpaceError> for QueueRefusal {
    fn from(error: SpaceError) -> Self {
        let reason = error.to_string();
        match error {
            SpaceError::Storage(_) => Self::Store(reason),
            _ => Self::Refused(reason),
        }
    }
}

impl QueueRefusal {
    /// The answer to the sender of `message_id` to `target`.
    fn answer(self, message_id: &str, target: &str) -> Admission {
        let answer =
            |status: &str, reason: &str| Admission::Answer(receipt(status, message_id, reason));
        match self {
            Self::Full => answer(STATUS_REFUSED, HUB_FULL),
            Self::Policy(reason) => answer(STATUS_REFUSED, reason),
            Self::RateLimited(reason) => answer(STATUS_RATE_LIMITED, reason),
            Self::Refused(reason) => answer(STATUS_REFUSED, &reason),
            Self::Store(error) => {
                warn!(%error, target, "mail not routed");
                Admission::Failed(receipt(STATUS_UNAVAILABLE, message_id, HUB_STORE))
            }
        }
    }
}

/// The chain `delivery` starts, named after it, so every recipient of one
/// publication shares it and a retry finds it again.
fn root(delivery: &Delivery) -> ChainStamp {
    let digest = Sha256::digest(MessageKey::of(delivery).to_string().as_bytes());
    ChainStamp {
        chain_id: format!(
            "{CHAIN_PREFIX}{}",
            hex_encode(&digest[..CHAIN_DIGEST_BYTES])
        ),
        hop: 0,
    }
}

/// The opaque id of the live registration `route` names, which its host
/// incarnation, session and generation all set, so a restart or a new
/// registration of the session gets another. It never tells the route.
pub(super) fn instance_id(route: &Route) -> String {
    let digest = Sha256::digest(route.target().as_bytes());
    format!(
        "{INSTANCE_PREFIX}{}",
        hex_encode(&digest[..INSTANCE_DIGEST_BYTES])
    )
}

enum Admission {
    Answer(SendReceipt),
    /// The hub's store failed, with the receipt the sender gets.
    Failed(SendReceipt),
    Forward(Forward),
    Queued {
        pin: AgentPin,
        row: i64,
        message_id: String,
        waiter: flume::Receiver<SendReceipt>,
        drain: bool,
    },
}

fn receipt(status: &str, message_id: &str, reason: &str) -> SendReceipt {
    SendReceipt::new(status, message_id, Some(reason))
}

fn final_receipt(receipt: &SendReceipt, message_id: &str) -> bool {
    receipt.message_id == message_id
        && matches!(
            receipt.status.as_str(),
            STATUS_DELIVERED | STATUS_QUEUED | STATUS_HELD | STATUS_REFUSED | STATUS_RATE_LIMITED
        )
}

/// Whether queued mail stays queued after its recipient's `receipt`: the
/// recipient was rate limited or full, or its session went before it could
/// take the mail, which the alias's next session may.
fn retryable(receipt: &SendReceipt) -> bool {
    match receipt.status.as_str() {
        STATUS_RATE_LIMITED => true,
        STATUS_REFUSED => matches!(receipt.reason.as_deref(), Some(STALE_TARGET | CLOSED)),
        _ => false,
    }
}

/// Whether `peer` is one of `host`'s messaging sessions, as a roster may list it.
fn rosterable(host: &str, peer: &PeerInfo) -> bool {
    Route::parse(&peer.target)
        .is_ok_and(|route| route.host == host && route.session == peer.session_id)
        && peer.handle.as_deref().is_none_or(valid_handle)
}

fn join(tasks: Vec<MailTask>) -> Option<MailTask> {
    tasks.into_iter().reduce(|left, right| {
        Box::pin(async move {
            future::zip(left, right).await;
        })
    })
}

impl<S: MailStore> MailRouter<S> {
    /// A router for the hub `hub`, which pins aliases as their origin. It
    /// refuses senders outside every session, having no history to record
    /// their mail in.
    pub fn new(store: S, hub: SenderNode, options: RouterOptions) -> Self {
        Self::build(store, hub, options, None)
    }

    /// A router that also takes mail from outside every session and answers
    /// [`MailCommand`]s, recording into and reading from `history`.
    pub fn with_history(
        store: S,
        hub: SenderNode,
        options: RouterOptions,
        history: HubHistory,
    ) -> Self {
        Self::build(store, hub, options, Some(history))
    }

    fn build(
        mut store: S,
        hub: SenderNode,
        options: RouterOptions,
        history: Option<HubHistory>,
    ) -> Self {
        let paused = store.paused().unwrap_or_else(|error| {
            warn!(%error, "mail pause switch not read");
            false
        });
        let watches = history.is_some();
        let deadlines = Arc::new(Event::new());
        let router = Arc::new(Router {
            hub,
            options,
            history,
            deadlines: Arc::clone(&deadlines),
            state: Mutex::new(RouterState {
                store,
                deadlines,
                tree: Arc::default(),
                endpoints: BTreeMap::new(),
                next_endpoint: 0,
                draining: HashSet::new(),
                waiters: HashMap::new(),
                owners: HashMap::new(),
                offered: HashMap::new(),
                wakes: wake::Wakes::default(),
                paused,
                node_sends: HashMap::new(),
                recipient_sends: HashMap::new(),
                interrupts: HashMap::new(),
            }),
        });
        if watches {
            commission::watch_deadlines(Arc::downgrade(&router));
        }
        Self(router)
    }

    pub fn paused(&self) -> bool {
        lock(&self.0.state).paused
    }

    /// Pauses or resumes mail. While paused the hub queues mail and wakes
    /// and drains nothing; resuming answers the drain of every agent with
    /// mail waiting.
    pub fn set_paused(&self, paused: bool) -> Result<Option<MailTask>, String> {
        {
            let mut state = lock(&self.0.state);
            state.store.set_paused(paused)?;
            state.paused = paused;
        }
        if paused {
            return Ok(None);
        }
        self.offer_waiting()
    }

    pub fn hub(&self) -> &SenderNode {
        &self.0.hub
    }

    /// Expires the mail past its expiry by `now_ms`, which sends, drains and
    /// inbox reads otherwise do only as they pass, and drops the names,
    /// links, chains and spend records past their retention.
    pub fn sweep(&self, now_ms: u64) {
        let mut state = lock(&self.0.state);
        state.expire(now_ms);
        state.prune_pins(now_ms);
        if let Err(error) = state.store.prune_chains(now_ms) {
            warn!(%error, "mail chains not pruned");
        }
    }

    pub fn inbox(&self, query: &InboxQuery) -> Result<InboxPage, String> {
        let mut state = lock(&self.0.state);
        state.expire((self.0.options.clock)());
        state.store.inbox(query)
    }

    /// Links an instance on the machine `node`, which says hello first. The
    /// hub's frames for it arrive on the receiver.
    pub fn connect(&self, node: SenderNode) -> (MailConnection<S>, flume::Receiver<MailFrame>) {
        self.connect_with(node, None, None)
    }

    /// [`Self::connect`] for an instance whose sessions' memberships the
    /// hub's owner may change while `control` says the hub grants it.
    pub fn connect_controlled(
        &self,
        node: SenderNode,
        control: ControlGate,
    ) -> (MailConnection<S>, flume::Receiver<MailFrame>) {
        self.connect_with(node, None, Some(control))
    }

    fn connect_with(
        &self,
        node: SenderNode,
        source: Option<RosterSource>,
        control: Option<ControlGate>,
    ) -> (MailConnection<S>, flume::Receiver<MailFrame>) {
        let (outbound, frames) = flume::bounded(MAIL_BACKLOG);
        let mut state = lock(&self.0.state);
        let endpoint = state.next_endpoint;
        state.next_endpoint += 1;
        state.endpoints.insert(
            endpoint,
            Endpoint {
                own: node.id == self.0.hub.id,
                node,
                host: None,
                reported: Vec::new(),
                roster: Vec::new(),
                space_revision: None,
                conflicts: HashSet::new(),
                source,
                control,
                outbound,
                forwards: HashMap::new(),
                asks: HashMap::new(),
                next_forward: 0,
                sends: VecDeque::new(),
            },
        );
        (
            MailConnection {
                router: self.clone(),
                endpoint,
            },
            frames,
        )
    }
}

impl<S: MailStore> MailConnection<S> {
    /// Handles one frame from the node. A returned task finishes the work,
    /// forwards and answers included, and must run concurrently with later
    /// frames, since a forward may wait on this very channel. An error is a
    /// protocol violation that closes the channel.
    pub fn receive(&self, frame: MailFrame) -> Result<Option<MailTask>, MailError> {
        let router = &self.router.0;
        match frame {
            MailFrame::Hello { host } => router.hello(self.endpoint, host).map(|()| None),
            MailFrame::Roster { mut peers, spaces } => {
                for peer in &mut peers {
                    peer.space = spaces.get(&peer.session_id).copied();
                }
                let drains = {
                    let mut state = lock(&router.state);
                    let now = (router.options.clock)();
                    state.helloed(self.endpoint)?;
                    if state.endpoints[&self.endpoint].source.is_some() {
                        return Ok(None);
                    }
                    state.apply_roster(self.endpoint, peers, now, &router.hub)
                };
                Ok(self.router.drains(drains))
            }
            MailFrame::List { id, viewer } => {
                let tasks = self.router.refresh();
                let (peers, asleep, host, outbound) = {
                    let mut state = lock(&router.state);
                    state.helloed(self.endpoint)?;
                    let own = state.is_own(self.endpoint);
                    let viewer = match viewer {
                        Some((session, reported)) => state.space_of(own, session, reported),
                        None => Some(GENERAL),
                    };
                    let (peers, registered) = viewer
                        .map(|space| state.directory(space))
                        .unwrap_or_default();
                    (
                        peers,
                        registered,
                        state.wakes.host().cloned(),
                        state.endpoints[&self.endpoint].outbound.clone(),
                    )
                };
                let asleep = directory::reached(asleep, host.as_ref());
                outbound
                    .try_send(directory::directory_frame(id, peers, asleep))
                    .map_err(|_| MailError::Protocol(NODE_BACKLOG))?;
                Ok(join(tasks))
            }
            MailFrame::Send {
                id,
                target,
                delivery,
                key,
            } if router.history.is_some() => {
                let mut tasks = self.router.refresh();
                tasks.push(match key {
                    Some(key) => self.send_keyed(id, target, *delivery, key)?,
                    None => self.send_recorded(id, target, *delivery)?,
                });
                Ok(join(tasks))
            }
            MailFrame::Send {
                id,
                target,
                delivery,
                ..
            } => {
                let mut tasks = self.router.refresh();
                let (admission, outbound) = {
                    let mut state = lock(&router.state);
                    state.helloed(self.endpoint)?;
                    let now = (router.options.clock)();
                    let admission =
                        state.admit(self.endpoint, &target, *delivery, now, &router.options);
                    (admission, state.endpoints[&self.endpoint].outbound.clone())
                };
                tasks.push(Arc::clone(router).answer(id, admission, outbound));
                Ok(join(tasks))
            }
            MailFrame::Receipt { id, receipt } => {
                let mut state = lock(&router.state);
                state.helloed(self.endpoint)?;
                if let Some(pending) = state
                    .endpoints
                    .get_mut(&self.endpoint)
                    .and_then(|endpoint| endpoint.forwards.remove(&id))
                {
                    if final_receipt(&receipt, &pending.message_id)
                        && !retryable(&receipt)
                        && let Some(token) = pending.settlement
                    {
                        if !state
                            .offered
                            .get(&token.row)
                            .is_some_and(|owner| owner.endpoint == self.endpoint)
                        {
                            return Ok(None);
                        }
                        let now = (router.options.clock)();
                        let stored = if receipt.status == STATUS_REFUSED {
                            state.store.reject(
                                token.row,
                                receipt.reason.as_deref().unwrap_or(INVALID_MAIL),
                                now,
                            )
                        } else {
                            let status = match receipt.status.as_str() {
                                STATUS_DELIVERED => AdmissionStatus::Delivered,
                                STATUS_HELD => AdmissionStatus::Held,
                                _ => AdmissionStatus::Queued,
                            };
                            state.store.mark_admitted(
                                token.row,
                                &StoredAdmission {
                                    status,
                                    token: token.nonce,
                                    admitted_ms: now,
                                },
                            )
                        };
                        if let Err(error) = stored {
                            warn!(%error, "mail admission not stored");
                            return Ok(None);
                        }
                        if receipt.status == STATUS_REFUSED {
                            state.offered.remove(&token.row);
                            state.deadlines.notify(usize::MAX);
                        }
                    }
                    let _ = pending.answer.try_send(receipt);
                }
                Ok(None)
            }
            MailFrame::Settle { id, token, outcome } => {
                let mut state = lock(&router.state);
                state.helloed(self.endpoint)?;
                let refusal = state
                    .settle_delivery(self.endpoint, &token, &outcome, (router.options.clock)())
                    .err();
                state.endpoints[&self.endpoint]
                    .outbound
                    .try_send(MailFrame::Settled { id, refusal })
                    .map_err(|_| MailError::Protocol(NODE_BACKLOG))?;
                Ok(None)
            }
            MailFrame::Spent { id, spend } => {
                let mut state = lock(&router.state);
                state.helloed(self.endpoint)?;
                let refusal = state
                    .charge(self.endpoint, spend, (router.options.clock)())
                    .err();
                state.endpoints[&self.endpoint]
                    .outbound
                    .try_send(MailFrame::Charged { id, refusal })
                    .map_err(|_| MailError::Protocol(NODE_BACKLOG))?;
                Ok(None)
            }
            MailFrame::Claim {
                space,
                id,
                session,
                handle,
            } => {
                let tasks = self.router.refresh();
                let mut state = lock(&router.state);
                state.helloed(self.endpoint)?;
                let own = state.is_own(self.endpoint);
                let refusal = match parse_handle(&handle) {
                    Ok(handle) => {
                        let now = (router.options.clock)();
                        state
                            .space_of(own, session, space.unwrap_or(GENERAL))
                            .ok_or_else(|| NOT_ATTESTED.to_owned())
                            .and_then(|space| {
                                state.claim(
                                    self.endpoint,
                                    (session, &scoped(space, &handle)),
                                    false,
                                    now,
                                    &router.hub,
                                )
                            })
                            .err()
                    }
                    Err(refusal) => Some(refusal),
                };
                state.endpoints[&self.endpoint]
                    .outbound
                    .try_send(MailFrame::Claimed { id, refusal })
                    .map_err(|_| MailError::Protocol(NODE_BACKLOG))?;
                drop(state);
                Ok(join(tasks))
            }
            MailFrame::Command { id, command } => {
                let (node, outbound) = {
                    let state = lock(&router.state);
                    state.helloed(self.endpoint)?;
                    let endpoint = &state.endpoints[&self.endpoint];
                    (endpoint.node.clone(), endpoint.outbound.clone())
                };
                let router = self.router.clone();
                Ok(Some(Box::pin(async move {
                    let mut answer = router.command(node, *command).await;
                    answer.fit(id);
                    let answer = Box::new(answer);
                    let _ = outbound.send_async(MailFrame::Answer { id, answer }).await;
                })))
            }
            MailFrame::Work { id, route, op } => self.work(id, &route, *op),
            MailFrame::Recall { id, route, read } => self.recall(id, &route, *read),
            MailFrame::Note { route, note } => self.note(&route, *note).map(|()| None),
            MailFrame::Admitted {
                token,
                status,
                reason,
            } => {
                let mut state = lock(&router.state);
                state.helloed(self.endpoint)?;
                let now = (router.options.clock)();
                state.readmit(self.endpoint, &token, &status, reason.as_deref(), now);
                Ok(None)
            }
            MailFrame::Publish { id, delivery, key } => self.publish(id, *delivery, key),
            MailFrame::Commission { id, route, op } => self.commission(id, &route, *op),
            answer @ (MailFrame::Reviewed { id, .. }
            | MailFrame::Decided { id, .. }
            | MailFrame::Controlled { id, .. }) => {
                let mut state = lock(&router.state);
                state.helloed(self.endpoint)?;
                if let Some(asked) = state
                    .endpoints
                    .get_mut(&self.endpoint)
                    .and_then(|endpoint| endpoint.asks.remove(&id))
                {
                    let _ = asked.try_send(answer);
                }
                Ok(None)
            }
            MailFrame::Welcome { .. }
            | MailFrame::Conflict { .. }
            | MailFrame::Peers { .. }
            | MailFrame::Sent { .. }
            | MailFrame::Deliver { .. }
            | MailFrame::Claimed { .. }
            | MailFrame::Answer { .. }
            | MailFrame::Review { .. }
            | MailFrame::Decide { .. }
            | MailFrame::Control { .. }
            | MailFrame::Settled { .. }
            | MailFrame::Charged { .. }
            | MailFrame::Worked { .. }
            | MailFrame::Recalled { .. }
            | MailFrame::Published { .. }
            | MailFrame::Commissioned { .. }
            | MailFrame::Revoke { .. } => Err(MailError::Protocol(HUB_FRAME)),
        }
    }
}

impl<S: MailStore> Drop for MailConnection<S> {
    /// Unlinks the instance and passes each alias it held to a session
    /// waiting for it, whose mail drains on the next send to it.
    fn drop(&mut self) {
        let mut state = lock(&self.router.0.state);
        state.endpoints.remove(&self.endpoint);
        state
            .offered
            .retain(|_, owner| owner.endpoint != self.endpoint);
        let released: Vec<String> = state
            .owners
            .iter()
            .filter(|(_, owner)| owner.endpoint == self.endpoint)
            .map(|(alias, _)| alias.clone())
            .collect();
        for alias in released {
            state.owners.remove(&alias);
            state.promote(&alias);
        }
    }
}

impl<S: MailStore> MailRouter<S> {
    fn refresh(&self) -> Vec<MailTask> {
        self.0.refresh()
    }

    fn drains(&self, pins: Vec<AgentPin>) -> Option<MailTask> {
        self.0.drains(pins)
    }
}

impl<S: MailStore> Router<S> {
    /// Reads the roster of every instance in this process, outside the lock,
    /// since a host dropped meanwhile unlinks itself.
    fn refresh(self: &Arc<Self>) -> Vec<MailTask> {
        let router = self;
        let sources: Vec<(u64, RosterSource)> = lock(&router.state)
            .endpoints
            .iter()
            .filter(|(_, endpoint)| endpoint.host.is_some())
            .filter_map(|(&id, endpoint)| Some((id, endpoint.source.clone()?)))
            .collect();
        let rosters: Vec<(u64, Vec<PeerInfo>)> = sources
            .into_iter()
            .map(|(id, source)| (id, source().unwrap_or_default()))
            .collect();
        let now = (router.options.clock)();
        let mut state = lock(&router.state);
        let mut drains = Vec::new();
        let revision = state.tree().ok().map(|tree| tree.revision());
        let outdated: Vec<_> = state
            .endpoints
            .iter()
            .filter(|(_, linked)| linked.source.is_none() && linked.space_revision != revision)
            .map(|(&id, linked)| (id, linked.reported.clone()))
            .collect();
        for (id, peers) in rosters.into_iter().chain(outdated) {
            drains.extend(state.apply_roster(id, peers, now, &router.hub));
        }
        drop(state);
        self.drains(drains).into_iter().collect()
    }

    fn drains(self: &Arc<Self>, pins: Vec<AgentPin>) -> Option<MailTask> {
        join(
            pins.into_iter()
                .map(|pin| Arc::clone(self).drain(pin))
                .collect(),
        )
    }
}

impl<S: MailStore> Router<S> {
    /// Welcomes `endpoint`'s instance as `host`, telling it whether the hub
    /// lets its owner change its sessions' memberships, which the instance
    /// then holds the hub to. The grant is read outside the router's lock.
    fn hello(&self, endpoint: u64, host: String) -> Result<(), MailError> {
        let gate = lock(&self.state)
            .endpoints
            .get(&endpoint)
            .and_then(|linked| linked.control.clone());
        let control = gate.is_some_and(|granted| granted());
        let mut state = lock(&self.state);
        if state.endpoints[&endpoint].host.is_some() {
            return Err(MailError::Protocol(HELLO_TWICE));
        }
        if !valid_token(&host) {
            return Err(MailError::Protocol(INVALID_HOST));
        }
        if state
            .endpoints
            .values()
            .any(|linked| linked.host.as_deref() == Some(&host))
        {
            return Err(MailError::Protocol(HOST_LINKED));
        }
        state.prune_pins((self.options.clock)());
        let linked = state
            .endpoints
            .get_mut(&endpoint)
            .ok_or(MailError::Protocol(HELLO_FIRST))?;
        linked.host = Some(host);
        linked
            .outbound
            .try_send(MailFrame::Welcome {
                node: linked.node.id.clone(),
                label: linked.node.label.clone(),
                control,
            })
            .map_err(|_| MailError::Protocol(NODE_BACKLOG))
    }

    /// Answers the send `id` once `admission` settles.
    fn answer(
        self: Arc<Self>,
        id: u64,
        admission: Admission,
        outbound: flume::Sender<MailFrame>,
    ) -> MailTask {
        Box::pin(async move {
            let receipt = self.settle(admission).await;
            let _ = outbound
                .send_async(MailFrame::Sent {
                    id,
                    receipt,
                    replay: None,
                })
                .await;
        })
    }

    /// The receipt `admission` comes to.
    async fn settle(self: Arc<Self>, admission: Admission) -> SendReceipt {
        match admission {
            Admission::Answer(receipt) | Admission::Failed(receipt) => receipt,
            Admission::Forward(forward) => {
                let message_id = forward.message_id.clone();
                self.forwarded(forward)
                    .await
                    .unwrap_or_else(|| receipt(STATUS_UNKNOWN, &message_id, NO_ANSWER))
            }
            Admission::Queued {
                pin,
                row,
                message_id,
                waiter,
                drain,
            } => {
                // The drain outlives this answer while it waits to offer
                // mail its recipient could not take yet.
                if drain {
                    smol::spawn(Arc::clone(&self).drain(pin)).detach();
                }
                let answer = self.within(async { waiter.recv_async().await.ok() }).await;
                lock(&self.state).waiters.remove(&row);
                answer.unwrap_or_else(|| receipt(STATUS_QUEUED, &message_id, QUEUED_AT_HUB))
            }
        }
    }

    async fn within<T>(&self, answer: impl Future<Output = Option<T>>) -> Option<T> {
        let timeout = (self.options.forward_timeout)();
        future::or(answer, async {
            timeout.await;
            None
        })
        .await
    }

    /// The recipient's final receipt for `forward`, or `None` when its link
    /// went or it did not answer in time.
    async fn forwarded(&self, forward: Forward) -> Option<SendReceipt> {
        let answer = self
            .within(async { forward.answer.recv_async().await.ok() })
            .await;
        if let Some(endpoint) = lock(&self.state).endpoints.get_mut(&forward.endpoint) {
            endpoint.forwards.remove(&forward.id);
        }
        answer.filter(|receipt| final_receipt(receipt, &forward.message_id))
    }

    /// Hands `pin`'s queued mail to its holder in row order, one at a time,
    /// until none is left to offer or a forward gets no answer. Once the holder
    /// cannot take a sender's mail yet, the drain passes over the rest of
    /// that sender's mail, so it keeps its order, and offers it again after
    /// a wait, a bounded number of times, unless a later send to the alias
    /// drains first.
    fn drain(self: Arc<Self>, pin: AgentPin) -> MailTask {
        Box::pin(async move {
            let mut retry_wake = self.request_wake(&pin).await;
            let mut deferred = HashSet::new();
            let mut waits = 0;
            let mut reread = false;
            loop {
                let now = (self.options.clock)();
                let next = lock(&self.state).next_forward(&pin, now, &deferred);
                match next {
                    Next::Offered {
                        row,
                        sender,
                        forward,
                    } => {
                        let endpoint = forward.endpoint;
                        match self.forwarded(forward).await {
                            Some(answer) if retryable(&answer) => {
                                let mut state = lock(&self.state);
                                state.waiters.remove(&row);
                                state.offered.remove(&row);
                                let _ = state.store.unattempted(row);
                                let _ = state.store.note_problem(
                                    row,
                                    answer.reason.as_deref().unwrap_or(NO_ANSWER),
                                );
                                deferred.insert(sender);
                            }
                            Some(answer) => {
                                lock(&self.state).answer_waiter(row, answer);
                            }
                            None => {
                                let mut state = lock(&self.state);
                                state.offered.remove(&row);
                                let _ = state.store.note_problem(row, NO_ANSWER);
                                if state
                                    .holder(&pin)
                                    .is_some_and(|(holder, _)| holder.endpoint != endpoint)
                                {
                                    deferred.clear();
                                    continue;
                                }
                                state.stop_drain(&pin.agent);
                                return;
                            }
                        }
                    }
                    Next::Deferred => {
                        lock(&self.state).stop_drain(&pin.agent);
                        if waits == MAX_DRAIN_RETRIES {
                            return;
                        }
                        waits += 1;
                        (self.options.drain_retry)().await;
                        if !lock(&self.state).draining.insert(pin.agent) {
                            return;
                        }
                        deferred.clear();
                    }
                    Next::Ended if retry_wake && waits < MAX_DRAIN_RETRIES => {
                        // A woken agent's conversation may run in this process,
                        // whose roster the hub reads rather than hears, so the
                        // first read comes at once.
                        if reread {
                            waits += 1;
                            (self.options.drain_retry)().await;
                        }
                        reread = true;
                        if !lock(&self.state).draining.insert(pin.agent) {
                            return;
                        }
                        if let Some(others) = join(self.refresh()) {
                            smol::spawn(others).detach();
                        }
                        retry_wake = self.request_wake(&pin).await;
                    }
                    Next::Ended => return,
                }
            }
        })
    }
}

impl PeerInfo {
    fn space(&self) -> SpaceId {
        self.space.unwrap_or(GENERAL)
    }
    fn alias_key(&self) -> Option<String> {
        Some(scoped(self.space(), self.handle.as_deref()?))
    }
}

impl<S: MailStore> RouterState<S> {
    fn tree(&mut self) -> Result<Arc<SpaceTree>, String> {
        if let Some(spaces) = self.store.spaces() {
            let revision = spaces.revision().map_err(|error| error.to_string())?;
            if revision != self.tree.revision() {
                self.tree = Arc::new(spaces.tree().map_err(|error| error.to_string())?);
            }
        }
        fault::reached(Fault::SpacesRead).map_err(|error| error.to_string())?;
        Ok(Arc::clone(&self.tree))
    }

    fn is_own(&self, endpoint: u64) -> bool {
        self.endpoints
            .get(&endpoint)
            .is_some_and(|linked| linked.own)
    }

    fn space_of(&mut self, own: bool, session: SessionId, reported: SpaceId) -> Option<SpaceId> {
        let tree = self.tree().ok()?;
        self.assigned(&tree, own, session, reported).ok()?
    }

    /// The space `session` works in. The hub's database decides for its `own`
    /// machine alone: a linked one may have a session of the same id, moved or
    /// copied from here, in a space of its own.
    fn assigned(
        &self,
        tree: &SpaceTree,
        own: bool,
        session: SessionId,
        reported: SpaceId,
    ) -> Result<Option<SpaceId>, String> {
        let space = match self.store.spaces().filter(|_| own) {
            Some(spaces) => spaces
                .reported(session, reported)
                .map_err(|error| error.to_string())?,
            None => Some(reported),
        };
        Ok(space.filter(|space| *space != ALL_SPACES && tree.get(*space).is_some()))
    }

    /// The key of the messaging name `name` as `viewer` means it. `agent` is
    /// the id the name came with, which finds it in any space.
    fn alias_for(
        &mut self,
        viewer: Option<SpaceId>,
        name: &str,
        agent: Option<AgentId>,
    ) -> Result<String, String> {
        if let Some(id) = agent
            && let Some(alias) = self.store.alias(&id)?
            && split_scoped(&alias).1 == name
        {
            return Ok(alias);
        }
        Ok(scoped(viewer.unwrap_or(GENERAL), name))
    }

    /// The space `agent` works in, and the address it has there unless its name
    /// was retired. A plain session the hub forgot has All spaces, where nobody
    /// works.
    fn address_of(&mut self, agent: &AgentId) -> Result<(SpaceId, Option<String>), String> {
        if let Some(alias) = self.store.alias(agent)? {
            let (space, alias) = split_scoped(&alias);
            return Ok((space, Some(agent_address(alias, agent))));
        }
        let persistent = self
            .store
            .agent(agent)?
            .is_some_and(|agent| agent.persistent);
        let tree = self.tree()?;
        let space = if persistent || !tree.is_divided() {
            tree.home(ItemKind::Agent, &agent.to_string())
        } else {
            ALL_SPACES
        };
        Ok((space, None))
    }

    /// The name `space` knows `agent` by: `alias`, `alias#agt_...` when
    /// another space shares the agent, else none.
    fn named_in(&mut self, space: SpaceId, agent: &AgentId) -> Result<Option<String>, String> {
        let Some(key) = self.store.alias(agent)? else {
            return Ok(None);
        };
        let (home, alias) = split_scoped(&key);
        if home == space {
            return Ok(Some(alias.to_owned()));
        }
        let shared = self
            .store
            .agent(agent)?
            .is_some_and(|agent| agent.persistent)
            && self
                .tree()?
                .access(space, ItemKind::Agent, &agent.to_string())
                .is_some();
        Ok(shared.then(|| format!("{alias}#{agent}")))
    }

    /// The space `target` is in, and the persistent agent an `@alias` names.
    fn target_space(
        &mut self,
        viewer: Option<SpaceId>,
        target: &str,
    ) -> Result<(SpaceId, Option<AgentId>), QueueRefusal> {
        if let Some(address) = target.strip_prefix(HANDLE_PREFIX) {
            let (alias, agent) = split_agent(address).map_err(|_| INVALID_TARGET)?;
            let name = parse_handle(alias).map_err(|_| INVALID_HANDLE)?;
            let key = self
                .alias_for(viewer, &name, agent)
                .map_err(QueueRefusal::Store)?;
            let home = split_scoped(&key).0;
            return match self
                .store
                .resolve(&key, agent.as_ref())
                .map_err(QueueRefusal::Store)?
            {
                Resolution::Agent { agent, .. } => Ok((home, agent.persistent.then_some(agent.id))),
                Resolution::Retired { .. } if viewer.is_none_or(|v| v == home) => {
                    Err(QueueRefusal::Policy(ALIAS_RETIRED))
                }
                Resolution::RequiresAgentId => Err(QueueRefusal::Policy(ALIAS_AGENT_REQUIRED)),
                _ => Err(QueueRefusal::Policy(UNKNOWN_HANDLE)),
            };
        }
        Route::parse(target).map_err(|_| INVALID_TARGET)?;
        let peer = self.peer(target).ok_or(STALE_TARGET)?;
        Ok((peer.space(), None))
    }

    /// The space `target` is in, once the sender of `delivery` may write to
    /// it from its own.
    fn authorize(&mut self, target: &str, delivery: &Delivery) -> Result<SpaceId, QueueRefusal> {
        let viewer = delivery.sender.viewer;
        let (home, recipient) = self.target_space(viewer, target)?;
        let Some(space) = viewer else { return Ok(home) };
        let hidden = QueueRefusal::Policy(if target.starts_with(HANDLE_PREFIX) {
            UNKNOWN_HANDLE
        } else {
            STALE_TARGET
        });
        if delivery.commission.is_some() {
            return Ok(home);
        }
        if let Some(topic) = delivery.audience.topic() {
            let tree = self.tree().map_err(QueueRefusal::Store)?;
            let key = tree.topic(space, topic);
            return (matches!(
                tree.access(space, ItemKind::Topic, &key),
                Some(Access::Home | Access::Use)
            ) && tree.access(home, ItemKind::Topic, &key).is_some())
            .then_some(home)
            .ok_or(hidden);
        }
        if home == space {
            return Ok(home);
        }
        if !delivery.audience.is_direct() {
            return Err(hidden);
        }
        let tree = self.tree().map_err(QueueRefusal::Store)?;
        let can_use = |space, id: AgentId| {
            tree.access(space, ItemKind::Agent, &id.to_string()) == Some(Access::Use)
        };
        let recipient = match recipient {
            None => self.spoken_for(target).map_err(QueueRefusal::Store)?,
            named => named,
        };
        if recipient.is_some_and(|agent| can_use(space, agent)) {
            return Ok(home);
        }
        if delivery.reply_sender.as_deref() == Some(target)
            && let Some(message) = delivery.reply_to.as_deref()
            && let Some(agent) = self
                .spoken_for(&delivery.sender.route.target())
                .map_err(QueueRefusal::Store)?
            && can_use(home, agent)
        {
            for party in [
                LinkRecipient::Agent(agent),
                LinkRecipient::Session(delivery.sender.route.session.to_string()),
            ] {
                if self
                    .store
                    .linked(&party, target, message)
                    .map_err(QueueRefusal::Store)?
                    .is_some()
                {
                    return Ok(home);
                }
            }
        }
        Err(hidden)
    }

    /// Takes from `delivery` what a recipient in `home` may not know of a
    /// sender in another space.
    fn redact_sender(&mut self, delivery: &mut Delivery, home: SpaceId) {
        if delivery.sender.viewer.is_none_or(|space| space == home) {
            return;
        }
        let route = delivery.sender.route.target();
        let shared = self.shared_handle(&route, home);
        delivery.sender.handle.clone_from(&shared);
        delivery.sender.redact(shared);
    }

    /// How `space` knows the session at `target` of another space: as the
    /// persistent agent it speaks for, when that one is shared.
    fn shared_handle(&mut self, target: &str, space: SpaceId) -> Option<String> {
        let agent = self.spoken_for(target).ok()??;
        self.named_in(space, &agent).ok()?
    }

    /// The persistent agent whose conversation the session at `target` is,
    /// on the machine the agent is pinned to. Only that opens a session to
    /// another space, whatever agent a roster names.
    fn spoken_for(&mut self, target: &str) -> Result<Option<AgentId>, String> {
        let Some((node, session, agent)) = self.endpoints.values().find_map(|linked| {
            let peer = linked.roster.iter().find(|peer| peer.target == target)?;
            Some((linked.node.id.clone(), peer.session_id, peer.agent?))
        }) else {
            return Ok(None);
        };
        let pinned = self
            .store
            .agent(&agent)?
            .is_some_and(|agent| agent.persistent && agent.node == node);
        let bound = self
            .store
            .conversation(&agent)?
            .is_some_and(|binding| binding.session == session);
        Ok((pinned && bound).then_some(agent))
    }

    fn peer(&self, target: &str) -> Option<&PeerInfo> {
        self.endpoints
            .values()
            .flat_map(|ep| &ep.roster)
            .find(|peer| peer.target == target)
    }
}

impl<S: MailStore> RouterState<S> {
    fn binding_allows(
        &mut self,
        agent: &AgentId,
        session: SessionId,
        advertised: Option<AgentId>,
    ) -> Result<bool, String> {
        let Some(agent) = self.store.agent(agent)? else {
            return Ok(false);
        };
        if !agent.persistent {
            return Ok(true);
        }
        Ok(advertised == Some(agent.id)
            && agent.lifecycle == Lifecycle::Active
            && self
                .store
                .conversation(&agent.id)?
                .is_some_and(|binding| binding.session == session))
    }

    fn settle_delivery(
        &mut self,
        endpoint: u64,
        token: &SettlementToken,
        outcome: &SettlementOutcome,
        now: u64,
    ) -> Result<(), String> {
        let owned: Vec<_> = self
            .owners
            .iter()
            .filter(|(_, owner)| owner.endpoint == endpoint && owner.listed)
            .map(|(alias, owner)| (alias.clone(), owner.session))
            .collect();
        let mut authorized = false;
        for (alias, session) in owned {
            let advertised = self.endpoints[&endpoint]
                .roster
                .iter()
                .find(|peer| peer.session_id == session)
                .and_then(|peer| peer.agent);
            if let Resolution::Agent { agent, .. } =
                self.store.resolve(&alias, Some(&token.agent))?
                && agent.id == token.agent
                && agent.node == self.endpoints[&endpoint].node.id
                && self.binding_allows(&agent.id, session, advertised)?
            {
                authorized = true;
                break;
            }
        }
        if !authorized {
            return Err(INVALID_SETTLEMENT.into());
        }
        match outcome {
            SettlementOutcome::Settled => match self.store.settle(token, now)? {
                Settlement::Settled | Settlement::AlreadySettled => {}
                _ => return Err(INVALID_SETTLEMENT.into()),
            },
            SettlementOutcome::Rejected { reason } => {
                let row = self
                    .store
                    .queued(&token.agent)?
                    .into_iter()
                    .find(|row| row.id == token.row);
                match row {
                    Some(row)
                        if row
                            .admission
                            .as_ref()
                            .is_some_and(|admission| admission.token == token.nonce) =>
                    {
                        self.store.reject(token.row, reason, now)?;
                        self.deadlines.notify(usize::MAX);
                    }
                    None if self.store.outcome(token.row)?.is_some_and(|outcome| {
                        outcome.agent == token.agent && outcome.kind == OutcomeKind::Rejected
                    }) => {}
                    _ => return Err(INVALID_SETTLEMENT.into()),
                }
            }
        }
        self.offered.remove(&token.row);
        Ok(())
    }

    /// Records what the node at `endpoint` made of queued mail it admitted
    /// once screening finished, so the inbox shows a hold that came after
    /// its receipt. Mail offered elsewhere or admitted again since stays.
    fn readmit(
        &mut self,
        endpoint: u64,
        token: &SettlementToken,
        status: &str,
        reason: Option<&str>,
        now: u64,
    ) {
        if !self
            .offered
            .get(&token.row)
            .is_some_and(|owner| owner.endpoint == endpoint)
        {
            return;
        }
        let status = match status {
            STATUS_HELD => AdmissionStatus::Held,
            STATUS_QUEUED => AdmissionStatus::Queued,
            _ => return,
        };
        let admitted = match self.store.queued_row(token.row) {
            Ok(row) => row.is_some_and(|row| {
                row.mail.agent == token.agent
                    && row
                        .admission
                        .is_some_and(|admission| admission.token == token.nonce)
            }),
            Err(error) => return warn!(%error, row = token.row, "screened admission not read"),
        };
        if !admitted {
            return;
        }
        let stored = StoredAdmission {
            status,
            token: token.nonce.clone(),
            admitted_ms: now,
        };
        if let Err(error) = self.store.mark_admitted(token.row, &stored) {
            warn!(%error, row = token.row, reason, "screened admission not stored");
        }
    }

    fn helloed(&self, endpoint: u64) -> Result<(), MailError> {
        match self.endpoints.get(&endpoint) {
            Some(linked) if linked.host.is_some() => Ok(()),
            _ => Err(MailError::Protocol(HELLO_FIRST)),
        }
    }

    fn label_of(&self, node: &str) -> String {
        self.endpoints
            .values()
            .find(|endpoint| endpoint.node.id == node)
            .map_or_else(|| node.to_owned(), |endpoint| endpoint.node.label.clone())
    }

    /// Grants `alias` to `session` of `endpoint`, pinning it to the
    /// endpoint's machine when no machine holds it yet. `derived` says
    /// Caudra named the session rather than its user, and `listed` that the
    /// endpoint's roster shows it.
    fn grant(
        &mut self,
        endpoint: u64,
        identity: (SessionId, Option<AgentId>),
        (alias, derived): (&str, bool),
        listed: bool,
        now: u64,
        hub: &SenderNode,
    ) -> Result<AgentPin, Refusal> {
        let (session, advertised) = identity;
        let node = self.endpoints[&endpoint].node.id.clone();
        let space = split_scoped(alias).0;
        let held = self.store.held_by(session).map_err(Refusal::Store)?;
        if let Some(spaces) = self.store.spaces()
            && held.iter().any(|held| split_scoped(&held.alias).0 != space)
        {
            // Only its roster tells that a session of a linked machine moved.
            spaces
                .follow_session(&node, session, space)
                .map_err(|error| Refusal::Store(error.to_string()))?;
        }
        if matches!(
            self.store.resolve(alias, None).map_err(Refusal::Store)?,
            Resolution::Retired { .. }
        ) {
            return Err(Refusal::Policy(ALIAS_RETIRED));
        }
        let pin = match self.store.pin(alias).map_err(Refusal::Store)? {
            Some(pin) if pin.node != node => return Err(Refusal::Held(self.label_of(&pin.node))),
            Some(pin) => pin,
            None => {
                let pin = AgentPin {
                    agent: AgentId::generate(),
                    alias: alias.to_owned(),
                    node,
                    origin_hub: hub.id.clone(),
                    generated: derived,
                    created_ms: now,
                    seen_ms: now,
                };
                self.store.insert_pin(&pin).map_err(Refusal::Store)?;
                pin
            }
        };
        if !self
            .binding_allows(&pin.agent, session, advertised)
            .map_err(Refusal::Store)?
        {
            return Err(Refusal::Policy(AGENT_BINDING_REQUIRED));
        }
        if let Some(owner) = self.owners.get(alias).copied() {
            let advertised = self
                .endpoints
                .get(&owner.endpoint)
                .and_then(|endpoint| {
                    endpoint
                        .roster
                        .iter()
                        .find(|peer| peer.session_id == owner.session)
                })
                .and_then(|peer| peer.agent);
            if !self
                .binding_allows(&pin.agent, owner.session, advertised)
                .map_err(Refusal::Store)?
            {
                self.owners.remove(alias);
            }
        }
        match self.owners.get(alias).copied() {
            Some(owner) if (owner.endpoint, owner.session) != (endpoint, session) => {
                let holder = self
                    .endpoints
                    .get(&owner.endpoint)
                    .map_or_else(|| pin.node.clone(), |holder| holder.node.label.clone());
                Err(Refusal::Held(holder))
            }
            owner => {
                let holder = self.store.holder(&pin.agent).map_err(Refusal::Store)?;
                if owner.is_none() {
                    self.kept_for(&pin, holder, session)?;
                }
                if holder != Some(session) {
                    self.store
                        .hold(&pin.agent, session)
                        .map_err(Refusal::Store)?;
                }
                self.owners.insert(
                    alias.to_owned(),
                    Owner {
                        endpoint,
                        session,
                        listed: listed || owner.is_some_and(|owner| owner.listed),
                    },
                );
                Ok(pin)
            }
        }
    }

    /// Refuses `session` the name of `pin` while it stays with `holder`,
    /// another session. Mail waits for it under a generated name, which a
    /// session that derives the same name later must never read. Or a move gave
    /// `session` this name with a number, under which its own mail waits.
    fn kept_for(
        &mut self,
        pin: &AgentPin,
        holder: Option<SessionId>,
        session: SessionId,
    ) -> Result<(), Refusal> {
        if holder == Some(session) {
            return Ok(());
        }
        if pin.generated && self.store.counts(&pin.agent).map_err(Refusal::Store)?.agent > 0 {
            return Err(Refusal::Policy(ALIAS_KEPT_FOR_HOLDER));
        }
        if holder.is_some()
            && let Some(name) = self.numbered(&pin.alias, session)?
        {
            return Err(Refusal::Numbered(name));
        }
        Ok(())
    }

    /// The name with a number that a move between spaces gave `session` in
    /// place of `alias`, unless the session answers to it.
    fn numbered(&mut self, alias: &str, session: SessionId) -> Result<Option<String>, Refusal> {
        if !self.tree().map_err(Refusal::Store)?.is_divided() {
            return Ok(None);
        }
        let (space, name) = split_scoped(alias);
        let own = self.store.held_by(session).map_err(Refusal::Store)?;
        let numbered = own.iter().find_map(|own| {
            let (home, numbered) = split_scoped(&own.alias);
            (home == space
                && !self.owners.contains_key(&own.alias)
                && is_numbered_name(numbered, name))
            .then(|| numbered.to_owned())
        });
        Ok(numbered)
    }

    /// Reserves `alias` for `session` of `endpoint` before its roster shows
    /// it, answering why not. `derived` says Caudra named the session.
    fn claim(
        &mut self,
        endpoint: u64,
        (session, alias): (SessionId, &str),
        derived: bool,
        now: u64,
        hub: &SenderNode,
    ) -> Result<(), String> {
        let reserved = self
            .owners
            .iter()
            .filter(|(held, owner)| {
                owner.endpoint == endpoint && !owner.listed && held.as_str() != alias
            })
            .count();
        if reserved >= MAX_SESSIONS {
            return Err(TOO_MANY_CLAIMS.into());
        }
        self.grant(endpoint, (session, None), (alias, derived), false, now, hub)
            .map(drop)
            .map_err(Refusal::reason)
    }

    /// Grants a released `alias` to a session whose roster shows it on the
    /// machine it is pinned to, answering its pin.
    fn promote(&mut self, alias: &str) -> Option<AgentPin> {
        let pin = self.store.pin(alias).ok().flatten()?;
        let (endpoint, session) = self.endpoints.iter().find_map(|(&id, endpoint)| {
            let session = endpoint
                .roster
                .iter()
                .find(|peer| peer.alias_key().as_deref() == Some(alias))?
                .session_id;
            (endpoint.node.id == pin.node).then_some((id, session))
        })?;
        let advertised = self.endpoints[&endpoint]
            .roster
            .iter()
            .find(|peer| peer.session_id == session)
            .and_then(|peer| peer.agent);
        if !self.binding_allows(&pin.agent, session, advertised).ok()? {
            return None;
        }
        let holder = self.store.holder(&pin.agent).ok()?;
        self.kept_for(&pin, holder, session).ok()?;
        if holder != Some(session) {
            self.store.hold(&pin.agent, session).ok()?;
        }
        self.owners.insert(
            alias.to_owned(),
            Owner {
                endpoint,
                session,
                listed: true,
            },
        );
        if let Some(endpoint) = self.endpoints.get_mut(&endpoint) {
            endpoint.conflicts.remove(alias);
        }
        Some(pin)
    }

    /// The sessions of `reported` that `host` may list and the hub knows a
    /// space for, each with that space, and the revision of the tree they
    /// follow. No revision while a session is left out: saving it decides its
    /// space without changing the tree.
    fn placed_peers(
        &mut self,
        own: bool,
        host: &str,
        reported: &[PeerInfo],
    ) -> Result<(Vec<PeerInfo>, Option<u64>), String> {
        let tree = self.tree()?;
        let mut revision = Some(tree.revision());
        let mut peers = Vec::new();
        for peer in reported
            .iter()
            .filter(|peer| rosterable(host, peer))
            .take(MAX_SESSIONS)
        {
            match self.assigned(&tree, own, peer.session_id, peer.space())? {
                Some(space) => peers.push(PeerInfo {
                    space: (space != GENERAL).then_some(space),
                    ..peer.clone()
                }),
                None => revision = None,
            }
        }
        Ok((peers, revision))
    }

    /// Replaces `endpoint`'s roster with the one it `reported`: releases the
    /// aliases it no longer shows, grants those nobody else holds, notes those
    /// held elsewhere, and answers the pins that came back with mail waiting,
    /// which the caller drains. While the space tree cannot be read, the
    /// roster stays as it was.
    fn apply_roster(
        &mut self,
        endpoint: u64,
        reported: Vec<PeerInfo>,
        now: u64,
        hub: &SenderNode,
    ) -> Vec<AgentPin> {
        let Some(host) = self
            .endpoints
            .get(&endpoint)
            .and_then(|linked| linked.host.clone())
        else {
            return Vec::new();
        };
        let current = self.tree().ok().map(|tree| tree.revision());
        let linked = &self.endpoints[&endpoint];
        if current.is_some() && current == linked.space_revision && reported == linked.reported {
            return Vec::new();
        }
        let placed = self.placed_peers(linked.own, &host, &reported);
        let Some(linked) = self.endpoints.get_mut(&endpoint) else {
            return Vec::new();
        };
        linked.reported = reported;
        let (peers, revision) = match placed {
            Ok(placed) => placed,
            Err(error) => {
                warn!(%error, endpoint, "spaces not read; the roster stays as it was");
                linked.space_revision = None;
                return Vec::new();
            }
        };
        if revision != linked.space_revision {
            // A move may have displaced a generated pin without changing the session's roster.
            self.owners.retain(|alias, owner| {
                owner.endpoint != endpoint
                    || self.store.pin(alias).ok().flatten().is_some_and(|pin| {
                        self.store.holder(&pin.agent).ok().flatten() == Some(owner.session)
                    })
            });
        }
        let known_conflicts = self.endpoints[&endpoint].conflicts.clone();
        let shows = |session: SessionId, alias: &str| {
            peers.iter().any(|peer| {
                peer.session_id == session && peer.alias_key().as_deref() == Some(alias)
            })
        };
        let renamed = |session: SessionId, alias: &str| {
            peers.iter().any(|peer| {
                peer.session_id == session
                    && (peer.handle.is_some() || peer.space() != split_scoped(alias).0)
            })
        };
        let shown: HashSet<String> = self
            .owners
            .iter()
            .filter(|(_, owner)| owner.endpoint == endpoint && owner.listed)
            .map(|(alias, _)| alias.clone())
            .collect();
        let released: Vec<String> = self
            .owners
            .iter()
            .filter(|(alias, owner)| {
                owner.endpoint == endpoint
                    && !shows(owner.session, alias)
                    && (owner.listed || renamed(owner.session, alias))
            })
            .map(|(alias, _)| alias.clone())
            .collect();
        for alias in &released {
            self.owners.remove(alias);
        }
        let mut conflicts = HashSet::new();
        let mut notices = Vec::new();
        let mut returned = Vec::new();
        for peer in &peers {
            let Some(ref alias) = peer.alias_key() else {
                continue;
            };
            if self.is_moving(peer, alias) {
                continue;
            }
            match self.grant(
                endpoint,
                (peer.session_id, peer.agent),
                (alias, peer.derived),
                true,
                now,
                hub,
            ) {
                Ok(pin) => {
                    if pin.seen_ms < now
                        && let Err(error) = self.store.touch(&pin.agent, now)
                    {
                        warn!(%error, alias, "messaging name not touched");
                    }
                    if !shown.contains(alias) {
                        returned.push(pin);
                    }
                }
                Err(Refusal::Store(error)) => warn!(%error, alias, "messaging name not read"),
                Err(refusal) => {
                    conflicts.insert(alias.clone());
                    if !known_conflicts.contains(alias) {
                        let numbered = self.numbered(alias, peer.session_id).ok().flatten();
                        notices.push(MailFrame::Conflict {
                            session: peer.session_id,
                            handle: split_scoped(alias).1.to_owned(),
                            holder: match numbered.map_or(refusal, Refusal::Numbered) {
                                Refusal::Held(holder) => holder,
                                refusal => refusal.reason(),
                            },
                        });
                    }
                }
            }
        }
        let Some(linked) = self.endpoints.get_mut(&endpoint) else {
            return Vec::new();
        };
        linked.roster = peers;
        linked.space_revision = revision;
        linked.conflicts = conflicts;
        for notice in notices {
            let _ = linked.outbound.try_send(notice);
        }
        returned.extend(released.iter().filter_map(|alias| self.promote(alias)));
        returned
            .into_iter()
            .filter(|pin| {
                self.store
                    .counts(&pin.agent)
                    .is_ok_and(|counts| counts.agent > 0)
                    && self.draining.insert(pin.agent)
            })
            .collect()
    }

    /// Whether the agent of `peer` has the name of `alias` in another space, as
    /// it does between the moves of its conversation and of its name. A name
    /// granted meanwhile would stay behind, pinned to nobody.
    fn is_moving(&mut self, peer: &PeerInfo, alias: &str) -> bool {
        let own = peer
            .agent
            .and_then(|agent| self.store.alias(&agent).ok().flatten());
        own.is_some_and(|own| own != alias && split_scoped(&own).1 == split_scoped(alias).1)
    }

    fn held_alias(&self, endpoint: u64, peer: &PeerInfo) -> Option<String> {
        self.owners.iter().find_map(|(alias, owner)| {
            (owner.endpoint == endpoint
                && owner.session == peer.session_id
                && split_scoped(alias).0 == peer.space())
            .then(|| alias.clone())
        })
    }

    /// Whether `peer`, listed by `endpoint`, holds its handle.
    fn owns(&self, endpoint: u64, peer: &PeerInfo) -> bool {
        peer.alias_key().is_some_and(|handle| {
            self.owners
                .get(&handle)
                .is_some_and(|owner| owner.endpoint == endpoint && owner.session == peer.session_id)
        })
    }

    /// Every listed session, a handle shown only for the session holding it.
    fn listed(&self) -> Vec<PeerInfo> {
        self.endpoints
            .iter()
            .flat_map(|(&id, endpoint)| {
                endpoint.roster.iter().map(move |peer| {
                    let mut peer = peer.clone();
                    if !self.owns(id, &peer) {
                        peer.handle = None;
                    }
                    peer
                })
            })
            .collect()
    }

    /// The live session holding the alias `pin`'s agent has now, which a move
    /// to another space changes, and its route.
    fn holder(&mut self, pin: &AgentPin) -> Option<(Owner, String)> {
        let alias = self.store.alias(&pin.agent).ok()??;
        let owner = *self.owners.get(&alias)?;
        let endpoint = self.endpoints.get(&owner.endpoint)?;
        if endpoint.node.id != pin.node {
            return None;
        }
        let own = endpoint.own;
        let peer = endpoint.roster.iter().find(|peer| {
            peer.session_id == owner.session && peer.alias_key().as_ref() == Some(&alias)
        })?;
        let (advertised, reported) = (peer.agent, peer.space());
        let route = peer.target.clone();
        if self.space_of(own, owner.session, reported)? != split_scoped(&alias).0 {
            return None;
        }
        self.binding_allows(&pin.agent, owner.session, advertised)
            .ok()?
            .then_some((owner, route))
    }

    /// Hands `delivery` to `endpoint`, as mail its queue keeps until
    /// `queued_until_ms` when it has that.
    fn forward(
        &mut self,
        endpoint: u64,
        mut delivery: Delivery,
        queued_until_ms: Option<u64>,
        settlement: Option<MailSettlement>,
    ) -> Option<Forward> {
        let linked = self.endpoints.get_mut(&endpoint)?;
        if delivery.sender.redacted() {
            delivery.sender.ingress_token = None;
        }
        let id = linked.next_forward;
        linked.next_forward += 1;
        let message_id = delivery.message_id.clone();
        let settlement_token = settlement
            .as_ref()
            .map(|settlement| settlement.token.clone());
        linked
            .outbound
            .try_send(MailFrame::Deliver {
                id,
                delivery: Box::new(delivery),
                queued_until_ms,
                settlement,
            })
            .ok()?;
        let (answer, answered) = flume::bounded(1);
        linked.forwards.insert(
            id,
            PendingForward {
                answer,
                message_id: message_id.clone(),
                settlement: settlement_token,
            },
        );
        Some(Forward {
            endpoint,
            id,
            message_id,
            answer: answered,
        })
    }

    fn expire(&mut self, now: u64) {
        match self.store.expire(now) {
            Ok(0) => {}
            Ok(expired) => {
                self.offered.retain(|row, _| {
                    self.store
                        .outcome(*row)
                        .is_ok_and(|outcome| outcome.is_none())
                });
                warn!(expired, "undelivered mail expired after 7 days");
                self.deadlines.notify(usize::MAX);
            }
            Err(error) => warn!(%error, "expired mail not dropped"),
        }
    }

    /// Gives up on `row` for `reason`. `None` when that could not be stored.
    fn dead_letter(&mut self, row: i64, reason: &str, now: u64) -> Option<()> {
        self.store
            .dead_letter(row, reason, now)
            .inspect_err(|error| warn!(%error, row, "dead letter not stored"))
            .ok()?;
        self.waiters.remove(&row);
        self.deadlines.notify(usize::MAX);
        Some(())
    }

    fn prune_pins(&mut self, now: u64) {
        let cutoff = now.saturating_sub(PIN_RETENTION.as_millis() as u64);
        match self.store.prune(cutoff) {
            Ok(0) => {}
            Ok(pruned) => tracing::debug!(pruned, "pruned messaging names unseen for 30 days"),
            Err(error) => warn!(%error, "messaging names not pruned"),
        }
    }

    /// Hands its holder the first row of `pin`'s queue that no sender in
    /// `deferred` sent.
    fn next_forward(&mut self, pin: &AgentPin, now: u64, deferred: &HashSet<String>) -> Next {
        self.expire(now);
        self.first_forward(pin, now, deferred).unwrap_or_else(|| {
            self.stop_drain(&pin.agent);
            Next::Ended
        })
    }

    fn first_forward(
        &mut self,
        pin: &AgentPin,
        now: u64,
        deferred: &HashSet<String>,
    ) -> Option<Next> {
        if self.paused {
            return None;
        }
        let mut rows = self
            .store
            .queued(&pin.agent)
            .inspect_err(|error| warn!(%error, alias = pin.alias, "queued mail not read"))
            .ok()?;
        let (owner, route) = self.holder(pin)?;
        // Held, so the last wake worked: the next starts without backoff.
        self.wakes.forget_backoff(&pin.agent);
        if !self.home_takes_mail(&pin.agent, &rows) {
            rows.retain(|row| row.admission.is_some());
        }
        let mut passed_over = false;
        for queued in rows {
            if self.offered.get(&queued.id) == Some(&owner) {
                continue;
            }
            if deferred.contains(&queued.mail.sender_route) {
                passed_over = true;
                continue;
            }
            if queued.admission.is_none()
                && self
                    .admit_budget(
                        Stage::Drain,
                        &pin.agent,
                        queued.id,
                        queued
                            .mail
                            .chain
                            .as_ref()
                            .map(|chain| chain.chain_id.as_str()),
                        now,
                    )
                    .is_err()
            {
                continue;
            }
            if queued.attempts >= MAX_MAIL_ATTEMPTS && queued.admission.is_none() {
                self.dead_letter(queued.id, DEAD_LETTER, now)?;
                continue;
            }
            let Ok(mut delivery) = serde_json::from_str::<Delivery>(&queued.mail.delivery) else {
                warn!(row = queued.id, "unreadable queued mail dropped");
                self.dead_letter(queued.id, INVALID_MAIL, now)?;
                continue;
            };
            delivery.target = route;
            let nonce = match queued.admission {
                Some(admission) => admission.token,
                None => token().ok()?,
            };
            let settlement = MailSettlement {
                token: SettlementToken {
                    row: queued.id,
                    agent: pin.agent,
                    nonce,
                },
                sender_route: queued.mail.sender_route.clone(),
                message_id: queued.mail.message_id.clone(),
                digest: Sha256::digest(queued.mail.delivery.as_bytes()).into(),
            };
            if let Err(error) = self.store.attempted(queued.id) {
                warn!(%error, row = queued.id, "mail attempt not counted");
            }
            let forward = self.forward(
                owner.endpoint,
                delivery,
                Some(queued.mail.expires_ms),
                Some(settlement),
            )?;
            self.offered.insert(queued.id, owner);
            return Some(Next::Offered {
                row: queued.id,
                sender: queued.mail.sender_route,
                forward,
            });
        }
        passed_over.then_some(Next::Deferred)
    }

    fn answer_waiter(&mut self, row: i64, answer: SendReceipt) {
        if let Some((_, waiter)) = self.waiters.remove(&row) {
            let _ = waiter.try_send(answer);
        }
    }

    /// Ends `agent`'s drain; its waiting senders hear the mail is queued.
    fn stop_drain(&mut self, agent: &AgentId) {
        self.draining.remove(agent);
        self.waiters.retain(|_, (waiting, _)| waiting != agent);
    }

    fn admit(
        &mut self,
        endpoint: u64,
        target: &str,
        mut delivery: Delivery,
        now: u64,
        options: &RouterOptions,
    ) -> Admission {
        match self.placed(endpoint, target, &mut delivery, now, options) {
            Ok(stamp) => self.route(target, delivery, stamp, now, options),
            Err(answer) => *answer,
        }
    }

    /// Attests `delivery`'s sender, stamping its machine, and places it in
    /// its chain; else answers why not.
    fn placed(
        &mut self,
        endpoint: u64,
        target: &str,
        delivery: &mut Delivery,
        now: u64,
        options: &RouterOptions,
    ) -> Result<ChainStamp, Box<Admission>> {
        let message_id = delivery.message_id.clone();
        if !delivery.audience.is_direct() {
            return Err(Box::new(Admission::Answer(receipt(
                STATUS_REFUSED,
                &message_id,
                INVALID_MAIL,
            ))));
        }
        let listed =
            self.attest(endpoint, delivery, now, options)
                .map_err(|(status, reason)| {
                    Box::new(Admission::Answer(receipt(status, &message_id, reason)))
                })?;
        self.place(endpoint, &listed, delivery)
            .map_err(|refusal| Box::new(refusal.answer(&message_id, target)))
    }

    /// Counts a send of `endpoint` against its rates and, once its roster
    /// lists the sending session under the host the channel said hello
    /// with, stamps the sender's machine and answers its listing. Else the
    /// status and reason it refuses.
    fn attest(
        &mut self,
        endpoint: u64,
        delivery: &mut Delivery,
        now: u64,
        options: &RouterOptions,
    ) -> Result<PeerInfo, (&'static str, &'static str)> {
        let Some(linked) = self.endpoints.get_mut(&endpoint) else {
            return Err((STATUS_UNAVAILABLE, HELLO_FIRST));
        };
        if !take_send(&mut linked.sends, now, options.max_sends_per_minute) {
            return Err((STATUS_RATE_LIMITED, HUB_RATE_LIMITED));
        }
        if !take_keyed_send(
            &mut self.node_sends,
            &linked.node.id,
            now,
            options.max_node_sends_per_minute,
        ) {
            return Err((STATUS_RATE_LIMITED, NODE_RATE_LIMITED));
        }
        self.identify(endpoint, delivery)
    }

    /// [`Self::attest`] without counting the send against any rate, for a
    /// repeat the hub answers from what it kept.
    fn identify(
        &self,
        endpoint: u64,
        delivery: &mut Delivery,
    ) -> Result<PeerInfo, (&'static str, &'static str)> {
        let Some(linked) = self.endpoints.get(&endpoint) else {
            return Err((STATUS_UNAVAILABLE, HELLO_FIRST));
        };
        let sender = delivery.sender.route.target();
        let listed = linked
            .roster
            .iter()
            .find(|peer| peer.target == sender)
            .cloned();
        let listed = listed
            .filter(|_| {
                !delivery.sender.external
                    && delivery.sender.ingress_token.is_none()
                    && !delivery.sender.external_hold
                    && linked.host.as_deref() == Some(delivery.sender.route.host.as_str())
            })
            .ok_or((STATUS_REFUSED, NOT_ATTESTED))?;
        delivery.sender.viewer = Some(listed.space());
        delivery.sender.node = Some(linked.node.clone());
        delivery.commission = None;
        delivery.thread = None;
        Ok(listed)
    }

    /// Where `delivery` from `sender` sits in its chain: one forward past
    /// the message its turn took in when the hub gave that message to this
    /// sender, else the root of a chain of its own. A message the hub gave
    /// someone else is no cause this sender may name.
    fn place(
        &mut self,
        endpoint: u64,
        sender: &PeerInfo,
        delivery: &Delivery,
    ) -> Result<ChainStamp, QueueRefusal> {
        let Some(cause) = &delivery.cause else {
            return Ok(root(delivery));
        };
        if let Some(link) = self
            .link_to(endpoint, sender, &cause.sender_route, &cause.message_id)
            .map_err(QueueRefusal::Store)?
        {
            return Ok(ChainStamp {
                chain_id: link.stamp.chain_id,
                hop: link.stamp.hop.saturating_add(1),
            });
        }
        if self
            .store
            .delivered(&cause.sender_route, &cause.message_id)
            .map_err(QueueRefusal::Store)?
        {
            return Err(QueueRefusal::Policy(INVALID_CAUSE));
        }
        Ok(root(delivery))
    }

    /// A delivery to this session or to an agent it speaks for.
    fn link_to(
        &mut self,
        endpoint: u64,
        sender: &PeerInfo,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<MailLink>, String> {
        let mut recipients = vec![LinkRecipient::Session(sender.session_id.to_string())];
        recipients.extend(sender.agent.map(LinkRecipient::Agent));
        if let Some(ref handle) = sender.alias_key()
            && self.owners.get(handle).is_some_and(|owner| {
                owner.endpoint == endpoint && owner.session == sender.session_id
            })
            && let Some(pin) = self.store.pin(handle)?
        {
            recipients.push(LinkRecipient::Agent(pin.agent));
        }
        self.first_link(recipients, sender_route, message_id)
    }

    /// A delivery to the closed `session` or to an agent whose name it held.
    fn link_to_closed(
        &mut self,
        session: SessionId,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<MailLink>, String> {
        let mut recipients = vec![LinkRecipient::Session(session.to_string())];
        let pins = self.store.held_by(session)?;
        recipients.extend(pins.into_iter().map(|pin| LinkRecipient::Agent(pin.agent)));
        self.first_link(recipients, sender_route, message_id)
    }

    fn first_link(
        &mut self,
        recipients: Vec<LinkRecipient>,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<MailLink>, String> {
        for recipient in recipients {
            if let Some(link) = self.store.linked(&recipient, sender_route, message_id)? {
                return Ok(Some(link));
            }
        }
        Ok(None)
    }

    /// Refuses `stamp` once it is more forwards from its root than `agent`
    /// takes, or the hub's default for a recipient that is no persistent agent.
    fn check_hops(
        &mut self,
        agent: Option<&AgentId>,
        stamp: &ChainStamp,
    ) -> Result<(), QueueRefusal> {
        let mut max_hops = DEFAULT_MAX_HOPS;
        if let Some(agent) = agent
            && self
                .store
                .agent(agent)
                .map_err(QueueRefusal::Store)?
                .is_some_and(|agent| agent.persistent)
            && let Some(budget) = self
                .store
                .revision(agent)
                .map_err(QueueRefusal::Store)?
                .and_then(|revision| revision.definition.budget)
        {
            max_hops = budget.max_hops;
        }
        if stamp.hop > max_hops {
            return Err(QueueRefusal::Policy(HOP_LIMIT));
        }
        Ok(())
    }

    /// Routes an attested `delivery` to `target`, an `@alias` or a route,
    /// under `stamp`, which replaces any chain the sender set.
    fn route(
        &mut self,
        target: &str,
        delivery: Delivery,
        stamp: ChainStamp,
        now: u64,
        options: &RouterOptions,
    ) -> Admission {
        self.route_for(target, delivery, stamp, now, options, None)
    }

    /// Routes `delivery` as [`Self::route`] does. Mail for a generated name
    /// whose session is not live queues only when `session` held it last.
    fn route_for(
        &mut self,
        target: &str,
        mut delivery: Delivery,
        stamp: ChainStamp,
        now: u64,
        options: &RouterOptions,
        session: Option<SessionId>,
    ) -> Admission {
        let message_id = delivery.message_id.clone();
        let answer =
            |status: &str, reason: &str| Admission::Answer(receipt(status, &message_id, reason));
        if delivery.sender.is_owner()
            && let Some(key) = delivery.audience.topic()
        {
            delivery.audience = PeerAudience::Topic {
                topic: split_scoped(key).1.to_owned(),
            };
        }
        if !delivery.has_valid_metadata() {
            return answer(STATUS_REFUSED, INVALID_MAIL);
        }
        let home = match self.authorize(target, &delivery) {
            Ok(home) => home,
            Err(refusal) => return refusal.answer(&message_id, target),
        };
        self.redact_sender(&mut delivery, home);
        match self.store.stopped(&stamp.chain_id) {
            Ok(None) => {}
            Ok(Some(_)) => return answer(STATUS_REFUSED, CHAIN_STOPPED),
            Err(error) => return QueueRefusal::Store(error).answer(&message_id, target),
        }
        if stamp.hop == 0
            && let Some(token) = &delivery.sender.ingress_token
            && let Err(error) = self.store.root_token(&stamp.chain_id, token, now)
        {
            return QueueRefusal::Store(error).answer(&message_id, target);
        }
        delivery.target = target.to_owned();
        delivery.cause = None;
        delivery.chain = Some(stamp.clone());
        let Some(alias) = target.strip_prefix(HANDLE_PREFIX) else {
            let Ok(route) = Route::parse(target) else {
                return answer(STATUS_REFUSED, INVALID_TARGET);
            };
            let Some((recipient, agent)) = self.endpoints.iter().find_map(|(&id, linked)| {
                let peer = linked.roster.iter().find(|peer| peer.target == target)?;
                (linked.host.as_deref() == Some(route.host.as_str())).then_some((id, peer.agent))
            }) else {
                return answer(STATUS_REFUSED, STALE_TARGET);
            };
            if self.paused {
                return answer(STATUS_UNAVAILABLE, MAIL_PAUSED);
            }
            if let Some(blocked) = self.blocked(recipient) {
                let reason = format!("{RECIPIENT_BLOCKED} {blocked}");
                return answer(STATUS_UNAVAILABLE, &reason);
            }
            let rate_key = agent.map_or_else(|| target.to_owned(), |agent| agent.to_string());
            let linked = self
                .check_hops(agent.as_ref(), &stamp)
                .and_then(|()| self.check_send(agent.as_ref(), &rate_key, &stamp, now, options))
                .and_then(|()| {
                    self.store
                        .link(&MailLink {
                            recipient: LinkRecipient::Session(route.session.to_string()),
                            sender_route: delivery.sender.route.target(),
                            message_id: message_id.clone(),
                            stamp,
                            created_ms: now,
                        })
                        .map_err(QueueRefusal::Store)
                });
            if let Err(refusal) = linked {
                return refusal.answer(&message_id, target);
            }
            return match self.forward(recipient, delivery, None, None) {
                Some(forward) => Admission::Forward(forward),
                None => answer(STATUS_UNAVAILABLE, RECIPIENT_BACKLOG),
            };
        };
        let Ok((alias, agent)) = split_agent(alias) else {
            return answer(STATUS_REFUSED, INVALID_TARGET);
        };
        let Ok(alias) = parse_handle(alias) else {
            return answer(STATUS_REFUSED, INVALID_HANDLE);
        };
        self.expire(now);
        match self.queue(
            (&scoped(home, &alias), agent.as_ref()),
            delivery,
            &stamp,
            (now, session),
            options,
        ) {
            Ok(Some(_)) if self.paused => answer(STATUS_QUEUED, MAIL_PAUSED),
            Ok(Some((pin, row))) => {
                let (waiting, waiter) = flume::bounded(1);
                self.waiters.insert(row, (pin.agent, waiting));
                let drain = self.draining.insert(pin.agent);
                Admission::Queued {
                    pin,
                    row,
                    message_id: message_id.clone(),
                    waiter,
                    drain,
                }
            }
            Ok(None) => answer(STATUS_REFUSED, UNKNOWN_HANDLE),
            Err(refusal) => refusal.answer(&message_id, &alias),
        }
    }

    /// Queues `delivery` for `alias`'s agent, or finds it queued by an
    /// earlier attempt. `None` when no machine ever showed the alias, or
    /// when Caudra generated it and no session holds it live: such a name
    /// keeps mail only for commissions and for `session`, when it held the
    /// name last, so a guessed name never queues.
    fn queue(
        &mut self,
        (alias, agent): (&str, Option<&AgentId>),
        delivery: Delivery,
        stamp: &ChainStamp,
        (now, session): (u64, Option<SessionId>),
        options: &RouterOptions,
    ) -> Result<Option<(AgentPin, i64)>, QueueRefusal> {
        let sender_route = delivery.sender.route.target();
        let pin = match self
            .store
            .resolve(alias, agent)
            .map_err(QueueRefusal::Store)?
        {
            Resolution::Agent { agent, binding } => agent_pin(agent, binding),
            Resolution::Retired { .. } => return Err(QueueRefusal::Policy(ALIAS_RETIRED)),
            Resolution::RequiresAgentId => return Err(QueueRefusal::Policy(ALIAS_AGENT_REQUIRED)),
            Resolution::Unknown => return Ok(None),
        };
        if let Some(row) = self
            .store
            .queued_id(&pin.agent, &sender_route, &delivery.message_id)
            .map_err(QueueRefusal::Store)?
        {
            return Ok(Some((pin, row)));
        }
        if pin.generated
            && delivery.commission.is_none()
            && self.holder(&pin).is_none()
            && (session.is_none()
                || self.store.holder(&pin.agent).map_err(QueueRefusal::Store)? != session)
        {
            return Ok(None);
        }
        self.check_hops(Some(&pin.agent), stamp)?;
        self.check_send(
            Some(&pin.agent),
            &pin.agent.to_string(),
            stamp,
            now,
            options,
        )?;
        let counts = self.store.counts(&pin.agent).map_err(QueueRefusal::Store)?;
        if counts.agent >= MAX_AGENT_MAIL || counts.total >= MAX_HUB_MAIL {
            return Err(QueueRefusal::Full);
        }
        let mail = NewMail {
            agent: pin.agent,
            sender_route,
            message_id: delivery.message_id.clone(),
            delivery: serde_json::to_string(&delivery)
                .map_err(|error| QueueRefusal::Store(error.to_string()))?,
            created_ms: now,
            expires_ms: now.saturating_add(MAIL_RETENTION.as_millis() as u64),
            chain: Some(stamp.clone()),
        };
        let row = self.store.enqueue(&mail).map_err(QueueRefusal::Store)?;
        Ok(Some((pin, row)))
    }

    /// Counts a send to `recipient`, keyed `rate_key`, against its inbound
    /// rate, then asks the admission about `stamp`'s chain. A spent chain
    /// stops and dead-letters its mail.
    fn check_send(
        &mut self,
        recipient: Option<&AgentId>,
        rate_key: &str,
        stamp: &ChainStamp,
        now: u64,
        options: &RouterOptions,
    ) -> Result<(), QueueRefusal> {
        if !take_keyed_send(
            &mut self.recipient_sends,
            rate_key,
            now,
            options.max_recipient_sends_per_minute,
        ) {
            return Err(QueueRefusal::RateLimited(RECIPIENT_RATE_LIMITED));
        }
        match self.admission(Stage::Send, recipient, Some(&stamp.chain_id), now) {
            Ok(()) => Ok(()),
            Err(AdmissionRefusal::ChainSpent(reason)) => {
                self.exhaust_chain(&stamp.chain_id, &reason, now);
                Err(QueueRefusal::Refused(reason))
            }
            Err(AdmissionRefusal::Limit(reason)) => Err(QueueRefusal::Refused(reason)),
            Err(AdmissionRefusal::Store(error)) => Err(QueueRefusal::Store(error)),
        }
    }
}

fn agent_pin(agent: Agent, binding: AliasBinding) -> AgentPin {
    AgentPin {
        agent: agent.id,
        alias: binding.alias,
        node: agent.node,
        origin_hub: agent.origin_hub,
        generated: agent.generated,
        created_ms: agent.created_ms,
        seen_ms: agent.seen_ms,
    }
}

/// Links `host` to `router` in this process, as the hub's own machine.
pub fn attach_local<S: MailStore>(router: &MailRouter<S>, host: &PeerHost) -> Result<(), String> {
    let weak = host.downgrade();
    let source: RosterSource = Arc::new(move || weak.upgrade().map(|host| host.mail_roster()));
    let own: ControlGate = Arc::new(|| true);
    attach(router, host, router.hub().clone(), Some(source), Some(own))
}

/// Links `host` to `router` in this process as the machine `node` would
/// over a link, telling the hub its roster itself.
#[cfg(all(test, unix))]
pub(crate) fn attach_remote<S: MailStore>(
    router: &MailRouter<S>,
    host: &PeerHost,
    node: SenderNode,
) -> Result<(), String> {
    attach(router, host, node, None, None)
}

fn attach<S: MailStore>(
    router: &MailRouter<S>,
    host: &PeerHost,
    node: SenderNode,
    source: Option<RosterSource>,
    control: Option<ControlGate>,
) -> Result<(), String> {
    let reads_roster = source.is_some();
    let (connection, inbound) = router.connect_with(node, source, control);
    connection
        .receive(host.mail_hello())
        .map_err(|error| error.to_string())?;
    let Ok(MailFrame::Welcome {
        node,
        label,
        control,
    }) = inbound.try_recv()
    else {
        return Err("The messaging hub did not welcome this instance".into());
    };
    let (outbound, frames) = flume::bounded(MAIL_BACKLOG);
    let pump = smol::spawn(async move {
        while let Ok(frame) = frames.recv_async().await {
            match connection.receive(frame) {
                Ok(Some(task)) => smol::spawn(task).detach(),
                Ok(None) => {}
                Err(error) => {
                    warn!(%error, "mail channel closed");
                    break;
                }
            }
        }
    });
    MailClient::link(
        host,
        SenderNode { id: node, label },
        control,
        (outbound, inbound),
        Some(pump),
        reads_roster,
    );
    #[cfg(debug_assertions)]
    host.0.keep_hub_history(
        router
            .0
            .history
            .as_ref()
            .map(|history| history.history.clone()),
    );
    Ok(())
}

/// The in-memory hub every host started in `directory` links to, as if one
/// `caudra serve` ran on this machine, keeping its message history under
/// `directory`.
#[cfg(debug_assertions)]
pub(super) fn loopback(directory: &Path) -> Result<MailRouter<MemoryMailStore>, String> {
    let mut loopbacks = lock(LOOPBACKS.get_or_init(Mutex::default));
    loopbacks.retain(|_, router| router.strong_count() > 0);
    if let Some(router) = loopbacks.get(directory).and_then(Weak::upgrade) {
        return Ok(MailRouter(router));
    }
    let history = HubHistory::open(
        &PeerHost::test_state(directory),
        &caudra_config::MessagingConfig::default(),
    )?;
    let router = MailRouter::with_history(
        MemoryMailStore::default(),
        SenderNode {
            id: LOOPBACK_NODE.into(),
            label: LOOPBACK_LABEL.into(),
        },
        RouterOptions::default(),
        history,
    );
    loopbacks.insert(directory.to_owned(), Arc::downgrade(&router.0));
    Ok(router)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::{fs, io, mem};

    use caudra_config::{InboundPolicy, MessagingConfig};
    use caudra_providers::PeerAudience;
    use caudra_storage::StateDir;
    use caudra_storage::agents::{
        Agent, AgentBudget, AgentDefinition, AgentRegistry, AgentSubscriptions,
        ConversationBinding, DEFAULT_MAX_HOPS, Lifecycle, NewAgent, Resolution, Revision,
        WakeLimits,
    };
    use caudra_storage::chains::{
        CHAIN_RETENTION_MS, Chain, ChainStamp, Charge, DAY_MS, LinkRecipient, MailLink, Spend,
        SpendReport, day_of,
    };
    use caudra_storage::fault::{self, Fault};
    use caudra_storage::id::{AgentId, CommissionId, MailTokenId, SessionId, SpaceId};
    use caudra_storage::mail::{
        Admission as StoredAdmission, InboxKind, InboxPage, InboxQuery, MailOutcome, MailQueue,
        OutcomeKind, Settlement,
    };
    use caudra_storage::mail_events::{EventKind, MailEvents, NewMailEvent};
    use caudra_storage::messages::{
        GroupPolicy, HistoryChannel, MAX_PRINCIPAL_REQUESTS, MAX_THREAD_REPLIES, MessageLog,
        MessageRecipient, MessageRef, MessageThread, ReportKind, Retention, STALE_ATTEMPT_MS,
        WorkFilter, WorkOutcome, WorkRefusal, WorkState,
    };
    use caudra_storage::sessions::{PermissionMode, SessionDatabase};
    use caudra_storage::spaces::{ALL_SPACES, Access, GENERAL, ItemKind, SpaceSpend, scoped};
    use futures_lite::future;
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    #[cfg(unix)]
    use super::attach_remote;
    use super::budget::{
        CHAIN_SPENT, CHAIN_TURNS_SPENT, DAILY_SPENT, MODELS_LOOKED_UP, TOKEN_SPENT,
        WAKES_CONCURRENT, WAKES_PER_HOUR,
    };
    use super::command::{NO_HUB_HISTORY, NOT_BOUND_HOLDER, SESSION_UNREACHABLE};
    use super::directory::directory_frame;
    use super::owner::{INVALID_AUDIENCE, STALE_PREVIEW};
    use super::requests::{SENDER_REQUESTS_FULL, SESSION_PRINCIPAL, Settled};
    use super::{
        ALIAS_HELD, ALIAS_KEPT_FOR_HOLDER, ALIAS_NUMBERED, Admission, AgentPin, CHAIN_STOPPED,
        ExternalSender, HELLO_FIRST, HOP_LIMIT, HUB_FRAME, HUB_FULL, HUB_RATE_LIMITED, HUB_STORE,
        HubHistory, INVALID_CAUSE, MAIL_RETENTION, MAX_AGENT_MAIL, MAX_DIRECTORY, MAX_HUB_MAIL,
        MailConnection, MailCounts, MailRouter, MailStore, MailTask, MemoryMailStore, NO_ANSWER,
        NOT_ATTESTED, NewMail, Next, OwnerPost, QUEUED_AT_HUB, QueuedMail, RECIPIENT_BACKLOG,
        REQUEST_CONFLICT, REQUEST_IN_FLIGHT, RouterOptions, SqliteMailStore, root,
    };
    use super::{
        AdmissionRefusal, AdmissionRequest, Budgets, DEAD_LETTER, DRAIN_RETRY_DELAY, LIMITS_UNREAD,
        MAIL_PAUSED, MAX_MAIL_ATTEMPTS, NODE_RATE_LIMITED, RECIPIENT_RATE_LIMITED, Stage,
        WakeAdmission, WakeRequest, usd_micros,
    };
    use crate::StoredSession;
    use crate::hold::tests::{Hold, spend_dollars};
    #[cfg(unix)]
    use crate::peers::RequestIdentity;
    use crate::peers::commission::{
        CommissionAnswer, CommissionOp, CommissionTag, GuidanceFrom, GuidanceTag,
    };
    use crate::peers::ledger::{
        ChannelRead, HistoryAnswer, HistoryNote, HistoryRead, LedgerFailure, Publication,
        WorkAdmission, WorkAnswer, WorkClaim, WorkOp,
    };
    use crate::peers::mail::{
        CHARGE_UNRECORDED, CommandAnswer, LogChannel, LogEntry, MAIL_BACKLOG, MAIL_VERSION,
        MailActor, MailCommand, MailError, MailFrame, MailSettlement, RegisteredAgent, SenderNode,
        SettlementOutcome, SettlementToken, TurnSpend, decode, encode,
    };
    #[cfg(unix)]
    use crate::peers::mail::{HUB_LOST, MailClient};
    #[cfg(unix)]
    use crate::peers::settlement::JOURNAL_UNAVAILABLE;
    #[cfg(unix)]
    use crate::peers::tests::{descriptor, directory};
    use crate::peers::{
        CLOSED, Delivery, EXPIRED_DELIVERY, FULL, HELD_FOR_REVIEW, HELD_INGRESS, MessageKey,
        NO_THREAD, PeerInfo, PublishReceipt, RATE_EXCEEDED, REFUSED_POLICY, RETRY_WINDOW, Route,
        SCREENING, STALE_TARGET, STATUS_CONSUMED, STATUS_DELIVERED, STATUS_HELD, STATUS_QUEUED,
        STATUS_RATE_LIMITED, STATUS_REFUSED, STATUS_UNAVAILABLE, STATUS_UNKNOWN, SendReceipt,
        Sender, THREAD_FULL, THREAD_TOPIC_MISMATCH, ThreadStamp, UNKNOWN_HANDLE, WireMode,
        WorkAction, handle_address, lock, token, wall_ms,
    };
    #[cfg(unix)]
    use crate::peers::{PeerDescriptor, PeerHost, PeerSession};
    #[cfg(unix)]
    use caudra_storage::sessions::StoredPeerControls;

    const HUB: &str = "hub";
    const NODE: &str = "laptop";
    const OTHER_NODE: &str = "desktop";
    const THIRD_NODE: &str = "server";
    const LABEL: &str = "nightly-ci";
    const TOKEN: &str = "mtk_brisk-calm-otter";
    const GROUP: &str = "builders";
    const TOPIC: &str = "ci.builds";
    const OTHER_TOPIC: &str = "ci.deploys";
    const NO_GROUP_WORK: &str = "a thread reply queues no consumer-group work";
    const CALL: u64 = 1;
    const ALIAS: &str = "peer_ci-watcher";
    const WAKEABLE_ALIAS: &str = "peer_night-owl";
    const PAUSED_ALIAS: &str = "peer_paused-owl";
    const UNLINKED_ALIAS: &str = "peer_far-owl";
    const MISSING_ALIAS: &str = "peer_nobody-here";
    const NUMBERED_ALIAS: &str = "peer_nobody-here-2";
    const LONG_ALIAS: &str = "peer_answers-to-a-name-of-32-letters";
    const LONG_NUMBERED_ALIAS: &str = "peer_answers-to-a-name-of-32-l-2";
    /// [`ALIAS`], [`GROUP`] and [`TOPIC`] of the space `Divided` names [`NODE`], as its owner
    /// calls them.
    const FULL_ALIAS: &str = "General/laptop/peer_ci-watcher";
    const FULL_GROUP: &str = "General/laptop/builders";
    const FULL_TOPIC: &str = "General/laptop/ci.builds";
    const LOG_ROWS: u32 = 10;
    const TEXT: &str = "The nightly build failed";
    const OTHER_TEXT: &str = "The nightly build passed";
    const RETRY_KEY: &str = "nightly-build-42";
    const OTHER_LABEL: &str = "weekly-ci";
    const OTHER_GROUP: &str = "reviewers";
    const DEAD_RUN: &str = "run-that-died";
    const OTHER_RUN: &str = "run-after-restart";
    const NAME: &str = "peer";
    #[cfg(unix)]
    const TITLE: &str = "Fix login bug";
    #[cfg(unix)]
    const TITLED_ALIAS: &str = "peer_fix-login-bug";
    #[cfg(unix)]
    const SECOND_TITLED_ALIAS: &str = "peer_fix-login-bug-2";
    const FORGED_NODE: &str = "forged";
    const ROUNDS: usize = 3;
    const DISK_FULL: &str = "database or disk is full";
    const VERSION_FIELD: &str = "v";
    const QUEUED_UNTIL_FIELD: &str = "queued_until_ms";
    const REJECTED: &str = "The owner rejected this message";
    const FORGED_CHAIN: &str = "chn_forged";
    const UNKNOWN_MESSAGE: &str = "pmsg_never-sent-here";
    const STOP_REASON: &str = "The owner stopped this chain";
    const AGENT_MAX_HOPS: u32 = 2;
    const HISTORY_DAYS: u64 = 30;
    const HISTORY_MESSAGES: u64 = 100;
    #[cfg(unix)]
    const REQUEST_ID: &str = "request-1";
    /// What stands where the host's journal belongs, so it cannot open.
    #[cfg(unix)]
    const JOURNAL_BLOCKER: &str = "not a directory";
    #[cfg(unix)]
    const TAKEN_ONCE: &str = "the conversation must take the mail exactly once";

    enum Timeout {
        Never,
        Immediate,
    }

    struct Hub<S: MailStore = MemoryMailStore> {
        router: MailRouter<S>,
        clock: Arc<AtomicU64>,
        /// Holds every drain's wait before it offers mail again, until dropped.
        retry_gate: Mutex<Option<flume::Sender<()>>>,
    }

    impl Hub {
        fn new(timeout: Timeout, max_sends_per_minute: usize) -> Self {
            Self::build(timeout, max_sends_per_minute, None)
        }

        /// A hub keeping its message history in `directory`.
        fn recorded(directory: &Path) -> Self {
            let state = StateDir::from_path(directory.to_owned());
            let history = HubHistory::open(&state, &MessagingConfig::default()).unwrap();
            Self::build(Timeout::Never, super::MAX_SENDS_PER_MINUTE, Some(history))
        }

        /// [`Self::recorded`] as the hub run `run`.
        fn recorded_run(directory: &Path, run: &str) -> Self {
            let state = StateDir::from_path(directory.to_owned());
            let history = HubHistory::open(&state, &MessagingConfig::default()).unwrap();
            Self::with_options(
                MemoryMailStore::default(),
                Timeout::Never,
                Some(history),
                |options| options.run = run.into(),
            )
        }

        fn build(
            timeout: Timeout,
            max_sends_per_minute: usize,
            history: Option<HubHistory>,
        ) -> Self {
            Hub::with_store(
                MemoryMailStore::default(),
                timeout,
                max_sends_per_minute,
                history,
            )
        }

        fn default() -> Self {
            Self::new(Timeout::Never, super::MAX_SENDS_PER_MINUTE)
        }

        fn queued(&self) -> usize {
            lock(&self.router.0.state).store.queue.len()
        }
    }

    impl<S: MailStore> Hub<S> {
        fn with_store(
            store: S,
            timeout: Timeout,
            max_sends_per_minute: usize,
            history: Option<HubHistory>,
        ) -> Self {
            Self::with_options(store, timeout, history, |options| {
                options.max_sends_per_minute = max_sends_per_minute;
                options.max_node_sends_per_minute =
                    max_sends_per_minute.max(options.max_node_sends_per_minute);
                options.max_recipient_sends_per_minute =
                    max_sends_per_minute.max(options.max_recipient_sends_per_minute);
            })
        }

        fn with_options(
            store: S,
            timeout: Timeout,
            history: Option<HubHistory>,
            tune: impl FnOnce(&mut RouterOptions),
        ) -> Self {
            let clock = Arc::new(AtomicU64::new(wall_ms()));
            let now = Arc::clone(&clock);
            let (retry_gate, retried) = flume::unbounded::<()>();
            let mut options = RouterOptions {
                clock: Arc::new(move || now.load(Ordering::Relaxed)),
                forward_timeout: Arc::new(move || -> MailTask {
                    match timeout {
                        Timeout::Never => Box::pin(future::pending()),
                        Timeout::Immediate => Box::pin(future::ready(())),
                    }
                }),
                drain_retry: Arc::new(move || -> MailTask {
                    let retried = retried.clone();
                    Box::pin(async move {
                        let _ = retried.recv_async().await;
                    })
                }),
                ..RouterOptions::default()
            };
            tune(&mut options);
            Self {
                router: MailRouter::build(store, node(HUB), options, history),
                clock,
                retry_gate: Mutex::new(Some(retry_gate)),
            }
        }

        fn advance(&self, by: u64) {
            self.clock.fetch_add(by, Ordering::Relaxed);
        }

        /// Ends every drain's wait, now and from now on.
        fn retry(&self) {
            lock(&self.retry_gate).take();
        }
    }

    /// A store whose disk is full until `freed`: it reads, and refuses every
    /// new row and every admission.
    #[derive(Default)]
    struct FullDisk {
        store: MemoryMailStore,
        freed: bool,
    }

    impl FullDisk {
        fn writable(&self) -> Result<(), String> {
            if self.freed {
                Ok(())
            } else {
                Err(DISK_FULL.into())
            }
        }
    }

    impl MailStore for FullDisk {
        fn resolve(&mut self, alias: &str, agent: Option<&AgentId>) -> Result<Resolution, String> {
            self.store.resolve(alias, agent)
        }
        fn agent(&mut self, agent: &AgentId) -> Result<Option<Agent>, String> {
            self.store.agent(agent)
        }
        fn alias(&mut self, agent: &AgentId) -> Result<Option<String>, String> {
            self.store.alias(agent)
        }
        fn conversation(&mut self, agent: &AgentId) -> Result<Option<ConversationBinding>, String> {
            self.store.conversation(agent)
        }
        fn revision(&mut self, agent: &AgentId) -> Result<Option<Revision>, String> {
            self.store.revision(agent)
        }
        fn mark_admitted(&mut self, id: i64, admission: &StoredAdmission) -> Result<bool, String> {
            self.writable()?;
            self.store.mark_admitted(id, admission)
        }
        fn settle(&mut self, token: &SettlementToken, now_ms: u64) -> Result<Settlement, String> {
            self.store.settle(token, now_ms)
        }
        fn reject(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, String> {
            self.store.reject(id, reason, now_ms)
        }
        fn dead_letter(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, String> {
            self.store.dead_letter(id, reason, now_ms)
        }
        fn note_problem(&mut self, id: i64, reason: &str) -> Result<bool, String> {
            self.store.note_problem(id, reason)
        }
        fn outcome(&mut self, id: i64) -> Result<Option<MailOutcome>, String> {
            self.store.outcome(id)
        }
        fn inbox(&mut self, query: &InboxQuery) -> Result<InboxPage, String> {
            self.store.inbox(query)
        }
        fn pin(&mut self, alias: &str) -> Result<Option<AgentPin>, String> {
            self.store.pin(alias)
        }
        fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), String> {
            self.store.insert_pin(pin)
        }
        fn touch(&mut self, agent: &AgentId, seen_ms: u64) -> Result<(), String> {
            self.store.touch(agent, seen_ms)
        }
        fn holder(&mut self, agent: &AgentId) -> Result<Option<SessionId>, String> {
            self.store.holder(agent)
        }
        fn hold(&mut self, agent: &AgentId, session: SessionId) -> Result<(), String> {
            self.store.hold(agent, session)
        }
        fn held_by(&mut self, session: SessionId) -> Result<Vec<AgentPin>, String> {
            self.store.held_by(session)
        }
        fn prune(&mut self, seen_before_ms: u64) -> Result<usize, String> {
            self.store.prune(seen_before_ms)
        }
        fn queued_id(
            &mut self,
            agent: &AgentId,
            sender_route: &str,
            message_id: &str,
        ) -> Result<Option<i64>, String> {
            self.store.queued_id(agent, sender_route, message_id)
        }
        fn enqueue(&mut self, mail: &NewMail) -> Result<i64, String> {
            self.writable()?;
            self.store.enqueue(mail)
        }
        fn replace(&mut self, id: i64, message_id: &str, delivery: &str) -> Result<bool, String> {
            self.writable()?;
            self.store.replace(id, message_id, delivery)
        }
        fn queued(&mut self, agent: &AgentId) -> Result<Vec<QueuedMail>, String> {
            self.store.queued(agent)
        }
        fn queued_row(&mut self, id: i64) -> Result<Option<QueuedMail>, String> {
            self.store.queued_row(id)
        }
        fn attempted(&mut self, id: i64) -> Result<(), String> {
            self.store.attempted(id)
        }
        fn unattempted(&mut self, id: i64) -> Result<(), String> {
            self.store.unattempted(id)
        }
        fn delete(&mut self, id: i64) -> Result<(), String> {
            self.store.delete(id)
        }
        fn expire(&mut self, now_ms: u64) -> Result<usize, String> {
            self.store.expire(now_ms)
        }
        fn prune_chains(&mut self, now_ms: u64) -> Result<(), String> {
            self.store.prune_chains(now_ms)
        }
        fn counts(&mut self, agent: &AgentId) -> Result<MailCounts, String> {
            self.store.counts(agent)
        }
        fn link(&mut self, link: &MailLink) -> Result<(), String> {
            self.store.link(link)
        }
        fn linked(
            &mut self,
            recipient: &LinkRecipient,
            sender_route: &str,
            message_id: &str,
        ) -> Result<Option<MailLink>, String> {
            self.store.linked(recipient, sender_route, message_id)
        }
        fn delivered(&mut self, sender_route: &str, message_id: &str) -> Result<bool, String> {
            self.store.delivered(sender_route, message_id)
        }
        fn chain(&mut self, chain_id: &str) -> Result<Option<Chain>, String> {
            self.store.chain(chain_id)
        }
        fn stop_chain(&mut self, chain_id: &str, reason: &str) -> Result<bool, String> {
            self.store.stop_chain(chain_id, reason)
        }
        fn root_token(&mut self, chain_id: &str, token: &str, now_ms: u64) -> Result<(), String> {
            self.store.root_token(chain_id, token, now_ms)
        }
        fn report(&mut self, report: &SpendReport, now_ms: u64) -> Result<Charge, String> {
            self.writable()?;
            self.store.report(report, now_ms)
        }
        fn agent_spend(&mut self, agent: &AgentId, day: u64) -> Result<Spend, String> {
            self.store.agent_spend(agent, day)
        }
        fn token_spend(&mut self, token: &str, day: u64) -> Result<Spend, String> {
            self.store.token_spend(token, day)
        }
        fn token_limit(&mut self, token: &str) -> Result<Option<u64>, String> {
            self.store.token_limit(token)
        }
        fn dead_letter_chain(
            &mut self,
            chain_id: &str,
            reason: &str,
            now_ms: u64,
        ) -> Result<Vec<i64>, String> {
            self.store.dead_letter_chain(chain_id, reason, now_ms)
        }
        fn waiting(&mut self) -> Result<Vec<AgentPin>, String> {
            self.store.waiting()
        }
        fn paused(&mut self) -> Result<bool, String> {
            self.store.paused()
        }
        fn set_paused(&mut self, paused: bool) -> Result<(), String> {
            self.store.set_paused(paused)
        }
        fn subscribers(&mut self) -> Result<Vec<super::Subscriber>, String> {
            self.store.subscribers()
        }
    }

    fn node(id: &str) -> SenderNode {
        SenderNode {
            id: id.into(),
            label: format!("{id} machine"),
        }
    }

    fn route(host: &str) -> Route {
        Route {
            host: host.into(),
            session: SessionId::generate(),
            generation: token().unwrap(),
        }
    }

    fn peer(route: &Route, handle: Option<&str>) -> PeerInfo {
        PeerInfo {
            space: None,
            target: route.target(),
            agent: None,
            session_id: route.session,
            name: NAME.into(),
            handle: handle.map(str::to_owned),
            derived: false,
            cwd: PathBuf::from("/"),
            busy: false,
            blocked: false,
            inbound: InboundPolicy::Auto,
            topics: Vec::new(),
            broadcasts: false,
            groups: Vec::new(),
            status: None,
        }
    }

    fn delivery(from: &Route) -> Delivery {
        Delivery {
            message_id: token().unwrap(),
            issued_ms: wall_ms(),
            target: String::new(),
            sender: Sender {
                route: from.clone(),
                name: NAME.into(),
                handle: None,
                canonical_cwd: None,
                mode: WireMode::Build,
                permission_mode: PermissionMode::Ask,
                external: false,
                hook: None,
                node: Some(node(FORGED_NODE)),
                ingress_token: None,
                viewer: None,
                external_hold: false,
            },
            text: TEXT.into(),
            reply_to: None,
            reply_sender: None,
            audience: PeerAudience::Direct,
            cause: None,
            chain: None,
            commission: None,
            thread: None,
            quiet: false,
        }
    }

    fn run(task: Option<MailTask>) {
        if let Some(task) = task {
            smol::spawn(task).detach();
        }
    }

    /// A linked instance with one session, which answers to `handle`.
    struct Node<S: MailStore = MemoryMailStore> {
        connection: MailConnection<S>,
        frames: flume::Receiver<MailFrame>,
        route: Route,
        next_send: u64,
    }

    impl<S: MailStore> Node<S> {
        fn link(hub: &Hub<S>, id: &str, handle: Option<&str>) -> Self {
            Self::link_as(hub, id, route(&token().unwrap()), handle)
        }

        /// Links the instance whose one session is at `route`.
        fn link_as(hub: &Hub<S>, id: &str, route: Route, handle: Option<&str>) -> Self {
            let (connection, frames) = hub.router.connect(node(id));
            let host = route.host.clone();
            let mut linked = Self {
                connection,
                frames,
                route,
                next_send: 0,
            };
            linked.receive(MailFrame::Hello { host });
            assert!(matches!(linked.next(), MailFrame::Welcome { node, .. } if node == id));
            linked.roster(handle);
            linked
        }

        /// Links the instance whose one session at `route` answers to
        /// `handle`, a name Caudra derived for it.
        fn link_derived(hub: &Hub<S>, id: &str, route: Route, handle: &str) -> Self {
            let linked = Self::link_as(hub, id, route, None);
            linked.receive(MailFrame::Roster {
                spaces: Default::default(),
                peers: vec![PeerInfo {
                    derived: true,
                    ..peer(&linked.route, Some(handle))
                }],
            });
            linked
        }

        fn roster(&mut self, handle: Option<&str>) {
            let peers = vec![peer(&self.route, handle)];
            self.receive(MailFrame::Roster {
                spaces: Default::default(),
                peers,
            });
        }

        fn receive(&self, frame: MailFrame) {
            run(self.connection.receive(frame).unwrap());
        }

        fn next(&self) -> MailFrame {
            smol::block_on(self.frames.recv_async()).unwrap()
        }

        /// Sends `delivery` to `target` without waiting for the answer.
        fn send(&mut self, target: &str, delivery: Delivery) -> u64 {
            self.send_keyed(target, delivery, None)
        }

        /// [`Self::send`] under the retry `key`, if any.
        fn send_keyed(&mut self, target: &str, delivery: Delivery, key: Option<&str>) -> u64 {
            self.next_send += 1;
            self.receive(MailFrame::Send {
                id: self.next_send,
                target: target.into(),
                delivery: Box::new(delivery),
                key: key.map(str::to_owned),
            });
            self.next_send
        }

        fn sent(&self) -> SendReceipt {
            match self.next() {
                MailFrame::Sent { receipt, .. } => receipt,
                frame => panic!("expected an answer, got {frame:?}"),
            }
        }

        fn delivered(&self) -> (u64, Delivery) {
            let (id, delivery, _) = self.delivered_until();
            (id, delivery)
        }

        fn durable_delivery(&self) -> (u64, Delivery, MailSettlement) {
            match self.next() {
                MailFrame::Deliver {
                    id,
                    delivery,
                    settlement: Some(settlement),
                    ..
                } => (id, *delivery, settlement),
                frame => panic!("expected durable delivery, got {frame:?}"),
            }
        }

        fn settle_mail(
            &self,
            token: SettlementToken,
            outcome: SettlementOutcome,
        ) -> Option<String> {
            self.receive(MailFrame::Settle {
                id: CALL,
                token,
                outcome,
            });
            match self.next() {
                MailFrame::Settled { id: CALL, refusal } => refusal,
                frame => panic!("expected settlement, got {frame:?}"),
            }
        }

        /// The next delivery, with when the hub's queue drops it.
        fn delivered_until(&self) -> (u64, Delivery, Option<u64>) {
            match self.next() {
                MailFrame::Deliver {
                    id,
                    delivery,
                    queued_until_ms,
                    ..
                } => (id, *delivery, queued_until_ms),
                frame => panic!("expected a delivery, got {frame:?}"),
            }
        }

        fn answer(&self, id: u64, delivery: &Delivery) {
            self.answer_with(id, delivery, STATUS_QUEUED, None);
        }

        /// The next delivery, once it is answered.
        fn take(&self) -> Delivery {
            let (id, delivery) = self.delivered();
            self.answer(id, &delivery);
            delivery
        }

        fn recall(&self, read: HistoryRead) -> Result<HistoryAnswer, LedgerFailure> {
            self.receive(MailFrame::Recall {
                id: CALL,
                route: self.route.target(),
                read: Box::new(read),
            });
            match self.next() {
                MailFrame::Recalled { result, .. } => result.map(|answer| *answer),
                frame => panic!("expected a history answer, got {frame:?}"),
            }
        }

        /// Notes that `delivery` reached `status` for its session.
        fn note_reached(&self, delivery: &Delivery, status: &str) {
            self.receive(MailFrame::Note {
                route: self.route.target(),
                note: Box::new(HistoryNote::Reached {
                    sender_route: delivery.sender.route.target(),
                    message_id: delivery.message_id.clone(),
                    name: LABEL.into(),
                    handle: Some(ALIAS.into()),
                    status: status.into(),
                    reason: None,
                }),
            });
        }

        /// Runs the commission operation `op`, whose answer
        /// [`Self::commissioned`] reads.
        fn commission(&self, op: CommissionOp) {
            self.receive(MailFrame::Commission {
                id: CALL,
                route: self.route.target(),
                op: Box::new(op),
            });
        }

        fn commissioned(&self) -> Result<CommissionAnswer, LedgerFailure> {
            match self.next() {
                MailFrame::Commissioned { result, .. } => result.map(|answer| *answer),
                frame => panic!("expected a commission answer, got {frame:?}"),
            }
        }

        /// Requests a commission of the agent at `target`, which `assignee`
        /// takes, and answers the request it got with the commission's id.
        fn request_of(&self, assignee: &Self, target: &str) -> (CommissionId, Delivery) {
            self.commission(CommissionOp::Request {
                target: target.into(),
                key: RETRY_KEY.into(),
                deadline_ms: None,
                delivery: Box::new(delivery(&self.route)),
            });
            let request = assignee.take();
            match self.commissioned() {
                Ok(CommissionAnswer::Requested { commission, .. }) => (commission.id, request),
                answer => panic!("expected a commission, got {answer:?}"),
            }
        }

        /// Accepts and claims `commission`, answering its lease.
        fn lease(&self, commission: CommissionId) -> String {
            self.commission(CommissionOp::Accept { commission });
            self.commissioned().unwrap();
            self.commission(CommissionOp::Claim { commission });
            match self.commissioned() {
                Ok(CommissionAnswer::Claimed { token, .. }) => token,
                answer => panic!("expected a lease, got {answer:?}"),
            }
        }

        fn answer_with(&self, id: u64, delivery: &Delivery, status: &str, reason: Option<&str>) {
            self.receive(MailFrame::Receipt {
                id,
                receipt: SendReceipt::new(status, &delivery.message_id, reason),
            });
        }

        fn claim(&self, handle: &str) -> Option<String> {
            self.receive(MailFrame::Claim {
                space: None,
                id: CALL,
                session: self.route.session,
                handle: handle.into(),
            });
            match self.next() {
                MailFrame::Claimed { id, refusal } if id == CALL => refusal,
                frame => panic!("expected a claim answer, got {frame:?}"),
            }
        }

        fn command(&self, command: MailCommand) -> CommandAnswer {
            self.receive(MailFrame::Command {
                id: CALL,
                command: Box::new(command),
            });
            match self.next() {
                MailFrame::Answer { id, answer } if id == CALL => *answer,
                frame => panic!("expected a command answer, got {frame:?}"),
            }
        }

        fn handles(&self) -> Vec<(String, Option<String>)> {
            self.receive(MailFrame::List {
                viewer: None,
                id: CALL,
            });
            let MailFrame::Peers { peers, .. } = self.next() else {
                panic!("expected the directory");
            };
            peers
                .into_iter()
                .map(|peer| (peer.target, peer.handle))
                .collect()
        }
    }

    fn receipt_of(answer: CommandAnswer) -> PublishReceipt {
        match answer {
            CommandAnswer::Receipt { receipt, .. } => receipt,
            answer => panic!("expected a receipt, got {answer:?}"),
        }
    }

    fn reason(receipt: &SendReceipt) -> (&str, Option<&str>) {
        (receipt.status.as_str(), receipt.reason.as_deref())
    }

    fn reason_of(receipt: &PublishReceipt) -> Vec<(&str, Option<&str>)> {
        receipt
            .recipients
            .iter()
            .map(|recipient| (recipient.status.as_str(), recipient.reason.as_deref()))
            .collect()
    }

    #[test]
    fn the_hub_inbox_shows_mail_its_receiver_held_after_screening() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let impostor = Node::link(&hub, NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (id, received, settlement) = holder.durable_delivery();
        holder.answer_with(id, &received, STATUS_QUEUED, Some(SCREENING));
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(SCREENING)));
        let held = || {
            hub.router
                .inbox(&InboxQuery {
                    kinds: Vec::new(),
                    agent: None,
                    before: None,
                    limit: 1,
                })
                .unwrap()
                .entries
                .iter()
                .any(|entry| entry.kind == InboxKind::Held)
        };
        let admitted = MailFrame::Admitted {
            token: settlement.token,
            status: STATUS_HELD.into(),
            reason: Some(HELD_FOR_REVIEW.into()),
        };
        impostor.receive(admitted.clone());
        assert!(!held());
        holder.receive(admitted);
        assert!(held());
    }

    #[test_case(false; "settled")]
    #[test_case(true; "rejected")]
    fn phase3_settlement_checks_endpoint_and_replays(rejected: bool) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let impostor = Node::link(&hub, NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (id, received, settlement) = holder.durable_delivery();
        holder.answer(id, &received);
        sender.sent();
        assert_eq!(hub.queued(), 1);
        let outcome = if rejected {
            SettlementOutcome::Rejected {
                reason: REJECTED.into(),
            }
        } else {
            SettlementOutcome::Settled
        };
        assert_eq!(
            impostor
                .settle_mail(settlement.token.clone(), outcome.clone())
                .as_deref(),
            Some(super::INVALID_SETTLEMENT)
        );
        let mut forged = settlement.token.clone();
        forged.nonce = token().unwrap();
        assert_eq!(
            holder.settle_mail(forged, outcome.clone()).as_deref(),
            Some(super::INVALID_SETTLEMENT)
        );
        assert_eq!(
            holder.settle_mail(settlement.token.clone(), outcome.clone()),
            None
        );
        assert_eq!(holder.settle_mail(settlement.token.clone(), outcome), None);
        assert_eq!(hub.queued(), 0);
        let result = lock(&hub.router.0.state)
            .store
            .outcome(settlement.token.row)
            .unwrap()
            .unwrap();
        assert_eq!(
            result.kind,
            if rejected {
                OutcomeKind::Rejected
            } else {
                OutcomeKind::Settled
            }
        );
    }

    #[test_case(STATUS_QUEUED; "queued")]
    #[test_case(STATUS_HELD; "held")]
    fn phase3_admitted_mail_survives_relink_without_blocking_the_drain(status: &str) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (id, received, first) = holder.durable_delivery();
        holder.answer_with(id, &received, status, None);
        sender.sent();
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (id, received, second) = holder.durable_delivery();
        holder.answer(id, &received);
        sender.sent();
        assert_eq!(hub.queued(), 2);
        assert_eq!(
            holder.settle_mail(second.token, SettlementOutcome::Settled),
            None
        );
        drop(holder);
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let (id, received, replay) = holder.durable_delivery();
        assert_eq!(first, replay);
        holder.answer(id, &received);
        assert_eq!(
            holder.settle_mail(replay.token.clone(), SettlementOutcome::Settled),
            None
        );
        assert_eq!(
            holder.settle_mail(replay.token, SettlementOutcome::Settled),
            None
        );
        assert_eq!(hub.queued(), 0);
    }

    #[test_case(false; "retired")]
    #[test_case(true; "reclaimed")]
    fn phase3_alias_resolution_refuses_unsafe_bare_names(reclaimed: bool) {
        let hub = Hub::default();
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let (old, agent) = {
            let mut state = lock(&hub.router.0.state);
            let binding = state
                .store
                .aliases
                .get_mut(ALIAS)
                .unwrap()
                .last_mut()
                .unwrap();
            binding.retired_ms = Some(wall_ms());
            let old = binding.agent;
            let mut binding = binding.clone();
            if reclaimed {
                let mut agent = state.store.agents[&old].clone();
                agent.id = AgentId::generate();
                binding.agent = agent.id;
                binding.generation += 1;
                binding.retired_ms = None;
                binding.requires_agent_id = true;
                state.store.agents.insert(agent.id, agent);
                state
                    .store
                    .aliases
                    .get_mut(ALIAS)
                    .unwrap()
                    .push(binding.clone());
            }
            (old, binding.agent)
        };
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        assert_eq!(
            reason(&sender.sent()),
            (
                STATUS_REFUSED,
                Some(if reclaimed {
                    super::ALIAS_AGENT_REQUIRED
                } else {
                    super::ALIAS_RETIRED
                })
            )
        );
        sender.send(&format!("@{ALIAS}#{agent}"), delivery(&sender.route));
        assert_eq!(
            reason(&sender.sent()),
            if reclaimed {
                (STATUS_QUEUED, Some(QUEUED_AT_HUB))
            } else {
                (STATUS_REFUSED, Some(super::ALIAS_RETIRED))
            }
        );
        sender.send(&format!("@{ALIAS}#{old}"), delivery(&sender.route));
        assert_eq!(
            reason(&sender.sent()),
            (STATUS_REFUSED, Some(super::ALIAS_RETIRED))
        );
    }

    fn definition(policy: &str) -> AgentDefinition {
        AgentDefinition {
            cwd: "/".into(),
            model: None,
            profile: None,
            mode: "build".into(),
            inbound_policy: policy.into(),
            permission_ceiling: "ask".into(),
            enabled: true,
            wake: WakeLimits {
                max_concurrent: 1.try_into().unwrap(),
                per_hour: 1.try_into().unwrap(),
            },
            budget: None,
            limits: Default::default(),
            subscriptions: Default::default(),
        }
    }

    /// Creates the space `name` in General.
    fn create_space(registry: &AgentRegistry, name: &str) -> SpaceId {
        let spaces = registry.spaces();
        let space = spaces.made(name);
        spaces.changed(space, |space| space.parent = Some(GENERAL));
        space
    }

    /// Creates a persistent agent on `node` in `space` that no session holds.
    fn create_agent(
        registry: &mut AgentRegistry,
        space: SpaceId,
        node: &str,
        alias: &str,
    ) -> AgentId {
        let agent = AgentId::generate();
        register(registry, agent, space, node, alias);
        agent
    }

    fn register(
        registry: &mut AgentRegistry,
        agent: AgentId,
        space: SpaceId,
        node: &str,
        alias: &str,
    ) {
        let new = NewAgent {
            id: agent,
            node: node.into(),
            origin_hub: HUB.into(),
            generated: false,
            created_ms: wall_ms(),
        };
        registry
            .create(space, &new, Some(alias), &definition("accept"), wall_ms())
            .unwrap();
    }

    fn persistent(hub: &Hub, session: SessionId) -> AgentId {
        let mut state = lock(&hub.router.0.state);
        let agent = state.store.pin(ALIAS).unwrap().unwrap().agent;
        state.store.agents.get_mut(&agent).unwrap().persistent = true;
        state.store.conversations.insert(
            agent,
            ConversationBinding {
                agent,
                session,
                generation: 1,
                bound_ms: wall_ms(),
            },
        );
        state.store.revisions.insert(
            agent,
            Revision {
                agent,
                revision: 1,
                created_ms: wall_ms(),
                definition: definition("accept"),
            },
        );
        agent
    }

    /// Registers a persistent agent under `alias`, pinned to `node`, that no
    /// session holds.
    fn asleep(hub: &Hub, alias: &str, node: &str) -> AgentId {
        let mut state = lock(&hub.router.0.state);
        let agent = AgentId::generate();
        state
            .store
            .insert_pin(&AgentPin {
                agent,
                alias: alias.into(),
                node: node.into(),
                origin_hub: HUB.into(),
                generated: false,
                created_ms: wall_ms(),
                seen_ms: wall_ms(),
            })
            .unwrap();
        state.store.agents.get_mut(&agent).unwrap().persistent = true;
        state.store.revisions.insert(
            agent,
            Revision {
                agent,
                revision: 1,
                created_ms: wall_ms(),
                definition: definition("auto"),
            },
        );
        agent
    }

    /// A wake host whose linked machines are `nodes`; it wakes nothing.
    struct Linked(Vec<&'static str>);

    impl super::WakeHost for Linked {
        fn wake<'a>(
            &'a self,
            _: &'a AgentId,
            _: &'a Revision,
            _: Option<&'a ConversationBinding>,
            _: &'a super::WakeSender,
        ) -> super::MailFuture<'a, super::WakeRequest> {
            Box::pin(future::ready(super::WakeRequest::Deferred {
                reason: NO_ANSWER.into(),
            }))
        }

        fn reaches(&self, node: &str) -> bool {
            self.0.contains(&node)
        }
    }

    fn listed<S: MailStore>(node: &Node<S>) -> (Vec<PeerInfo>, Vec<RegisteredAgent>) {
        node.receive(MailFrame::List {
            viewer: None,
            id: CALL,
        });
        match node.next() {
            MailFrame::Peers { peers, asleep, .. } => (peers, asleep),
            frame => panic!("expected the directory, got {frame:?}"),
        }
    }

    struct Divided {
        directory: TempDir,
        registry: AgentRegistry,
        log: MessageLog,
        private: SpaceId,
        agent: AgentId,
        owner: Node<SqliteMailStore>,
        caller: Node<SqliteMailStore>,
    }

    impl Divided {
        fn new() -> Self {
            Self::with_caller_on(OTHER_NODE)
        }

        fn with_caller_on(caller: &str) -> Self {
            let directory = tempdir().unwrap();
            let state = StateDir::from_path(directory.path().to_owned());
            let mut registry = AgentRegistry::open(&state).unwrap();
            let private = create_space(&registry, NODE);
            let hub = Hub::with_store(
                SqliteMailStore::open(&state).unwrap(),
                Timeout::Never,
                super::MAX_SENDS_PER_MINUTE,
                Some(HubHistory::open(&state, &MessagingConfig::default()).unwrap()),
            );
            let owner = Node::link(&hub, NODE, None);
            let caller = Node::link(&hub, caller, Some(WAKEABLE_ALIAS));
            let agent = create_agent(&mut registry, private, NODE, ALIAS);
            registry
                .bind_conversation(&agent, &owner.route.session, None, wall_ms())
                .unwrap();
            let frame = MailFrame::roster(vec![PeerInfo {
                space: Some(private),
                agent: Some(agent),
                ..peer(&owner.route, Some(ALIAS))
            }]);
            let bytes = encode(&frame).unwrap();
            owner.receive(decode(&bytes[4..]).unwrap());
            let log = MessageLog::open_existing(&state).unwrap();
            Self {
                directory,
                registry,
                log,
                private,
                agent,
                owner,
                caller,
            }
        }

        fn address(&self) -> String {
            format!("@{ALIAS}#{}", self.agent)
        }

        fn share(&self, kind: ItemKind, access: Option<Access>) {
            let item = if kind == ItemKind::Agent {
                self.agent.to_string()
            } else {
                scoped(self.private, TOPIC)
            };
            self.registry
                .spaces()
                .share(kind, &item, GENERAL, access, HUB)
                .unwrap();
        }

        fn state(&self) -> StateDir {
            StateDir::from_path(self.directory.path().to_owned())
        }

        /// Saves `session` in `space`, or undecided without one.
        fn save(&self, session: SessionId, space: Option<SpaceId>) -> SessionDatabase {
            let mut database = SessionDatabase::open_state(&self.state()).unwrap();
            let mut saved = StoredSession::new("test/model", "/");
            saved.id = session;
            saved.set_space(space);
            database.save(&saved, None).unwrap();
            database
        }

        /// Lists the caller in the private space, under `handle`.
        fn admit_caller(&self, handle: Option<&str>) {
            self.caller.receive(MailFrame::Roster {
                spaces: [(self.caller.route.session, self.private)].into(),
                peers: vec![peer(&self.caller.route, handle)],
            });
        }

        /// The sessions `viewer`, a session in the space beside it, sees.
        fn seen_by(&self, viewer: SessionId, space: SpaceId) -> Vec<PeerInfo> {
            self.caller.receive(MailFrame::List {
                id: CALL,
                viewer: Some((viewer, space)),
            });
            match self.caller.next() {
                MailFrame::Peers { peers, .. } => peers,
                frame => panic!("expected the directory, got {frame:?}"),
            }
        }

        /// Asks the hub as its owner.
        fn ask(&self, request: MailCommand) -> smol::Task<CommandAnswer> {
            self.ask_as(MailActor::Owner, request)
        }

        fn ask_as(&self, actor: MailActor, request: MailCommand) -> smol::Task<CommandAnswer> {
            let router = self.caller.connection.router.clone();
            let command = MailCommand::As {
                actor,
                request: Box::new(request),
            };
            smol::spawn(async move { router.command(node(HUB), command).await })
        }

        /// The owner's log of `channel`, newest first.
        fn owner_log(&self, channel: LogChannel) -> Vec<LogEntry> {
            let limit = LOG_ROWS;
            match smol::block_on(self.ask(MailCommand::Log { channel, limit })) {
                CommandAnswer::Log { entries } => entries,
                answer => panic!("expected the log, got {answer:?}"),
            }
        }

        /// Creates [`GROUP`] on [`TOPIC`], both of the private space.
        fn create_group(&mut self) {
            self.log
                .create_group(
                    &scoped(self.private, GROUP),
                    &[TOPIC.into()],
                    &GroupPolicy::default(),
                    wall_ms(),
                )
                .unwrap();
        }

        /// Queues a post for the group it creates, answering the work's name.
        fn queue_work(&mut self) -> String {
            self.create_group();
            let (_, receipt) = self.post();
            assert_eq!(receipt.queued[0].group, GROUP);
            receipt.queued[0].work.clone()
        }

        fn claim(&self) -> WorkClaim {
            let claimed = self.work(WorkOp::Claim {
                name: NAME.into(),
                handle: None,
                groups: vec![GROUP.into()],
                admission: WorkAdmission {
                    inbound: InboundPolicy::Auto,
                    screens: false,
                },
            });
            match claimed {
                Ok(WorkAnswer::Claimed { claim: Some(claim) }) => *claim,
                answer => panic!("expected a claim, got {answer:?}"),
            }
        }

        fn recall(&self, read: HistoryRead) -> HistoryAnswer {
            self.caller.recall(read).unwrap()
        }

        /// Has `assignee` do `commission`, answering what the history records
        /// of its outcome.
        fn outcome_of(
            &self,
            assignee: &Node<SqliteMailStore>,
            commission: CommissionId,
        ) -> LogEntry {
            let token = assignee.lease(commission);
            assignee.commission(CommissionOp::Complete {
                commission,
                token,
                result: TEXT.into(),
                evidence: Vec::new(),
            });
            assignee.commissioned().unwrap();
            self.owner_log(LogChannel::All).remove(0)
        }

        fn retire_agent(&mut self) {
            self.registry
                .set_lifecycle(&self.agent, Lifecycle::Retired, wall_ms())
                .unwrap();
        }

        fn work(&self, op: WorkOp) -> Result<WorkAnswer, String> {
            self.caller.receive(MailFrame::Work {
                id: CALL,
                route: self.caller.route.target(),
                op: Box::new(op),
            });
            let MailFrame::Worked { result, .. } = self.caller.next() else {
                panic!()
            };
            result.map(|answer| *answer).map_err(|error| error.reason())
        }

        fn post(&self) -> (Delivery, PublishReceipt) {
            let root = Delivery {
                audience: topic(),
                ..delivery(&self.owner.route)
            };
            publish(&self.owner, root.clone());
            (root, *self.owner.published().0.unwrap())
        }
    }

    #[test]
    fn legacy_peer_is_general() {
        let mut fixture = Divided::new();
        let roster = MailFrame::roster(vec![peer(&fixture.caller.route, None)]);
        let body = serde_json::to_value(roster).unwrap();
        assert!(body.get("spaces").is_none());
        let (peers, asleep) = listed(&fixture.caller);
        assert!(asleep.is_empty());
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].target, fixture.caller.route.target());
        assert_eq!(fixture.caller.claim(ALIAS), None);
        fixture.caller.roster(Some(ALIAS));
        assert_eq!(
            fixture.caller.handles(),
            vec![(fixture.caller.route.target(), Some(ALIAS.into()))]
        );
        let target = fixture.owner.route.target();
        fixture
            .caller
            .send(&target, delivery(&fixture.caller.route));
        assert_eq!(
            reason(&fixture.caller.sent()),
            (STATUS_REFUSED, Some(STALE_TARGET))
        );
        assert!(fixture.owner.frames.is_empty());
    }

    #[test]
    fn a_displaced_generated_name_does_not_inherit_the_incoming_agents_mail() {
        let mut fixture = Divided::new();
        fixture.caller.receive(MailFrame::roster(vec![PeerInfo {
            derived: true,
            ..peer(&fixture.caller.route, Some(MISSING_ALIAS))
        }]));
        let incoming = create_agent(
            &mut fixture.registry,
            fixture.private,
            OTHER_NODE,
            MISSING_ALIAS,
        );
        fixture
            .registry
            .spaces()
            .move_agent(incoming, GENERAL, HUB)
            .unwrap();
        fixture.caller.receive(MailFrame::List {
            id: CALL,
            viewer: None,
        });
        assert!(
            matches!(fixture.caller.next(), MailFrame::Conflict {handle, ..} if handle == MISSING_ALIAS)
        );
        let MailFrame::Peers { peers, asleep, .. } = fixture.caller.next() else {
            panic!()
        };
        assert_eq!(peers[0].handle, None);
        assert_eq!(asleep[0].agent, incoming);
    }

    #[test_case(true ; "its_name_first")]
    #[test_case(false ; "its_conversation_first")]
    fn an_agent_that_moves_leaves_its_name_to_nobody(name_first: bool) {
        let fixture = Divided::new();
        let session = fixture.owner.route.session;
        let move_name = || {
            let spaces = fixture.registry.spaces();
            spaces
                .follow_sessions(NODE, &[(session, GENERAL)].into())
                .unwrap();
            listed(&fixture.caller);
        };
        let move_conversation = || {
            fixture.owner.receive(MailFrame::roster(vec![PeerInfo {
                agent: Some(fixture.agent),
                ..peer(&fixture.owner.route, Some(ALIAS))
            }]));
        };

        if name_first {
            move_name();
            move_conversation();
        } else {
            move_conversation();
            move_name();
        }

        for left in [scoped(fixture.private, ALIAS), format!("{ALIAS}-2")] {
            let found = fixture.registry.resolve(&left, None).unwrap();
            assert_eq!(found, Resolution::Unknown, "{left}");
        }
        let (peers, _) = listed(&fixture.caller);
        let moved = peers.iter().find(|peer| peer.session_id == session);
        assert_eq!(moved.unwrap().handle.as_deref(), Some(ALIAS));
    }

    #[test]
    fn sending_by_session_id_keeps_the_targets_space_when_two_sessions_share_a_name() {
        let mut fixture = Divided::new();
        fixture.caller.roster(Some(ALIAS));
        let target = fixture.owner.route.session;
        for session in [target, SessionId::generate()] {
            assert_eq!(
                fixture.caller.command(to_session(session, None)),
                CommandAnswer::refused(SESSION_UNREACHABLE)
            );
        }
        assert!(fixture.owner.frames.is_empty());
        let sent = fixture.ask(to_session(target, None));
        fixture.owner.take();
        let receipt = receipt_of(smol::block_on(sent));
        assert_eq!(receipt.recipients[0].status, STATUS_QUEUED);
        assert!(fixture.caller.frames.is_empty());
    }

    #[test]
    fn a_saved_name_of_an_unknown_session_does_not_reach_its_namesake_in_general() {
        let fixture = Divided::new();
        fixture.caller.receive(MailFrame::roster(Vec::new()));

        let sent = fixture.ask(to_session(SessionId::generate(), Some(WAKEABLE_ALIAS)));

        assert_eq!(
            smol::block_on(sent),
            CommandAnswer::refused(SESSION_UNREACHABLE)
        );
    }

    #[test]
    fn the_saved_session_decides_before_the_roster_even_when_undecided() {
        let fixture = Divided::with_caller_on(HUB);
        let session = fixture.caller.route.session;
        let database = fixture.save(session, None);
        let visible = || fixture.seen_by(session, fixture.private);
        assert!(visible().is_empty());
        database
            .spaces()
            .move_sessions(&[session], fixture.private, HUB)
            .unwrap();
        assert_eq!(visible().len(), 2);
        database
            .spaces()
            .move_sessions(&[session], GENERAL, HUB)
            .unwrap();
        let peers = visible();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].target, fixture.caller.route.target());
    }

    #[test]
    fn a_linked_session_is_where_its_machine_says_though_the_hub_saved_one_of_its_id() {
        let fixture = Divided::new();
        let session = fixture.caller.route.session;
        fixture.save(session, Some(GENERAL));

        fixture.admit_caller(Some(WAKEABLE_ALIAS));

        let listed_in = |space| {
            let mut peers = fixture.seen_by(session, space);
            peers.retain(|peer| peer.session_id == session);
            peers.pop().and_then(|peer| peer.handle)
        };
        assert_eq!(listed_in(GENERAL), None);
        assert_eq!(listed_in(fixture.private).as_deref(), Some(WAKEABLE_ALIAS));
        let left = fixture.registry.resolve(WAKEABLE_ALIAS, None).unwrap();
        assert_eq!(left, Resolution::Unknown);
    }

    #[test]
    fn shared_agent_reply_requires_live_share() {
        let mut fixture = Divided::new();
        let target = fixture.address();
        fixture.share(ItemKind::Agent, Some(Access::Read));
        let (peers, _) = listed(&fixture.caller);
        let shared = peers
            .iter()
            .find(|peer| peer.agent == Some(fixture.agent))
            .unwrap();
        assert!(shared.cwd.as_os_str().is_empty() && shared.name.is_empty());
        assert_eq!(handle_address(shared.handle.as_ref().unwrap()), target);
        for address in [&target, &handle_address(MISSING_ALIAS)] {
            let request = delivery(&fixture.caller.route);
            fixture.caller.send(address, request.clone());
            assert_eq!(
                reason(&fixture.caller.sent()),
                (STATUS_REFUSED, Some(UNKNOWN_HANDLE))
            );
            fixture.caller.commission(CommissionOp::Request {
                target: address.clone(),
                key: RETRY_KEY.into(),
                deadline_ms: None,
                delivery: Box::new(request),
            });
            assert_eq!(
                fixture.caller.commissioned().unwrap_err().reason(),
                UNKNOWN_HANDLE
            );
        }
        assert!(fixture.owner.frames.is_empty());
        fixture.share(ItemKind::Agent, Some(Access::Use));
        let mut request = delivery(&fixture.caller.route);
        request.sender.handle = Some(WAKEABLE_ALIAS.into());
        fixture.caller.send(&target, request);
        let (id, received) = fixture.owner.delivered();
        assert!(received.sender.handle.is_none());
        assert!(
            received
                .sender
                .node
                .as_ref()
                .is_some_and(|node| node.id.is_empty() && node.label.is_empty())
        );
        fixture.owner.answer(id, &received);
        assert_eq!(fixture.caller.sent().status, STATUS_QUEUED);
        let caller = fixture.caller.route.target();
        let from = fixture.owner.route.clone();
        let answer = |message: &str| Delivery {
            reply_to: Some(message.into()),
            reply_sender: Some(caller.clone()),
            ..delivery(&from)
        };
        fixture.owner.send(&caller, answer(UNKNOWN_MESSAGE));
        assert_eq!(
            reason(&fixture.owner.sent()),
            (STATUS_REFUSED, Some(STALE_TARGET))
        );
        fixture.owner.send(&caller, answer(&received.message_id));
        let (id, response) = fixture.caller.delivered();
        assert_eq!(
            handle_address(response.sender.handle.as_ref().unwrap()),
            target
        );
        fixture.caller.answer(id, &response);
        assert_eq!(fixture.owner.sent().status, STATUS_QUEUED);
        fixture.share(ItemKind::Agent, None);
        fixture.owner.send(&caller, answer(&received.message_id));
        assert_eq!(
            reason(&fixture.owner.sent()),
            (STATUS_REFUSED, Some(STALE_TARGET))
        );
        assert!(fixture.caller.frames.is_empty());
    }

    #[test]
    fn a_delivery_note_cannot_join_a_private_conversation_or_name_a_foreign_party() {
        let mut fixture = Divided::new();
        let private = delivery(&fixture.owner.route);
        fixture
            .log
            .record(&private.history_entry(wall_ms()), &[])
            .unwrap();
        fixture.caller.note_reached(&private, STATUS_QUEUED);
        assert!(
            matches!(fixture.recall(HistoryRead::Channels), HistoryAnswer::Channels { channels } if channels.is_empty())
        );

        fixture.share(ItemKind::Agent, Some(Access::Use));
        fixture
            .caller
            .send(&fixture.address(), delivery(&fixture.caller.route));
        let received = fixture.owner.take();
        assert_eq!(fixture.caller.sent().status, STATUS_QUEUED);
        fixture.owner.note_reached(&received, STATUS_QUEUED);
        let HistoryAnswer::Channels { channels } = fixture.recall(HistoryRead::Channels) else {
            panic!()
        };
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].name, None);
        assert_eq!(channels[0].handle, None);
    }

    #[test]
    fn retry_cannot_reveal_or_redeliver() {
        let mut fixture = Divided::new();
        fixture.share(ItemKind::Agent, Some(Access::Use));
        let target = fixture.address();
        let request = delivery(&fixture.caller.route);
        fixture
            .caller
            .send_keyed(&target, request.clone(), Some(RETRY_KEY));
        fixture.owner.take();
        let first = fixture.caller.sent();
        assert_eq!(first.status, STATUS_QUEUED);
        fixture.share(ItemKind::Agent, None);
        fixture
            .caller
            .send_keyed(&target, request.clone(), Some(RETRY_KEY));
        assert_eq!(
            fixture.caller.answered(),
            (first, Some(request.sender.route.target()))
        );
        for address in [&target, &handle_address(MISSING_ALIAS)] {
            fixture.caller.send_keyed(
                address,
                delivery(&request.sender.route),
                Some(&token().unwrap()),
            );
            let (refused, replay) = fixture.caller.answered();
            assert_eq!(reason(&refused), (STATUS_REFUSED, Some(UNKNOWN_HANDLE)));
            assert_eq!(replay, None);
        }
        assert!(fixture.owner.frames.is_empty());
    }

    #[test_case(true; "while_the_agent_is_shared")]
    #[test_case(false; "after_the_share_was_withdrawn")]
    fn a_lost_answer_is_sent_again_only_where_the_sender_may_still_write(shared: bool) {
        let mut fixture = Divided::new();
        fixture.share(ItemKind::Agent, Some(Access::Use));
        let target = fixture.owner.route.target();
        let request = delivery(&fixture.caller.route);
        fixture
            .caller
            .send_keyed(&target, request.clone(), Some(RETRY_KEY));
        let (id, received) = fixture.owner.delivered();
        fixture
            .owner
            .answer_with(id, &received, STATUS_UNKNOWN, None);
        assert_eq!(fixture.caller.sent().status, STATUS_UNKNOWN);
        if !shared {
            fixture.share(ItemKind::Agent, None);
        }

        fixture
            .caller
            .send_keyed(&target, request.clone(), Some(RETRY_KEY));

        let expected = if shared {
            assert_eq!(fixture.owner.take().message_id, request.message_id);
            (STATUS_QUEUED, None)
        } else {
            (STATUS_REFUSED, Some(STALE_TARGET))
        };
        let (receipt, replay) = fixture.caller.answered();
        assert_eq!(reason(&receipt), expected);
        assert_eq!(replay, Some(request.sender.route.target()));
        assert!(fixture.owner.frames.is_empty());
    }

    #[test]
    fn thread_and_catchup_lose_access() {
        let fixture = Divided::new();
        let (root, _) = fixture.post();
        let read = |id: &str| {
            fixture.recall(HistoryRead::Thread {
                sender_route: root.sender.route.target(),
                message_id: id.into(),
                before: None,
                limit: 1,
            })
        };
        let unseen = || {
            fixture.recall(HistoryRead::Unseen {
                patterns: vec![TOPIC.into()],
                limit: 1,
            })
        };
        fixture.share(ItemKind::Topic, Some(Access::Read));
        assert!(matches!(
            read(&root.message_id),
            HistoryAnswer::Thread { root: Some(_), .. }
        ));
        assert!(
            matches!(unseen(), HistoryAnswer::Messages { messages, .. } if messages.len() == 1 && messages[0].message.sender.node.is_none())
        );
        let respond = |parent| {
            publish(&fixture.caller, reply(&fixture.caller, parent));
            refusal(fixture.caller.published().0)
        };
        let read_only = respond(&root);
        fixture.share(ItemKind::Topic, None);
        assert_eq!(read(&root.message_id), read(UNKNOWN_MESSAGE));
        assert!(
            matches!(unseen(), HistoryAnswer::Messages { messages, .. } if messages.is_empty())
        );
        let missing = Delivery {
            message_id: UNKNOWN_MESSAGE.into(),
            ..root.clone()
        };
        assert_eq!(respond(&root), respond(&missing));
        assert_ne!(respond(&root), read_only);
        let page = fixture.recall(HistoryRead::Page {
            channel: ChannelRead::Topic {
                topic: scoped(fixture.private, TOPIC),
            },
            before: None,
            limit: 1,
        });
        assert!(matches!(page, HistoryAnswer::Page { messages, .. } if messages.is_empty()));
        assert!(fixture.owner.frames.is_empty());
    }

    #[test]
    fn shell_app_and_token_respect_home() {
        let fixture = Divided::new();
        let shell = |request| {
            fixture.caller.command(MailCommand::As {
                actor: MailActor::Session {
                    session: fixture.caller.route.session,
                    space: GENERAL,
                },
                request: Box::new(request),
            })
        };
        assert!(matches!(
            shell(MailCommand::Groups),
            CommandAnswer::Refused { .. }
        ));
        let router = &fixture.caller.connection.router;
        let bound = fixture.owner.route.session.to_string();
        for to in [fixture.address(), handle_address(MISSING_ALIAS)] {
            let receipt = receipt_of(shell(MailCommand::Send {
                from: LABEL.into(),
                to: to.clone(),
                text: TEXT.into(),
                key: None,
                quiet: false,
            }));
            assert_eq!(
                reason_of(&receipt),
                [(STATUS_REFUSED, Some(UNKNOWN_HANDLE))]
            );
            for app in [false, true] {
                let sender = ExternalSender {
                    viewer: Some(GENERAL),
                    label: LABEL.into(),
                    token: (!app).then(MailTokenId::generate),
                    node: node(HUB),
                    hold: false,
                    app,
                    quiet: false,
                };
                let result = smol::block_on(router.admit_external(
                    &sender,
                    &to,
                    app.then_some(bound.as_str()),
                    TEXT,
                    None,
                ));
                if app {
                    let address = &to[..to.find('#').unwrap_or(to.len())];
                    let refusal = format!("{NOT_BOUND_HOLDER} {address}");
                    assert_eq!(result.unwrap_err(), refusal);
                } else {
                    let receipt = result.unwrap().answer;
                    assert_eq!(
                        reason_of(&receipt),
                        [(STATUS_REFUSED, Some(UNKNOWN_HANDLE))]
                    );
                }
            }
        }
        assert!(fixture.owner.frames.is_empty());
        assert_eq!(
            lock(&router.0.state)
                .store
                .counts(&fixture.agent)
                .unwrap()
                .agent,
            0
        );
        fixture.post();
        let events = MailEvents::open(&fixture.state()).unwrap();
        let last = events
            .append(&NewMailEvent {
                kind: EventKind::Commission,
                agent: Some(fixture.agent),
                commission: Some(CommissionId::generate()),
                chain_id: None,
                topic: None,
                body: "{}".into(),
                created_ms: wall_ms(),
            })
            .unwrap();
        assert_eq!(
            events.after_in(GENERAL, 0, 10).unwrap(),
            (Some(last), Vec::new())
        );
        assert_eq!(events.after_in(fixture.private, 0, 10).unwrap().1.len(), 2);
        fixture.share(ItemKind::Agent, Some(Access::Use));
        fixture.share(ItemKind::Topic, Some(Access::Read));
        let (_, shown) = events.after_in(GENERAL, 0, 10).unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].event.topic.as_deref(), Some(TOPIC));
        assert!(!shown[0].event.body.contains("sender"));
    }

    #[test]
    fn foreign_work_is_unknown() {
        let mut fixture = Divided::new();
        let work = fixture.queue_work();
        let original = fixture.log.work_item(&work).unwrap();
        assert_eq!(
            fixture.work(WorkOp::Groups).unwrap(),
            WorkAnswer::Groups { groups: Vec::new() }
        );
        for name in [&work, &token().unwrap()] {
            let expected = WorkRefusal::UnknownWork(name.clone()).to_string();
            for op in [
                WorkOp::Manage {
                    work: name.clone(),
                    action: WorkAction::Retry,
                },
                WorkOp::Finish {
                    work: name.clone(),
                    token: None,
                    outcome: WorkOutcome::Retry(TEXT.into()),
                },
                WorkOp::Renew {
                    work: name.clone(),
                    token: RETRY_KEY.into(),
                },
                WorkOp::Release {
                    work: name.clone(),
                    token: RETRY_KEY.into(),
                },
            ] {
                assert_eq!(fixture.work(op).unwrap_err(), expected);
            }
        }
        assert_eq!(fixture.log.work_item(&work).unwrap(), original);
        fixture.admit_caller(None);
        let claim = fixture.claim();
        assert_eq!(claim.item.name, work);
        assert_eq!(claim.item.group, GROUP);
        assert_eq!(claim.item.message.message.audience.topic(), Some(TOPIC));
    }

    #[test]
    fn a_session_gone_from_the_roster_still_returns_work_under_its_lease() {
        let mut fixture = Divided::new();
        let work = fixture.queue_work();
        fixture.admit_caller(None);
        let token = fixture.claim().token;
        fixture.caller.receive(MailFrame::roster(Vec::new()));

        let released = fixture.work(WorkOp::Release {
            work: work.clone(),
            token,
        });

        assert_eq!(released, Ok(WorkAnswer::Done));
        let item = fixture.log.work_item(&work).unwrap();
        assert_eq!(item.state, WorkState::Pending);
    }

    /// The hub no longer knows that the session worked in the private space,
    /// so it takes it for no reader of General either.
    #[test]
    fn work_finished_by_a_closed_session_names_no_sender_of_general() {
        let mut fixture = Divided::new();
        fixture.share(ItemKind::Topic, Some(Access::Use));
        fixture.create_group();
        mem::swap(&mut fixture.owner, &mut fixture.caller);
        fixture.post();
        let claim = fixture.claim();
        fixture.caller.receive(MailFrame::roster(Vec::new()));

        let finished = fixture.work(WorkOp::Finish {
            work: claim.item.name,
            token: Some(claim.token),
            outcome: WorkOutcome::Completed(None),
        });

        let Ok(WorkAnswer::Item { item }) = finished else {
            panic!("expected the work, got {finished:?}");
        };
        assert!(item.message.message.sender.name.is_empty());
    }

    /// A linked machine reports its roster on its own time, so until then the
    /// hub knows no space for a session of it, even one it saved the id of.
    #[test_case(HUB, Ok(GROUP); "on_this_machine")]
    #[test_case(OTHER_NODE, Err(NOT_ATTESTED); "but_not_on_a_linked_one")]
    fn an_unlisted_session_works_only_in_the_space_it_is_saved_in(
        machine: &str,
        expected: Result<&str, &str>,
    ) {
        let mut fixture = Divided::with_caller_on(machine);
        fixture.queue_work();
        fixture.caller.receive(MailFrame::roster(Vec::new()));
        assert_eq!(fixture.work(WorkOp::Groups).unwrap_err(), NOT_ATTESTED);

        fixture.save(fixture.caller.route.session, Some(fixture.private));

        let names = fixture.work(WorkOp::Groups).map(|answer| {
            let WorkAnswer::Groups { groups } = answer else {
                panic!("expected the groups, got {answer:?}");
            };
            let names: Vec<_> = groups.into_iter().map(|group| group.name).collect();
            names.join(",")
        });
        assert_eq!(names.as_deref().map_err(String::as_str), expected);
    }

    #[test]
    fn a_closed_sessions_last_note_is_kept_once_there_are_spaces() {
        let mut fixture = Divided::new();
        fixture.admit_caller(None);
        let target = fixture.caller.route.target();
        let message = delivery(&fixture.owner.route);
        fixture.owner.send(&target, message);
        let received = fixture.caller.take();
        assert_eq!(fixture.owner.sent().status, STATUS_QUEUED);
        fixture.caller.receive(MailFrame::roster(Vec::new()));

        fixture.caller.note_reached(&received, STATUS_CONSUMED);

        let entries = fixture.owner_log(LogChannel::All);
        assert_eq!(entries[0].deliveries.len(), 1);
        assert_eq!(entries[0].deliveries[0].status, STATUS_CONSUMED);
    }

    #[test]
    fn a_closed_session_whose_space_the_hub_lost_is_no_reader_in_general() {
        let fixture = Divided::new();
        fixture.share(ItemKind::Topic, Some(Access::Read));
        fixture.admit_caller(None);
        let (post, _) = fixture.post();
        fixture.caller.receive(MailFrame::roster(Vec::new()));

        fixture.caller.note_reached(&post, STATUS_CONSUMED);

        assert!(fixture.owner_log(LogChannel::All)[0].deliveries.is_empty());
    }

    #[test]
    fn a_closed_sessions_note_finds_the_copy_its_agent_subscribed_to() {
        let mut fixture = Divided::new();
        let subscribed = AgentDefinition {
            subscriptions: AgentSubscriptions {
                topics: vec![TOPIC.into()],
                ..AgentSubscriptions::default()
            },
            ..definition("accept")
        };
        fixture
            .registry
            .update(&fixture.agent, 1, &subscribed, wall_ms())
            .unwrap();
        fixture.admit_caller(None);
        publish(
            &fixture.caller,
            Delivery {
                audience: topic(),
                ..delivery(&fixture.caller.route)
            },
        );
        let received = fixture.owner.take();
        fixture.caller.published().0.unwrap();
        fixture.owner.receive(MailFrame::roster(Vec::new()));

        fixture.owner.note_reached(&received, STATUS_CONSUMED);

        let entries = fixture.owner_log(LogChannel::All);
        let statuses: Vec<_> = entries[0]
            .deliveries
            .iter()
            .map(|delivery| delivery.status.as_str())
            .collect();
        assert_eq!(statuses, [STATUS_CONSUMED]);
    }

    #[test]
    fn a_page_names_only_recipients_of_its_readers_space() {
        let mut fixture = Divided::new();
        fixture.share(ItemKind::Topic, Some(Access::Read));
        let recipient = |name: &str, space| MessageRecipient {
            session: SessionId::generate().to_string(),
            name: Some(name.into()),
            handle: None,
            space,
        };
        let posted = Delivery {
            audience: PeerAudience::Topic {
                topic: scoped(fixture.private, TOPIC),
            },
            ..delivery(&fixture.owner.route)
        };
        fixture
            .log
            .record(
                &posted.history_entry(wall_ms()),
                &[
                    recipient(NAME, None),
                    recipient(LABEL, Some(fixture.private)),
                ],
            )
            .unwrap();

        let page = fixture.recall(HistoryRead::Page {
            channel: ChannelRead::Topic {
                topic: TOPIC.into(),
            },
            before: None,
            limit: 1,
        });

        let HistoryAnswer::Page { deliveries, .. } = page else {
            panic!("expected a page, got {page:?}");
        };
        let names: Vec<_> = deliveries
            .iter()
            .map(|delivery| delivery.recipient_name.as_deref())
            .collect();
        assert_eq!(names, [Some(NAME)]);
    }

    #[test]
    fn only_the_owner_reads_who_wrote_from_another_space() {
        let mut fixture = Divided::new();
        fixture.share(ItemKind::Agent, Some(Access::Use));
        let target = fixture.owner.route.target();
        let mut request = delivery(&fixture.caller.route);
        request.sender.handle = Some(WAKEABLE_ALIAS.into());
        fixture.caller.send(&target, request);
        let received = fixture.owner.take();
        assert!(received.sender.redacted());
        assert!(received.sender.name.is_empty() && received.sender.handle.is_none());
        assert_eq!(fixture.caller.sent().status, STATUS_QUEUED);
        fixture.owner.note_reached(&received, STATUS_CONSUMED);

        let page = |reader: &Node<SqliteMailStore>, other: &Node<SqliteMailStore>| {
            let page = reader.recall(HistoryRead::Page {
                channel: ChannelRead::Direct {
                    peer: other.route.session.to_string(),
                },
                before: None,
                limit: 1,
            });
            match page {
                Ok(HistoryAnswer::Page {
                    mut messages,
                    mut deliveries,
                    ..
                }) => (messages.remove(0).message.sender, deliveries.pop()),
                answer => panic!("expected a page, got {answer:?}"),
            }
        };
        let (sender, _) = page(&fixture.owner, &fixture.caller);
        assert!(sender.name.is_empty() && sender.handle.is_none() && sender.node.is_none());
        let (sender, reached) = page(&fixture.caller, &fixture.owner);
        assert_eq!(sender.name, NAME);
        assert_eq!(reached.unwrap().recipient_name, None);

        let logged = fixture.owner_log(LogChannel::All).remove(0);
        let sender = logged.message.message.sender;
        assert_eq!(sender.name, NAME);
        assert_eq!(sender.handle.as_deref(), Some(WAKEABLE_ALIAS));
        assert_eq!(sender.node.as_deref(), Some(OTHER_NODE));
        assert_eq!(
            logged.deliveries[0].recipient_handle.as_deref(),
            Some(FULL_ALIAS)
        );
    }

    /// The requester is in General and its assignee, a shared agent, in the
    /// private space: each reads of the other only what its space may know,
    /// and the owner reads both in full.
    #[test]
    fn commission_mail_hides_its_author_from_another_space_but_not_from_the_owner() {
        let fixture = Divided::new();
        fixture.share(ItemKind::Agent, Some(Access::Use));
        let shared = format!("{ALIAS}#{}", fixture.agent);
        let (requester, assignee) = (&fixture.caller, &fixture.owner);
        let (commission, request) = requester.request_of(assignee, &fixture.address());
        assert!(request.sender.redacted() && request.sender.name.is_empty());
        let token = assignee.lease(commission);

        assignee.commission(CommissionOp::Progress {
            commission,
            token: token.clone(),
            kind: ReportKind::Question,
            note: TEXT.into(),
        });
        let report = requester.take();
        assignee.commissioned().unwrap();
        assert!(report.sender.redacted());
        assert_eq!(report.sender.name, handle_address(&shared));

        requester.commission(CommissionOp::Guide {
            commission,
            text: OTHER_TEXT.into(),
            interrupt: false,
        });
        let guidance = assignee.take();
        requester.commissioned().unwrap();
        assert!(guidance.sender.redacted() && guidance.sender.name.is_empty());

        assignee.commission(CommissionOp::Complete {
            commission,
            token,
            result: TEXT.into(),
            evidence: Vec::new(),
        });
        let outcome = requester.take();
        assignee.commissioned().unwrap();
        let finish = outcome.commission.unwrap().finish.unwrap();
        assert_eq!(finish.assignee, Some(shared));

        let authors: Vec<_> = fixture
            .owner_log(LogChannel::All)
            .into_iter()
            .map(|entry| entry.message.message.sender)
            .map(|sender| (sender.name, sender.node.unwrap_or_default()))
            .collect();
        let author = |name: String, node: &str| (name, node.to_owned());
        assert_eq!(
            authors[1..],
            [
                author(handle_address(WAKEABLE_ALIAS), OTHER_NODE),
                author(handle_address(ALIAS), NODE),
                author(NAME.into(), OTHER_NODE),
            ]
        );
    }

    #[test]
    fn a_requester_only_cancels_a_commission_whose_agent_is_no_longer_shared() {
        let fixture = Divided::new();
        fixture.share(ItemKind::Agent, Some(Access::Use));
        let (requester, assignee) = (&fixture.caller, &fixture.owner);
        let (commission, _) = requester.request_of(assignee, &fixture.address());
        assignee.lease(commission);
        fixture.share(ItemKind::Agent, None);

        requester.commission(CommissionOp::Guide {
            commission,
            text: OTHER_TEXT.into(),
            interrupt: false,
        });

        assert_eq!(
            requester.commissioned().unwrap_err(),
            LedgerFailure::Refused {
                reason: UNKNOWN_HANDLE.into()
            }
        );
        assert!(assignee.frames.is_empty());
        requester.commission(CommissionOp::Cancel {
            commission,
            reason: TEXT.into(),
        });
        requester.commissioned().unwrap();
    }

    #[test_case(false; "from_another_space")]
    #[test_case(true; "from_the_same_space")]
    fn a_requester_reads_where_its_commission_runs_only_from_the_same_space(same: bool) {
        let fixture = Divided::new();
        let target = if same {
            fixture.admit_caller(Some(WAKEABLE_ALIAS));
            handle_address(ALIAS)
        } else {
            fixture.share(ItemKind::Agent, Some(Access::Use));
            fixture.address()
        };
        let (requester, assignee) = (&fixture.caller, &fixture.owner);
        let (commission, _) = requester.request_of(assignee, &target);
        assignee.lease(commission);
        let placed = |reader: &Node<SqliteMailStore>| {
            let mut answer = reader.commissioned().unwrap();
            answer.commissions_mut()[0].live.is_some()
        };

        for op in [
            CommissionOp::Show { commission },
            CommissionOp::List { limit: 1 },
            CommissionOp::Page {
                before: None,
                limit: 1,
            },
        ] {
            requester.commission(op);
            assert_eq!(placed(requester), same);
        }
        requester.commission(CommissionOp::Guide {
            commission,
            text: OTHER_TEXT.into(),
            interrupt: false,
        });
        assignee.take();
        assert_eq!(placed(requester), same);
        assignee.commission(CommissionOp::Show { commission });
        assert!(placed(assignee));
    }

    #[test]
    fn mail_reaches_an_agent_that_moves_while_it_is_woken() {
        let mut fixture = Divided::new();
        let agent = create_agent(
            &mut fixture.registry,
            fixture.private,
            OTHER_NODE,
            MISSING_ALIAS,
        );
        let (entered, waking) = flume::unbounded();
        let (release, released) = flume::unbounded();
        fixture.caller.connection.router.set_wake_host(
            Arc::new(WakeProbe {
                entered,
                release: released,
            }),
            None,
        );
        let sent = delivery(&fixture.owner.route);
        fixture
            .owner
            .send(&handle_address(MISSING_ALIAS), sent.clone());
        assert_eq!(smol::block_on(waking.recv_async()), Ok(agent));

        fixture
            .registry
            .spaces()
            .move_agent(agent, GENERAL, HUB)
            .unwrap();
        fixture
            .registry
            .bind_conversation(&agent, &fixture.caller.route.session, None, wall_ms())
            .unwrap();
        fixture.caller.receive(MailFrame::roster(vec![PeerInfo {
            agent: Some(agent),
            ..peer(&fixture.caller.route, Some(MISSING_ALIAS))
        }]));
        release.send(()).unwrap();

        assert_eq!(fixture.caller.take().message_id, sent.message_id);
    }

    #[test]
    fn a_commissions_outcome_reaches_a_requester_renamed_meanwhile() {
        let mut fixture = Divided::new();
        fixture.admit_caller(Some(WAKEABLE_ALIAS));
        let (commission, _) = fixture
            .owner
            .request_of(&fixture.caller, &handle_address(WAKEABLE_ALIAS));
        let token = fixture.caller.lease(commission);
        let now = wall_ms();
        fixture
            .registry
            .retire_alias(&scoped(fixture.private, ALIAS), now)
            .unwrap();
        fixture
            .registry
            .bind_alias(MISSING_ALIAS, &fixture.agent, now)
            .unwrap();
        fixture.owner.receive(MailFrame::roster(vec![PeerInfo {
            space: Some(fixture.private),
            agent: Some(fixture.agent),
            ..peer(&fixture.owner.route, Some(MISSING_ALIAS))
        }]));

        fixture.caller.commission(CommissionOp::Complete {
            commission,
            token,
            result: TEXT.into(),
            evidence: Vec::new(),
        });

        fixture.caller.commissioned().unwrap();
        let outcome = fixture.owner.take();
        assert!(outcome.commission.unwrap().finish.is_some());
    }

    #[test]
    fn a_session_of_a_linked_machine_gets_its_outcome_in_the_space_it_moved_to() {
        let mut fixture = Divided::new();
        fixture.admit_caller(Some(WAKEABLE_ALIAS));
        let (commission, _) = fixture
            .caller
            .request_of(&fixture.owner, &fixture.address());

        fixture.caller.roster(Some(WAKEABLE_ALIAS));
        fixture.outcome_of(&fixture.owner, commission);

        let outcome = fixture.caller.take();
        assert!(outcome.commission.unwrap().finish.is_some());
    }

    #[test]
    fn an_outcome_for_a_retired_requester_is_recorded_in_the_space_it_worked_in() {
        let mut fixture = Divided::new();
        fixture.admit_caller(Some(WAKEABLE_ALIAS));
        let (commission, _) = fixture
            .owner
            .request_of(&fixture.caller, &handle_address(WAKEABLE_ALIAS));
        fixture.retire_agent();

        let outcome = fixture.outcome_of(&fixture.caller, commission);

        assert_eq!(outcome.message.message.sender.space, Some(fixture.private));
        assert_eq!(outcome.deliveries[0].space, Some(fixture.private));
    }

    #[test]
    fn an_outcome_for_a_requester_the_hub_forgot_is_recorded_in_no_space_anyone_works_in() {
        let fixture = Divided::new();
        fixture.share(ItemKind::Agent, Some(Access::Use));
        fixture.caller.receive(MailFrame::roster(vec![PeerInfo {
            derived: true,
            ..peer(&fixture.caller.route, Some(MISSING_ALIAS))
        }]));
        let (commission, _) = fixture
            .caller
            .request_of(&fixture.owner, &fixture.address());
        fixture.caller.receive(MailFrame::roster(Vec::new()));
        let mut queue = MailQueue::open(&fixture.state()).unwrap();
        assert_eq!(queue.prune(wall_ms() + DAY_MS).unwrap(), 1);

        let outcome = fixture.outcome_of(&fixture.owner, commission);

        assert_eq!(outcome.message.message.sender.space, Some(ALL_SPACES));
        assert_eq!(outcome.deliveries[0].space, Some(ALL_SPACES));
    }

    #[test]
    fn an_approved_request_to_a_retired_agent_is_recorded_in_the_space_it_worked_in() {
        let mut fixture = Divided::new();
        fixture.share(ItemKind::Agent, Some(Access::Use));
        fixture
            .registry
            .update(&fixture.agent, 1, &definition("hold"), wall_ms())
            .unwrap();
        fixture.caller.commission(CommissionOp::Request {
            target: fixture.address(),
            key: RETRY_KEY.into(),
            deadline_ms: None,
            delivery: Box::new(delivery(&fixture.caller.route)),
        });
        let Ok(CommissionAnswer::Requested { commission, .. }) = fixture.caller.commissioned()
        else {
            panic!("expected a commission");
        };
        fixture.retire_agent();

        let router = &fixture.caller.connection.router;
        smol::block_on(router.approve_commission(commission.id, commission.revision)).unwrap();

        let request = fixture.owner_log(LogChannel::All).pop().unwrap();
        assert_eq!(request.deliveries[0].space, Some(fixture.private));
    }

    #[test]
    fn spaces_are_read_and_rosters_placed_again_only_after_a_change() {
        let fixture = Divided::new();
        let router = &fixture.caller.connection.router;
        let read = || {
            router.refresh_detached();
            let mut state = lock(&router.0.state);
            let tree = Arc::as_ptr(&state.tree().unwrap());
            let rosters: Vec<_> = state
                .endpoints
                .values()
                .map(|linked| linked.roster.as_ptr())
                .collect();
            (tree, rosters)
        };
        let first = read();
        assert_eq!(read(), first);

        fixture.share(ItemKind::Agent, Some(Access::Use));

        let changed = read();
        assert_ne!(changed.0, first.0);
        assert_ne!(changed.1, first.1);
    }

    #[test]
    fn a_roster_waits_until_the_spaces_can_be_read() {
        let fixture = Divided::new();
        // One read compares the roster with the last one, and one places it.
        for _ in 0..2 {
            fault::at(Fault::SpacesRead, || Err(io::Error::other(DISK_FULL)));
        }

        fixture.caller.receive(MailFrame::roster(Vec::new()));

        let caller = fixture.caller.route.target();
        let state = &fixture.caller.connection.router.0.state;
        assert!(lock(state).peer(&caller).is_some());
        assert!(fixture.caller.handles().is_empty());
    }

    #[test]
    fn an_agent_created_while_the_directory_is_read_shows_in_its_own_space_only() {
        let fixture = Divided::new();
        let (state, private) = (fixture.state(), fixture.private);
        fault::at(Fault::SpacesRead, move || {
            let mut registry = AgentRegistry::open(&state).unwrap();
            create_agent(&mut registry, private, OTHER_NODE, MISSING_ALIAS);
            Ok(())
        });
        let router = &fixture.caller.connection.router.0;
        let registered = |space| lock(&router.state).directory(space).1.len();

        assert_eq!(registered(GENERAL), 0);
        assert_eq!(registered(private), 1);
    }

    #[test_case(MISSING_ALIAS, NUMBERED_ALIAS, false; "that_left")]
    #[test_case(MISSING_ALIAS, NUMBERED_ALIAS, true; "that_is_live")]
    #[test_case(LONG_ALIAS, LONG_NUMBERED_ALIAS, false; "cut_for_its_number")]
    fn a_moved_session_takes_its_numbered_name_rather_than_that_of_another(
        name: &str,
        numbered: &str,
        live: bool,
    ) {
        let fixture = Divided::with_caller_on(HUB);
        let moved = route(&fixture.caller.route.host);
        let derived = |route: &Route, space, handle: &str| PeerInfo {
            derived: true,
            space,
            ..peer(route, Some(handle))
        };
        let other = derived(&fixture.caller.route, None, name);
        fixture.caller.receive(MailFrame::roster(vec![
            other.clone(),
            derived(&moved, Some(fixture.private), name),
        ]));
        let database = fixture.save(moved.session, Some(fixture.private));
        let list = |handle: Option<&str>| {
            let mut peers = Vec::from_iter(live.then(|| other.clone()));
            peers.extend(handle.map(|handle| derived(&moved, None, handle)));
            fixture.caller.receive(MailFrame::roster(peers));
        };
        list(None);
        database
            .spaces()
            .move_sessions(&[moved.session], GENERAL, HUB)
            .unwrap();

        list(Some(name));

        match fixture.caller.next() {
            MailFrame::Conflict { handle, holder, .. } => {
                assert_eq!(handle, name);
                assert_eq!(holder, format!("{ALIAS_NUMBERED} {numbered}"));
            }
            frame => panic!("expected a conflict, got {frame:?}"),
        }
        list(Some(numbered));
        let handles = fixture.caller.handles();
        assert!(handles.contains(&(moved.target(), Some(numbered.to_owned()))));
    }

    #[test]
    fn a_session_whose_agent_talks_elsewhere_now_is_listed_in_its_own_space_only() {
        let mut fixture = Divided::new();
        fixture.share(ItemKind::Agent, Some(Access::Use));
        let speaker = fixture.owner.route.clone();
        let sees = |fixture: &Divided, viewer: &Route, space| {
            fixture
                .seen_by(viewer.session, space)
                .iter()
                .any(|peer| peer.target == speaker.target())
        };
        assert!(sees(&fixture, &fixture.caller.route, GENERAL));
        fixture
            .registry
            .bind_conversation(&fixture.agent, &SessionId::generate(), Some(1), wall_ms())
            .unwrap();

        fixture.owner.receive(MailFrame::roster(vec![PeerInfo {
            space: Some(fixture.private),
            agent: Some(fixture.agent),
            busy: true,
            ..peer(&speaker, Some(ALIAS))
        }]));

        assert!(sees(&fixture, &speaker, fixture.private));
        assert!(!sees(&fixture, &fixture.caller.route, GENERAL));
    }

    #[test_case(FULL_ALIAS; "after_its_space")]
    #[test_case(ALIAS; "by_a_name_only_one_space_has")]
    fn the_owner_writes_to_an_agent_of_any_space(to: &str) {
        let fixture = Divided::new();
        let sent = fixture.ask(MailCommand::Send {
            from: LABEL.into(),
            to: to.into(),
            text: TEXT.into(),
            key: None,
            quiet: false,
        });

        let received = fixture.owner.take();

        assert_eq!(received.sender.name, LABEL);
        let receipt = receipt_of(smol::block_on(sent));
        assert_eq!(receipt.recipients[0].handle.as_deref(), Some(FULL_ALIAS));
        let with = |handle: &str| {
            let handle = handle.to_owned();
            fixture.owner_log(LogChannel::With { handle }).len()
        };
        assert_eq!((with(to), with(&format!("General/{ALIAS}"))), (1, 0));
    }

    /// The owner and a session in General share a script's keys, so what the
    /// session repeats may have gone to another space.
    #[test]
    fn a_repeat_from_general_names_no_session_of_another_space() {
        let fixture = Divided::new();
        let send = MailCommand::Send {
            from: LABEL.into(),
            to: ALIAS.into(),
            text: TEXT.into(),
            key: Some(RETRY_KEY.into()),
            quiet: false,
        };
        let sent = fixture.ask(send.clone());
        fixture.owner.take();
        let sent = receipt_of(smol::block_on(sent));
        let session = MailActor::Session {
            session: fixture.caller.route.session,
            space: GENERAL,
        };

        let repeated = receipt_of(smol::block_on(fixture.ask_as(session, send)));

        assert_eq!(repeated.message_id, sent.message_id);
        assert_eq!(sent.recipients[0].title, NAME);
        assert_eq!(repeated.recipients[0].title, handle_address(ALIAS));
    }

    #[test]
    fn the_owner_publishes_to_a_topic_of_any_space() {
        let mut fixture = Divided::new();
        fixture.queue_work();
        let publish = |topic: &str| {
            let published = fixture.ask(MailCommand::Publish {
                from: LABEL.into(),
                topic: topic.into(),
                text: TEXT.into(),
                key: None,
                quiet: false,
            });
            receipt_of(smol::block_on(published))
        };

        assert_eq!(publish(FULL_TOPIC).queued[0].group, FULL_GROUP);
        assert!(publish(TOPIC).queued.is_empty());

        let topics = |pattern: &str| {
            let pattern = pattern.to_owned();
            let entries = fixture.owner_log(LogChannel::Topics { pattern });
            let named: Vec<_> = entries
                .iter()
                .map(|entry| entry.message.message.audience.topic().unwrap().to_owned())
                .collect();
            named
        };
        assert_eq!(topics("ci.*"), [TOPIC, FULL_TOPIC, FULL_TOPIC]);
        assert_eq!(topics("laptop/ci.*"), [FULL_TOPIC, FULL_TOPIC]);
        assert_eq!(topics("General/ci.*"), [TOPIC]);
    }

    fn owner_post(kind: &str, target: String) -> OwnerPost {
        OwnerPost {
            kind: kind.into(),
            target,
            text: TEXT.into(),
            key: RETRY_KEY.into(),
            confirmation: None,
        }
    }

    #[test]
    fn the_name_of_a_shared_topic_means_that_topic_in_a_post_of_the_owner() {
        let mut fixture = Divided::new();
        fixture.share(ItemKind::Topic, Some(Access::Read));
        fixture.create_group();
        let router = fixture.caller.connection.router.clone();
        let mut post = owner_post("topic", TOPIC.into());

        let preview = smol::block_on(router.preview_owner(&post)).unwrap();
        post.confirmation = Some(preview.confirmation);
        smol::block_on(router.send_owner(post)).unwrap();

        assert_eq!(preview.topic, Some(scoped(fixture.private, TOPIC)));
        assert_eq!(preview.groups, [scoped(fixture.private, GROUP)]);
        let sent = &fixture.owner_log(LogChannel::All)[0].message.message;
        assert_eq!(sent.audience.topic(), Some(FULL_TOPIC));
    }

    #[test]
    fn a_post_of_the_owner_needs_another_preview_once_its_name_means_another_topic() {
        let fixture = Divided::new();
        fixture.share(ItemKind::Topic, Some(Access::Read));
        let router = fixture.caller.connection.router.clone();
        let mut post = owner_post("topic", TOPIC.into());

        let preview = smol::block_on(router.preview_owner(&post)).unwrap();
        fixture.share(ItemKind::Topic, None);
        post.confirmation = Some(preview.confirmation);

        let refused = smol::block_on(router.send_owner(post)).unwrap_err();
        assert_eq!(refused, STALE_PREVIEW);
    }

    #[test_case(SpaceId::generate(); "a_deleted_space")]
    #[test_case(ALL_SPACES; "the_baseline")]
    fn the_owner_posts_to_no_topic_of(space: SpaceId) {
        let fixture = Divided::new();
        let post = owner_post("topic", scoped(space, TOPIC));

        let preview = fixture.caller.connection.router.preview_owner(&post);

        assert_eq!(smol::block_on(preview).unwrap_err(), INVALID_AUDIENCE);
    }

    #[test]
    fn an_agent_of_any_space_takes_and_answers_a_post_of_the_owner() {
        let mut fixture = Divided::new();
        let router = fixture.caller.connection.router.clone();
        let mut post = owner_post("direct", fixture.agent.to_string());
        let preview = smol::block_on(router.preview_owner(&post)).unwrap();
        assert_eq!(preview.recipients[0].name, scoped(fixture.private, ALIAS));
        post.confirmation = Some(preview.confirmation);
        let sent = smol::spawn(async move { router.send_owner(post).await });
        let received = fixture.owner.take();
        let receipt = smol::block_on(sent).unwrap();
        assert_eq!(receipt.recipients[0].status, STATUS_QUEUED);
        fixture.owner.note_reached(&received, STATUS_CONSUMED);

        let target = received.sender.route.target();
        let reply = Delivery {
            target: target.clone(),
            reply_to: Some(received.message_id),
            reply_sender: Some(target.clone()),
            ..delivery(&fixture.owner.route)
        };
        fixture.owner.send(&target, reply);

        assert_eq!(fixture.owner.sent().status, STATUS_DELIVERED);
    }

    /// A client of an older build says not who asks, and one of this build
    /// asks as the owner: a key the script used through either is the same.
    #[test]
    fn a_scripts_retry_key_stays_good_across_an_update_of_its_client() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let send = MailCommand::Send {
            from: LABEL.into(),
            to: ALIAS.into(),
            text: TEXT.into(),
            key: Some(RETRY_KEY.into()),
            quiet: false,
        };
        let owner = MailCommand::As {
            actor: MailActor::Owner,
            request: Box::new(send.clone()),
        };

        let answers = [send, owner]
            .map(|command| smol::block_on(hub.router.command(node(OTHER_NODE), command)));

        let [
            CommandAnswer::Receipt {
                receipt: first,
                replay: false,
            },
            CommandAnswer::Receipt {
                receipt: again,
                replay: true,
            },
        ] = answers
        else {
            panic!("expected one send and its replay, got {answers:?}");
        };
        assert_eq!(again.message_id, first.message_id);
    }

    #[test]
    fn the_directory_lists_agents_asleep_after_live_sessions_and_says_which_wake() {
        let hub = Hub::default();
        let lister = Node::link(&hub, NODE, None);
        let unlinked = asleep(&hub, UNLINKED_ALIAS, THIRD_NODE);
        let wakeable = asleep(&hub, WAKEABLE_ALIAS, NODE);
        let paused = asleep(&hub, PAUSED_ALIAS, NODE);
        lock(&hub.router.0.state)
            .store
            .agents
            .get_mut(&paused)
            .unwrap()
            .lifecycle = Lifecycle::Paused;
        let squatter = Node::link(&hub, OTHER_NODE, Some(WAKEABLE_ALIAS));
        assert!(matches!(squatter.next(), MailFrame::Conflict { .. }));
        let (_, asleep) = listed(&lister);
        assert!(
            asleep.iter().all(|agent| !agent.wakeable
                && agent.reason.as_deref()
                    == Some(if agent.agent == paused {
                        super::AGENT_PAUSED
                    } else {
                        super::NO_WAKER
                    })),
            "{asleep:?}"
        );
        hub.router.set_wake_host(Arc::new(Linked(vec![NODE])), None);
        let (peers, asleep) = listed(&lister);
        assert_eq!(peers.len(), 2);
        assert!(
            peers
                .iter()
                .all(|peer| peer.handle.as_deref() != Some(WAKEABLE_ALIAS)),
            "{peers:?}"
        );
        let shown: Vec<_> = asleep
            .iter()
            .map(|agent| (agent.agent, agent.wakeable, agent.reason.as_deref()))
            .collect();
        assert_eq!(
            shown,
            [
                (wakeable, true, None),
                (unlinked, false, Some(super::NODE_UNLINKED)),
                (paused, false, Some(super::AGENT_PAUSED)),
            ]
        );
        let CommandAnswer::Status { status } = lister.command(MailCommand::Status) else {
            panic!("expected the hub's status");
        };
        assert_eq!(
            status
                .agents
                .iter()
                .map(|agent| agent.agent)
                .collect::<Vec<_>>(),
            [wakeable, paused]
        );
    }

    #[test_case(MAX_DIRECTORY, 0; "full_of_live_sessions")]
    #[test_case(MAX_DIRECTORY - 1, 1; "room_for_one")]
    fn agents_asleep_fill_only_what_the_directory_cap_leaves(live: usize, shown: usize) {
        let peers = (0..live).map(|_| peer(&route(NAME), None)).collect();
        let sleeping = (0..2)
            .map(|index| RegisteredAgent {
                alias: format!("{ALIAS}-{index}"),
                agent: AgentId::generate(),
                node: NODE.into(),
                cwd: "/".into(),
                live: false,
                wakeable: true,
                reason: None,
            })
            .collect();
        let MailFrame::Peers { peers, asleep, .. } = directory_frame(CALL, peers, sleeping) else {
            panic!("expected the directory");
        };
        assert_eq!((peers.len(), asleep.len()), (live, shown));
    }

    struct WakeProbe {
        entered: flume::Sender<AgentId>,
        release: flume::Receiver<()>,
    }

    impl super::WakeHost for WakeProbe {
        fn wake<'a>(
            &'a self,
            agent: &'a AgentId,
            _: &'a Revision,
            _: Option<&'a ConversationBinding>,
            _: &'a super::WakeSender,
        ) -> super::MailFuture<'a, super::WakeRequest> {
            Box::pin(async move {
                self.entered.send(*agent).unwrap();
                self.release.recv_async().await.unwrap();
                super::WakeRequest::Started
            })
        }
    }

    #[test_case(false; "nonpersistent")]
    #[test_case(true; "persistent")]
    fn phase3_wake_reservation_serializes_concurrent_mail(is_persistent: bool) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        if is_persistent {
            persistent(&hub, holder.route.session);
        }
        drop(holder);
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        sender.sent();
        let pin = lock(&hub.router.0.state).store.pin(ALIAS).unwrap().unwrap();
        let (entered, entered_rx) = flume::unbounded();
        let (release, release_rx) = flume::unbounded();
        hub.router.set_wake_host(
            Arc::new(WakeProbe {
                entered,
                release: release_rx,
            }),
            None,
        );
        if !is_persistent {
            smol::block_on(hub.router.0.request_wake(&pin));
            assert!(entered_rx.is_empty());
            return;
        }
        let router = Arc::clone(&hub.router.0);
        let first_pin = pin.clone();
        let first = smol::spawn(async move {
            router.request_wake(&first_pin).await;
        });
        assert_eq!(smol::block_on(entered_rx.recv_async()).unwrap(), pin.agent);
        smol::block_on(hub.router.0.request_wake(&pin));
        assert!(entered_rx.is_empty());
        release.send(()).unwrap();
        smol::block_on(first);
        smol::block_on(hub.router.0.request_wake(&pin));
        assert!(entered_rx.is_empty());
        assert_eq!(hub.queued(), 1);
    }

    #[test_case(false; "ordinary_session")]
    #[test_case(true; "bound_agent")]
    fn phase3_persistent_alias_requires_agent_and_conversation(bound: bool) {
        let hub = Hub::default();
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut holder = Node::link(&hub, NODE, None);
        let agent = persistent(&hub, holder.route.session);
        assert_eq!(
            holder.claim(ALIAS).as_deref(),
            Some(super::AGENT_BINDING_REQUIRED)
        );
        let mut peer = peer(&holder.route, Some(ALIAS));
        peer.agent = bound.then_some(agent);
        holder.receive(MailFrame::Roster {
            spaces: Default::default(),
            peers: vec![peer],
        });
        if bound {
            assert!(
                holder
                    .handles()
                    .iter()
                    .any(|(_, alias)| alias.as_deref() == Some(ALIAS))
            );
        } else {
            assert!(matches!(holder.next(), MailFrame::Conflict { .. }));
            assert!(holder.handles().iter().all(|(_, alias)| alias.is_none()));
        }
        holder.roster(None);
    }

    #[test_case(false; "expired")]
    #[test_case(true; "dead_lettered")]
    fn phase3_terminal_queue_problems_keep_outcomes(dead: bool) {
        let hub = Hub::default();
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        sender.sent();
        let (pin, row) = {
            let mut state = lock(&hub.router.0.state);
            let pin = state.store.pin(ALIAS).unwrap().unwrap();
            let row = state.store.queue.values_mut().next().unwrap();
            if dead {
                row.attempts = super::MAX_MAIL_ATTEMPTS;
            }
            (pin, row.id)
        };
        if !dead {
            hub.advance(MAIL_RETENTION.as_millis() as u64);
        }
        let _holder = Node::link(&hub, NODE, Some(ALIAS));
        let now = hub.clock.load(Ordering::Relaxed);
        let mut state = lock(&hub.router.0.state);
        state.next_forward(&pin, now, &Default::default());
        let outcome = state.store.outcome(row).unwrap().unwrap();
        assert_eq!(
            outcome.kind,
            if dead {
                OutcomeKind::DeadLettered
            } else {
                OutcomeKind::Expired
            }
        );
        assert!(outcome.delivery.is_some());
    }

    #[test]
    fn a_node_says_hello_before_anything_else() {
        let hub = Hub::default();
        let (connection, _frames) = hub.router.connect(node(NODE));
        let refused = connection.receive(MailFrame::List {
            viewer: None,
            id: 1,
        });
        assert!(matches!(refused, Err(MailError::Protocol(reason)) if reason == HELLO_FIRST));
    }

    #[test_case(true; "another_host")]
    #[test_case(false; "unlisted_session")]
    fn a_sender_the_link_does_not_list_is_refused(forged_host: bool) {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, None);
        let from = if forged_host {
            route(&token().unwrap())
        } else {
            route(&sender.route.host)
        };
        sender.send(&recipient.route.target(), delivery(&from));
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(NOT_ATTESTED)));
    }

    #[test]
    fn the_hub_attests_the_machine_a_message_came_from() {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);
        sender.send(&recipient.route.target(), sent.clone());
        let (id, received) = recipient.delivered();
        recipient.answer(id, &received);
        assert_eq!(received.sender.node, Some(node(NODE)));
        assert_eq!(received.target, recipient.route.target());
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
    }

    #[test_case(NODE; "same_machine")]
    #[test_case(OTHER_NODE; "another_machine")]
    fn a_second_claimant_of_a_live_alias_conflicts_and_is_listed_without_it(claimant: &str) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let claimant = Node::link(&hub, claimant, Some(ALIAS));
        assert!(matches!(
            claimant.next(),
            MailFrame::Conflict { handle, holder: label, .. }
                if handle == ALIAS && label == node(NODE).label
        ));
        assert_eq!(
            claimant.handles(),
            [
                (holder.route.target(), Some(ALIAS.to_owned())),
                (claimant.route.target(), None),
            ]
        );
    }

    #[test_case(true; "derived")]
    #[test_case(false; "chosen")]
    fn derived_roster_names_pin_as_generated(derived: bool) {
        let hub = Hub::default();
        let node = Node::link(&hub, NODE, None);
        node.receive(MailFrame::Roster {
            spaces: Default::default(),
            peers: vec![PeerInfo {
                derived,
                ..peer(&node.route, Some(ALIAS))
            }],
        });
        let pin = lock(&hub.router.0.state).store.pin(ALIAS).unwrap().unwrap();
        assert_eq!(pin.generated, derived);
    }

    #[test_case(NODE, true; "same_machine_takes_it_over")]
    #[test_case(OTHER_NODE, false; "another_machine_leaves_it_pinned")]
    fn a_released_alias_passes_to_a_claimant_on_its_machine(claimant: &str, passes: bool) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let claimant = Node::link(&hub, claimant, Some(ALIAS));
        claimant.next();
        drop(holder);
        let alias = passes.then(|| ALIAS.to_owned());
        assert_eq!(claimant.handles(), [(claimant.route.target(), alias)]);
        let mut sender = Node::link(&hub, THIRD_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        if !passes {
            assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
            return;
        }
        let (id, received) = claimant.delivered();
        claimant.answer(id, &received);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
    }

    #[test]
    fn a_claimed_alias_is_free_again_once_its_instance_goes() {
        let hub = Hub::default();
        let first = Node::link(&hub, NODE, None);
        let second = Node::link(&hub, NODE, None);
        assert_eq!(first.claim(ALIAS), None);
        assert_eq!(
            second.claim(ALIAS),
            Some(format!("{ALIAS_HELD} {}", node(NODE).label))
        );
        drop(first);
        assert_eq!(second.claim(ALIAS), None);
    }

    #[test_case(true, None, false; "external")]
    #[test_case(false, Some(TOKEN), false; "token")]
    #[test_case(false, None, true; "ingress_hold")]
    fn a_node_cannot_send_with_provenance_only_the_hub_attests(
        external: bool,
        token: Option<&str>,
        external_hold: bool,
    ) {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, None);
        let mut forged = delivery(&sender.route);
        forged.sender.external = external;
        forged.sender.ingress_token = token.map(str::to_owned);
        forged.sender.external_hold = external_hold;
        sender.send(&recipient.route.target(), forged);
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(NOT_ATTESTED)));
    }

    #[test_case(GuidanceFrom::Owner; "owner")]
    #[test_case(GuidanceFrom::Requester; "requester")]
    fn a_node_cannot_pass_its_mail_off_as_commission_guidance(from: GuidanceFrom) {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, None);
        let mut forged = delivery(&sender.route);
        forged.commission = Some(CommissionTag {
            id: CommissionId::generate(),
            deadline_ms: None,
            outcome: None,
            report: None,
            approved: true,
            finish: None,
            guidance: Some(GuidanceTag {
                from,
                interrupt: true,
            }),
        });
        sender.send(&recipient.route.target(), forged);
        let (id, received) = recipient.delivered();
        recipient.answer(id, &received);
        assert_eq!(received.commission, None);
    }

    #[test_case(true; "held")]
    #[test_case(false; "accepted")]
    fn the_hub_attests_the_ingress_it_admits(hold: bool) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let recipient = Node::link(&hub, NODE, Some(ALIAS));
        let token = MailTokenId::generate();
        let sender = ExternalSender {
            viewer: Some(super::GENERAL),
            label: LABEL.into(),
            token: Some(token),
            node: node(HUB),
            hold,
            app: false,
            quiet: false,
        };
        let router = hub.router.clone();
        let admitted = smol::spawn(async move {
            router
                .admit_external(&sender, &handle_address(ALIAS), None, TEXT, None)
                .await
        });
        let (id, received) = recipient.delivered();
        recipient.answer(id, &received);
        let receipt = smol::block_on(admitted).unwrap().answer;
        let attested = received.sender;
        assert!(attested.external);
        assert_eq!(
            (
                attested.name.as_str(),
                attested.ingress_token,
                attested.external_hold,
                attested.node,
                attested.handle,
                received.reply_to,
            ),
            (
                LABEL,
                Some(token.to_string()),
                hold,
                Some(node(HUB)),
                None,
                None
            )
        );
        assert_eq!(
            receipt
                .recipients
                .iter()
                .map(|recipient| (recipient.status.as_str(), recipient.reason.as_deref()))
                .collect::<Vec<_>>(),
            [(STATUS_QUEUED, None)]
        );
    }

    #[test]
    fn a_hub_without_history_takes_no_external_mail() {
        let hub = Hub::default();
        let client = Node::link(&hub, NODE, None);
        let answer = client.command(MailCommand::Send {
            from: LABEL.into(),
            to: handle_address(ALIAS),
            text: TEXT.into(),
            key: None,
            quiet: false,
        });
        assert_eq!(answer, CommandAnswer::refused(NO_HUB_HISTORY));
    }

    #[test]
    fn a_command_sends_as_a_script_on_the_clients_machine_and_the_log_shows_it() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let client = Node::link(&hub, OTHER_NODE, None);
        let receipt = receipt_of(client.command(MailCommand::Send {
            from: LABEL.into(),
            to: handle_address(ALIAS),
            text: TEXT.into(),
            key: None,
            quiet: false,
        }));
        assert_eq!(
            receipt
                .recipients
                .iter()
                .map(|recipient| (recipient.status.as_str(), recipient.reason.as_deref()))
                .collect::<Vec<_>>(),
            [(STATUS_QUEUED, Some(QUEUED_AT_HUB))]
        );
        let CommandAnswer::Log { entries } = client.command(MailCommand::Log {
            channel: LogChannel::All,
            limit: u32::MAX,
        }) else {
            panic!("expected the log");
        };
        let [entry] = entries.as_slice() else {
            panic!("expected one message, got {entries:?}");
        };
        let sender = &entry.message.message.sender;
        assert_eq!(entry.message.message.message_id, receipt.message_id);
        assert_eq!(
            (
                sender.name.as_str(),
                sender.external,
                sender.node.as_deref()
            ),
            (LABEL, true, Some(OTHER_NODE))
        );
        assert_eq!(entry.deliveries.len(), 1);
    }

    fn to_session(session: SessionId, saved_name: Option<&str>) -> MailCommand {
        MailCommand::SendToSession {
            from: LABEL.into(),
            session,
            saved_name: saved_name.map(str::to_owned),
            text: TEXT.into(),
            key: None,
            quiet: false,
        }
    }

    #[test]
    fn a_command_reaches_a_live_session_by_its_id_under_the_name_it_holds_now() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let recipient = Node::link(&hub, NODE, Some(ALIAS));
        let command = to_session(recipient.route.session, Some(MISSING_ALIAS));
        let router = hub.router.clone();
        let sent = smol::spawn(async move { router.command(node(OTHER_NODE), command).await });

        let (id, received) = recipient.delivered();
        recipient.answer(id, &received);
        let receipt = receipt_of(smol::block_on(sent));

        assert_eq!(received.text, TEXT);
        assert!(received.sender.external);
        let [delivered] = receipt.recipients.as_slice() else {
            panic!("expected one recipient, got {:?}", receipt.recipients);
        };
        assert_eq!(
            (delivered.handle.as_deref(), delivered.status.as_str()),
            (Some(ALIAS), STATUS_QUEUED)
        );
    }

    #[test]
    fn a_command_to_a_session_gone_offline_queues_under_its_saved_name() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let session = holder.route.session;
        drop(holder);
        let client = Node::link(&hub, OTHER_NODE, None);

        let receipt = receipt_of(client.command(to_session(session, Some(ALIAS))));

        assert_eq!(
            receipt
                .recipients
                .iter()
                .map(|recipient| (recipient.status.as_str(), recipient.reason.as_deref()))
                .collect::<Vec<_>>(),
            [(STATUS_QUEUED, Some(QUEUED_AT_HUB))]
        );
    }

    #[test]
    fn a_command_to_an_offline_session_without_a_saved_name_is_refused() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let client = Node::link(&hub, NODE, None);

        let answer = client.command(to_session(SessionId::generate(), None));

        assert_eq!(answer, CommandAnswer::refused(SESSION_UNREACHABLE));
    }

    #[test]
    fn a_command_publication_queues_work_for_a_group_and_lists_it() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let client = Node::link(&hub, NODE, None);
        let created = client.command(MailCommand::CreateGroup {
            name: GROUP.into(),
            patterns: vec![TOPIC.into()],
            policy: GroupPolicy::default(),
        });
        assert!(matches!(created, CommandAnswer::Group { group } if group.name == GROUP));
        let receipt = receipt_of(client.command(MailCommand::Publish {
            from: LABEL.into(),
            topic: TOPIC.into(),
            text: TEXT.into(),
            key: None,
            quiet: false,
        }));
        assert_eq!(receipt.queued.len(), 1);
        let CommandAnswer::Work { items } = client.command(MailCommand::Work {
            filter: WorkFilter::default(),
            before: None,
            limit: u32::MAX,
        }) else {
            panic!("expected work items");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].group, GROUP);
    }

    #[test]
    fn mail_for_an_alias_gone_offline_waits_and_drains_in_order() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        drop(holder);
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let sent: Vec<Delivery> = (0..ROUNDS).map(|_| delivery(&sender.route)).collect();
        for delivery in &sent {
            sender.send(&handle_address(ALIAS), delivery.clone());
            assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        }
        let back = Node::link(&hub, NODE, Some(ALIAS));
        for delivery in &sent {
            let (id, received) = back.delivered();
            assert_eq!(received.message_id, delivery.message_id);
            assert_eq!(received.target, back.route.target());
            back.answer(id, &received);
        }
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (id, received) = back.delivered();
        back.answer(id, &received);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
    }

    #[test]
    fn mail_to_a_generated_name_no_live_session_holds_is_refused() {
        let hub = Hub::default();
        drop(Node::link_derived(
            &hub,
            NODE,
            route(&token().unwrap()),
            ALIAS,
        ));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        assert_eq!(
            reason(&sender.sent()),
            (STATUS_REFUSED, Some(UNKNOWN_HANDLE))
        );
    }

    #[test]
    fn commission_mail_to_a_generated_name_waits_for_its_session() {
        let hub = Hub::default();
        let at = route(&token().unwrap());
        drop(Node::link_derived(&hub, NODE, at.clone(), ALIAS));
        let mut outcome = delivery(&at);
        outcome.commission = Some(CommissionTag {
            id: CommissionId::generate(),
            deadline_ms: None,
            outcome: None,
            report: None,
            approved: true,
            finish: None,
            guidance: None,
        });
        let stamp = root(&outcome);
        let now = hub.clock.load(Ordering::Relaxed);
        let admission = lock(&hub.router.0.state).route(
            &handle_address(ALIAS),
            outcome,
            stamp,
            now,
            &hub.router.0.options,
        );
        assert!(matches!(admission, Admission::Queued { .. }));
    }

    #[test_case(true; "mail_waits_for_the_session_that_held_it")]
    #[test_case(false; "without_mail_it_passes")]
    fn a_generated_name_passes_to_another_session_only_without_mail(waiting: bool) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let at = route(&token().unwrap());
        drop(Node::link_derived(&hub, NODE, at.clone(), ALIAS));
        let client = Node::link(&hub, OTHER_NODE, None);
        if waiting {
            let receipt = receipt_of(client.command(to_session(at.session, Some(ALIAS))));
            assert_eq!(reason_of(&receipt), [(STATUS_QUEUED, Some(QUEUED_AT_HUB))]);
        }

        let newcomer = Node::link_derived(&hub, NODE, route(&token().unwrap()), ALIAS);
        if waiting {
            assert!(matches!(
                newcomer.next(),
                MailFrame::Conflict { handle, holder, .. }
                    if handle == ALIAS && holder == ALIAS_KEPT_FOR_HOLDER
            ));
        }
        let held = (!waiting).then(|| ALIAS.to_owned());
        assert!(
            newcomer
                .handles()
                .contains(&(newcomer.route.target(), held))
        );
        if !waiting {
            return;
        }
        drop(newcomer);
        let back = Node::link_derived(&hub, NODE, at, ALIAS);
        let (id, received) = back.delivered();
        assert_eq!(received.text, TEXT);
        back.answer(id, &received);
    }

    #[test]
    fn a_command_to_an_offline_session_skips_a_name_another_session_held_since() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let at = route(&token().unwrap());
        drop(Node::link_derived(&hub, NODE, at.clone(), ALIAS));
        drop(Node::link_derived(
            &hub,
            NODE,
            route(&token().unwrap()),
            ALIAS,
        ));
        let client = Node::link(&hub, OTHER_NODE, None);

        let receipt = receipt_of(client.command(to_session(at.session, Some(ALIAS))));

        assert_eq!(
            reason_of(&receipt),
            [(STATUS_REFUSED, Some(UNKNOWN_HANDLE))]
        );
    }

    #[test]
    fn mail_past_its_retention_is_dropped() {
        let hub = Hub::default();
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        hub.advance(MAIL_RETENTION.as_millis() as u64);
        let fresh = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), fresh.clone());
        sender.sent();
        let back = Node::link(&hub, NODE, Some(ALIAS));
        let (id, received) = back.delivered();
        assert_eq!(received.message_id, fresh.message_id);
        back.answer(id, &received);
    }

    #[test_case(CHAIN_RETENTION_MS, true; "within_retention")]
    #[test_case(CHAIN_RETENTION_MS + 1, false; "past_retention")]
    fn a_sweep_drops_links_and_chains_past_retention(age_ms: u64, kept: bool) {
        let hub = Hub::default();
        let now = hub.clock.load(Ordering::Relaxed);
        let node = Node::link(&hub, NODE, None);
        let cause = delivery(&node.route);
        let link = MailLink {
            recipient: LinkRecipient::Session(node.route.session.to_string()),
            sender_route: cause.sender.route.target(),
            message_id: cause.message_id.clone(),
            stamp: root(&cause),
            created_ms: now,
        };
        lock(&hub.router.0.state).store.link(&link).unwrap();

        hub.router.sweep(now + age_ms);

        let store = &mut lock(&hub.router.0.state).store;
        let linked = store.linked(&link.recipient, &link.sender_route, &link.message_id);
        assert_eq!(linked.unwrap().is_some(), kept);
        let chain = store.chain(&link.stamp.chain_id).unwrap();
        assert_eq!(chain.is_some(), kept);
    }

    #[test]
    fn the_queue_refuses_mail_past_an_agents_cap() {
        let hub = Hub::new(Timeout::Never, usize::MAX);
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        for _ in 0..MAX_AGENT_MAIL {
            sender.send(&handle_address(ALIAS), delivery(&sender.route));
            sender.sent();
        }
        let first = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), first);
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(HUB_FULL)));
    }

    #[test]
    fn the_queue_refuses_mail_past_the_hubs_cap() {
        let hub = Hub::new(Timeout::Never, usize::MAX);
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let others = AgentId::generate();
        let mut state = lock(&hub.router.0.state);
        let store = &mut state.store;
        for id in 1..MAX_HUB_MAIL as i64 {
            let mail = NewMail {
                agent: others,
                sender_route: sender.route.target(),
                message_id: token().unwrap(),
                delivery: String::new(),
                created_ms: wall_ms(),
                expires_ms: u64::MAX,
                chain: None,
            };
            store.queue.insert(
                id,
                QueuedMail {
                    id,
                    mail,
                    attempts: 0,
                    admission: None,
                    problem: None,
                },
            );
        }
        store.next_id = store.queue.len() as i64;
        drop(state);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(HUB_FULL)));
    }

    #[test]
    fn a_retry_finds_its_queued_mail_rather_than_queueing_it_again() {
        let hub = Hub::default();
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);
        for _ in 0..ROUNDS {
            sender.send(&handle_address(ALIAS), sent.clone());
            sender.sent();
        }
        assert_eq!(lock(&hub.router.0.state).store.queue.len(), 1);
    }

    #[test]
    fn an_instance_past_its_send_rate_is_limited() {
        let hub = Hub::new(Timeout::Never, 1);
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, Some(ALIAS));
        sender.send(&recipient.route.target(), delivery(&sender.route));
        let (id, received) = recipient.delivered();
        recipient.answer(id, &received);
        sender.sent();
        sender.send(&recipient.route.target(), delivery(&sender.route));
        assert_eq!(
            reason(&sender.sent()),
            (STATUS_RATE_LIMITED, Some(HUB_RATE_LIMITED))
        );
    }

    #[test_case(true, STATUS_QUEUED, QUEUED_AT_HUB; "alias_mail_stays_queued")]
    #[test_case(false, STATUS_UNKNOWN, NO_ANSWER; "route_mail_is_unknown")]
    fn a_recipient_that_does_not_answer_in_time(alias: bool, status: &str, why: &str) {
        let hub = Hub::new(Timeout::Immediate, super::MAX_SENDS_PER_MINUTE);
        let mut sender = Node::link(&hub, NODE, None);
        let recipient = Node::link(&hub, OTHER_NODE, Some(ALIAS));
        let target = if alias {
            handle_address(ALIAS)
        } else {
            recipient.route.target()
        };
        sender.send(&target, delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (status, Some(why)));
        recipient.delivered();
    }

    #[test_case(true; "alias_nobody_showed")]
    #[test_case(false; "gone_instance")]
    fn mail_without_a_recipient_is_refused(alias: bool) {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, NODE, None);
        let (target, why) = if alias {
            (handle_address(MISSING_ALIAS), UNKNOWN_HANDLE)
        } else {
            (route(&token().unwrap()).target(), STALE_TARGET)
        };
        sender.send(&target, delivery(&sender.route));
        assert_eq!(reason(&sender.sent()), (STATUS_REFUSED, Some(why)));
    }

    #[test]
    fn mail_whose_holder_unlinks_mid_forward_stays_queued_for_its_return() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), sent.clone());
        let (_, forwarded) = holder.delivered();
        assert_eq!(forwarded.message_id, sent.message_id);

        drop(holder);

        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        let back = Node::link(&hub, NODE, Some(ALIAS));
        let (id, received) = back.delivered();
        assert_eq!(received.message_id, sent.message_id);
        back.answer(id, &received);
    }

    /// A store that cannot write says so to the sender, rather than
    /// answering `queued` for mail it never kept, and the same mail sent
    /// again once the disk has room reaches its recipient once.
    #[test]
    fn a_store_that_cannot_write_refuses_mail_the_sender_sends_again_later() {
        let hub = Hub::with_store(
            FullDisk::default(),
            Timeout::Never,
            super::MAX_SENDS_PER_MINUTE,
            None,
        );
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);

        sender.send(&handle_address(ALIAS), sent.clone());
        assert_eq!(
            reason(&sender.sent()),
            (STATUS_UNAVAILABLE, Some(HUB_STORE))
        );
        assert_eq!(lock(&hub.router.0.state).store.store.queue.len(), 0);

        lock(&hub.router.0.state).store.freed = true;
        sender.send(&handle_address(ALIAS), sent.clone());
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let (id, received, settlement) = holder.durable_delivery();
        holder.answer(id, &received);
        assert_eq!(received.message_id, sent.message_id);
        assert_eq!(
            holder.settle_mail(settlement.token, SettlementOutcome::Settled),
            None
        );
        assert_eq!(lock(&hub.router.0.state).store.store.queue.len(), 0);
        assert!(holder.frames.is_empty());
    }

    /// A machine that stops reading its mail fills only its own bounded
    /// backlog: mail past it is refused, and mail to others still flows.
    #[test]
    fn a_recipient_that_stops_reading_holds_up_no_other_recipient() {
        let hub = Hub::new(Timeout::Never, usize::MAX);
        let mut sender = Node::link(&hub, NODE, None);
        let stalled = Node::link(&hub, OTHER_NODE, None);
        let reading = Node::link(&hub, THIRD_NODE, None);
        for _ in 0..=MAIL_BACKLOG {
            sender.send(&stalled.route.target(), delivery(&sender.route));
        }

        assert_eq!(
            reason(&sender.sent()),
            (STATUS_UNAVAILABLE, Some(RECIPIENT_BACKLOG))
        );
        sender.send(&reading.route.target(), delivery(&sender.route));
        let (id, received) = reading.delivered();
        reading.answer(id, &received);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
        assert_eq!(stalled.frames.len(), MAIL_BACKLOG);
    }

    #[test_case(true; "alias")]
    #[test_case(false; "route")]
    fn only_mail_the_hub_queued_carries_its_expiry(alias: bool) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let target = if alias {
            handle_address(ALIAS)
        } else {
            holder.route.target()
        };
        sender.send(&target, delivery(&sender.route));
        let (id, received, queued_until_ms) = holder.delivered_until();
        holder.answer(id, &received);
        let expires_ms = hub.clock.load(Ordering::Relaxed) + MAIL_RETENTION.as_millis() as u64;
        assert_eq!(queued_until_ms, alias.then_some(expires_ms));
    }

    #[test_case(""; "on_the_frame")]
    #[test_case("/delivery"; "on_the_delivery")]
    fn a_sender_cannot_mark_its_own_mail_as_queued(at: &str) {
        let frame = MailFrame::Send {
            id: CALL,
            target: handle_address(ALIAS),
            delivery: Box::new(delivery(&route(&token().unwrap()))),
            key: None,
        };
        let mut body = serde_json::to_value(frame).unwrap();
        body[VERSION_FIELD] = MAIL_VERSION.into();
        assert!(decode(&serde_json::to_vec(&body).unwrap()).is_ok());
        body.pointer_mut(at)
            .and_then(Value::as_object_mut)
            .unwrap()
            .insert(QUEUED_UNTIL_FIELD.into(), u64::MAX.into());
        assert!(matches!(
            decode(&serde_json::to_vec(&body).unwrap()),
            Err(MailError::Malformed(_))
        ));
    }

    #[test]
    fn a_node_cannot_hand_the_hub_a_delivery() {
        let hub = Hub::default();
        let sender = Node::link(&hub, NODE, None);
        let forged = MailFrame::Deliver {
            id: CALL,
            delivery: Box::new(delivery(&sender.route)),
            queued_until_ms: Some(u64::MAX),
            settlement: None,
        };
        let refused = sender.connection.receive(forged);
        assert!(matches!(refused, Err(MailError::Protocol(reason)) if reason == HUB_FRAME));
    }

    #[test_case(STATUS_RATE_LIMITED, RATE_EXCEEDED; "rate_limited")]
    #[test_case(STATUS_RATE_LIMITED, FULL; "full_inbox")]
    #[test_case(STATUS_REFUSED, CLOSED; "closed_session")]
    #[test_case(STATUS_REFUSED, STALE_TARGET; "gone_session")]
    fn mail_its_recipient_cannot_take_yet_is_offered_again(status: &str, why: &str) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let attempts = |hub: &Hub| {
            let state = lock(&hub.router.0.state);
            state.store.queue.values().next().unwrap().attempts
        };
        let first = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), first.clone());
        let (id, received) = holder.delivered();
        assert_eq!(attempts(&hub), 1, "a crash of the hub counts too");
        holder.answer_with(id, &received, status, Some(why));
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        assert_eq!(hub.queued(), 1);

        hub.retry();

        let (id, received) = holder.delivered();
        assert_eq!(received.message_id, first.message_id);
        assert_eq!(attempts(&hub), 1, "a receiver that answers is not lost");
        holder.answer(id, &received);
        let second = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), second.clone());
        let (id, received) = holder.delivered();
        assert_eq!(received.message_id, second.message_id);
        holder.answer(id, &received);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, None));
        assert_eq!(hub.queued(), 2);
    }

    /// Other senders' mail goes on while one sender's waits, which keeps
    /// its order behind the mail the recipient could not take yet.
    #[test]
    fn mail_the_recipient_cannot_take_from_one_sender_holds_up_only_that_sender() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut limited = Node::link(&hub, OTHER_NODE, None);
        let mut other = Node::link(&hub, THIRD_NODE, None);
        let first = delivery(&limited.route);
        limited.send(&handle_address(ALIAS), first.clone());
        let (id, received) = holder.delivered();
        holder.answer_with(id, &received, STATUS_RATE_LIMITED, Some(RATE_EXCEEDED));
        limited.sent();
        let later = delivery(&limited.route);
        limited.send(&handle_address(ALIAS), later.clone());
        let unrelated = delivery(&other.route);
        other.send(&handle_address(ALIAS), unrelated.clone());

        loop {
            let (id, received) = holder.delivered();
            assert_ne!(received.message_id, later.message_id);
            if received.message_id == unrelated.message_id {
                holder.answer(id, &received);
                break;
            }
            holder.answer_with(id, &received, STATUS_RATE_LIMITED, Some(RATE_EXCEEDED));
        }
        assert_eq!(reason(&other.sent()), (STATUS_QUEUED, None));
        hub.retry();

        for sent in [&first, &later] {
            let (id, received) = holder.delivered();
            assert_eq!(received.message_id, sent.message_id);
            holder.answer(id, &received);
        }
    }

    #[test]
    fn mail_its_receiver_never_answers_ends_as_a_dead_letter() {
        let hub = Hub::new(Timeout::Immediate, super::MAX_SENDS_PER_MINUTE);
        let _holder = Node::link(&hub, NODE, Some(ALIAS));
        let unheard = delivery(&route(&token().unwrap()));
        let mail = NewMail {
            agent: pin(&hub).agent,
            sender_route: unheard.sender.route.target(),
            message_id: unheard.message_id.clone(),
            delivery: serde_json::to_string(&unheard).unwrap(),
            created_ms: unheard.issued_ms,
            expires_ms: u64::MAX,
            chain: None,
        };
        lock(&hub.router.0.state).store.enqueue(&mail).unwrap();
        let offer = || smol::block_on(hub.router.offer_waiting().unwrap().unwrap());

        for _ in 0..MAX_MAIL_ATTEMPTS {
            offer();
        }
        assert_eq!(hub.queued(), 1);
        offer();

        let state = lock(&hub.router.0.state);
        let outcome = state.store.outcomes.values().next().unwrap();
        assert!(state.store.queue.is_empty());
        assert_eq!(
            (outcome.kind, outcome.reason.as_deref()),
            (OutcomeKind::DeadLettered, Some(DEAD_LETTER))
        );
    }

    #[test_case(STATUS_HELD, HELD_INGRESS; "held")]
    #[test_case(STATUS_REFUSED, REFUSED_POLICY; "refused_by_policy")]
    #[test_case(STATUS_REFUSED, EXPIRED_DELIVERY; "expired")]
    fn mail_its_recipient_answers_for_good_leaves_the_queue(status: &str, why: &str) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (id, received) = holder.delivered();
        holder.answer_with(id, &received, status, Some(why));
        assert_eq!(reason(&sender.sent()), (status, Some(why)));
        assert_eq!(hub.queued(), usize::from(status == STATUS_HELD));
    }

    /// A host takes queued mail older than its sender's retry window, and
    /// answers its redelivery, after the link lost its first answer, with
    /// the receipt it gave first.
    #[cfg(unix)]
    #[test]
    fn a_redelivery_after_the_link_dropped_gets_the_first_receipt() {
        let directory = directory();
        let host = PeerHost::unlinked_in(directory.path().to_owned(), Arc::default()).unwrap();
        let session = host
            .register(descriptor(directory.path(), InboundPolicy::Accept))
            .unwrap();
        let hub = Hub::default();
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let mut sent = delivery(&sender.route);
        sent.issued_ms -= 2 * RETRY_WINDOW.as_millis() as u64;
        let holder = Node::link_as(&hub, NODE, session.0.route.clone(), Some(ALIAS));
        sender.send(&handle_address(ALIAS), sent);
        let (_, forwarded, queued_until_ms) = holder.delivered_until();
        let first = host.receive_mail(forwarded, queued_until_ms, None);
        drop(holder);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));

        let holder = Node::link_as(&hub, NODE, session.0.route.clone(), Some(ALIAS));
        let (id, redelivered, queued_until_ms) = holder.delivered_until();
        let again = host.receive_mail(redelivered.clone(), queued_until_ms, None);
        holder.answer(id, &redelivered);

        assert_ne!(first.status, STATUS_REFUSED, "{first:?}");
        assert_eq!(again, first);
    }

    /// A host holding `ALIAS` as its one session, linked to `hub` through a
    /// node the test drives, with a sender on another machine.
    #[cfg(unix)]
    fn alias_holder(hub: &Hub) -> (TempDir, PeerHost, PeerSession, Node, Node) {
        let directory = directory();
        let host = PeerHost::unlinked_in(directory.path().to_owned(), Arc::default()).unwrap();
        let session = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        let holder = Node::link_as(hub, NODE, session.0.route.clone(), Some(ALIAS));
        let sender = Node::link(hub, OTHER_NODE, None);
        (directory, host, session, holder, sender)
    }

    /// Takes the one message `session` holds into a turn, then settles it
    /// through `holder` under the token the host settles it with, which the
    /// hub must take, so it drops the mail.
    #[cfg(unix)]
    fn take_once(session: &PeerSession, holder: &Node, hub: &Hub) {
        let owed = lock(&session.0.state)
            .inbox
            .iter()
            .find_map(|item| item.settlement.clone())
            .expect(TAKEN_ONCE);
        let claim = session.claim().expect(TAKEN_ONCE);
        assert_eq!(claim.messages().len(), 1, "{TAKEN_ONCE}");
        claim.commit();
        assert!(session.claim().is_none(), "{TAKEN_ONCE}");
        assert_eq!(
            holder.settle_mail(owed.token, SettlementOutcome::Settled),
            None
        );
        assert_eq!(hub.queued(), 0);
    }

    /// Queued mail whose admission never reached the hub, because the
    /// holder's link dropped after the hub forwarded it, is forwarded again
    /// under the same sender and message id; the host recognises it, so the
    /// conversation takes it once, and the hub keeps it until it is settled.
    #[cfg(unix)]
    #[test]
    fn queued_mail_forwarded_again_after_its_admission_was_lost_is_taken_once() {
        let hub = Hub::default();
        let (_directory, host, session, holder, mut sender) = alias_holder(&hub);
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (_, forwarded, settlement) = holder.durable_delivery();
        let first = host.receive_mail(forwarded.clone(), None, Some(settlement.clone()));
        drop(holder);
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        assert_eq!(hub.queued(), 1);

        let holder = Node::link_as(&hub, NODE, session.0.route.clone(), Some(ALIAS));
        let (id, redelivered, again) = holder.durable_delivery();
        assert_eq!(key(&redelivered), key(&forwarded));
        assert_ne!(again.token, settlement.token);
        assert_eq!(
            host.receive_mail(redelivered.clone(), None, Some(again)),
            first
        );
        holder.answer(id, &redelivered);

        take_once(&session, &holder, &hub);
    }

    /// A host that cannot open its delivery journal takes no queued mail and
    /// says so with an answer the hub retries, so the hub keeps the mail and
    /// forwards it again once the journal opens.
    #[cfg(unix)]
    #[test]
    fn queued_mail_waits_at_the_hub_while_its_holder_cannot_journal_it() {
        let hub = Hub::default();
        let (directory, host, session, holder, mut sender) = alias_holder(&hub);
        let journal = PeerHost::test_state(directory.path());
        fs::write(journal.path(), JOURNAL_BLOCKER).unwrap();
        sender.send(&handle_address(ALIAS), delivery(&sender.route));
        let (id, forwarded, settlement) = holder.durable_delivery();

        let refused = host.receive_mail(forwarded.clone(), None, Some(settlement));
        assert_eq!(
            reason(&refused),
            (STATUS_RATE_LIMITED, Some(JOURNAL_UNAVAILABLE))
        );
        assert!(session.claim().is_none());
        holder.answer_with(id, &forwarded, &refused.status, refused.reason.as_deref());
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        assert_eq!(hub.queued(), 1);

        fs::remove_file(journal.path()).unwrap();
        hub.retry();
        let (id, redelivered, again) = holder.durable_delivery();
        assert_eq!(key(&redelivered), key(&forwarded));
        let admitted = host.receive_mail(redelivered.clone(), None, Some(again));
        assert_eq!(admitted.status, STATUS_QUEUED);
        holder.answer(id, &redelivered);

        take_once(&session, &holder, &hub);
    }

    /// A send whose hub link closes before the hub answers is `unknown`,
    /// naming the closed link, never lost in silence; the same send retried
    /// once the host links again reaches its recipient once.
    #[cfg(unix)]
    #[test]
    fn a_send_cut_off_by_its_hub_is_unknown_and_its_retry_arrives_once() {
        let directory = directory();
        let host = PeerHost::unlinked_in(directory.path().to_owned(), Arc::default()).unwrap();
        let session = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        let hub = Hub::default();
        let recipient = Node::link(&hub, NODE, None);
        let target = recipient.route.target();
        let send = || {
            let (session, target) = (session.clone(), target.clone());
            smol::spawn(async move {
                session
                    .send(&target, TEXT, None, RequestIdentity::call(REQUEST_ID))
                    .await
            })
        };
        let (to_hub, at_hub) = flume::unbounded();
        let (to_node, at_node) = flume::unbounded();
        let _cut = MailClient::attach(&host, node(OTHER_NODE), false, to_hub, at_node, None);

        let sending = send();
        let first = smol::block_on(async {
            loop {
                if let MailFrame::Send { delivery, .. } = at_hub.recv_async().await.unwrap() {
                    return delivery.message_id;
                }
            }
        });
        drop(to_node);
        let unanswered = smol::block_on(sending).unwrap();
        assert_eq!(reason(&unanswered), (STATUS_UNKNOWN, Some(HUB_LOST)));

        attach_remote(&hub.router, &host, node(OTHER_NODE)).unwrap();
        let retrying = send();
        let (id, delivered) = recipient.delivered();
        recipient.answer(id, &delivered);
        let retried = smol::block_on(retrying).unwrap();

        assert_eq!(reason(&retried), (STATUS_QUEUED, None));
        assert_eq!(delivered.message_id, first);
        assert!(recipient.frames.is_empty());
    }

    /// A session titled [`TITLE`] with `controls`, after its hub said that
    /// `holder` has the name it answered to.
    #[cfg(unix)]
    fn after_conflict(
        controls: Option<StoredPeerControls>,
        holder: String,
    ) -> (TempDir, PeerHost, PeerSession) {
        let directory = directory();
        let host = PeerHost::unlinked_in(directory.path().to_owned(), Arc::default()).unwrap();
        let session = host
            .register_with_controls(
                PeerDescriptor {
                    name: TITLE.into(),
                    ..descriptor(directory.path(), InboundPolicy::Auto)
                },
                &MessagingConfig::default(),
                controls,
            )
            .unwrap();
        session.claim_handle().unwrap();
        assert_eq!(session.handle().as_deref(), Some(TITLED_ALIAS));
        let (to_hub, _at_hub) = flume::unbounded();
        let (to_node, at_node) = flume::unbounded();
        let _client = MailClient::attach(&host, node(OTHER_NODE), false, to_hub, at_node, None);
        to_node
            .send(MailFrame::Conflict {
                session: session.session_id(),
                handle: TITLED_ALIAS.into(),
                holder,
            })
            .unwrap();
        drop(to_node);
        smol::block_on(async {
            loop {
                let changed = host.notified();
                if host.0.mail().is_none() {
                    break;
                }
                changed.await;
            }
        });
        (directory, host, session)
    }

    #[cfg(unix)]
    #[test]
    fn conflicting_derived_name_moves_to_next_candidate() {
        let (_directory, _host, session) = after_conflict(None, node(NODE).label);
        assert_eq!(session.handle().as_deref(), Some(SECOND_TITLED_ALIAS));
        assert_eq!(
            session.controls().derived_handle.as_deref(),
            Some(SECOND_TITLED_ALIAS)
        );
    }

    #[cfg(unix)]
    #[test]
    fn conflicting_chosen_name_stays() {
        let (_directory, _host, session) = after_conflict(chosen_name(), node(NODE).label);
        assert_eq!(session.handle().as_deref(), Some(TITLED_ALIAS));
        assert_eq!(session.controls().handle.as_deref(), Some(TITLED_ALIAS));
        assert_eq!(session.controls().derived_handle, None);
    }

    /// Its mail waits under the name with a number, which its title may spell
    /// no longer.
    #[cfg(unix)]
    #[test_case(None; "a_name_from_a_title")]
    #[test_case(chosen_name(); "a_chosen_name")]
    fn a_session_answers_to_the_name_a_move_gave_it(controls: Option<StoredPeerControls>) {
        let given = format!("{ALIAS_NUMBERED} {WAKEABLE_ALIAS}");
        let (_directory, _host, session) = after_conflict(controls, given);
        assert_eq!(session.handle().as_deref(), Some(WAKEABLE_ALIAS));
    }

    #[cfg(unix)]
    fn chosen_name() -> Option<StoredPeerControls> {
        Some(StoredPeerControls {
            handle: Some(TITLED_ALIAS.into()),
            ..StoredPeerControls::default()
        })
    }

    /// Who names which cause for the message it sends.
    #[derive(Debug, Clone, Copy)]
    enum Cause {
        /// The recipient of the first message answers it.
        Received,
        /// A third machine names the first message, which it never got.
        Foreign,
        /// The recipient names a message the hub never routed.
        Unknown,
        /// The recipient names no cause, and claims a chain of its own.
        Forged,
    }

    fn key(delivery: &Delivery) -> MessageKey {
        MessageKey::of(delivery)
    }

    /// The hub places a message by its own record of what it gave the
    /// sender, whatever chain the sender claims.
    #[test_case(Cause::Received; "received_cause_follows_one_hop_further")]
    #[test_case(Cause::Foreign; "foreign_cause_is_refused")]
    #[test_case(Cause::Unknown; "unknown_cause_starts_a_new_chain")]
    #[test_case(Cause::Forged; "forged_chain_is_overwritten")]
    fn the_hub_places_each_message_in_its_chain(cause: Cause) {
        let hub = Hub::default();
        let mut first = Node::link(&hub, NODE, None);
        let mut second = Node::link(&hub, OTHER_NODE, None);
        let mut third = Node::link(&hub, THIRD_NODE, None);
        let opening = delivery(&first.route);
        first.send(&second.route.target(), opening.clone());
        let (id, received) = second.delivered();
        second.answer(id, &received);
        first.sent();
        assert_eq!(received.chain, Some(root(&opening)));
        assert_eq!(received.cause, None);

        let sender = match cause {
            Cause::Foreign => &mut third,
            _ => &mut second,
        };
        let mut answer = delivery(&sender.route);
        match cause {
            Cause::Received | Cause::Foreign => answer.cause = Some(key(&opening)),
            Cause::Unknown => {
                answer.cause = Some(MessageKey {
                    message_id: UNKNOWN_MESSAGE.into(),
                    ..key(&opening)
                });
            }
            Cause::Forged => {
                answer.chain = Some(ChainStamp {
                    chain_id: FORGED_CHAIN.into(),
                    hop: DEFAULT_MAX_HOPS,
                });
            }
        }
        sender.send(&first.route.target(), answer.clone());

        if let Cause::Foreign = cause {
            assert_eq!(
                reason(&sender.sent()),
                (STATUS_REFUSED, Some(INVALID_CAUSE))
            );
            return;
        }
        let (id, placed) = first.delivered();
        first.answer(id, &placed);
        sender.sent();
        let expected = match cause {
            Cause::Received => ChainStamp {
                hop: 1,
                ..root(&opening)
            },
            _ => root(&answer),
        };
        assert_eq!((placed.chain, placed.cause), (Some(expected), None));
    }

    /// A message past the hops its recipient takes is refused at send: the
    /// hub's default for a plain session, its budget for a persistent agent.
    #[test_case(None, DEFAULT_MAX_HOPS, STATUS_QUEUED, None; "default_at_the_limit")]
    #[test_case(None, DEFAULT_MAX_HOPS + 1, STATUS_REFUSED, Some(HOP_LIMIT); "default_past_the_limit")]
    #[test_case(Some(AGENT_MAX_HOPS), AGENT_MAX_HOPS, STATUS_QUEUED, None; "budget_at_the_limit")]
    #[test_case(Some(AGENT_MAX_HOPS), AGENT_MAX_HOPS + 1, STATUS_REFUSED, Some(HOP_LIMIT); "budget_past_the_limit")]
    fn a_message_past_its_recipients_hops_is_refused(
        max_hops: Option<u32>,
        hop: u32,
        status: &str,
        why: Option<&str>,
    ) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        if let Some(max_hops) = max_hops {
            let agent = persistent(&hub, holder.route.session);
            lock(&hub.router.0.state)
                .store
                .revisions
                .get_mut(&agent)
                .unwrap()
                .definition
                .budget = Some(AgentBudget {
                max_hops,
                ..AgentBudget::default()
            });
            let mut listed = peer(&holder.route, Some(ALIAS));
            listed.agent = Some(agent);
            holder.receive(MailFrame::Roster {
                spaces: Default::default(),
                peers: vec![listed],
            });
        }
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let cause = delivery(&holder.route);
        lock(&hub.router.0.state)
            .store
            .link(&MailLink {
                recipient: LinkRecipient::Session(sender.route.session.to_string()),
                sender_route: cause.sender.route.target(),
                message_id: cause.message_id.clone(),
                stamp: ChainStamp {
                    hop: hop - 1,
                    ..root(&cause)
                },
                created_ms: wall_ms(),
            })
            .unwrap();
        let mut answer = delivery(&sender.route);
        answer.cause = Some(key(&cause));

        sender.send(&handle_address(ALIAS), answer);

        if status == STATUS_QUEUED {
            let (id, received) = holder.delivered();
            holder.answer(id, &received);
            assert_eq!(received.chain.map(|chain| chain.hop), Some(hop));
        }
        assert_eq!(reason(&sender.sent()), (status, why));
    }

    #[test]
    fn a_stopped_chain_takes_no_new_message() {
        let hub = Hub::default();
        let mut first = Node::link(&hub, NODE, None);
        let mut second = Node::link(&hub, OTHER_NODE, None);
        let opening = delivery(&first.route);
        first.send(&second.route.target(), opening.clone());
        let (id, received) = second.delivered();
        second.answer(id, &received);
        first.sent();
        let stopped = lock(&hub.router.0.state)
            .store
            .stop_chain(&root(&opening).chain_id, STOP_REASON)
            .unwrap();
        let mut answer = delivery(&second.route);
        answer.cause = Some(key(&opening));

        second.send(&first.route.target(), answer);

        assert!(stopped);
        assert_eq!(
            reason(&second.sent()),
            (STATUS_REFUSED, Some(CHAIN_STOPPED))
        );
    }

    /// Queued mail keeps the chain the hub stamped on it through a restart,
    /// and the settlement digest covers that stamp.
    #[test]
    fn queued_mail_keeps_its_chain_across_a_hub_restart() {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_owned());
        let start = || {
            Hub::with_store(
                SqliteMailStore::open(&state).unwrap(),
                Timeout::Never,
                super::MAX_SENDS_PER_MINUTE,
                None,
            )
        };
        let sent = {
            let hub = start();
            drop(Node::link(&hub, NODE, Some(ALIAS)));
            let mut sender = Node::link(&hub, OTHER_NODE, None);
            let sent = delivery(&sender.route);
            sender.send(&handle_address(ALIAS), sent.clone());
            assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(QUEUED_AT_HUB)));
            sent
        };

        let hub = start();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let (id, received, settlement) = holder.durable_delivery();
        holder.answer(id, &received);

        let stored = lock(&hub.router.0.state)
            .store
            .queued_row(settlement.token.row)
            .unwrap()
            .unwrap();
        let covered: Delivery = serde_json::from_str(&stored.mail.delivery).unwrap();
        assert_eq!(received.chain, Some(root(&sent)));
        assert_eq!(
            (stored.mail.chain, covered.chain),
            (received.chain.clone(), received.chain)
        );
        assert_eq!(
            settlement.digest,
            <[u8; 32]>::from(Sha256::digest(stored.mail.delivery.as_bytes()))
        );
    }

    /// A message read back from the hub's history keeps the machine the hub
    /// attested and the review its ingress token asks for.
    #[test_case(true; "held")]
    #[test_case(false; "accepted")]
    fn history_keeps_the_provenance_the_hub_attested(hold: bool) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let sender = ExternalSender {
            viewer: Some(super::GENERAL),
            label: LABEL.into(),
            token: Some(MailTokenId::generate()),
            node: node(HUB),
            hold,
            app: false,
            quiet: false,
        };
        smol::block_on(hub.router.publish_external(&sender, TOPIC, TEXT, None)).unwrap();
        let log = MessageLog::open(
            &StateDir::from_path(directory.path().to_owned()),
            &Retention {
                days: HISTORY_DAYS,
                max_messages: HISTORY_MESSAGES,
            },
            wall_ms(),
        )
        .unwrap();
        let stored = log
            .history(&HistoryChannel::Topics(vec![TOPIC.into()]), None, 1)
            .unwrap()
            .remove(0);

        let reloaded = Delivery::from_history(stored, &route(NODE)).unwrap();

        assert_eq!(
            (reloaded.sender.node, reloaded.sender.external_hold),
            (Some(node(HUB)), hold)
        );
    }

    const DAILY_USD: f64 = 1.0;
    const MODEL: &str = "anthropic/claude-opus-4-8";
    /// A model that runs on the user's own hardware, which no budget in dollars pays for.
    const FREE_MODEL: &str = "ollama/qwen3";
    const RELEASE: &str = "Release";
    const RELEASE_PAUSED: &str = "The space \"Release\" is paused";
    const RELEASE_SPENT: &str = "The space \"Release\" has spent its budget";
    const UNREADABLE: &str = "unreadable";
    const WAITING_MAILS: usize = 36;
    const HISTORY_PAGE: usize = 8;
    const ONE_RECORD: &str = "a retried publication must leave one record and one queued mail";
    const ATTESTED_ORIGIN: &str = "the hub must record the machine it attested the sender on";
    const CHAIN_USD: f64 = 0.5;
    const TOKEN_USD: f64 = 2.0;
    const SPENT_MICROS: u64 = 1_234;
    const TURN_KEY: &str = "ses_spender/turn-1";
    const EARLIER_CHAIN: &str = "chn_earlier";
    const HOUR_MS: u64 = 60 * 60 * 1000;
    const RATE: usize = 2;

    /// The persistent agent holding `ALIAS`, its conversation `session`,
    /// with `budget` and the wake limits given.
    fn budgeted(
        hub: &Hub,
        session: SessionId,
        budget: Option<AgentBudget>,
        per_hour: u32,
        max_concurrent: u32,
    ) -> AgentId {
        let agent = persistent(hub, session);
        let mut state = lock(&hub.router.0.state);
        let definition = &mut state.store.revisions.get_mut(&agent).unwrap().definition;
        definition.budget = budget;
        definition.wake = WakeLimits {
            per_hour: per_hour.try_into().unwrap(),
            max_concurrent: max_concurrent.try_into().unwrap(),
        };
        agent
    }

    /// Installs a wake host that records each wake and waits for a release
    /// before it answers, and the hub's budgets.
    fn install_budgets(hub: &Hub) -> (flume::Receiver<AgentId>, flume::Sender<()>) {
        install(hub, Budgets::default())
    }

    /// [`install_budgets`] with `budgets` as the hub's.
    fn install(hub: &Hub, budgets: Budgets) -> (flume::Receiver<AgentId>, flume::Sender<()>) {
        let (entered, entered_rx) = flume::unbounded();
        let (release, release_rx) = flume::unbounded();
        hub.router.set_wake_host(
            Arc::new(WakeProbe {
                entered,
                release: release_rx,
            }),
            Some(Arc::new(budgets)),
        );
        (entered_rx, release)
    }

    /// Queues one message for `ALIAS` from another machine, answering it.
    fn queue_for_alias(hub: &Hub) -> Delivery {
        let mut sender = Node::link(hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), sent.clone());
        assert_eq!(reason(&sender.sent()).0, STATUS_QUEUED);
        sent
    }

    fn now(hub: &Hub) -> u64 {
        (hub.router.0.options.clock)()
    }

    fn report(hub: &Hub, agent: Option<AgentId>, chain: Option<&str>, spend: Spend) {
        let now = now(hub);
        lock(&hub.router.0.state)
            .store
            .report(
                &SpendReport {
                    turn_key: token().unwrap(),
                    agent,
                    chain_id: chain.map(Into::into),
                    spend,
                },
                now,
            )
            .unwrap();
    }

    fn spent(micros: u64) -> Spend {
        Spend { micros, turns: 1 }
    }

    fn spend_frame(agent: Option<AgentId>) -> MailFrame {
        MailFrame::Spent {
            id: CALL,
            spend: TurnSpend {
                agent,
                turn_key: TURN_KEY.into(),
                chain: None,
                micros: SPENT_MICROS,
                turns: 1,
            },
        }
    }

    fn pin(hub: &Hub) -> AgentPin {
        lock(&hub.router.0.state).store.pin(ALIAS).unwrap().unwrap()
    }

    #[test_case(1, 2, WAKES_PER_HOUR; "per_hour")]
    #[test_case(2, 1, WAKES_CONCURRENT; "max_concurrent")]
    fn a_wake_past_its_limits_is_refused_until_they_allow_it(
        per_hour: u32,
        max_concurrent: u32,
        refusal: &str,
    ) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let agent = budgeted(&hub, holder.route.session, None, per_hour, max_concurrent);
        let budgets = Budgets::default();
        let start = now(&hub);
        let mut state = lock(&hub.router.0.state);
        let mut admit = |now_ms| {
            budgets.admit(
                &mut state.store,
                &AdmissionRequest {
                    stage: Stage::Wake,
                    recipient: Some(&agent),
                    chain: None,
                    now_ms,
                },
            )
        };

        assert_eq!(admit(start), Ok(()));
        assert_eq!(admit(start), Err(AdmissionRefusal::Limit(refusal.into())));
        budgets.finished(&agent, false);
        assert_eq!(admit(start + HOUR_MS + 1), Ok(()));
    }

    #[test]
    fn a_spent_daily_budget_holds_the_wake_with_its_reason_until_the_next_utc_day() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let budget = AgentBudget {
            daily_usd: Some(DAILY_USD),
            ..AgentBudget::default()
        };
        let agent = budgeted(&hub, holder.route.session, Some(budget), 1, 1);
        drop(holder);
        queue_for_alias(&hub);
        report(&hub, Some(agent), None, spent(usd_micros(DAILY_USD)));
        let (entered, release) = install_budgets(&hub);
        let pin = pin(&hub);

        assert!(!smol::block_on(hub.router.0.request_wake(&pin)));
        let page = hub
            .router
            .inbox(&InboxQuery {
                kinds: Vec::new(),
                agent: None,
                before: None,
                limit: 1,
            })
            .unwrap();
        assert!(entered.is_empty());
        assert_eq!(page.entries[0].reason.as_deref(), Some(DAILY_SPENT));

        hub.advance(DAY_MS - now(&hub) % DAY_MS);
        release.send(()).unwrap();
        assert!(smol::block_on(hub.router.0.request_wake(&pin)));
        assert_eq!(entered.try_recv(), Ok(agent));
    }

    /// A hub with mail for the persistent agent [`ALIAS`], which belongs to the
    /// space [`RELEASE`], may wake once an hour, and is held by no session.
    struct Asleep {
        directory: TempDir,
        state: StateDir,
        space: SpaceId,
        hub: Hub,
        agent: AgentId,
        /// Where its conversation runs once it is open.
        route: Route,
    }

    impl Asleep {
        fn new(model: Option<&str>, mails: usize) -> Self {
            Self::on(Hub::default(), model, mails)
        }

        fn on(hub: Hub, model: Option<&str>, mails: usize) -> Self {
            let directory = tempdir().unwrap();
            let state = StateDir::from_path(directory.path().to_owned());
            let holder = Node::link(&hub, NODE, Some(ALIAS));
            let route = holder.route.clone();
            let agent = budgeted(&hub, route.session, None, 1, 1);
            (lock(&hub.router.0.state).store.revisions)
                .get_mut(&agent)
                .unwrap()
                .definition
                .model = model.map(Into::into);
            drop(holder);
            let mut registry = AgentRegistry::open(&state).unwrap();
            let space = create_space(&registry, RELEASE);
            register(&mut registry, agent, space, NODE, ALIAS);
            for _ in 0..mails {
                queue_for_alias(&hub);
            }
            Self {
                directory,
                state,
                space,
                hub,
                agent,
                route,
            }
        }

        fn budgets(&self) -> Budgets {
            Budgets::new(self.state.clone())
        }

        fn wake(&self) -> bool {
            smol::block_on(self.hub.router.0.request_wake(&pin(&self.hub)))
        }

        /// Opens the conversation of the agent, answering what then drains its
        /// queue.
        fn open(&self) -> (Node, MailTask) {
            let holder = Node::link_as(&self.hub, NODE, self.route.clone(), None);
            let roster = MailFrame::roster(vec![PeerInfo {
                agent: Some(self.agent),
                ..peer(&self.route, Some(ALIAS))
            }]);
            let drain = holder.connection.receive(roster).unwrap().unwrap();
            (holder, drain)
        }

        fn waiting(&self) -> Vec<QueuedMail> {
            lock(&self.hub.router.0.state)
                .store
                .queued(&self.agent)
                .unwrap()
        }

        fn problems(&self) -> Vec<Option<String>> {
            let waiting = self.waiting().into_iter();
            waiting.map(|row| row.problem).collect()
        }
    }

    #[test_case(Hold::Pause, Some(MODEL), RELEASE_PAUSED; "paused")]
    #[test_case(Hold::Pause, None, RELEASE_PAUSED; "paused_and_its_definition_names_no_model")]
    #[test_case(Hold::SpentBudget, Some(MODEL), RELEASE_SPENT; "spent")]
    fn a_held_home_space_holds_the_wake_with_its_reason(
        hold: Hold,
        model: Option<&str>,
        reason: &str,
    ) {
        let asleep = Asleep::new(model, 1);
        hold.begin(&asleep.state, asleep.space);
        let (entered, release) = install(&asleep.hub, asleep.budgets());
        release.send(()).unwrap();

        assert!(!asleep.wake());
        let problem = asleep.problems().remove(0).unwrap();
        assert!(problem.starts_with(reason), "{problem}");
        assert!(entered.is_empty());

        hold.end(&asleep.state, asleep.space);
        assert!(asleep.wake());
        assert_eq!(entered.try_recv(), Ok(asleep.agent));
    }

    #[test_case(Some(MODEL), true; "a_model_that_costs_money")]
    #[test_case(Some(FREE_MODEL), false; "a_free_model")]
    #[test_case(None, false; "no_model_named")]
    fn a_spent_dollar_budget_holds_only_an_agent_it_has_to_pay_for(
        model: Option<&str>,
        held: bool,
    ) {
        let asleep = Asleep::new(model, 1);
        spend_dollars(&asleep.state, asleep.space);
        let (entered, release) = install(&asleep.hub, asleep.budgets());
        release.send(()).unwrap();

        assert_eq!(asleep.wake(), !held);
        assert_eq!(entered.is_empty(), held);
    }

    #[test]
    fn mail_for_an_open_conversation_waits_until_its_space_resumes() {
        let asleep = Asleep::new(None, 1);
        Hold::Pause.begin(&asleep.state, asleep.space);
        install(&asleep.hub, asleep.budgets());
        let (holder, drain) = asleep.open();
        smol::block_on(drain);
        assert!(holder.frames.is_empty());
        assert_eq!(asleep.problems(), [Some(RELEASE_PAUSED.to_owned())]);

        Hold::Pause.end(&asleep.state, asleep.space);
        run(asleep.hub.router.offer_waiting().unwrap());

        let (_, received, _) = holder.durable_delivery();
        assert_eq!(received.message_id, asleep.waiting()[0].mail.message_id);
    }

    /// The hub still has to learn what became of mail a conversation took
    /// before the pause.
    #[test]
    fn mail_its_conversation_took_is_offered_again_while_its_space_is_paused() {
        let asleep = Asleep::new(None, 1);
        install(&asleep.hub, asleep.budgets());
        let (holder, drain) = asleep.open();
        let drain = smol::spawn(drain);
        let (id, received, taken) = holder.durable_delivery();
        holder.answer(id, &received);
        smol::block_on(drain);
        drop(holder);
        Hold::Pause.begin(&asleep.state, asleep.space);

        let (holder, drain) = asleep.open();
        run(Some(drain));

        assert_eq!(holder.durable_delivery().2, taken);
    }

    /// A conversation may stop again as soon as it took its mail.
    #[test]
    fn mail_wakes_an_agent_at_once_after_a_wake_that_worked() {
        let asleep = Asleep::new(None, 1);
        let (entered, entered_rx) = flume::unbounded();
        let (release, release_rx) = flume::unbounded();
        asleep.hub.router.set_wake_host(
            Arc::new(WakeProbe {
                entered,
                release: release_rx,
            }),
            None,
        );
        release.send(()).unwrap();
        assert!(asleep.wake());
        assert_eq!(entered_rx.try_recv(), Ok(asleep.agent));

        let (holder, _) = asleep.open();
        let (pin, now) = (pin(&asleep.hub), now(&asleep.hub));
        let next = lock(&asleep.hub.router.0.state).next_forward(&pin, now, &HashSet::new());
        assert!(matches!(next, Next::Offered { .. }));
        drop(holder);

        release.send(()).unwrap();
        assert!(asleep.wake());
        assert_eq!(entered_rx.try_recv(), Ok(asleep.agent));
    }

    /// [`Budgets`] that count how often the hub asks about the space of an
    /// agent.
    struct Asked {
        budgets: Budgets,
        homes: Arc<AtomicUsize>,
    }

    impl WakeAdmission for Asked {
        fn admit(
            &self,
            store: &mut dyn MailStore,
            request: &AdmissionRequest<'_>,
        ) -> Result<(), AdmissionRefusal> {
            self.budgets.admit(store, request)
        }

        fn check_home(
            &self,
            store: &mut dyn MailStore,
            agent: &AgentId,
        ) -> Result<(), AdmissionRefusal> {
            self.homes.fetch_add(1, Ordering::Relaxed);
            self.budgets.check_home(store, agent)
        }
    }

    #[test_case(false; "asleep")]
    #[test_case(true; "with_an_open_conversation")]
    fn the_hub_asks_once_about_the_space_that_holds_many_mails(open: bool) {
        let asleep = Asleep::new(None, WAITING_MAILS);
        Hold::Pause.begin(&asleep.state, asleep.space);
        let homes = Arc::new(AtomicUsize::new(0));
        let asked = Asked {
            budgets: asleep.budgets(),
            homes: Arc::clone(&homes),
        };
        asleep
            .hub
            .router
            .set_wake_host(Arc::new(Linked(Vec::new())), Some(Arc::new(asked)));

        if open {
            smol::block_on(asleep.open().1);
        } else {
            smol::block_on(asleep.hub.router.offer_waiting().unwrap().unwrap());
        }

        assert_eq!(homes.load(Ordering::Relaxed), 1);
        assert_eq!(
            asleep.problems(),
            vec![Some(RELEASE_PAUSED.to_owned()); WAITING_MAILS]
        );
    }

    #[test]
    fn mail_waits_while_the_limits_of_its_agent_cannot_be_read() {
        let asleep = Asleep::new(None, 1);
        let blocker = asleep.directory.path().join(UNREADABLE);
        fs::write(&blocker, []).unwrap();
        let budgets = Budgets::new(StateDir::from_path(blocker.clone()));
        let (entered, release) = install(&asleep.hub, budgets);
        release.send(()).unwrap();

        assert!(!asleep.wake());
        assert_eq!(asleep.problems(), [Some(LIMITS_UNREAD.to_owned())]);

        fs::remove_file(&blocker).unwrap();
        smol::spawn(asleep.hub.router.offer_again().unwrap().unwrap()).detach();
        assert_eq!(smol::block_on(entered.recv_async()), Ok(asleep.agent));
    }

    #[test]
    fn mail_waits_while_the_spend_that_counts_for_its_agent_cannot_be_read() {
        let asleep = Asleep::new(Some(MODEL), 1);
        spend_dollars(&asleep.state, GENERAL);
        let past_any_sum = SpaceSpend {
            micros: i64::MAX.unsigned_abs(),
            tokens: 0,
        };
        (SessionDatabase::open_state(&asleep.state).unwrap().spaces())
            .charge(asleep.space, past_any_sum)
            .unwrap();
        let (entered, release) = install(&asleep.hub, asleep.budgets());
        release.send(()).unwrap();

        assert!(!asleep.wake());
        assert_eq!(asleep.problems(), [Some(LIMITS_UNREAD.to_owned())]);
        assert!(entered.is_empty());
    }

    #[test]
    fn a_model_is_looked_up_only_where_a_budget_may_have_to_pay_for_it() {
        let asleep = Asleep::new(Some(MODEL), 0);
        let budgets = asleep.budgets();
        let looked_up = || {
            let before = MODELS_LOOKED_UP.get();
            let mut state = lock(&asleep.hub.router.0.state);
            let home = budgets.check_home(&mut state.store, &asleep.agent);
            (home.is_err(), MODELS_LOOKED_UP.get() - before)
        };

        assert_eq!(looked_up(), (false, 0));
        spend_dollars(&asleep.state, asleep.space);
        assert_eq!(looked_up(), (true, 1));
    }

    /// An admission that cannot read the space of `unread`, and tells which
    /// agents the hub asks it about.
    struct UnreadHome {
        unread: AgentId,
        asked: flume::Sender<AgentId>,
    }

    impl WakeAdmission for UnreadHome {
        fn admit(
            &self,
            _: &mut dyn MailStore,
            _: &AdmissionRequest<'_>,
        ) -> Result<(), AdmissionRefusal> {
            Ok(())
        }

        fn check_home(
            &self,
            _: &mut dyn MailStore,
            agent: &AgentId,
        ) -> Result<(), AdmissionRefusal> {
            self.asked.send(*agent).unwrap();
            if *agent == self.unread {
                return Err(AdmissionRefusal::Store(UNREADABLE.into()));
            }
            Ok(())
        }
    }

    #[test]
    fn only_an_agent_whose_limits_could_not_be_read_is_offered_its_mail_again() {
        let hub = Hub::default();
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let [unread, other] = [WAKEABLE_ALIAS, UNLINKED_ALIAS].map(|alias| {
            let agent = asleep(&hub, alias, NODE);
            sender.send(&handle_address(alias), delivery(&sender.route));
            assert_eq!(reason(&sender.sent()).0, STATUS_QUEUED);
            agent
        });
        let (asked, homes) = flume::unbounded();
        let (answers, scripted) = flume::unbounded();
        hub.router.set_wake_host(
            Arc::new(Scripted(scripted)),
            Some(Arc::new(UnreadHome { unread, asked })),
        );
        for _ in 0..2 {
            let reason = NO_ANSWER.into();
            answers.send(WakeRequest::Refused { reason }).unwrap();
        }

        smol::block_on(hub.router.offer_waiting().unwrap().unwrap());
        assert_eq!(
            homes.drain().collect::<HashSet<_>>(),
            [unread, other].into()
        );

        smol::block_on(hub.router.offer_again().unwrap().unwrap());
        assert_eq!(homes.drain().collect::<Vec<_>>(), [unread]);
    }

    #[test]
    fn an_offer_a_running_drain_kept_from_its_agent_is_made_again() {
        let asleep = Asleep::new(None, 1);
        Hold::Pause.begin(&asleep.state, asleep.space);
        install(&asleep.hub, asleep.budgets());
        let (holder, drain) = asleep.open();
        let router = &asleep.hub.router;
        assert!(router.offer_waiting().unwrap().is_none());
        smol::block_on(drain);
        assert!(holder.frames.is_empty());

        Hold::Pause.end(&asleep.state, asleep.space);
        smol::spawn(router.offer_again().unwrap().unwrap()).detach();

        let (_, received, _) = holder.durable_delivery();
        assert_eq!(received.message_id, asleep.waiting()[0].mail.message_id);
        assert!(router.offer_again().unwrap().is_none(), "it is made once");
    }

    /// A wake host that gives these answers in turn.
    struct Scripted(flume::Receiver<WakeRequest>);

    impl super::WakeHost for Scripted {
        fn wake<'a>(
            &'a self,
            _: &'a AgentId,
            _: &'a Revision,
            _: Option<&'a ConversationBinding>,
            _: &'a super::WakeSender,
        ) -> super::MailFuture<'a, WakeRequest> {
            Box::pin(async { self.0.recv_async().await.unwrap() })
        }
    }

    #[test_case(Some(WakeRequest::Deferred { reason: NO_ANSWER.into() }), true; "put_off")]
    #[test_case(Some(WakeRequest::Unanswered { reason: NO_ANSWER.into() }), false; "unanswered")]
    #[test_case(None, false; "timed_out")]
    #[test_case(Some(WakeRequest::Started), false; "started")]
    fn only_a_wake_that_started_nothing_leaves_the_hourly_limit_alone(
        first: Option<WakeRequest>,
        woken_again: bool,
    ) {
        let hub = Hub::new(Timeout::Immediate, super::MAX_SENDS_PER_MINUTE);
        let asleep = Asleep::on(hub, None, 1);
        let (answers, scripted) = flume::unbounded();
        asleep.hub.router.set_wake_host(
            Arc::new(Scripted(scripted)),
            Some(Arc::new(Budgets::default())),
        );
        if let Some(first) = first {
            answers.send(first).unwrap();
        }

        assert!(asleep.wake());
        answers.send(WakeRequest::Started).unwrap();
        asleep.hub.advance(DRAIN_RETRY_DELAY.as_millis() as u64);

        assert_eq!(asleep.wake(), woken_again);
        assert_eq!(answers.is_empty(), woken_again);
    }

    #[test]
    fn the_directory_says_which_agents_their_space_keeps_asleep() {
        let asleep = Asleep::new(None, 0);
        let lister = Node::link(&asleep.hub, OTHER_NODE, None);
        asleep.hub.router.set_wake_host(
            Arc::new(Linked(vec![NODE])),
            Some(Arc::new(asleep.budgets())),
        );
        let shown = || {
            let agent = listed(&lister).1.remove(0);
            (agent.wakeable, agent.reason)
        };
        assert_eq!(shown(), (true, None));

        Hold::Pause.begin(&asleep.state, asleep.space);
        assert_eq!(shown(), (false, Some(RELEASE_PAUSED.to_owned())));
    }

    /// Publishes `delivery` on `TOPIC` from `node` and answers the hub's receipt.
    fn publish_topic(node: &Node, delivery: &Delivery) -> PublishReceipt {
        let delivery = Delivery {
            audience: PeerAudience::Topic {
                topic: TOPIC.into(),
            },
            ..delivery.clone()
        };
        node.receive(MailFrame::Publish {
            id: CALL,
            delivery: Box::new(delivery),
            key: None,
        });
        match node.next() {
            MailFrame::Published {
                id: CALL,
                result: Ok(receipt),
                ..
            } => *receipt,
            frame => panic!("expected a publication receipt, got {frame:?}"),
        }
    }

    #[test]
    fn an_offline_subscribed_agent_gets_a_publication_once_its_budget_allows_a_wake() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let route = holder.route.clone();
        let budget = AgentBudget {
            daily_usd: Some(DAILY_USD),
            ..AgentBudget::default()
        };
        let agent = budgeted(&hub, route.session, Some(budget), 1, 1);
        lock(&hub.router.0.state)
            .store
            .revisions
            .get_mut(&agent)
            .unwrap()
            .definition
            .subscriptions
            .topics = vec![TOPIC.into()];
        drop(holder);
        let publisher = Node::link(&hub, OTHER_NODE, None);
        let published = delivery(&publisher.route);

        let receipt = publish_topic(&publisher, &published);
        let retried = publish_topic(&publisher, &published);

        let queued = (
            receipt.recipients[0].handle.as_deref(),
            receipt.recipients[0].status.as_str(),
            receipt.recipients[0].reason.as_deref(),
        );
        assert_eq!(queued, (Some(ALIAS), STATUS_QUEUED, Some(QUEUED_AT_HUB)));
        assert_eq!(retried.recipients.len(), receipt.recipients.len());
        assert_eq!(retried.recipients[0].handle, receipt.recipients[0].handle);
        assert_eq!(hub.queued(), 1, "{ONE_RECORD}");
        let recorded = smol::block_on(
            hub.router
                .0
                .history
                .as_ref()
                .unwrap()
                .history
                .query(|log| log.history(&HistoryChannel::All, None, HISTORY_PAGE)),
        )
        .unwrap();
        assert_eq!(recorded.len(), 1, "{ONE_RECORD}");
        assert_eq!(
            recorded[0].message.sender.node.as_deref(),
            Some(OTHER_NODE),
            "{ATTESTED_ORIGIN}"
        );

        report(&hub, Some(agent), None, spent(usd_micros(DAILY_USD)));
        let (entered, release) = install_budgets(&hub);
        let pin = pin(&hub);
        assert!(!smol::block_on(hub.router.0.request_wake(&pin)));
        assert!(entered.is_empty());
        hub.advance(DAY_MS - now(&hub) % DAY_MS);
        release.send(()).unwrap();
        assert!(smol::block_on(hub.router.0.request_wake(&pin)));
        assert_eq!(entered.try_recv(), Ok(agent));

        let woken = Node::link_as(&hub, NODE, route.clone(), None);
        let mut listed = peer(&route, Some(ALIAS));
        listed.agent = Some(agent);
        run(woken
            .connection
            .receive(MailFrame::Roster {
                spaces: Default::default(),
                peers: vec![listed],
            })
            .unwrap());
        let (_, taken, _) = woken.durable_delivery();
        assert_eq!(
            (taken.message_id, taken.audience.topic()),
            (published.message_id, Some(TOPIC))
        );
    }

    #[test_case(true; "reported_by_its_agent")]
    #[test_case(false; "found_at_wake")]
    fn a_spent_chain_stops_and_dead_letters_its_queue(reported: bool) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let budget = AgentBudget {
            chain_usd: Some(CHAIN_USD),
            ..AgentBudget::default()
        };
        let agent = budgeted(&hub, holder.route.session, Some(budget), 1, 1);
        drop(holder);
        let chain = root(&queue_for_alias(&hub)).chain_id;
        let (entered, _release) = install_budgets(&hub);

        if reported {
            let reporter = Node::link(&hub, NODE, None);
            reporter.receive(MailFrame::Spent {
                id: CALL,
                spend: TurnSpend {
                    agent: Some(agent),
                    turn_key: TURN_KEY.into(),
                    chain: Some(chain.clone()),
                    micros: usd_micros(CHAIN_USD),
                    turns: 1,
                },
            });
            assert!(matches!(
                reporter.next(),
                MailFrame::Charged { refusal: None, .. }
            ));
        } else {
            report(&hub, None, Some(&chain), spent(usd_micros(CHAIN_USD)));
            assert!(!smol::block_on(hub.router.0.request_wake(&pin(&hub))));
        }

        let mut state = lock(&hub.router.0.state);
        let outcome = state.store.outcomes.values().next().cloned().unwrap();
        assert!(entered.is_empty());
        assert_eq!(
            state.store.stopped(&chain).unwrap().as_deref(),
            Some(CHAIN_SPENT)
        );
        assert!(state.store.queue.is_empty());
        assert_eq!(
            (outcome.kind, outcome.reason.as_deref()),
            (OutcomeKind::DeadLettered, Some(CHAIN_SPENT))
        );
    }

    #[test_case(false; "within_its_budget")]
    #[test_case(true; "past_its_budget")]
    fn a_live_holder_takes_queued_mail_only_within_its_chain_budget(spent_already: bool) {
        let hub = Hub::default();
        let mut holder = Node::link(&hub, NODE, Some(ALIAS));
        let budget = AgentBudget {
            chain_turns: Some(1),
            ..AgentBudget::default()
        };
        let agent = budgeted(&hub, holder.route.session, Some(budget), 1, 1);
        holder.roster(None);
        let chain = root(&queue_for_alias(&hub)).chain_id;
        install_budgets(&hub);
        if spent_already {
            report(&hub, None, Some(&chain), spent(0));
        }
        let mut listed = peer(&holder.route, Some(ALIAS));
        listed.agent = Some(agent);

        let drain = holder
            .connection
            .receive(MailFrame::Roster {
                spaces: Default::default(),
                peers: vec![listed],
            })
            .unwrap()
            .unwrap();

        if spent_already {
            smol::block_on(drain);
            assert!(holder.frames.is_empty());
        } else {
            run(Some(drain));
            let (id, received, _) = holder.durable_delivery();
            holder.answer(id, &received);
        }
        let stopped = lock(&hub.router.0.state).store.stopped(&chain).unwrap();
        assert_eq!(
            stopped.as_deref(),
            spent_already.then_some(CHAIN_TURNS_SPENT)
        );
    }

    #[test_case(true, NODE_RATE_LIMITED; "per_node")]
    #[test_case(false, RECIPIENT_RATE_LIMITED; "per_recipient")]
    fn a_send_past_a_hub_rate_is_limited_and_never_delivered(per_node: bool, limited: &str) {
        let hub = Hub::with_options(
            MemoryMailStore::default(),
            Timeout::Never,
            None,
            |options| {
                if per_node {
                    options.max_node_sends_per_minute = RATE;
                } else {
                    options.max_recipient_sends_per_minute = RATE;
                }
            },
        );
        let recipient = Node::link(&hub, THIRD_NODE, None);
        let mut first = Node::link(&hub, NODE, None);
        let mut second = Node::link(&hub, if per_node { NODE } else { OTHER_NODE }, None);
        let target = recipient.route.target();
        for sender in [&mut first, &mut second] {
            sender.send(&target, delivery(&sender.route));
            let (id, received) = recipient.delivered();
            recipient.answer(id, &received);
            assert_eq!(reason(&sender.sent()).0, STATUS_QUEUED);
        }

        first.send(&target, delivery(&first.route));

        assert_eq!(reason(&first.sent()), (STATUS_RATE_LIMITED, Some(limited)));
        assert!(recipient.frames.is_empty());
    }

    #[test_case(false; "on_one_link")]
    #[test_case(true; "after_a_reconnect")]
    fn a_spend_reported_again_is_charged_once(reconnect: bool) {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let agent = persistent(&hub, holder.route.session);
        let mut reporter = Node::link(&hub, NODE, None);
        reporter.receive(spend_frame(Some(agent)));
        let first = reporter.next();
        if reconnect {
            drop(reporter);
            reporter = Node::link(&hub, NODE, None);
        }

        reporter.receive(spend_frame(Some(agent)));

        let charged = MailFrame::Charged {
            id: CALL,
            refusal: None,
        };
        let today = day_of(now(&hub));
        let spend = lock(&hub.router.0.state)
            .store
            .agent_spend(&agent, today)
            .unwrap();
        assert_eq!(
            (encode(&first).unwrap(), encode(&reporter.next()).unwrap()),
            (encode(&charged).unwrap(), encode(&charged).unwrap())
        );
        assert_eq!(spend, spent(SPENT_MICROS));
    }

    #[test]
    fn a_node_charges_no_agent_pinned_elsewhere() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let agent = persistent(&hub, holder.route.session);
        let reporter = Node::link(&hub, OTHER_NODE, None);

        reporter.receive(spend_frame(Some(agent)));

        let MailFrame::Charged { refusal, .. } = reporter.next() else {
            panic!("expected a charge");
        };
        assert_eq!(refusal.as_deref(), Some(super::SPENT_ELSEWHERE));
    }

    /// A store that cannot write answers with the one reason the node
    /// reports again, so the turn's spend is never dropped.
    #[test]
    fn a_spend_the_store_cannot_record_is_reported_again() {
        let hub = Hub::with_store(
            FullDisk::default(),
            Timeout::Never,
            super::MAX_SENDS_PER_MINUTE,
            None,
        );
        let reporter = Node::link(&hub, NODE, None);

        reporter.receive(spend_frame(None));

        let MailFrame::Charged { refusal, .. } = reporter.next() else {
            panic!("expected a charge");
        };
        assert_eq!(refusal.as_deref(), Some(CHARGE_UNRECORDED));
    }

    #[test]
    fn a_paused_hub_queues_without_waking() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        persistent(&hub, holder.route.session);
        drop(holder);
        let (entered, _release) = install_budgets(&hub);
        assert!(hub.router.set_paused(true).unwrap().is_none());
        let mut sender = Node::link(&hub, OTHER_NODE, None);

        sender.send(&handle_address(ALIAS), delivery(&sender.route));

        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(MAIL_PAUSED)));
        assert!(!smol::block_on(hub.router.0.request_wake(&pin(&hub))));
        assert!(entered.is_empty());
        assert_eq!(hub.queued(), 1);
    }

    #[test]
    fn resuming_a_paused_hub_delivers_what_it_queued() {
        let hub = Hub::default();
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        hub.router.set_paused(true).unwrap();
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let sent = delivery(&sender.route);
        sender.send(&handle_address(ALIAS), sent.clone());
        assert_eq!(reason(&sender.sent()), (STATUS_QUEUED, Some(MAIL_PAUSED)));
        assert!(holder.frames.is_empty());

        run(hub.router.set_paused(false).unwrap());

        let (_, received, _) = holder.durable_delivery();
        assert!(!hub.router.paused());
        assert_eq!(received.message_id, sent.message_id);
    }

    #[test_case(false, STATUS_QUEUED, QUEUED_AT_HUB; "within_its_budget")]
    #[test_case(true, STATUS_REFUSED, TOKEN_SPENT; "past_its_budget")]
    fn an_ingress_token_past_its_daily_budget_starts_no_chain(
        spent_already: bool,
        status: &str,
        why: &str,
    ) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        install_budgets(&hub);
        let token = MailTokenId::generate();
        let now = now(&hub);
        {
            let mut state = lock(&hub.router.0.state);
            state
                .store
                .limit_token(&token.to_string(), usd_micros(TOKEN_USD));
            state
                .store
                .root_token(EARLIER_CHAIN, &token.to_string(), now)
                .unwrap();
        }
        if spent_already {
            report(
                &hub,
                None,
                Some(EARLIER_CHAIN),
                spent(usd_micros(TOKEN_USD)),
            );
        }
        let sender = ExternalSender {
            viewer: Some(super::GENERAL),
            label: LABEL.into(),
            token: Some(token),
            node: node(HUB),
            hold: false,
            app: false,
            quiet: false,
        };

        let receipt = smol::block_on(hub.router.admit_external(
            &sender,
            &handle_address(ALIAS),
            None,
            TEXT,
            None,
        ))
        .unwrap()
        .answer;

        let recipient = &receipt.recipients[0];
        assert_eq!(
            (recipient.status.as_str(), recipient.reason.as_deref()),
            (status, Some(why))
        );
    }

    #[derive(Clone, Copy)]
    enum Request {
        Send,
        Publish,
        Broadcast,
    }

    #[derive(Clone, Copy)]
    enum Origin {
        Session,
        Script(&'static str),
    }

    impl<S: MailStore> Node<S> {
        /// The answer to the next send, and the route the first attempt
        /// sent from when the hub replayed it.
        fn answered(&self) -> (SendReceipt, Option<String>) {
            match self.next() {
                MailFrame::Sent {
                    receipt, replay, ..
                } => (receipt, replay),
                frame => panic!("expected an answer, got {frame:?}"),
            }
        }

        /// Publishes `delivery` to `audience` under the retry `key`
        /// without waiting for the answer.
        fn publish_keyed(&self, audience: PeerAudience, delivery: Delivery, key: &str) {
            self.receive(MailFrame::Publish {
                id: CALL,
                delivery: Box::new(Delivery {
                    audience,
                    ..delivery
                }),
                key: Some(key.into()),
            });
        }

        /// The answer to the next publication, and the route the first
        /// attempt sent from when the hub replayed it.
        fn published(&self) -> (Publication, Option<String>) {
            match self.next() {
                MailFrame::Published { result, replay, .. } => (result, replay),
                frame => panic!("expected a publication answer, got {frame:?}"),
            }
        }

        /// Lists its session as taking `TOPIC` and broadcasts.
        fn subscribe(&self) {
            let mut listed = peer(&self.route, None);
            listed.topics = vec![TOPIC.into()];
            listed.broadcasts = true;
            self.receive(MailFrame::Roster {
                spaces: Default::default(),
                peers: vec![listed],
            });
        }
    }

    fn topic() -> PeerAudience {
        PeerAudience::Topic {
            topic: TOPIC.into(),
        }
    }

    /// The route of the session at `route` once it restarted.
    fn restarted(route: &Route) -> Route {
        Route {
            generation: token().unwrap(),
            ..route.clone()
        }
    }

    /// What the hub answered `request` of `text` under `RETRY_KEY` from
    /// `node`: the message id it names, else why it refused, and whether it
    /// replayed an earlier answer. Nobody takes the request live.
    fn keyed(
        node: &mut Node,
        request: Request,
        text: &str,
    ) -> (Result<String, String>, Option<String>) {
        let sent = Delivery {
            text: text.into(),
            ..delivery(&node.route)
        };
        let audience = match request {
            Request::Send => {
                node.send_keyed(&handle_address(ALIAS), sent, Some(RETRY_KEY));
                let (receipt, replay) = node.answered();
                let answer = match receipt.status.as_str() {
                    STATUS_REFUSED | STATUS_UNAVAILABLE => Err(receipt.reason.unwrap_or_default()),
                    _ => Ok(receipt.message_id),
                };
                return (answer, replay);
            }
            Request::Publish => topic(),
            Request::Broadcast => PeerAudience::Broadcast,
        };
        node.publish_keyed(audience, sent, RETRY_KEY);
        let (result, replay) = node.published();
        (
            result
                .map(|receipt| receipt.message_id)
                .map_err(|refusal| refusal.reason),
            replay,
        )
    }

    /// The message id `origin` sends under `RETRY_KEY` to `ALIAS` with,
    /// and whether the hub replayed an earlier answer.
    fn send_as(hub: &Hub, origin: Origin) -> (String, bool) {
        let mut sender = Node::link(hub, OTHER_NODE, None);
        match origin {
            Origin::Session => {
                sender.send_keyed(
                    &handle_address(ALIAS),
                    delivery(&sender.route),
                    Some(RETRY_KEY),
                );
                let (receipt, replay) = sender.answered();
                (receipt.message_id, replay.is_some())
            }
            Origin::Script(label) => match sender.command(MailCommand::Send {
                from: label.into(),
                to: handle_address(ALIAS),
                text: TEXT.into(),
                key: Some(RETRY_KEY.into()),
                quiet: false,
            }) {
                CommandAnswer::Receipt { receipt, replay } => (receipt.message_id, replay),
                answer => panic!("expected a receipt, got {answer:?}"),
            },
        }
    }

    #[test]
    fn a_keyed_send_replayed_after_the_sender_restarts_returns_the_first_receipt() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let first = delivery(&sender.route);
        sender.send_keyed(&handle_address(ALIAS), first.clone(), Some(RETRY_KEY));
        let (receipt, replay) = sender.answered();
        assert_eq!(replay, None);
        let route = restarted(&sender.route);
        drop(sender);
        let mut sender = Node::link_as(&hub, OTHER_NODE, route, None);

        sender.send_keyed(
            &handle_address(ALIAS),
            delivery(&sender.route),
            Some(RETRY_KEY),
        );

        let (replayed, replay) = sender.answered();
        assert_eq!(replay, Some(first.sender.route.target()));
        assert_eq!(replayed, receipt);
        assert_eq!(replayed.message_id, first.message_id);
        assert_eq!(hub.queued(), 1, "{ONE_RECORD}");
    }

    #[test]
    fn a_keyed_publication_replay_sends_nothing_again() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let subscriber = Node::link(&hub, NODE, None);
        subscriber.subscribe();
        let publisher = Node::link(&hub, OTHER_NODE, None);
        publisher.publish_keyed(topic(), delivery(&publisher.route), RETRY_KEY);
        let (id, received) = subscriber.delivered();
        subscriber.answer(id, &received);
        let (first, replay) = publisher.published();
        let first = first.unwrap();
        assert_eq!(replay, None);

        publisher.publish_keyed(topic(), delivery(&publisher.route), RETRY_KEY);

        let (again, replay) = publisher.published();
        assert_eq!(replay, Some(publisher.route.target()));
        assert_eq!(again.unwrap(), first);
        assert!(subscriber.frames.is_empty());
    }

    #[test_case(Request::Send; "send")]
    #[test_case(Request::Publish; "publish")]
    #[test_case(Request::Broadcast; "broadcast")]
    fn a_key_reused_for_other_text_is_a_conflict(request: Request) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let (first, _) = keyed(&mut sender, request, TEXT);
        assert!(first.is_ok(), "{first:?}");

        let again = keyed(&mut sender, request, OTHER_TEXT);

        assert_eq!(again, (Err(REQUEST_CONFLICT.into()), None));
    }

    #[test]
    fn a_concurrent_request_under_one_key_answers_in_flight() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        sender.send_keyed(
            &handle_address(ALIAS),
            delivery(&sender.route),
            Some(RETRY_KEY),
        );
        holder.delivered();

        let second = sender.send_keyed(
            &handle_address(ALIAS),
            delivery(&sender.route),
            Some(RETRY_KEY),
        );

        let MailFrame::Sent {
            id,
            receipt,
            replay,
        } = sender.next()
        else {
            panic!("expected an answer");
        };
        assert_eq!(
            (id, reason(&receipt), replay),
            (second, (STATUS_UNAVAILABLE, Some(REQUEST_IN_FLIGHT)), None)
        );
        assert!(holder.frames.is_empty());
    }

    /// The first attempt routed the mail and the history learned its
    /// outcome, but the attempt never settled the key: its hub died, or it
    /// hung past its time. A repeat answers what the history knows and
    /// sends nothing, since the mail may have gone out already.
    #[test_case(true; "after_the_hub_restarts")]
    #[test_case(false; "once_the_attempt_goes_stale")]
    fn an_abandoned_reservation_answers_from_the_history(restart: bool) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded_run(directory.path(), DEAD_RUN);
        let holder = Node::link(&hub, NODE, Some(ALIAS));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let first = delivery(&sender.route);
        sender.send_keyed(&handle_address(ALIAS), first.clone(), Some(RETRY_KEY));
        holder.delivered();
        let (sender_route, message_id) = (first.sender.route.target(), first.message_id.clone());
        smol::block_on(
            hub.router
                .0
                .history
                .as_ref()
                .unwrap()
                .history
                .query(move |log| {
                    log.record_receipt(
                        &sender_route,
                        &message_id,
                        &handle_address(ALIAS),
                        STATUS_QUEUED,
                        Some(SCREENING),
                        wall_ms(),
                    )
                }),
        )
        .unwrap();
        let (_dead, _hub, holder) = if restart {
            let route = restarted(&sender.route);
            let restarted = Hub::recorded_run(directory.path(), OTHER_RUN);
            let holder_again = Node::link(&restarted, NODE, Some(ALIAS));
            sender = Node::link_as(&restarted, OTHER_NODE, route, None);
            (Some((hub, holder)), restarted, holder_again)
        } else {
            hub.advance(STALE_ATTEMPT_MS + 1);
            (None, hub, holder)
        };

        sender.send_keyed(
            &handle_address(ALIAS),
            delivery(&sender.route),
            Some(RETRY_KEY),
        );

        let (receipt, replay) = sender.answered();
        assert_eq!(replay, Some(first.sender.route.target()));
        assert_eq!(
            (reason(&receipt), receipt.message_id.as_str()),
            ((STATUS_QUEUED, Some(SCREENING)), first.message_id.as_str())
        );
        assert!(holder.frames.is_empty());
    }

    #[test_case(Origin::Session, Origin::Session; "two_sessions")]
    #[test_case(Origin::Session, Origin::Script(LABEL); "session_and_script")]
    #[test_case(Origin::Script(LABEL), Origin::Script(OTHER_LABEL); "two_script_labels")]
    fn one_key_from_two_principals_sends_twice(first: Origin, second: Origin) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        drop(Node::link(&hub, NODE, Some(ALIAS)));

        let (first, first_replayed) = send_as(&hub, first);
        let (second, second_replayed) = send_as(&hub, second);

        assert_ne!(first, second);
        assert_eq!((first_replayed, second_replayed), (false, false));
        assert_eq!(hub.queued(), 2);
    }

    /// One subscriber took the publication; the other's outcome is
    /// unknown. A repeat within the delivery window sends again only to
    /// the second, under the first message's identity; past it, to nobody.
    #[test_case(true; "within_the_window")]
    #[test_case(false; "past_the_window")]
    fn lost_reply_retries_only_original_unknown_recipients(within_window: bool) {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let taken = Node::link(&hub, NODE, None);
        let unknown = Node::link(&hub, THIRD_NODE, None);
        taken.subscribe();
        unknown.subscribe();
        let publisher = Node::link(&hub, OTHER_NODE, None);
        let first = delivery(&publisher.route);
        publisher.publish_keyed(topic(), first.clone(), RETRY_KEY);
        let (id, received) = taken.delivered();
        taken.answer(id, &received);
        let (id, received) = unknown.delivered();
        unknown.answer_with(id, &received, STATUS_UNKNOWN, None);
        publisher.published().0.unwrap();
        if !within_window {
            hub.advance(RETRY_WINDOW.as_millis() as u64);
        }

        publisher.publish_keyed(topic(), delivery(&publisher.route), RETRY_KEY);

        if within_window {
            let (id, again) = unknown.delivered();
            assert_eq!(again.message_id, first.message_id);
            unknown.answer(id, &again);
        }
        let (receipt, replay) = publisher.published();
        let receipt = receipt.unwrap();
        let expected = if within_window {
            STATUS_QUEUED
        } else {
            STATUS_UNKNOWN
        };
        let unknown_target = unknown.route.target();
        let outcome = receipt
            .recipients
            .iter()
            .find(|recipient| recipient.target == unknown_target)
            .map(|recipient| recipient.status.as_str());
        assert_eq!(replay, Some(first.sender.route.target()));
        assert_eq!(receipt.message_id, first.message_id);
        assert_eq!(outcome, Some(expected));
        assert!(taken.frames.is_empty());
        assert!(unknown.frames.is_empty());
    }

    /// The receiving host took the mail, but its answer never reached the
    /// hub. A repeat sends the delivery the hub froze, which the host knows
    /// for the one it took, rather than one rebuilt from the repeat.
    #[cfg(unix)]
    #[test]
    fn a_lost_answer_is_sent_again_as_the_delivery_the_receiver_took() {
        let receiving = directory();
        let host = PeerHost::unlinked_in(receiving.path().to_owned(), Arc::default()).unwrap();
        let session = host
            .register(descriptor(receiving.path(), InboundPolicy::Accept))
            .unwrap();
        session
            .set_subscriptions(vec![TOPIC.into()], false)
            .unwrap();
        let history = tempdir().unwrap();
        let hub = Hub::recorded(history.path());
        let subscriber = Node::link_as(&hub, NODE, session.0.route.clone(), None);
        subscriber.subscribe();
        let publisher = Node::link(&hub, OTHER_NODE, None);
        publisher.publish_keyed(topic(), delivery(&publisher.route), RETRY_KEY);
        let (id, received, queued_until_ms) = subscriber.delivered_until();
        let taken = host.receive_mail(received.clone(), queued_until_ms, None);
        subscriber.answer_with(id, &received, STATUS_UNKNOWN, None);
        assert_eq!(first_status(publisher.published().0), STATUS_UNKNOWN);

        publisher.publish_keyed(topic(), delivery(&publisher.route), RETRY_KEY);

        let (id, resent, queued_until_ms) = subscriber.delivered_until();
        let again = host.receive_mail(resent.clone(), queued_until_ms, None);
        subscriber.receive(MailFrame::Receipt {
            id,
            receipt: again.clone(),
        });
        let (publication, replay) = publisher.published();
        assert_eq!(
            serde_json::to_value(&resent).unwrap(),
            serde_json::to_value(&received).unwrap()
        );
        assert_eq!(taken.status, STATUS_QUEUED);
        assert_eq!(again, taken);
        assert_eq!(first_status(publication), STATUS_QUEUED);
        assert_eq!(replay, Some(publisher.route.target()));
        assert_eq!(session.claim().unwrap().messages().len(), 1);
    }

    fn first_status(publication: Publication) -> String {
        publication.unwrap().recipients[0].status.clone()
    }

    /// Two repeats overlap while the first answer is unknown: only one sends
    /// again, the other answers what is known so far, and the outcome the
    /// resend learns is what every later repeat answers.
    #[test]
    fn overlapping_repeats_send_a_lost_answer_again_once() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let subscriber = Node::link(&hub, NODE, None);
        subscriber.subscribe();
        let publisher = Node::link(&hub, OTHER_NODE, None);
        let repeat = || publisher.publish_keyed(topic(), delivery(&publisher.route), RETRY_KEY);
        repeat();
        let (id, received) = subscriber.delivered();
        subscriber.answer_with(id, &received, STATUS_UNKNOWN, None);
        assert_eq!(first_status(publisher.published().0), STATUS_UNKNOWN);

        repeat();
        let (id, resent) = subscriber.delivered();
        repeat();
        let (overlapped, overlapped_replay) = publisher.published();
        subscriber.answer(id, &resent);
        let resent_answer = first_status(publisher.published().0);
        repeat();
        let later = first_status(publisher.published().0);

        assert!(overlapped_replay.is_some());
        assert_eq!(first_status(overlapped), STATUS_UNKNOWN);
        assert_eq!(resent_answer, STATUS_QUEUED);
        assert_eq!(later, STATUS_QUEUED);
        assert!(subscriber.frames.is_empty());
    }

    #[test]
    fn a_resend_learns_only_the_outcomes_still_unknown() {
        let settled = |statuses: [&str; 3]| Settled {
            run: None,
            outcomes: statuses.map(|status| (status.to_owned(), None)).to_vec(),
            queued: Vec::new(),
        };

        let merged = settled([STATUS_QUEUED, STATUS_UNKNOWN, STATUS_UNKNOWN]).merged(settled([
            STATUS_UNKNOWN,
            STATUS_REFUSED,
            STATUS_UNKNOWN,
        ]));

        assert_eq!(
            merged.outcomes,
            settled([STATUS_QUEUED, STATUS_REFUSED, STATUS_UNKNOWN]).outcomes
        );
    }

    /// A sender holding its share of retry keys is refused a new one while
    /// every key it holds stays, and another sender still sends.
    #[test]
    fn a_sender_at_its_share_of_retry_keys_is_refused_a_new_one() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        drop(Node::link(&hub, NODE, Some(ALIAS)));
        let mut sender = Node::link(&hub, OTHER_NODE, None);
        let principal = format!("{SESSION_PRINCIPAL}{OTHER_NODE}:{}", sender.route.session);
        let now_ms = hub.clock.load(Ordering::Relaxed);
        smol::block_on(
            hub.router
                .0
                .history
                .as_ref()
                .unwrap()
                .history
                .query(move |log| {
                    Ok(log
                        .requests()
                        .seed(&principal, MAX_PRINCIPAL_REQUESTS, now_ms)?)
                }),
        )
        .unwrap();

        let refused = keyed(&mut sender, Request::Send, TEXT);

        let mut other = Node::link(&hub, THIRD_NODE, None);
        let (sent, _) = keyed(&mut other, Request::Send, TEXT);
        assert_eq!(refused, (Err(SENDER_REQUESTS_FULL.into()), None));
        assert!(sent.is_ok(), "{sent:?}");
        assert_eq!(hub.queued(), 1);
    }

    /// Sending a recorded publication again answers the work it first
    /// queued, not work for a group created since.
    #[test]
    fn a_publication_sent_again_answers_the_work_it_first_queued() {
        let directory = tempdir().unwrap();
        let hub = Hub::recorded(directory.path());
        let publisher = Node::link(&hub, NODE, None);
        let create = |name: &str| {
            publisher.command(MailCommand::CreateGroup {
                name: name.into(),
                patterns: vec![TOPIC.into()],
                policy: GroupPolicy::default(),
            })
        };
        create(GROUP);
        let published = delivery(&publisher.route);
        let first = publish_topic(&publisher, &published);
        create(OTHER_GROUP);

        let again = publish_topic(&publisher, &published);

        assert_eq!(first.queued.len(), 1);
        assert_eq!(again.queued, first.queued);
    }

    /// Who took part in a thread on `TOPIC`: `author` published its root,
    /// which `replier` and `watcher` subscribe to and took.
    struct Thread {
        _directory: TempDir,
        hub: Hub,
        author: Node,
        replier: Node,
        watcher: Node,
        root: Delivery,
    }

    impl Thread {
        fn new() -> Self {
            Self::authored(None, |_, _| {})
        }

        /// A thread whose author answers to `handle` and was `prepared`
        /// before it published the root.
        fn authored(handle: Option<&str>, prepare: fn(&Hub, &Node)) -> Self {
            let directory = tempdir().unwrap();
            let hub = Hub::recorded(directory.path());
            let author = Node::link(&hub, NODE, handle);
            prepare(&hub, &author);
            let replier = Node::link(&hub, OTHER_NODE, None);
            let watcher = Node::link(&hub, THIRD_NODE, None);
            replier.subscribe();
            watcher.subscribe();
            let mut root = Delivery {
                audience: topic(),
                ..delivery(&author.route)
            };
            root.sender.handle = handle.map(str::to_owned);
            publish(&author, root.clone());
            for node in [&replier, &watcher] {
                let (id, received) = node.delivered();
                node.answer(id, &received);
            }
            author.published().0.unwrap();
            Self {
                _directory: directory,
                hub,
                author,
                replier,
                watcher,
                root,
            }
        }

        /// Takes what `nodes` were sent of the last publication, then its
        /// receipt from `publisher`.
        fn taken(&self, publisher: &Node, nodes: &[&Node]) -> (Vec<Delivery>, Publication) {
            let received = nodes
                .iter()
                .map(|node| {
                    let (id, received) = node.delivered();
                    node.answer(id, &received);
                    received
                })
                .collect();
            (received, publisher.published().0)
        }
    }

    fn publish<S: MailStore>(node: &Node<S>, delivery: Delivery) {
        node.receive(MailFrame::Publish {
            id: CALL,
            delivery: Box::new(delivery),
            key: None,
        });
    }

    /// A reply from `node` on `TOPIC` in the thread of `parent`.
    fn reply<S: MailStore>(node: &Node<S>, parent: &Delivery) -> Delivery {
        Delivery {
            audience: topic(),
            reply_to: Some(parent.message_id.clone()),
            reply_sender: Some(parent.sender.route.target()),
            ..delivery(&node.route)
        }
    }

    /// Who sent the message `stamp` names, and as what.
    fn named(stamp: &MessageRef) -> (&str, &str) {
        (&stamp.sender_route, &stamp.message_id)
    }

    fn refusal(publication: Publication) -> String {
        publication.unwrap_err().reason
    }

    #[test]
    fn a_thread_reply_reaches_every_subscriber_of_the_root_topic() {
        let thread = Thread::new();
        thread.author.command(MailCommand::CreateGroup {
            name: GROUP.into(),
            patterns: vec![TOPIC.into()],
            policy: GroupPolicy::default(),
        });

        publish(&thread.replier, reply(&thread.replier, &thread.root));

        let (received, receipt) = thread.taken(&thread.replier, &[&thread.watcher, &thread.author]);
        let stamp = received[0].thread.clone().unwrap();
        let root = (
            thread.root.sender.route.target(),
            thread.root.message_id.clone(),
        );
        let root = (root.0.as_str(), root.1.as_str());
        assert_eq!(
            (named(&stamp.root), named(&stamp.parent), stamp.root_author),
            (root, root, false)
        );
        let receipt = receipt.unwrap();
        assert_eq!(receipt.recipients.len(), 2);
        assert!(receipt.queued.is_empty(), "{NO_GROUP_WORK}");
    }

    #[test]
    fn a_thread_reply_reaches_the_unsubscribed_root_author() {
        let thread = Thread::new();

        publish(&thread.replier, reply(&thread.replier, &thread.root));

        let (received, receipt) = thread.taken(&thread.replier, &[&thread.watcher, &thread.author]);
        let author_target = thread.author.route.target();
        let author = receipt
            .unwrap()
            .recipients
            .into_iter()
            .find(|recipient| recipient.target == author_target)
            .map(|recipient| recipient.status);
        assert_eq!(author.as_deref(), Some(STATUS_QUEUED));
        assert!(received[1].thread.as_ref().unwrap().root_author);
    }

    #[test]
    fn a_thread_reply_reaches_the_queue_of_a_persistent_root_author() {
        let Thread {
            _directory,
            hub,
            author,
            replier,
            watcher,
            root,
        } = Thread::authored(Some(ALIAS), |hub, author| {
            persistent(hub, author.route.session);
        });
        let agent = pin(&hub).agent;
        drop(author);

        publish(&replier, reply(&replier, &root));

        let (id, received) = watcher.delivered();
        watcher.answer(id, &received);
        let queue = format!("{}#{agent}", handle_address(ALIAS));
        let author = replier
            .published()
            .0
            .unwrap()
            .recipients
            .into_iter()
            .find(|recipient| recipient.target == queue)
            .map(|recipient| recipient.status);
        assert_eq!(author.as_deref(), Some(STATUS_QUEUED));
        let state = lock(&hub.router.0.state);
        let queued: Vec<Delivery> = state
            .store
            .queue
            .values()
            .map(|queued| serde_json::from_str(&queued.mail.delivery).unwrap())
            .collect();
        assert_eq!(queued.len(), 1);
        assert!(queued[0].thread.as_ref().unwrap().root_author);
    }

    #[test]
    fn a_root_author_name_passed_to_another_agent_gets_no_thread_copy() {
        let Thread {
            _directory,
            hub,
            author,
            replier,
            watcher,
            root,
        } = Thread::authored(Some(ALIAS), |_, _| {});
        drop(author);
        lock(&hub.router.0.state).store.aliases.remove(ALIAS);
        asleep(&hub, ALIAS, NODE);

        publish(&replier, reply(&replier, &root));

        let (id, received) = watcher.delivered();
        watcher.answer(id, &received);
        let receipt = replier.published().0.unwrap();
        assert_eq!(receipt.recipients.len(), 1);
        assert_eq!(hub.queued(), 0);
    }

    #[test]
    fn a_thread_reply_never_returns_to_its_author() {
        let thread = Thread::new();
        thread.author.subscribe();

        publish(&thread.author, reply(&thread.author, &thread.root));

        let (_, receipt) = thread.taken(&thread.author, &[&thread.replier, &thread.watcher]);
        assert_eq!(receipt.unwrap().recipients.len(), 2);
        assert!(thread.author.frames.is_empty());
    }

    #[test_case(PeerAudience::Direct; "direct")]
    #[test_case(PeerAudience::Broadcast; "broadcast")]
    fn a_reply_to_a_direct_or_broadcast_message_has_no_thread(audience: PeerAudience) {
        let mut thread = Thread::new();
        let parent = Delivery {
            audience: audience.clone(),
            ..delivery(&thread.author.route)
        };
        if audience.is_direct() {
            thread
                .author
                .send(&thread.replier.route.target(), parent.clone());
            let (id, received) = thread.replier.delivered();
            thread.replier.answer(id, &received);
            thread.author.sent();
        } else {
            publish(&thread.author, parent.clone());
            thread
                .taken(&thread.author, &[&thread.replier, &thread.watcher])
                .1
                .unwrap();
        }

        publish(&thread.replier, reply(&thread.replier, &parent));

        assert_eq!(refusal(thread.replier.published().0), NO_THREAD);
    }

    #[test]
    fn a_mismatched_topic_is_refused() {
        let thread = Thread::new();
        let elsewhere = Delivery {
            audience: PeerAudience::Topic {
                topic: OTHER_TOPIC.into(),
            },
            ..reply(&thread.replier, &thread.root)
        };

        publish(&thread.replier, elsewhere);

        assert_eq!(refusal(thread.replier.published().0), THREAD_TOPIC_MISMATCH);
    }

    #[test]
    fn a_thread_past_its_reply_cap_is_refused() {
        let thread = Thread::new();
        let root = thread.root.clone();
        smol::block_on(
            thread
                .hub
                .router
                .0
                .history
                .as_ref()
                .unwrap()
                .history
                .query(move |log| {
                    let sender_route = root.sender.route.target();
                    let seq = log.recorded(&sender_route, &root.message_id)?.unwrap();
                    let root_ref = MessageRef {
                        seq,
                        sender_route,
                        message_id: root.message_id.clone(),
                    };
                    let stamp = ThreadStamp::new(&MessageThread {
                        root: root_ref.clone(),
                        parent: root_ref,
                    });
                    for _ in 0..MAX_THREAD_REPLIES {
                        let reply = Delivery {
                            audience: topic(),
                            thread: Some(stamp.clone()),
                            ..delivery(&root.sender.route)
                        };
                        log.record(&reply.history_entry(wall_ms()), &[])?;
                    }
                    Ok(())
                }),
        )
        .unwrap();

        publish(&thread.replier, reply(&thread.replier, &thread.root));

        assert_eq!(refusal(thread.replier.published().0), THREAD_FULL);
        assert!(thread.watcher.frames.is_empty());
    }

    #[test]
    fn thread_replies_keep_the_chain_hop_limit() {
        let thread = Thread::new();
        let cause = delivery(&thread.author.route);
        lock(&thread.hub.router.0.state)
            .store
            .link(&MailLink {
                recipient: LinkRecipient::Session(thread.replier.route.session.to_string()),
                sender_route: cause.sender.route.target(),
                message_id: cause.message_id.clone(),
                stamp: ChainStamp {
                    hop: DEFAULT_MAX_HOPS,
                    ..root(&cause)
                },
                created_ms: wall_ms(),
            })
            .unwrap();
        let mut answer = reply(&thread.replier, &thread.root);
        answer.cause = Some(key(&cause));

        publish(&thread.replier, answer);

        let receipt = thread.replier.published().0.unwrap();
        let outcomes: Vec<_> = receipt
            .recipients
            .iter()
            .map(|recipient| (recipient.status.as_str(), recipient.reason.as_deref()))
            .collect();
        assert_eq!(outcomes, [(STATUS_REFUSED, Some(HOP_LIMIT)); 2]);
        assert!(thread.watcher.frames.is_empty() && thread.author.frames.is_empty());
    }

    #[test_case(PeerAudience::Direct; "direct")]
    #[test_case(topic(); "publication")]
    fn a_sender_cannot_set_the_thread_stamp(audience: PeerAudience) {
        let mut thread = Thread::new();
        let root = MessageRef {
            seq: 1,
            sender_route: thread.root.sender.route.target(),
            message_id: thread.root.message_id.clone(),
        };
        let forged = Delivery {
            audience: audience.clone(),
            thread: Some(ThreadStamp {
                root_author: true,
                ..ThreadStamp::new(&MessageThread {
                    root: root.clone(),
                    parent: root,
                })
            }),
            ..delivery(&thread.replier.route)
        };

        let received = if audience.is_direct() {
            thread.replier.send(&thread.watcher.route.target(), forged);
            let (id, received) = thread.watcher.delivered();
            thread.watcher.answer(id, &received);
            thread.replier.sent();
            received
        } else {
            publish(&thread.replier, forged);
            let (mut received, _) = thread.taken(&thread.replier, &[&thread.watcher]);
            received.remove(0)
        };

        assert_eq!(received.thread, None);
        assert!(thread.author.frames.is_empty());
    }

    #[test]
    fn a_keyed_thread_reply_replays_its_first_receipt() {
        let thread = Thread::new();
        thread
            .replier
            .publish_keyed(topic(), reply(&thread.replier, &thread.root), RETRY_KEY);
        let (_, first) = thread.taken(&thread.replier, &[&thread.watcher, &thread.author]);

        thread
            .replier
            .publish_keyed(topic(), reply(&thread.replier, &thread.root), RETRY_KEY);

        let (again, replay) = thread.replier.published();
        assert_eq!(replay, Some(thread.replier.route.target()));
        assert_eq!(again.unwrap(), first.unwrap());
        assert!(thread.watcher.frames.is_empty() && thread.author.frames.is_empty());
    }
}
