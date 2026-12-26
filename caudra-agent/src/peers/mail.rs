//! The mail channel between a node and its hub: `u32be length || JSON`
//! frames tagged `{"v":8,"type":...}`, the node's client that sends through
//! it, and the [`MailLink`] a [`PeerHost`] sends through. A client outside
//! every session, such as `caudra message`, sends [`MailCommand`]s on it.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_io::Timer;
use caudra_storage::id::{AgentId, CommissionId, Node, SessionId, SpaceId, deserialize_canonical};
use caudra_storage::mail_journal::EnvelopeDigest;
use caudra_storage::messages::{
    DeliveryRecord, GroupChange, GroupPolicy, StoredMessage, WorkDetail, WorkFilter, WorkGroup,
    WorkItem,
};
use caudra_storage::spaces::GENERAL;
use futures_lite::future;
use futures_lite::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use smol::Task;
use thiserror::Error;
use tracing::warn;

use super::commission::{CommissionAnswer, CommissionOp};
use super::hub::{
    ALIAS_NUMBERED, CONTROL_NOT_GRANTED, ControlApplied, ControlOp, UNKNOWN_INSTANCE,
};
use super::ledger::{
    HistoryAnswer, HistoryNote, HistoryRead, LedgerFailure, Publication, PublishRefusal,
    PublishRefusalKind, WorkAnswer, WorkOp,
};
use super::{
    Delivery, NO_PEER, PeerDecision, PeerHost, PeerInfo, PeerReviewToken, PublishReceipt,
    STALE_REVIEW, STALE_TARGET, STATUS_REFUSED, STATUS_UNAVAILABLE, STATUS_UNKNOWN, SendReceipt,
    WeakPeerHost, lock, token,
};
use crate::native::{FromWire, Project, WireHeldReview, WirePeerDecision, WirePeerDecisionResult};

pub const MAIL_VERSION: u64 = 8;
/// A 32 KiB body with its metadata, JSON escaping included.
pub const MAX_MAIL_FRAME: usize = 128 * 1024;
/// Frames either side queues for the other before it waits.
pub const MAIL_BACKLOG: usize = 64;
/// Longer than the hub's own forward deadline, so its answer arrives first.
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
const DIRECTORY_TIMEOUT: Duration = Duration::from_secs(5);
const CLAIM_TIMEOUT: Duration = Duration::from_secs(5);
/// Reviews whose token a node keeps for the hub; an older one is stale.
const MAX_KEPT_REVIEWS: usize = 64;
const LENGTH_BYTES: usize = 4;
const VERSION_KEY: &str = "v";
pub const HUB_LOST: &str = "The link to the messaging hub closed";
pub const HUB_SILENT: &str = "The messaging hub did not answer in time";
/// A charge the hub could not record, which the node reports again.
pub const CHARGE_UNRECORDED: &str = "The messaging hub could not record the spend";

/// Where the answer to a work or history call goes.
type LedgerReply<T> = flume::Sender<Result<Box<T>, LedgerFailure>>;
/// Which of [`Calls`]' tables holds the calls awaiting an answer of `T`.
type Table<T> = fn(&Calls) -> &Mutex<HashMap<u64, flume::Sender<T>>>;

/// A machine as the hub attests it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SenderNode {
    #[serde(deserialize_with = "deserialize_canonical::<Node, _>")]
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum MailFrame {
    /// The node's first frame: the host token every route of its instance carries.
    Hello {
        host: String,
    },
    /// `control` says whether the hub lets its owner change the
    /// memberships of this instance's sessions, which the instance refuses
    /// otherwise for as long as the channel lasts.
    Welcome {
        #[serde(deserialize_with = "deserialize_canonical::<Node, _>")]
        node: String,
        label: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        control: bool,
    },
    /// The instance's messaging registrations, replacing the last roster.
    Roster {
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        spaces: HashMap<SessionId, SpaceId>,
        peers: Vec<PeerInfo>,
    },
    /// `handle` of `session` is pinned to an agent on the machine `holder`
    /// names, its label when linked, else its node id. Or `holder` says why
    /// the session cannot have it, and after [`ALIAS_NUMBERED`] what it is
    /// called instead.
    Conflict {
        session: SessionId,
        handle: String,
        #[serde(deserialize_with = "deserialize_canonical::<Node, _>")]
        holder: String,
    },
    List {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        viewer: Option<(SessionId, SpaceId)>,
    },
    /// The live sessions, then the persistent agents no session holds now,
    /// whose mail the hub queues.
    Peers {
        id: u64,
        peers: Vec<PeerInfo>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        asleep: Vec<RegisteredAgent>,
    },
    /// `target` is `@alias`, `@alias#agt_...` or a route. Reclaimed aliases
    /// require the agent-qualified form. A send under a retry `key` the
    /// sender used before answers what the first one got.
    Send {
        id: u64,
        target: String,
        delivery: Box<Delivery>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// `replay` names the route an earlier send under the same retry key
    /// went out from, when the receipt is the one it got.
    Sent {
        id: u64,
        receipt: SendReceipt,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay: Option<String>,
    },
    /// `queued_until_ms` is when the hub's queue drops this mail, set only
    /// for mail it held for an `@alias`. The node takes such mail until then
    /// rather than within the sender's retry window. Only the hub sends this
    /// frame, so no sender can set it.
    Deliver {
        id: u64,
        delivery: Box<Delivery>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queued_until_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settlement: Option<MailSettlement>,
    },
    Receipt {
        id: u64,
        receipt: SendReceipt,
    },
    Settle {
        id: u64,
        token: SettlementToken,
        outcome: SettlementOutcome,
    },
    Settled {
        id: u64,
        refusal: Option<String>,
    },
    /// Asks the hub for `handle` on behalf of `session`, before the session
    /// lists it.
    Claim {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        space: Option<SpaceId>,
        session: SessionId,
        handle: String,
    },
    /// The hub granted the claim `id`, unless `refusal` says why not.
    Claimed {
        id: u64,
        refusal: Option<String>,
    },
    /// A command of a client outside every session.
    Command {
        id: u64,
        command: Box<MailCommand>,
    },
    Answer {
        id: u64,
        answer: Box<CommandAnswer>,
    },
    /// The hub's owner asks for `session`'s review of the hub-queued message
    /// it holds. The node keeps the review's token and answers its id.
    Review {
        id: u64,
        session: SessionId,
        message_id: String,
    },
    Reviewed {
        id: u64,
        review: Result<Box<WireHeldReview>, String>,
    },
    /// Decides the held message of the review the node keeps under `token`,
    /// as the node's inbound policy allows.
    Decide {
        id: u64,
        session: SessionId,
        token: u64,
        decision: WirePeerDecision,
    },
    Decided {
        id: u64,
        result: Result<WirePeerDecisionResult, String>,
    },
    /// What a session's turn cost. The node sends it again until the hub
    /// answers, which charges each turn key once.
    Spent {
        id: u64,
        spend: TurnSpend,
    },
    /// The hub charged the spend `id`, unless `refusal` says why not.
    Charged {
        id: u64,
        refusal: Option<String>,
    },
    /// Runs `op` on the hub's consumer groups for the session `route` names,
    /// after every frame the node sent before it.
    Work {
        id: u64,
        route: String,
        op: Box<WorkOp>,
    },
    Worked {
        id: u64,
        result: Result<Box<WorkAnswer>, LedgerFailure>,
    },
    /// Reads the hub's message history for the session `route` names.
    Recall {
        id: u64,
        route: String,
        read: Box<HistoryRead>,
    },
    Recalled {
        id: u64,
        result: Result<Box<HistoryAnswer>, LedgerFailure>,
    },
    /// What became of a message for the session `route` names. The hub
    /// records it and answers nothing.
    Note {
        route: String,
        note: Box<HistoryNote>,
    },
    /// Records a topic or broadcast message in the hub's history, queues
    /// its group work and its subscribed agents' mail, and sends it to every
    /// live subscriber. Sending it again leaves one record and its first
    /// audience, as does a publication under a retry `key` used before.
    Publish {
        id: u64,
        delivery: Box<Delivery>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// `replay` names the route an earlier publication under the same
    /// retry key went out from, when the result is the one it got.
    Published {
        id: u64,
        result: Publication,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay: Option<String>,
    },
    /// Runs `op` on the hub's commissions for the agent of the session
    /// `route` names, after every frame the node sent before it.
    Commission {
        id: u64,
        route: String,
        op: Box<CommissionOp>,
    },
    Commissioned {
        id: u64,
        result: Result<Box<CommissionAnswer>, LedgerFailure>,
    },
    /// What became of the queued mail `token` names once content screening
    /// finished, after its receipt said it was queued. The hub records it
    /// and answers nothing.
    Admitted {
        token: SettlementToken,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The hub voided the lease the session `route` names held on
    /// `commission`, so the turn working on it stops.
    Revoke {
        route: String,
        commission: CommissionId,
        reason: String,
    },
    /// The hub's owner changes one membership of the registration `route`
    /// names, while its memberships are still at `revision`.
    Control {
        id: u64,
        route: String,
        revision: String,
        op: ControlOp,
    },
    /// What the node made of the change `id`.
    Controlled {
        id: u64,
        result: Result<ControlApplied, String>,
    },
}

/// What one turn of a session cost at list price, subscription turns
/// included, charged to the agent it runs as and the chain its turn took
/// its cause from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnSpend {
    pub agent: Option<AgentId>,
    /// Names the turn, so a report sent again is charged once.
    pub turn_key: String,
    pub chain: Option<String>,
    pub micros: u64,
    pub turns: u64,
}

/// A persistent agent the hub knows, as its directory and the setup check
/// list it. Mail to an agent no live session holds queues at the hub, which
/// wakes it while `wakeable`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisteredAgent {
    pub alias: String,
    pub agent: AgentId,
    /// The label of the machine it runs on, or its node id while unlinked.
    #[serde(deserialize_with = "deserialize_canonical::<Node, _>")]
    pub node: String,
    pub cwd: String,
    /// A session of it is live now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
    pub wakeable: bool,
    /// Why the hub cannot wake it now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The hub's directory: its live sessions, then the agents asleep.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Directory {
    pub peers: Vec<PeerInfo>,
    pub asleep: Vec<RegisteredAgent>,
}

/// What the hub tells the setup check: itself, whether mail is paused, and
/// the persistent agents of the asking machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubStatus {
    pub hub: SenderNode,
    pub paused: bool,
    pub agents: Vec<RegisteredAgent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum MailActor {
    Owner,
    Session { session: SessionId, space: SpaceId },
}

/// What a client outside every session asks the hub. The hub records and
/// sends a message as the external sender `from` names, attesting the
/// machine itself; the client supplies no provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum MailCommand {
    As {
        actor: MailActor,
        request: Box<MailCommand>,
    },
    /// Sends `text` to the session holding the messaging name `to`. A
    /// retry `key` the same script used before answers the first receipt.
    Send {
        from: String,
        to: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        quiet: bool,
    },
    /// Sends `text` to the live session `session` under the name it holds
    /// now, or, while it is not live, to the name it saved, which the client
    /// reads from its own machine's sessions.
    SendToSession {
        from: String,
        session: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved_name: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        quiet: bool,
    },
    Publish {
        from: String,
        topic: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        quiet: bool,
    },
    /// Sends `text` to every listed session that takes broadcasts.
    Broadcast {
        from: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        quiet: bool,
    },
    /// The newest `limit` messages on `channel`, newest first.
    Log {
        channel: LogChannel,
        limit: u32,
    },
    Groups,
    Group {
        name: String,
    },
    CreateGroup {
        name: String,
        patterns: Vec<String>,
        policy: GroupPolicy,
    },
    ChangeGroup {
        name: String,
        change: GroupChange,
    },
    DeleteGroup {
        name: String,
    },
    /// Work items `filter` selects, newest first, older than the item `before` names.
    Work {
        filter: WorkFilter,
        before: Option<String>,
        limit: u32,
    },
    WorkDetail {
        work: String,
    },
    RetryWork {
        work: String,
    },
    HoldWork {
        work: String,
    },
    CancelWork {
        work: String,
    },
    /// The hub and the persistent agents of the asking machine, for the
    /// setup check.
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "channel", rename_all = "snake_case", deny_unknown_fields)]
pub enum LogChannel {
    All,
    Broadcast,
    /// Every stored topic the pattern matches.
    Topics {
        pattern: String,
    },
    /// Direct messages to or from whoever held the messaging name.
    With {
        handle: String,
    },
}

/// A stored message with what became of it for each recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub message: StoredMessage,
    pub deliveries: Vec<DeliveryRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
pub enum CommandAnswer {
    /// `replay` when the receipt is the one an earlier command under the
    /// same retry key got.
    Receipt {
        receipt: PublishReceipt,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replay: bool,
    },
    /// Newest first; the oldest entries are cut to fit a frame.
    Log {
        entries: Vec<LogEntry>,
    },
    Groups {
        groups: Vec<WorkGroup>,
    },
    Group {
        group: WorkGroup,
    },
    Deleted,
    /// Newest first; the oldest items are cut to fit a frame.
    Work {
        items: Vec<WorkItem>,
    },
    WorkDetail {
        detail: WorkDetail,
    },
    WorkItem {
        item: WorkItem,
    },
    Status {
        status: Box<HubStatus>,
    },
    Refused {
        reason: String,
    },
}

impl CommandAnswer {
    pub fn refused(reason: impl Into<String>) -> Self {
        Self::Refused {
            reason: reason.into(),
        }
    }

    /// Cuts the oldest log entries or work items until the answer to call
    /// `id` fits one frame.
    pub(super) fn fit(&mut self, id: u64) {
        match self {
            Self::Log { entries } => fit_list(entries, |entries| MailFrame::Answer {
                id,
                answer: Box::new(Self::Log { entries }),
            }),
            Self::Work { items } => fit_list(items, |items| MailFrame::Answer {
                id,
                answer: Box::new(Self::Work { items }),
            }),
            Self::Status { status } => {
                let (hub, paused) = (status.hub.clone(), status.paused);
                fit_list(&mut status.agents, |agents| MailFrame::Answer {
                    id,
                    answer: Box::new(Self::Status {
                        status: Box::new(HubStatus {
                            hub: hub.clone(),
                            paused,
                            agents,
                        }),
                    }),
                });
            }
            Self::Receipt { .. }
            | Self::Groups { .. }
            | Self::Group { .. }
            | Self::Deleted
            | Self::WorkDetail { .. }
            | Self::WorkItem { .. }
            | Self::Refused { .. } => {}
        }
    }
}

#[derive(Debug, Error)]
pub enum MailError {
    #[error("Mail frame length {0} is outside 1 byte to 128 KiB")]
    Length(usize),
    #[error("Unsupported mail frame version")]
    Version,
    /// Names where the frame broke, never what it holds, since serde quotes
    /// the values it rejects.
    #[error(
        "Malformed mail frame: {:?} error at line {}, column {}",
        .0.classify(),
        .0.line(),
        .0.column()
    )]
    Malformed(#[from] serde_json::Error),
    #[error("Mail channel failed: {0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Protocol(&'static str),
}

/// The hub's answer to a send or publication. `replay` names the route the
/// first request under the same retry key went out from, when the answer
/// is the one it got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered<T> {
    pub answer: T,
    pub replay: Option<String>,
}

impl<T> Answered<T> {
    pub fn fresh(answer: T) -> Self {
        Self {
            answer,
            replay: None,
        }
    }
}

pub type MailFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementToken {
    pub row: i64,
    pub agent: AgentId,
    pub nonce: String,
}

/// Leaves the nonce out, since it settles the row for whoever holds it.
impl fmt::Debug for SettlementToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SettlementToken")
            .field("row", &self.row)
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
}

/// Immutable queue identity, independent of the current receiving route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailSettlement {
    pub token: SettlementToken,
    pub sender_route: String,
    pub message_id: String,
    pub digest: EnvelopeDigest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SettlementOutcome {
    Settled,
    Rejected { reason: String },
}

/// How a [`PeerHost`] reaches its hub.
pub trait MailLink: Send + Sync {
    /// This instance's machine, as the hub welcomed it.
    fn node(&self) -> &SenderNode;
    /// The hub's directory of messaging sessions and sleeping agents.
    fn directory(
        &self,
        session: SessionId,
        space: SpaceId,
    ) -> MailFuture<'_, Result<Directory, String>>;
    /// Sends `delivery` to `target`, an `@alias` or a route, under the retry
    /// `key` when one is given, and returns the hub's receipt.
    fn send(
        &self,
        target: String,
        delivery: Delivery,
        key: Option<String>,
    ) -> MailFuture<'_, Answered<SendReceipt>>;
    /// Replaces this instance's roster at the hub.
    fn roster(&self, peers: Vec<PeerInfo>) -> MailFuture<'_, ()>;
    /// Asks the hub to grant `handle` to `session` alone, answering why not.
    fn claim(
        &self,
        session: SessionId,
        handle: String,
        space: SpaceId,
    ) -> MailFuture<'_, Result<(), String>>;
    /// Call after the session save commits. Retain the token and retry until
    /// this returns `Ok`, including after reconnecting to the hub.
    fn settle(
        &self,
        token: SettlementToken,
        outcome: SettlementOutcome,
    ) -> MailFuture<'_, Result<(), String>> {
        let _ = (token, outcome);
        Box::pin(async { Err(HUB_LOST.into()) })
    }
    /// Reports what a turn cost: `Ok(None)` once the hub charged it, and
    /// `Ok(Some(reason))` when it refused it for good. Retry an `Err`,
    /// including after reconnecting to the hub.
    fn report_spend(&self, spend: TurnSpend) -> MailFuture<'_, Result<Option<String>, String>> {
        let _ = spend;
        Box::pin(async { Err(HUB_LOST.into()) })
    }
    /// Runs `command` at the hub as a client outside every session would.
    fn command(&self, command: MailCommand) -> MailFuture<'_, CommandAnswer> {
        let _ = command;
        Box::pin(async { CommandAnswer::refused(HUB_LOST) })
    }
    /// Sends `op` for the session `route` names before this returns, so the
    /// hub runs it after whatever this host sent earlier, and answers the
    /// hub's result.
    fn work(&self, route: String, op: WorkOp) -> LedgerFuture<WorkAnswer> {
        let _ = (route, op);
        Box::pin(async { Err(LedgerFailure::unavailable(HUB_LOST)) })
    }
    /// Reads the hub's history for the session `route` names.
    fn recall(&self, route: String, read: HistoryRead) -> LedgerFuture<HistoryAnswer> {
        let _ = (route, read);
        Box::pin(async { Err(LedgerFailure::unavailable(HUB_LOST)) })
    }
    /// Sends `op` on the hub's commissions for the session `route` names
    /// before this returns, and answers the hub's result.
    fn commission(&self, route: String, op: CommissionOp) -> LedgerFuture<CommissionAnswer> {
        let _ = (route, op);
        Box::pin(async { Err(LedgerFailure::unavailable(HUB_LOST)) })
    }
    /// Tells the hub what became of a message for the session `route` names.
    fn note(&self, route: String, note: HistoryNote) {
        let _ = (route, note);
    }
    /// Tells the hub what became of the queued mail `token` names after its
    /// receipt: queued for a turn, or held with `reason`.
    fn admitted(&self, token: SettlementToken, status: String, reason: Option<String>) {
        let _ = (token, status, reason);
    }
    /// Publishes `delivery` through the hub under the retry `key` when one
    /// is given. The hub records it and picks its audience.
    fn publish(
        &self,
        delivery: Delivery,
        key: Option<String>,
    ) -> MailFuture<'_, Answered<Publication>> {
        let _ = (delivery, key);
        Box::pin(async {
            Answered::fresh(Err(PublishRefusal::new(
                PublishRefusalKind::Unavailable,
                HUB_LOST,
            )))
        })
    }
    /// Whether the hub reads this instance's roster itself whenever it needs
    /// it, so the host never pushes one.
    fn reads_roster(&self) -> bool {
        false
    }
}

/// The hub's answer to a history or work operation, which outlives the link
/// it went out on.
pub type LedgerFuture<T> = MailFuture<'static, Result<T, LedgerFailure>>;

impl MailFrame {
    pub(super) fn roster(peers: Vec<PeerInfo>) -> Self {
        Self::Roster {
            spaces: peers
                .iter()
                .filter_map(|peer| Some((peer.session_id, peer.space?)))
                .collect(),
            peers,
        }
    }

    /// The hello of a client outside every session, under a host token of
    /// its own that no route carries.
    pub fn client_hello() -> Result<Self, String> {
        Ok(Self::Hello { host: token()? })
    }
}

pub fn encode(frame: &MailFrame) -> Result<Vec<u8>, MailError> {
    let Value::Object(mut object) = serde_json::to_value(frame)? else {
        return Err(MailError::Protocol("A mail frame encodes as an object"));
    };
    object.insert(VERSION_KEY.into(), MAIL_VERSION.into());
    let body = serde_json::to_vec(&object)?;
    if body.len() > MAX_MAIL_FRAME {
        return Err(MailError::Length(body.len()));
    }
    let length = u32::try_from(body.len()).map_err(|_| MailError::Length(body.len()))?;
    let mut bytes = Vec::with_capacity(LENGTH_BYTES + body.len());
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

pub fn decode(body: &[u8]) -> Result<MailFrame, MailError> {
    let mut object: Map<String, Value> = serde_json::from_slice(body)?;
    if object
        .remove(VERSION_KEY)
        .and_then(|version| version.as_u64())
        != Some(MAIL_VERSION)
    {
        return Err(MailError::Version);
    }
    Ok(serde_json::from_value(Value::Object(object))?)
}

/// The next frame, or `None` when the stream ends between frames. The length
/// is checked before anything is allocated for the body.
pub async fn read_frame(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<Option<MailFrame>, MailError> {
    let mut length = [0; LENGTH_BYTES];
    if reader.read(&mut length[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut length[1..]).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_MAIL_FRAME {
        return Err(MailError::Length(length));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.map_err(|error| {
        if error.kind() == ErrorKind::UnexpectedEof {
            MailError::Protocol("The mail channel closed inside a frame")
        } else {
            error.into()
        }
    })?;
    decode(&body).map(Some)
}

pub async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &MailFrame,
) -> Result<(), MailError> {
    writer.write_all(&encode(frame)?).await?;
    writer.flush().await?;
    Ok(())
}

/// Cuts `peers` until the frame `frame` makes of them fits: subagents go
/// first, then the last sessions.
pub(super) fn fit_peers(peers: &mut Vec<PeerInfo>, frame: impl Fn(Vec<PeerInfo>) -> MailFrame) {
    let fits = |peers: &[PeerInfo]| encode(&frame(peers.to_vec())).is_ok();
    if fits(peers) {
        return;
    }
    for peer in peers.iter_mut() {
        if let Some(status) = &mut peer.status {
            status.without_subagents();
        }
    }
    fit_list(peers, frame);
}

/// Cuts the tail of `items` until the frame `frame` makes of them fits.
pub(super) fn fit_list<T: Clone>(items: &mut Vec<T>, frame: impl Fn(Vec<T>) -> MailFrame) {
    let fits = |items: &[T]| encode(&frame(items.to_vec())).is_ok();
    let lengths: Vec<usize> = (0..=items.len()).collect();
    let fitting = lengths.partition_point(|&length| fits(&items[..length]));
    items.truncate(fitting.saturating_sub(1));
}

async fn within<T>(deadline: Duration, answer: impl Future<Output = Option<T>>) -> Option<T> {
    future::or(answer, async {
        Timer::after(deadline).await;
        None
    })
    .await
}

#[derive(Default)]
struct Calls {
    next: AtomicU64,
    lists: Mutex<HashMap<u64, flume::Sender<Directory>>>,
    sends: Mutex<HashMap<u64, flume::Sender<Answered<SendReceipt>>>>,
    claims: Mutex<HashMap<u64, flume::Sender<Option<String>>>>,
    settlements: Mutex<HashMap<u64, flume::Sender<Option<String>>>>,
    charges: Mutex<HashMap<u64, flume::Sender<Option<String>>>>,
    commands: Mutex<HashMap<u64, flume::Sender<CommandAnswer>>>,
    works: Mutex<HashMap<u64, LedgerReply<WorkAnswer>>>,
    recalls: Mutex<HashMap<u64, LedgerReply<HistoryAnswer>>>,
    commissions: Mutex<HashMap<u64, LedgerReply<CommissionAnswer>>>,
    publications: Mutex<HashMap<u64, flume::Sender<Answered<Publication>>>>,
    /// The tokens of the reviews the hub asked for, newest last.
    reviews: Mutex<VecDeque<(u64, SessionId, PeerReviewToken)>>,
}

impl Calls {
    fn keep(&self, session: SessionId, token: PeerReviewToken) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut reviews = lock(&self.reviews);
        if reviews.len() == MAX_KEPT_REVIEWS {
            reviews.pop_front();
        }
        reviews.push_back((id, session, token));
        id
    }

    fn kept(&self, session: SessionId, id: u64) -> Option<PeerReviewToken> {
        lock(&self.reviews)
            .iter()
            .find(|(kept, held, _)| *kept == id && *held == session)
            .map(|(_, _, token)| token.clone())
    }

    /// What `host` answers the hub's review of `message_id`, held by `session`.
    fn review(
        &self,
        host: Option<PeerHost>,
        session: SessionId,
        message_id: &str,
    ) -> Result<Box<WireHeldReview>, String> {
        let review = host.ok_or(NO_PEER)?.review_hub_held(session, message_id)?;
        Ok(Box::new(WireHeldReview {
            summary: review.summary.project(),
            text: review.text,
            token: self.keep(session, review.token),
        }))
    }

    fn decide(
        &self,
        host: Option<PeerHost>,
        session: SessionId,
        token: u64,
        decision: WirePeerDecision,
    ) -> Result<WirePeerDecisionResult, String> {
        let host = host.ok_or(NO_PEER)?;
        let token = self.kept(session, token).ok_or(STALE_REVIEW)?;
        let decision = PeerDecision::from_wire(decision).map_err(|error| error.to_string())?;
        host.decide_hub_held(session, &token, decision)
            .map(|result| result.project())
    }
    fn open<T>(self: &Arc<Self>, table: Table<T>) -> Opened<T> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, answer) = flume::bounded(1);
        lock(table(self)).insert(id, sender);
        Opened {
            calls: Arc::clone(self),
            table,
            id,
            answer,
        }
    }

    fn answer<T>(table: &Mutex<HashMap<u64, flume::Sender<T>>>, id: u64, value: T) {
        if let Some(answer) = lock(table).remove(&id) {
            let _ = answer.try_send(value);
        }
    }
}

/// A call awaiting the hub's answer, which leaves its table however the call ends, a caller
/// that stopped waiting included.
struct Opened<T> {
    calls: Arc<Calls>,
    table: Table<T>,
    id: u64,
    answer: flume::Receiver<T>,
}

impl<T> Drop for Opened<T> {
    fn drop(&mut self) {
        lock((self.table)(&self.calls)).remove(&self.id);
    }
}

/// The node's end of a mail channel, as a [`MailLink`]: frames to the hub go
/// out on `outbound`, the hub's come in on `inbound`. It attaches itself to
/// its host once built and detaches when the hub hangs up.
pub struct MailClient {
    node: SenderNode,
    outbound: flume::Sender<MailFrame>,
    calls: Arc<Calls>,
    reads_roster: bool,
    _reader: Task<()>,
    _companion: Option<Task<()>>,
}

impl MailClient {
    /// Attaches a channel whose `hello` the hub answered with a welcome from
    /// `node`, which said whether the hub grants its owner `control` of the
    /// sessions' memberships. `companion` lives as long as the client, such
    /// as the task that pumps its frames.
    pub fn attach(
        host: &PeerHost,
        node: SenderNode,
        control: bool,
        outbound: flume::Sender<MailFrame>,
        inbound: flume::Receiver<MailFrame>,
        companion: Option<Task<()>>,
    ) -> Arc<Self> {
        Self::link(host, node, control, (outbound, inbound), companion, false)
    }

    pub(super) fn link(
        host: &PeerHost,
        node: SenderNode,
        control: bool,
        (outbound, inbound): (flume::Sender<MailFrame>, flume::Receiver<MailFrame>),
        companion: Option<Task<()>>,
        reads_roster: bool,
    ) -> Arc<Self> {
        let host_ref = host.downgrade();
        let client = Arc::new_cyclic(|client: &Weak<Self>| {
            let calls = Arc::new(Calls::default());
            Self {
                node,
                outbound: outbound.clone(),
                _reader: smol::spawn(read(
                    host_ref,
                    client.clone(),
                    Arc::clone(&calls),
                    control,
                    (outbound, inbound),
                )),
                calls,
                reads_roster,
                _companion: companion,
            }
        });
        host.attach_mail(client.clone());
        client
    }
}

/// Hands the hub's frames to `calls` and `host` until the hub hangs up.
/// Membership changes run beside the loop, refused unless the hub's welcome
/// granted `control`.
async fn read(
    host: WeakPeerHost,
    client: Weak<MailClient>,
    calls: Arc<Calls>,
    control: bool,
    (outbound, inbound): (flume::Sender<MailFrame>, flume::Receiver<MailFrame>),
) {
    while let Ok(frame) = inbound.recv_async().await {
        match frame {
            MailFrame::Peers { id, peers, asleep } => {
                Calls::answer(&calls.lists, id, Directory { peers, asleep });
            }
            MailFrame::Sent {
                id,
                receipt,
                replay,
            } => Calls::answer(
                &calls.sends,
                id,
                Answered {
                    answer: receipt,
                    replay,
                },
            ),
            MailFrame::Claimed { id, refusal } => Calls::answer(&calls.claims, id, refusal),
            MailFrame::Settled { id, refusal } => Calls::answer(&calls.settlements, id, refusal),
            MailFrame::Charged { id, refusal } => Calls::answer(&calls.charges, id, refusal),
            MailFrame::Answer { id, answer } => Calls::answer(&calls.commands, id, *answer),
            MailFrame::Worked { id, result } => Calls::answer(&calls.works, id, result),
            MailFrame::Recalled { id, result } => Calls::answer(&calls.recalls, id, result),
            MailFrame::Published { id, result, replay } => Calls::answer(
                &calls.publications,
                id,
                Answered {
                    answer: result,
                    replay,
                },
            ),
            MailFrame::Commissioned { id, result } => {
                Calls::answer(&calls.commissions, id, result);
            }
            MailFrame::Revoke {
                route,
                commission,
                reason,
            } => {
                if let Some(host) = host.upgrade() {
                    host.revoke_commission(&route, commission, &reason);
                }
            }
            MailFrame::Deliver {
                id,
                delivery,
                queued_until_ms,
                settlement,
            } => {
                let receipt = match host.upgrade() {
                    Some(host) => host.receive_mail(*delivery, queued_until_ms, settlement),
                    None => {
                        SendReceipt::new(STATUS_REFUSED, &delivery.message_id, Some(STALE_TARGET))
                    }
                };
                if outbound
                    .send_async(MailFrame::Receipt { id, receipt })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            MailFrame::Review {
                id,
                session,
                message_id,
            } => {
                let review = calls.review(host.upgrade(), session, &message_id);
                if outbound
                    .send_async(MailFrame::Reviewed { id, review })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            MailFrame::Decide {
                id,
                session,
                token,
                decision,
            } => {
                let result = calls.decide(host.upgrade(), session, token, decision);
                if outbound
                    .send_async(MailFrame::Decided { id, result })
                    .await
                    .is_err()
                {
                    break;
                }
            }
            MailFrame::Control {
                id,
                route,
                revision,
                op,
            } => {
                let (host, outbound) = (host.upgrade(), outbound.clone());
                smol::spawn(async move {
                    let result = match host {
                        Some(host) if control => host.control(&route, &revision, op).await,
                        Some(_) => Err(CONTROL_NOT_GRANTED.to_owned()),
                        None => Err(UNKNOWN_INSTANCE.to_owned()),
                    };
                    let _ = outbound
                        .send_async(MailFrame::Controlled { id, result })
                        .await;
                })
                .detach();
            }
            MailFrame::Conflict {
                session,
                handle,
                holder,
            } => match host.upgrade().map(|host| {
                let given = holder.strip_prefix(ALIAS_NUMBERED).map(str::trim_start);
                host.yield_handle(session, &handle, given)
            }) {
                Some(Ok(Some(renamed))) => warn!(
                    %session,
                    handle,
                    holder,
                    renamed,
                    "messaging name is pinned to another machine; the session answers to another"
                ),
                Some(Err(error)) => warn!(
                    %session,
                    handle,
                    holder,
                    %error,
                    "messaging name is pinned to another machine and the session kept it"
                ),
                Some(Ok(None)) | None => {
                    warn!(%session, handle, holder, "messaging name is pinned to another machine")
                }
            },
            MailFrame::Hello { .. }
            | MailFrame::Welcome { .. }
            | MailFrame::Roster { .. }
            | MailFrame::List { .. }
            | MailFrame::Send { .. }
            | MailFrame::Receipt { .. }
            | MailFrame::Settle { .. }
            | MailFrame::Claim { .. }
            | MailFrame::Command { .. }
            | MailFrame::Reviewed { .. }
            | MailFrame::Decided { .. }
            | MailFrame::Spent { .. }
            | MailFrame::Work { .. }
            | MailFrame::Recall { .. }
            | MailFrame::Note { .. }
            | MailFrame::Admitted { .. }
            | MailFrame::Publish { .. }
            | MailFrame::Commission { .. }
            | MailFrame::Controlled { .. } => {
                warn!("the messaging hub sent a frame only a node sends");
                break;
            }
        }
    }
    lock(&calls.commissions).clear();
    lock(&calls.lists).clear();
    lock(&calls.sends).clear();
    lock(&calls.claims).clear();
    lock(&calls.settlements).clear();
    lock(&calls.charges).clear();
    lock(&calls.commands).clear();
    lock(&calls.works).clear();
    lock(&calls.recalls).clear();
    lock(&calls.publications).clear();
    if let (Some(host), Some(client)) = (host.upgrade(), client.upgrade()) {
        let link: Arc<dyn MailLink> = client;
        host.detach_mail(&link);
    }
}

impl MailLink for MailClient {
    fn settle(
        &self,
        token: SettlementToken,
        outcome: SettlementOutcome,
    ) -> MailFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let call = self.calls.open(|calls| &calls.settlements);
            let id = call.id;
            if self
                .outbound
                .try_send(MailFrame::Settle { id, token, outcome })
                .is_err()
            {
                return Err(HUB_LOST.into());
            }
            let answer = within(SEND_TIMEOUT, async { call.answer.recv_async().await.ok() }).await;
            match answer {
                Some(None) => Ok(()),
                Some(Some(reason)) => Err(reason),
                None => Err(HUB_SILENT.into()),
            }
        })
    }

    fn report_spend(&self, spend: TurnSpend) -> MailFuture<'_, Result<Option<String>, String>> {
        Box::pin(async move {
            let call = self.calls.open(|calls| &calls.charges);
            let id = call.id;
            if self
                .outbound
                .try_send(MailFrame::Spent { id, spend })
                .is_err()
            {
                return Err(HUB_LOST.into());
            }
            let answer = within(SEND_TIMEOUT, async { call.answer.recv_async().await.ok() }).await;
            match answer {
                None => Err(HUB_SILENT.into()),
                Some(Some(refusal)) if refusal == CHARGE_UNRECORDED => Err(refusal),
                Some(refusal) => Ok(refusal),
            }
        })
    }

    fn node(&self) -> &SenderNode {
        &self.node
    }

    fn directory(
        &self,
        session: SessionId,
        space: SpaceId,
    ) -> MailFuture<'_, Result<Directory, String>> {
        Box::pin(async move {
            let call = self.calls.open(|calls| &calls.lists);
            if self
                .outbound
                .send_async(MailFrame::List {
                    id: call.id,
                    viewer: (space != GENERAL).then_some((session, space)),
                })
                .await
                .is_err()
            {
                return Err(HUB_LOST.into());
            }
            let peers = within(DIRECTORY_TIMEOUT, async {
                call.answer.recv_async().await.ok()
            })
            .await;
            peers.ok_or_else(|| HUB_SILENT.into())
        })
    }

    fn send(
        &self,
        target: String,
        delivery: Delivery,
        key: Option<String>,
    ) -> MailFuture<'_, Answered<SendReceipt>> {
        Box::pin(async move {
            let message_id = delivery.message_id.clone();
            let call = self.calls.open(|calls| &calls.sends);
            let frame = MailFrame::Send {
                id: call.id,
                target,
                delivery: Box::new(delivery),
                key,
            };
            if self.outbound.send_async(frame).await.is_err() {
                return Answered::fresh(SendReceipt::new(
                    STATUS_UNAVAILABLE,
                    &message_id,
                    Some(HUB_LOST),
                ));
            }
            let receipt =
                within(SEND_TIMEOUT, async { Some(call.answer.recv_async().await) }).await;
            match receipt {
                Some(Ok(answered)) => answered,
                Some(Err(_)) => Answered::fresh(SendReceipt::new(
                    STATUS_UNKNOWN,
                    &message_id,
                    Some(HUB_LOST),
                )),
                None => Answered::fresh(SendReceipt::new(
                    STATUS_UNKNOWN,
                    &message_id,
                    Some(HUB_SILENT),
                )),
            }
        })
    }

    fn roster(&self, mut peers: Vec<PeerInfo>) -> MailFuture<'_, ()> {
        Box::pin(async move {
            fit_peers(&mut peers, MailFrame::roster);
            let _ = self.outbound.send_async(MailFrame::roster(peers)).await;
        })
    }

    fn claim(
        &self,
        session: SessionId,
        handle: String,
        space: SpaceId,
    ) -> MailFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let call = self.calls.open(|calls| &calls.claims);
            let frame = MailFrame::Claim {
                space: (space != GENERAL).then_some(space),
                id: call.id,
                session,
                handle,
            };
            if self.outbound.send_async(frame).await.is_err() {
                return Err(HUB_LOST.into());
            }
            let refusal =
                within(CLAIM_TIMEOUT, async { call.answer.recv_async().await.ok() }).await;
            match refusal {
                Some(None) => Ok(()),
                Some(Some(refusal)) => Err(refusal),
                None => Err(HUB_SILENT.into()),
            }
        })
    }

    fn reads_roster(&self) -> bool {
        self.reads_roster
    }

    fn command(&self, command: MailCommand) -> MailFuture<'_, CommandAnswer> {
        Box::pin(async move {
            let call = self.calls.open(|calls| &calls.commands);
            if self
                .outbound
                .send_async(MailFrame::Command {
                    id: call.id,
                    command: Box::new(command),
                })
                .await
                .is_err()
            {
                return CommandAnswer::refused(HUB_LOST);
            }
            let answer = within(SEND_TIMEOUT, async { call.answer.recv_async().await.ok() }).await;
            answer.unwrap_or_else(|| CommandAnswer::refused(HUB_SILENT))
        })
    }

    fn work(&self, route: String, op: WorkOp) -> LedgerFuture<WorkAnswer> {
        let call = self.calls.open(|calls| &calls.works);
        let sent = queue(
            &self.outbound,
            MailFrame::Work {
                id: call.id,
                route,
                op: Box::new(op),
            },
        );
        Box::pin(async move { answered(sent, call).await?.map(|answer| *answer) })
    }

    fn recall(&self, route: String, read: HistoryRead) -> LedgerFuture<HistoryAnswer> {
        let call = self.calls.open(|calls| &calls.recalls);
        let sent = queue(
            &self.outbound,
            MailFrame::Recall {
                id: call.id,
                route,
                read: Box::new(read),
            },
        );
        Box::pin(async move { answered(sent, call).await?.map(|answer| *answer) })
    }

    fn commission(&self, route: String, op: CommissionOp) -> LedgerFuture<CommissionAnswer> {
        let call = self.calls.open(|calls| &calls.commissions);
        let sent = queue(
            &self.outbound,
            MailFrame::Commission {
                id: call.id,
                route,
                op: Box::new(op),
            },
        );
        Box::pin(async move { answered(sent, call).await?.map(|answer| *answer) })
    }

    fn note(&self, route: String, note: HistoryNote) {
        let frame = MailFrame::Note {
            route,
            note: Box::new(note),
        };
        if let Err(error) = self.outbound.try_send(frame) {
            warn!(%error, "a history note did not reach the messaging hub");
        }
    }

    fn admitted(&self, token: SettlementToken, status: String, reason: Option<String>) {
        let row = token.row;
        let frame = MailFrame::Admitted {
            token,
            status,
            reason,
        };
        if let Err(error) = self.outbound.try_send(frame) {
            warn!(%error, row, "a screened admission did not reach the messaging hub");
        }
    }

    fn publish(
        &self,
        delivery: Delivery,
        key: Option<String>,
    ) -> MailFuture<'_, Answered<Publication>> {
        Box::pin(async move {
            let call = self.calls.open(|calls| &calls.publications);
            let frame = MailFrame::Publish {
                id: call.id,
                delivery: Box::new(delivery),
                key,
            };
            answered(self.outbound.send_async(frame), call)
                .await
                .unwrap_or_else(|failure| {
                    Answered::fresh(Err(PublishRefusal::new(
                        PublishRefusalKind::Unavailable,
                        failure.reason(),
                    )))
                })
        })
    }
}

/// Sends `frame` now when the channel has room, else once it has, so what a
/// caller queues keeps its place behind what it queued before unless the
/// channel is full. Resolves to whether the frame went out.
fn queue(
    outbound: &flume::Sender<MailFrame>,
    frame: MailFrame,
) -> impl Future<Output = Result<(), ()>> + Send + 'static {
    let waiting = match outbound.try_send(frame) {
        Ok(()) => Ok(None),
        Err(flume::TrySendError::Full(frame)) => Ok(Some((outbound.clone(), frame))),
        Err(flume::TrySendError::Disconnected(_)) => Err(()),
    };
    async move {
        match waiting? {
            Some((outbound, frame)) => outbound.send_async(frame).await.map_err(drop),
            None => Ok(()),
        }
    }
}

/// The answer to `call`, whose frame `sent` sends, within the send deadline.
async fn answered<T, E>(
    sent: impl Future<Output = Result<(), E>>,
    call: Opened<T>,
) -> Result<T, LedgerFailure> {
    if sent.await.is_err() {
        return Err(LedgerFailure::unavailable(HUB_LOST));
    }
    within(SEND_TIMEOUT, async { call.answer.recv_async().await.ok() })
        .await
        .ok_or_else(|| LedgerFailure::unavailable(HUB_SILENT))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_config::InboundPolicy;
    use caudra_providers::PeerAudience;
    use caudra_storage::chains::ChainStamp;
    use caudra_storage::id::{AgentId, CommissionId, SessionId};
    use caudra_storage::messages::{
        Approval, Commission, CommissionNote, CommissionState, NoteKind, ReportKind, WorkOutcome,
    };
    use caudra_storage::sessions::PermissionMode;
    use futures_lite::io::Cursor;
    use futures_lite::{FutureExt, future};
    use serde_json::Value;
    use smol::block_on;
    use test_case::test_case;

    use super::{
        Calls, CommandAnswer, HUB_LOST, LogChannel, MAIL_VERSION, MAX_MAIL_FRAME, MailCommand,
        MailError, MailFrame, SenderNode, SettlementOutcome, SettlementToken, TurnSpend, answered,
        decode, encode, lock, read_frame,
    };
    use crate::native::{WirePeerDecision, WirePeerDecisionResult};
    use crate::peers::commission::{
        CommissionAnswer, CommissionFinish, CommissionOp, CommissionTag, GuidanceFrom, GuidanceTag,
    };
    use crate::peers::hub::{ControlApplied, ControlOp, ControlSave, STALE_REVISION};
    use crate::peers::ledger::{
        ChannelRead, HistoryNote, HistoryRead, LedgerFailure, PublishRefusal, PublishRefusalKind,
        WorkAdmission, WorkAnswer, WorkOp,
    };
    use crate::peers::{
        Delivery, MessageKey, PolicyHold, PublishReceipt, Route, STALE_REVIEW, STATUS_HELD,
        STATUS_QUEUED, SendReceipt, Sender, SkippedWork, WireMode, WorkAction,
    };

    const MESSAGE_ID: &str = "pmsg_brisk-calm-otter";
    const CAUSE_ID: &str = "pmsg_gentle-bright-falcon";
    const HOST: &str = "0123456789abcdef0123456789abcdef";
    const SETTLEMENT_NONCE: &str = "settlement-nonce";
    const SENDER_NAME: &str = "reviewer";
    const LEGACY_NODE: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const NODE: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const TEXT: &str = "The build failed";
    const CHAIN_ID: &str = "chn_0123456789abcdef";
    const HOP: u32 = 3;
    const ISSUED_MS: u64 = 1_800_000_000_000;
    const TURN_KEY: &str = "ses_0123/turn-1";
    const MICROS: u64 = 12_345;
    const WORK: &str = "wrk_nightly";
    const GROUP: &str = "ci-triage";
    const REQUEST_KEY: &str = "deploy-42";
    const REVISION: &str = "rev_0123456789abcdef";

    /// A delivery that answers another, as the hub placed it in its chain.
    fn chained() -> Delivery {
        let route = Route {
            host: HOST.into(),
            session: SessionId::generate(),
            generation: HOST.into(),
        };
        Delivery {
            message_id: MESSAGE_ID.into(),
            issued_ms: ISSUED_MS,
            target: route.target(),
            sender: Sender {
                route: route.clone(),
                name: SENDER_NAME.into(),
                handle: None,
                canonical_cwd: None,
                mode: WireMode::Build,
                permission_mode: PermissionMode::Ask,
                external: false,
                hook: None,
                node: None,
                ingress_token: None,
                viewer: None,
                external_hold: false,
            },
            text: TEXT.into(),
            reply_to: None,
            reply_sender: None,
            audience: PeerAudience::Direct,
            cause: Some(MessageKey {
                sender_route: route.target(),
                message_id: CAUSE_ID.into(),
            }),
            chain: Some(ChainStamp {
                chain_id: CHAIN_ID.into(),
                hop: HOP,
            }),
            commission: None,
            thread: None,
            quiet: false,
        }
    }

    fn sent(replay: Option<&str>) -> MailFrame {
        MailFrame::Sent {
            id: 7,
            receipt: SendReceipt::new(STATUS_QUEUED, MESSAGE_ID, None),
            replay: replay.map(str::to_owned),
        }
    }

    fn published(replay: Option<&str>) -> MailFrame {
        MailFrame::Published {
            id: 11,
            result: Ok(Box::new(PublishReceipt {
                message_id: MESSAGE_ID.into(),
                audience: PeerAudience::Broadcast,
                recipients: Vec::new(),
                skipped: 0,
                queued: Vec::new(),
            })),
            replay: replay.map(str::to_owned),
        }
    }

    fn command(command: MailCommand) -> MailFrame {
        MailFrame::Command {
            id: 5,
            command: Box::new(command),
        }
    }

    fn settle() -> MailFrame {
        MailFrame::Settle {
            id: 1,
            token: SettlementToken {
                row: 1,
                agent: AgentId::generate(),
                nonce: SETTLEMENT_NONCE.into(),
            },
            outcome: SettlementOutcome::Settled,
        }
    }

    fn claim() -> MailFrame {
        MailFrame::Work {
            id: 9,
            route: HOST.into(),
            op: Box::new(WorkOp::Claim {
                name: SENDER_NAME.into(),
                handle: None,
                groups: vec![GROUP.into()],
                admission: WorkAdmission {
                    inbound: InboundPolicy::Auto,
                    screens: true,
                },
            }),
        }
    }

    fn spent(agent: Option<AgentId>, chain: Option<&str>) -> MailFrame {
        MailFrame::Spent {
            id: 8,
            spend: TurnSpend {
                agent,
                turn_key: TURN_KEY.into(),
                chain: chain.map(Into::into),
                micros: MICROS,
                turns: 1,
            },
        }
    }

    fn commission_op(op: CommissionOp) -> MailFrame {
        MailFrame::Commission {
            id: 12,
            route: HOST.into(),
            op: Box::new(op),
        }
    }

    fn commissioned(answer: CommissionAnswer) -> MailFrame {
        MailFrame::Commissioned {
            id: 12,
            result: Ok(Box::new(answer)),
        }
    }

    fn stored_commission() -> Commission {
        Commission {
            id: CommissionId::generate(),
            requester: AgentId::generate(),
            requester_route: HOST.into(),
            assignee: AgentId::generate(),
            key: TURN_KEY.into(),
            state: CommissionState::Completed,
            approval: Approval::None,
            deadline_ms: Some(ISSUED_MS),
            chain: Some(ChainStamp {
                chain_id: CHAIN_ID.into(),
                hop: HOP,
            }),
            result: Some(TEXT.into()),
            evidence: vec![WORK.into()],
            reason: None,
            progress: Some(TEXT.into()),
            revision: 4,
            mail_row: Some(1),
            work: Some(WORK.into()),
            created_ms: ISSUED_MS,
            updated_ms: ISSUED_MS,
            live: None,
        }
    }

    fn stored_note() -> CommissionNote {
        CommissionNote {
            seq: 1,
            kind: NoteKind::Guidance,
            author: None,
            body: TEXT.into(),
            message_id: MESSAGE_ID.into(),
            interrupt: true,
            created_ms: ISSUED_MS,
        }
    }

    #[test_case(commission_op(CommissionOp::Request { target: format!("@{SENDER_NAME}"), key: TURN_KEY.into(), deadline_ms: Some(ISSUED_MS), delivery: Box::new(chained()) }); "commission_request")]
    #[test_case(commission_op(CommissionOp::Show { commission: CommissionId::generate() }); "commission_show")]
    #[test_case(commission_op(CommissionOp::List { limit: 20 }); "commission_list")]
    #[test_case(commission_op(CommissionOp::Page { before: Some(CommissionId::generate()), limit: 20 }); "commission_page")]
    #[test_case(commission_op(CommissionOp::Accept { commission: CommissionId::generate() }); "commission_accept")]
    #[test_case(commission_op(CommissionOp::Decline { commission: CommissionId::generate(), reason: TEXT.into() }); "commission_decline")]
    #[test_case(commission_op(CommissionOp::Claim { commission: CommissionId::generate() }); "commission_claim")]
    #[test_case(commission_op(CommissionOp::Renew { commission: CommissionId::generate(), token: SETTLEMENT_NONCE.into() }); "commission_renew")]
    #[test_case(commission_op(CommissionOp::Progress { commission: CommissionId::generate(), token: SETTLEMENT_NONCE.into(), kind: ReportKind::Question, note: TEXT.into() }); "commission_progress")]
    #[test_case(commission_op(CommissionOp::Complete { commission: CommissionId::generate(), token: SETTLEMENT_NONCE.into(), result: TEXT.into(), evidence: vec![WORK.into()] }); "commission_complete")]
    #[test_case(commission_op(CommissionOp::Fail { commission: CommissionId::generate(), token: SETTLEMENT_NONCE.into(), reason: TEXT.into() }); "commission_fail")]
    #[test_case(commission_op(CommissionOp::Cancel { commission: CommissionId::generate(), reason: TEXT.into() }); "commission_cancel")]
    #[test_case(commission_op(CommissionOp::Guide { commission: CommissionId::generate(), text: TEXT.into(), interrupt: true }); "commission_guide")]
    #[test_case(commissioned(CommissionAnswer::Requested { commission: Box::new(stored_commission()), receipt: Some(SendReceipt::new(STATUS_QUEUED, MESSAGE_ID, None)), alias: None }); "commissioned_requested")]
    #[test_case(commissioned(CommissionAnswer::Requested { commission: Box::new(stored_commission()), receipt: Some(SendReceipt::new(STATUS_QUEUED, MESSAGE_ID, None)), alias: Some(SENDER_NAME.into()) }); "commissioned_requested_named")]
    #[test_case(commissioned(CommissionAnswer::Commission { commission: Box::new(stored_commission()) }); "commissioned_one")]
    #[test_case(commissioned(CommissionAnswer::Shown { commission: Box::new(stored_commission()), notes: vec![stored_note()] }); "commissioned_shown")]
    #[test_case(commissioned(CommissionAnswer::Commissions { commissions: vec![stored_commission()], cut: false }); "commissioned_list")]
    #[test_case(commissioned(CommissionAnswer::Claimed { commission: Box::new(stored_commission()), token: SETTLEMENT_NONCE.into(), until_ms: ISSUED_MS }); "commissioned_claimed")]
    #[test_case(commissioned(CommissionAnswer::Renewed { until_ms: ISSUED_MS }); "commissioned_renewed")]
    #[test_case(commissioned(CommissionAnswer::Guided { commission: Box::new(stored_commission()), note: Box::new(stored_note()), receipt: SendReceipt::new(STATUS_QUEUED, MESSAGE_ID, None) }); "commissioned_guided")]
    #[test_case(MailFrame::Commissioned { id: 12, result: Err(LedgerFailure::Refused { reason: STALE_REVIEW.into() }) }; "commissioned_refused")]
    #[test_case(MailFrame::Commissioned { id: 12, result: Err(LedgerFailure::failed(STALE_REVIEW)) }; "commissioned_failed")]
    #[test_case(MailFrame::Revoke { route: HOST.into(), commission: CommissionId::generate(), reason: TEXT.into() }; "revoke")]
    #[test_case(MailFrame::Hello { host: HOST.into() }; "hello")]
    #[test_case(MailFrame::Welcome { node: NODE.into(), label: SENDER_NAME.into(), control: true }; "welcome_granting_control")]
    #[test_case(MailFrame::Control { id: 13, route: HOST.into(), revision: REVISION.into(), op: ControlOp::Subscribe { pattern: GROUP.into() } }; "control_subscribe")]
    #[test_case(MailFrame::Control { id: 13, route: HOST.into(), revision: REVISION.into(), op: ControlOp::Unsubscribe { pattern: GROUP.into() } }; "control_unsubscribe")]
    #[test_case(MailFrame::Control { id: 13, route: HOST.into(), revision: REVISION.into(), op: ControlOp::Join { group: GROUP.into() } }; "control_join")]
    #[test_case(MailFrame::Control { id: 13, route: HOST.into(), revision: REVISION.into(), op: ControlOp::Leave { group: GROUP.into() } }; "control_leave")]
    #[test_case(MailFrame::Control { id: 13, route: HOST.into(), revision: REVISION.into(), op: ControlOp::Broadcasts { enabled: false } }; "control_broadcasts")]
    #[test_case(MailFrame::Controlled { id: 13, result: Ok(ControlApplied { revision: REVISION.into(), changed: true, saved: ControlSave::Failed, save_error: Some(TEXT.into()) }) }; "controlled")]
    #[test_case(MailFrame::Controlled { id: 13, result: Err(STALE_REVISION.into()) }; "controlled_refused")]
    #[test_case(MailFrame::List { id: 3, viewer: None }; "list")]
    #[test_case(sent(None); "sent")]
    #[test_case(sent(Some(HOST)); "sent_replay")]
    #[test_case(MailFrame::Send { id: 8, target: HOST.into(), delivery: Box::new(chained()), key: Some(REQUEST_KEY.into()) }; "send_keyed")]
    #[test_case(MailFrame::Publish { id: 11, delivery: Box::new(chained()), key: Some(REQUEST_KEY.into()) }; "publish_keyed")]
    #[test_case(published(None); "published")]
    #[test_case(published(Some(HOST)); "published_replay")]
    #[test_case(command(MailCommand::Send { from: SENDER_NAME.into(), to: format!("@{SENDER_NAME}"), text: TEXT.into(), key: Some(REQUEST_KEY.into()), quiet: false }); "command_send_keyed")]
    #[test_case(command(MailCommand::SendToSession { from: SENDER_NAME.into(), session: SessionId::generate(), saved_name: Some(SENDER_NAME.into()), text: TEXT.into(), key: None, quiet: false }); "command_send_to_session")]
    #[test_case(command(MailCommand::Publish { from: SENDER_NAME.into(), topic: GROUP.into(), text: TEXT.into(), key: Some(REQUEST_KEY.into()), quiet: false }); "command_publish_keyed")]
    #[test_case(command(MailCommand::Broadcast { from: SENDER_NAME.into(), text: TEXT.into(), key: None, quiet: false }); "command_broadcast")]
    #[test_case(MailFrame::Answer { id: 5, answer: Box::new(CommandAnswer::Receipt { receipt: PublishReceipt { message_id: MESSAGE_ID.into(), audience: PeerAudience::Broadcast, recipients: Vec::new(), skipped: 0, queued: Vec::new() }, replay: true }) }; "answer_replay")]
    #[test_case(settle(); "settle")]
    #[test_case(MailFrame::Settled { id: 1, refusal: None }; "settled")]
    #[test_case(MailFrame::Claimed { id: 4, refusal: None }; "claimed")]
    #[test_case(MailFrame::Command { id: 5, command: Box::new(MailCommand::Log { channel: LogChannel::Topics { pattern: "ci.*".into() }, limit: 20 }) }; "command")]
    #[test_case(MailFrame::Review { id: 6, session: SessionId::generate(), message_id: MESSAGE_ID.into() }; "review")]
    #[test_case(MailFrame::Reviewed { id: 6, review: Err(STALE_REVIEW.into()) }; "reviewed")]
    #[test_case(MailFrame::Decide { id: 7, session: SessionId::generate(), token: 2, decision: WirePeerDecision::Approve }; "decide")]
    #[test_case(MailFrame::Decided { id: 7, result: Ok(WirePeerDecisionResult::Queued) }; "decided")]
    #[test_case(spent(Some(AgentId::generate()), Some(CHAIN_ID)); "spent")]
    #[test_case(spent(None, None); "spent_outside_an_agent_and_chain")]
    #[test_case(MailFrame::Charged { id: 8, refusal: None }; "charged")]
    #[test_case(MailFrame::Charged { id: 8, refusal: Some(STALE_REVIEW.into()) }; "charged_refused")]
    #[test_case(claim(); "work")]
    #[test_case(MailFrame::Work { id: 9, route: HOST.into(), op: Box::new(WorkOp::Finish { work: WORK.into(), token: Some(HOST.into()), outcome: WorkOutcome::Retry(TEXT.into()) }) }; "work_finish")]
    #[test_case(MailFrame::Work { id: 9, route: HOST.into(), op: Box::new(WorkOp::Manage { work: WORK.into(), action: WorkAction::Retry }) }; "work_manage")]
    #[test_case(MailFrame::Worked { id: 9, result: Ok(Box::new(WorkAnswer::Renewed { until_ms: ISSUED_MS })) }; "worked")]
    #[test_case(MailFrame::Worked { id: 9, result: Ok(Box::new(WorkAnswer::Skipped { skipped: vec![SkippedWork { group: GROUP.into(), hold: PolicyHold::Script, count: 2 }] })) }; "worked_skipped")]
    #[test_case(MailFrame::Worked { id: 9, result: Err(LedgerFailure::Refused { reason: STALE_REVIEW.into() }) }; "worked_refused")]
    #[test_case(MailFrame::Recall { id: 10, route: HOST.into(), read: Box::new(HistoryRead::Page { channel: ChannelRead::Direct { peer: HOST.into() }, before: Some(4), limit: 20 }) }; "recall")]
    #[test_case(MailFrame::Recalled { id: 10, result: Err(LedgerFailure::unavailable(HUB_LOST)) }; "recalled")]
    #[test_case(MailFrame::Note { route: HOST.into(), note: Box::new(HistoryNote::Seen { sender_route: HOST.into(), message_id: MESSAGE_ID.into() }) }; "note")]
    #[test_case(MailFrame::Admitted { token: SettlementToken { row: 4, agent: AgentId::generate(), nonce: SETTLEMENT_NONCE.into() }, status: STATUS_HELD.into(), reason: Some(TEXT.into()) }; "admitted")]
    #[test_case(MailFrame::Publish { id: 11, delivery: Box::new(chained()), key: None }; "publish")]
    #[test_case(MailFrame::Published { id: 11, result: Err(PublishRefusal::new(PublishRefusalKind::GroupFull, STALE_REVIEW)), replay: None }; "published_refused")]
    fn frames_round_trip_through_the_stream(frame: MailFrame) {
        let bytes = encode(&frame).unwrap();
        let read = smol::block_on(read_frame(&mut Cursor::new(bytes))).unwrap();
        assert_eq!(
            serde_json::to_value(read.unwrap()).unwrap(),
            serde_json::to_value(frame).unwrap()
        );
    }

    #[test_case(|delivery| MailFrame::Send { id: 8, target: HOST.into(), delivery, key: None }; "send")]
    #[test_case(|delivery| MailFrame::Deliver { id: 9, delivery, queued_until_ms: None, settlement: None }; "deliver")]
    fn a_delivery_keeps_its_cause_chain_and_commission_on_the_wire(
        frame: fn(Box<Delivery>) -> MailFrame,
    ) {
        let sent = Delivery {
            commission: Some(CommissionTag {
                id: CommissionId::generate(),
                deadline_ms: Some(ISSUED_MS),
                outcome: Some(CommissionState::Completed),
                report: Some(ReportKind::Blocked),
                approved: true,
                finish: Some(Box::new(CommissionFinish {
                    assignee: Some(HOST.into()),
                    result: Some(HOST.into()),
                    evidence: vec![HOST.into()],
                    reason: None,
                    chain: Some(HOST.into()),
                    unread_guidance: 2,
                })),
                guidance: Some(GuidanceTag {
                    from: GuidanceFrom::Owner,
                    interrupt: true,
                }),
            }),
            ..chained()
        };
        let bytes = encode(&frame(Box::new(sent.clone()))).unwrap();
        let read = smol::block_on(read_frame(&mut Cursor::new(bytes)))
            .unwrap()
            .unwrap();
        let (MailFrame::Send { delivery, .. } | MailFrame::Deliver { delivery, .. }) = read else {
            panic!("expected a delivery, got {read:?}");
        };
        assert_eq!(
            (delivery.cause, delivery.chain, delivery.commission),
            (sent.cause, sent.chain, sent.commission)
        );
    }

    #[test]
    fn a_frame_carries_its_version_and_type() {
        let bytes = encode(&MailFrame::List {
            id: 3,
            viewer: None,
        })
        .unwrap();
        let body: Value = serde_json::from_slice(&bytes[4..]).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"v": MAIL_VERSION, "type": "list", "id": 3})
        );
    }

    #[test_case(LEGACY_NODE, NODE; "legacy_id")]
    #[test_case(NODE, NODE; "node_id")]
    #[test_case(SENDER_NAME, SENDER_NAME; "label")]
    fn a_welcome_and_a_conflict_name_their_node_by_its_node_id(sent: &str, read: &str) {
        let welcome = format!(
            r#"{{"v":{MAIL_VERSION},"type":"welcome","node":"{sent}","label":"{SENDER_NAME}"}}"#
        );
        let conflict = format!(
            r#"{{"v":{MAIL_VERSION},"type":"conflict","session":"{}","handle":"{SENDER_NAME}","holder":"{sent}"}}"#,
            SessionId::generate()
        );

        assert!(
            matches!(decode(welcome.as_bytes()), Ok(MailFrame::Welcome { node, .. }) if node == read)
        );
        assert!(
            matches!(decode(conflict.as_bytes()), Ok(MailFrame::Conflict { holder, .. }) if holder == read)
        );
    }

    /// Mail a node held or the hub queued before the upgrade names its
    /// sender's machine as mail sent after it does.
    #[test_case(LEGACY_NODE, NODE; "legacy_id")]
    #[test_case(NODE, NODE; "node_id")]
    fn a_stored_sender_names_its_node_by_its_node_id(stored: &str, read: &str) {
        let sender: SenderNode = serde_json::from_value(serde_json::json!({
            "id": stored,
            "label": SENDER_NAME,
        }))
        .unwrap();
        assert_eq!(sender.id, read);
    }

    #[test]
    fn an_ended_stream_between_frames_reads_as_none() {
        let read = smol::block_on(read_frame(&mut Cursor::new(Vec::new()))).unwrap();
        assert!(read.is_none());
    }

    #[test_case(0; "empty")]
    #[test_case(MAX_MAIL_FRAME as u32 + 1; "oversized")]
    #[test_case(u32::MAX; "huge")]
    fn a_length_out_of_bounds_is_refused_before_reading_the_body(length: u32) {
        let read = smol::block_on(read_frame(&mut Cursor::new(length.to_be_bytes().to_vec())));
        assert!(matches!(read, Err(MailError::Length(found)) if found == length as usize));
    }

    #[test_case(r#"{"type":"list","id":3}"#; "missing_version")]
    #[test_case(r#"{"v":1,"type":"list","id":3}"#; "older_version")]
    #[test_case(r#"{"v":2,"type":"list","id":3}"#; "second_version")]
    #[test_case(r#"{"v":3,"type":"list","id":3}"#; "third_version")]
    #[test_case(r#"{"v":4,"type":"list","id":3}"#; "fourth_version")]
    #[test_case(r#"{"v":5,"type":"list","id":3}"#; "fifth_version")]
    #[test_case(r#"{"v":6,"type":"list","id":3}"#; "sixth_version")]
    #[test_case(r#"{"v":7,"type":"list","id":3}"#; "previous_version")]
    #[test_case(r#"{"v":9,"type":"list","id":3}"#; "future_version")]
    fn other_versions_are_refused(body: &str) {
        assert!(matches!(decode(body.as_bytes()), Err(MailError::Version)));
    }

    #[test_case(r#"{"v":8,"type":"gossip","id":3}"#; "unknown_type")]
    #[test_case(r#"{"v":8,"type":"list","id":3,"extra":true}"#; "unknown_field")]
    #[test_case(r#"{"v":8,"type":"command","id":3,"command":{"command":"send","from":"ci","to":"@a","text":"x","external":false}}"#; "client_provenance")]
    #[test_case(r#"{"v":8,"type":"control","id":3,"route":"r","revision":"rev_0","op":{"action":"rename","name":"x"}}"#; "unknown_control")]
    #[test_case(r#"[1]"#; "not_an_object")]
    fn malformed_frames_are_refused(body: &str) {
        assert!(matches!(
            decode(body.as_bytes()),
            Err(MailError::Malformed(_))
        ));
    }

    #[test]
    fn a_malformed_frame_error_never_quotes_the_frame() {
        const QUOTED: &str = "the deploy key is hunter2";
        let body = format!(r#"{{"v":{MAIL_VERSION},"type":"list","id":"{QUOTED}"}}"#);

        let Err(error) = decode(body.as_bytes()) else {
            panic!("a string id decoded");
        };

        assert!(!error.to_string().contains(QUOTED), "{error}");
    }

    #[test]
    fn a_settlement_token_prints_without_its_nonce() {
        const NONCE: &str = "settles-the-row";
        const ROW: i64 = 7;
        let token = SettlementToken {
            row: ROW,
            agent: AgentId::generate(),
            nonce: NONCE.into(),
        };

        assert!(!format!("{token:?}").contains(NONCE));
    }

    #[test]
    fn an_oversized_frame_is_refused_before_writing() {
        let frame = MailFrame::Hello {
            host: "h".repeat(MAX_MAIL_FRAME),
        };
        assert!(matches!(encode(&frame), Err(MailError::Length(_))));
    }

    /// A call leaves its table however its caller stops: a commission wait raced against a
    /// cancel and dropped mid-send, one dropped while awaiting its answer, or one answered.
    #[test_case(Ending::DroppedSending ; "dropped_while_sending")]
    #[test_case(Ending::DroppedWaiting ; "dropped_while_waiting")]
    #[test_case(Ending::Answered ; "answered")]
    fn a_call_leaves_its_table_however_it_ends(ending: Ending) {
        let calls = Arc::new(Calls::default());
        let call = calls.open(|calls| &calls.commissions);
        let id = call.id;
        assert_eq!(lock(&calls.commissions).len(), 1);
        let sent = match ending {
            Ending::DroppedSending => future::pending::<Result<(), ()>>().boxed(),
            Ending::DroppedWaiting | Ending::Answered => future::ready(Ok(())).boxed(),
        };
        let mut waiting = answered(sent, call).boxed();
        assert!(block_on(future::poll_once(&mut waiting)).is_none());
        match ending {
            Ending::Answered => {
                Calls::answer(
                    &calls.commissions,
                    id,
                    Err(LedgerFailure::unavailable(HUB_LOST)),
                );
                assert!(block_on(waiting).is_ok());
            }
            Ending::DroppedSending | Ending::DroppedWaiting => drop(waiting),
        }
        assert!(lock(&calls.commissions).is_empty());
    }

    enum Ending {
        DroppedSending,
        DroppedWaiting,
        Answered,
    }
}
