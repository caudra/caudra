//! Cooperative live messaging between the sessions of one user, through the
//! hub their processes link to. The hub attests each sender's machine, not
//! that a peer is an authentic Caudra process or has equivalent permissions.

use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(debug_assertions)]
use std::convert::Infallible;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::iter;
use std::mem;
#[cfg(debug_assertions)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwapOption;
use caudra_config::decisions::FeatureMode;
use caudra_config::spaces::SpaceContext;
use caudra_config::{InboundPolicy, MessagingConfig};
use caudra_hooks::meta::is_valid_name;
use caudra_providers::{
    HistoryItem, HistoryItemKind, Message, PeerAssignment, PeerAudience, PeerMessageOrigin,
    PeerScreening, PeerThread, UserOrigin,
};
use caudra_storage::StateDir;
use caudra_storage::chains::{ChainStamp, MAX_CHAIN_ID_BYTES, MICROS_PER_USD};
use caudra_storage::commission_spans::SpanKind;
use caudra_storage::id::{
    AgentId, CommissionId, PREFIX_SEPARATOR, PeerMessage, PeerMessageId, PeerName, PeerNameId,
    SessionId, SlugKind, SpaceId, canonical_slug,
};
use caudra_storage::mail_journal::{JournalEntry, JournalStatus};
pub use caudra_storage::messages::{
    ChannelSummary, HistoryVersion, MessageChannel, QueuedWork, WorkGroup, WorkItem, WorkOutcome,
    WorkState,
};
use caudra_storage::messages::{
    MessageAudience, MessageRef, MessageSender, MessageThread, NewMessage, OWNER_SESSION,
    REQUEST_RETENTION_MS, StoredMessage, check_request_key,
};
use caudra_storage::projects::project_label;
use caudra_storage::sessions::{
    PermissionMode, StoredInboundPolicy, StoredPeerControls, is_default_title, split_fork_title,
};
use caudra_storage::spaces::{GENERAL, split_scoped};
use caudra_storage::{DescriptiveIdCandidates, derived_phrase, random_task_id};
use caudra_terminal_host::status::{PaneShell, PaneState, PaneSubagent};
use caudra_terminal_host::todos::TodoSummary;
use event_listener::Event;
use futures_lite::future;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smol::{Task, Timer};
use tracing::warn;

use crate::AgentMode;
use crate::decisions::{DecisionContext, Decisions};
use crate::types::{TodoItem, todo_summary};
#[cfg(debug_assertions)]
use history::MessageHistory;
pub use history::history_retention;
use hub::REQUEST_CONFLICT;
use ledger::{ChannelRead, HistoryAnswer, HistoryNote, HistoryRead, Ledger, picked};
pub use mail::SenderNode;
use mail::{
    Answered, CommandAnswer, Directory, MailActor, MailCommand, MailFrame, MailLink,
    MailSettlement, RegisteredAgent, SettlementOutcome, TurnSpend,
};
pub use observe::{
    FinishedCommission, MessageKey, MessageObserver, ObservedMessage, ObservedSender,
    ObservedThread, SendFailure, SendFailureKind, SendOrigin, StoredDelivery, WorkCursor,
    WorkPause, WorkReported,
};
pub use release::{
    NOT_LISTED, RELEASE_BUSY, RELEASE_EXPIRED, RELEASE_LIMIT, RELEASE_REOPENED, RELEASE_SUPPORTED,
    RELEASE_TIMED_OUT, RELEASE_UNSAVED_EDITS, RELEASE_UNSUPPORTED, ReleaseAnswer, ReleaseFailure,
    ReleaseRequest, ReleaseStep, ReleaseWhen, TERMINAL_GONE, TOO_MANY_RELEASES, UNKNOWN_SESSION,
    deadline_at,
};
pub(crate) use screening::ScreenerSource;
#[cfg(test)]
pub(crate) use screening::testing as screening_testing;
use screening::{Judgement, MailVerdict, ScreenKey, Screener, Submitted, judge, screening_mode};
use settlement::{AdmittedMail, JOURNAL_UNAVAILABLE, Journal, Settlements, settle_through};

use setup::HubReach;
use spend::{Spends, report_through};
use topics::{parse_pattern, parse_topic, pattern_matches, validate_patterns};
#[cfg(all(test, unix))]
pub(crate) use work::unix_tests::{
    GROUP as TEST_GROUP, TEXT as TEST_WORK_TEXT, WorkSource, held_work,
};
pub use work::{
    AssignedWork, COMPLETION_REQUIRED, HELD_SCREENED_WORK, INVALID_GROUP, MAX_MEMBERSHIPS,
    MAX_OUTCOME_BYTES, ManagedWork, NOT_MEMBER, PAUSED_BY_CANCEL, SkippedWork,
    TOO_MANY_MEMBERSHIPS, WORK_POLL, WorkAction, WorkNotice, WorkTap, parked_by_screening,
    parse_group,
};
use work::{Assignments, check_memberships};

pub use command::{PeerAnswer, PeerCommand};
use commission::{CommissionTag, OwnedCommission};
pub(crate) use spans::{SpanSink, keep_unsaved_spans, unsaved_spans};

#[cfg(all(test, unix))]
mod agent_tests;
mod command;
pub mod commission;
mod history;
pub mod hub;
mod hub_store;
pub mod ledger;
pub mod mail;
mod observe;
mod release;
mod screening;
#[cfg(all(test, unix))]
mod screening_tests;
pub mod script;
mod settlement;
pub mod setup;
mod spans;
mod spend;
pub mod topics;
mod work;

pub const MAX_BODY_BYTES: usize = 32 * 1024;
/// Take-overs a terminal holds until its loop hears them.
const MAX_RELEASES: usize = 16;
const MAX_PENDING: usize = 50;
const MAX_HELD: usize = 50;
const MAX_SESSION_BYTES: usize = 1024 * 1024;
const MAX_PROCESS_BYTES: usize = 8 * 1024 * 1024;
const MAX_SESSIONS: usize = 64;
/// The subagents a session lists, so a full roster fits one frame.
const MAX_LISTED_SUBAGENTS: usize = 8;
/// The shell commands a session lists; the rest it only counts.
pub const MAX_LISTED_SHELLS: usize = 8;
const MAX_DEDUP: usize = 1024;
/// The longest session title or subagent name a peer lists.
pub const MAX_LABEL_BYTES: usize = 256;
const MAX_PATH_BYTES: usize = 4096;
const MAX_CORRELATION_BYTES: usize = 256;
const MAX_TARGET_BYTES: usize = 128;
const MAX_GROUP_BYTES: usize = 32;
const HANDLE_PREFIX: char = '@';
const ROUTE_SCHEME: &str = "p1";
/// Not a host token: no endpoint can register this host in Hello. Each
/// post has a fresh generation so its return route addresses only that post.
const OWNER_HOST: &str = "owner";
/// Sets a retry key's entry in the retry tables apart from a call's.
const KEY_ENTRY_PREFIX: &str = "key:";
/// Sets a hook's retry keys apart from its session's.
const HOOK_ENTRY_PREFIX: &str = "hook:";
/// Separates a messaging name from the agent a reclaimed name needs named.
pub(crate) const AGENT_SEPARATOR: char = '#';
const HANDLE_DOMAIN: &str = "caudra.messaging-name.v1";
const MAX_PEER_NAMES: usize = 4096;
const MAX_MESSAGE_NAMES: usize = MAX_DEDUP * 3;
const MAX_NAME_ATTEMPTS: usize = 32;
/// The longest stem a messaging name takes from a title or a worktree, which
/// leaves room for the number that tells colliding names apart.
const MAX_DERIVED_BASE: usize = 24;
const MESSAGE_WORDS: usize = 3;
const PEER_WORDS: usize = MESSAGE_WORDS * 2;
const CLAIM_BATCH: usize = 4;
const MAX_CATCH_UP: u32 = 16;
pub const MAX_HISTORY_PAGE: usize = 50;
const RATE_WINDOW: Duration = Duration::from_secs(60);
const RETRY_WINDOW: Duration = Duration::from_secs(300);
const CLOCK_SKEW: Duration = Duration::from_secs(30);
/// How often a host looks for sessions that another process moved to another
/// space, which its hub hears from it alone.
const ROSTER_RESCAN: Duration = Duration::from_secs(5);
const CLOSED: &str = "The peer session is closed";
const REFUSED_POLICY: &str = "Inbound messaging is refused by receiver policy";
const HELD_POLICY: &str = "Receiver policy requires local approval";
const HELD_BLOCKED: &str = "Receiver is blocked; local input must resume it";
const HELD_EXTERNAL: &str = "Automatic delivery admits a script's or webhook's message only once content screening finds it clean; this one needs approval or the inbound policy accept";
/// Why a received message is queued but waits for no turn yet.
pub const SCREENING: &str = "Content screening checks the message before the recipient sees it";
pub const HELD_SCREENED: &str =
    "Content screening found possible instructions to an agent; the owner must release it";
pub const HELD_UNSCREENED: &str =
    "Content screening could not check all of it; the owner must release it";
/// What a sender learns of a screening hold, never what screening found.
const HELD_FOR_REVIEW: &str = "Held for the recipient's owner to review";
pub const HELD_INGRESS: &str =
    "The hub holds a machine's message for approval unless its ingress token accepts it";
pub const NO_HUB: &str = "Messaging needs a running hub. Start `caudra serve` on this machine, or pair this machine with one using `caudra link`.";
pub const NO_HUB_STATUS: &str =
    "The hub did not send its status. Update Caudra on the hub's machine";
const RATE_EXCEEDED: &str = "Recipient peer message rate limit reached";
const DUPLICATE: &str = "The same text from this sender arrived within the last minute";
pub const SUPERSEDED: &str = "A newer progress report on the same commission replaced it";
pub const GUIDANCE_DROPPED: &str = "Its commission finished before a turn read it";
pub const FILED: &str =
    "Filed in message history without a turn, because its sender marked it quiet";
pub const INTERRUPTED_BY_GUIDANCE: &str = "Guidance arrived on the commission this session works on. Stopping this step so the next one reads it";
const NOT_SUBSCRIBED: &str = "The recipient is not subscribed to this topic or to broadcasts";
const PUBLISH_RATE_EXCEEDED: &str = "Publication rate limit reached; publish again in a minute";
const DIRECT_PUBLICATION: &str =
    "Publish to a topic or to broadcasts; send direct messages with `messaging.send`";
const INVALID_TEXT: &str = "Peer text must contain between 1 byte and 32 KiB of UTF-8";
const INVALID_CORRELATION: &str = "Peer request/correlation identity exceeds its limit";
const SEND_BLOCKED: &str = "Blocked or ReadOnly sessions cannot send peer messages";
const REUSED_REQUEST: &str = "Peer request identity was reused with different content";
const RETRY_INVALIDATED: &str = "Peer retry invalidated by a session policy or workspace change";
const SEND_INVALIDATED: &str = "Peer send invalidated by a session policy or workspace change";
const FOREIGN_RECEIPT: &str = "The hub answered for another message";
const RETRY_EXPIRED: &str = "Peer retry identity expired; do not retry as a new message";
const FULL: &str = "Live inbox capacity reached; no older message was removed";
const EXPIRED_DELIVERY: &str = "Peer message expired before it arrived, or the clocks differ";
const RETRY_FULL: &str = "Live retry identity capacity reached; try again once older messages pass the five-minute retry window";
const POLICY_FLOOR: &str = "Cannot weaken the project's configured inbound policy";
const INVALID_TARGET: &str = "Invalid peer target; use an address returned by discovery";
pub(crate) const STALE_TARGET: &str =
    "Peer target is closed or belongs to an obsolete registration";
const UNKNOWN_TARGET: &str =
    "Unknown peer address; use a target from peer discovery or an incoming peer message";
const UNKNOWN_REPLY: &str =
    "Unknown or expired peer message name for this target; send without reply_to";
const AMBIGUOUS_REPLY: &str = "Peer reply identity is ambiguous without its original sender";
const NAME_COLLISION: &str = "Unable to allocate a unique peer name within the attempt limit";
pub const INVALID_HANDLE: &str = "A messaging name is `peer_` followed by 1 to 32 lowercase letters, digits, and single hyphens. A name without the prefix gets it";
pub const INVALID_AGENT: &str =
    "An agent after a messaging name is its id as the hub shows it: name#agt_...";
const FOREIGN_SETTLEMENT: &str = "The hub's queue entry names another message";
const IDENTITY_REUSED: &str = "Peer message identity was reused with different content";
const OTHER_AGENT: &str = "The hub queued this message for another agent";
const AGENT_REGISTERED: &str = "This agent already has a live peer registration";
const HANDLE_IN_USE: &str = "is in use by another live session";
const ANSWERS_TO: &str = "this session answers to";
const UNTIL_RESUMED: &str = "until it is resumed while that name is free";
const UNNAMED: &str = "this session has no messaging name";
const UNKNOWN_HANDLE: &str = "No live session has this messaging name";
const AMBIGUOUS_HANDLE: &str = "Several live sessions advertise this messaging name; use an exact target from `messaging.sessions()`";
pub const STALE_REVIEW: &str =
    "Held message review is stale; inspect the current held messages again";
const NOT_HELD: &str = "Held message no longer exists";
const REJECTED: &str = "Rejected by the local receiver";
const HISTORY_HELD: &str =
    "Reading stored peer messages needs the inbound policy accept or auto in this session";
const NOT_RECORDED: &str = "Not sent, because the message history could not record it";
pub const NO_THREAD: &str = "Only a topic message has a thread; answer a direct message or a broadcast with `messaging.send`";
pub const THREAD_TOPIC_MISMATCH: &str =
    "A thread reply goes to the topic of the message it answers";
pub const THREAD_FULL: &str =
    "This thread reached its reply limit; publish a new message on its topic instead";
pub const UNKNOWN_THREAD: &str = "The message history no longer keeps the thread of that message";
const UNKNOWN_MESSAGE: &str = "Unknown or expired peer message name";
pub const MESSAGING_OFF: &str = "Agent messaging is unavailable in this process";
/// Why a controller's request of a session's peer finds nothing to act on.
pub const NO_PEER: &str = "The session has no peer registration";
pub const STATUS_QUEUED: &str = "queued";
pub const STATUS_HELD: &str = "held";
pub const STATUS_REFUSED: &str = "refused";
pub const STATUS_RATE_LIMITED: &str = "rate_limited";
pub const STATUS_UNAVAILABLE: &str = "unavailable";
pub const STATUS_UNKNOWN: &str = "unknown";
pub const STATUS_CONSUMED: &str = "consumed";
const STATUS_REJECTED: &str = "rejected";
const STATUS_DELIVERED: &str = "delivered";
const STATUS_DROPPED: &str = "dropped";
#[cfg(debug_assertions)]
const TEST_HISTORY_DIRECTORY: &str = "history";
static REGISTRATIONS: OnceLock<Mutex<HashMap<SessionId, Weak<SessionInner>>>> = OnceLock::new();
static PROCESS_BYTES: OnceLock<Arc<AtomicUsize>> = OnceLock::new();

/// The persistent agent a session runs as, the alias its hub knows it by,
/// and the inbound policy its revision sets, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerAgent {
    pub id: AgentId,
    pub alias: Option<String>,
    pub inbound: Option<StoredInboundPolicy>,
}

#[derive(Debug, Clone)]
pub struct PeerDescriptor {
    pub session_id: SessionId,
    pub name: String,
    pub cwd: PathBuf,
    pub mode: AgentMode,
    pub permission_mode: PermissionMode,
    pub inbound: InboundPolicy,
    pub blocked: bool,
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerInfo {
    #[serde(skip)]
    space: Option<SpaceId>,
    pub target: String,
    pub session_id: SessionId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Caudra gave the session `handle` rather than its user, so the session
    /// moves to another when a session on another machine holds it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub derived: bool,
    pub cwd: PathBuf,
    pub busy: bool,
    pub blocked: bool,
    pub inbound: InboundPolicy,
    /// Builds without audiences never advertise these, so publishers never
    /// select a peer that would read a publication as a direct message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broadcasts: bool,
    /// Consumer groups whose work the session takes. Work never travels to
    /// a session; it claims work from the history, so older peers that do
    /// not advertise groups take none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// What the session is doing. Builds before session status never say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<PeerStatus>,
    /// The persistent agent the session runs as, which the hub wakes and
    /// queues mail for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentId>,
}

/// Cuts `label` to what a peer may list, at a character boundary, so a long
/// title or subagent name never fails discovery.
pub fn bound_label(label: &mut String) {
    label.truncate(label.floor_char_boundary(MAX_LABEL_BYTES));
}

/// What a session is doing, as the terminal around its pane is told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerStatus {
    pub state: PaneState,
    /// The subagents still running, oldest first, at most
    /// [`MAX_LISTED_SUBAGENTS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<PaneSubagent>,
    /// The subagents still running that are not listed.
    #[serde(default, skip_serializing_if = "crate::types::is_zero")]
    pub more: usize,
    /// The shell commands still running, in a turn or in the background.
    #[serde(default, skip_serializing_if = "crate::types::is_zero")]
    pub shells: usize,
    /// The newest of them, oldest first, at most [`MAX_LISTED_SHELLS`].
    /// Builds before the list never send it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_shells: Vec<PaneShell>,
    /// The todo list the main agent last committed. `None` where it wrote
    /// none, and from builds before the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todos: Option<TodoSummary>,
}

impl PeerStatus {
    pub fn new(
        state: PaneState,
        mut subagents: Vec<PaneSubagent>,
        running_shells: Vec<PaneShell>,
    ) -> Self {
        let more = subagents.len().saturating_sub(MAX_LISTED_SUBAGENTS);
        subagents.truncate(MAX_LISTED_SUBAGENTS);
        for subagent in &mut subagents {
            bound_label(&mut subagent.name);
        }
        Self {
            state,
            subagents,
            more,
            shells: running_shells.len(),
            running_shells: listed_shells(running_shells),
            todos: None,
        }
    }

    /// Tells the main agent's committed list `todos`, none where it is empty.
    #[must_use]
    pub fn with_todos(self, todos: &[TodoItem]) -> Self {
        Self {
            todos: (!todos.is_empty()).then(|| todo_summary(todos)),
            ..self
        }
    }

    /// Lists none of the subagents, shells or todo items, only how many there
    /// are.
    fn without_subagents(&mut self) {
        self.more += self.subagents.len();
        self.subagents.clear();
        self.running_shells.clear();
        if let Some(todos) = &mut self.todos {
            todos.items.clear();
            todos.focus = None;
        }
    }
}

/// The newest [`MAX_LISTED_SHELLS`] of `shells`, oldest first, with their
/// ids cut to what a peer may list.
pub fn listed_shells(mut shells: Vec<PaneShell>) -> Vec<PaneShell> {
    shells.drain(..shells.len().saturating_sub(MAX_LISTED_SHELLS));
    for shell in &mut shells {
        bound_label(&mut shell.call_id);
        for id in shell.subagent.iter_mut().chain(shell.task.iter_mut()) {
            bound_label(id);
        }
    }
    shells
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerSummary {
    /// `@name`, or a word target for a peer without a messaging name.
    pub target: String,
    #[serde(alias = "name")]
    pub title: String,
    #[serde(default)]
    pub handle: Option<String>,
    pub cwd: PathBuf,
    pub busy: bool,
    pub blocked: bool,
    pub inbound: InboundPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broadcasts: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
}

/// The session that lists its peers, as its own agent reads it, so a script the agent starts can
/// address it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OwnSession {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub inbound: InboundPolicy,
    /// The session answers to a name it may still give up, such as its worktree's before its
    /// title gives it one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
}

impl PeerSummary {
    /// The `@name` form `messaging.send` accepts, when the session has a name.
    pub fn handle_address(&self) -> Option<String> {
        self.handle.as_deref().map(handle_address)
    }
}

/// Spells a messaging name the way `messaging.send` accepts it.
pub fn handle_address(handle: &str) -> String {
    format!("{HANDLE_PREFIX}{handle}")
}

pub fn deceptive(character: char) -> bool {
    matches!(character, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Peer text for display: terminal controls and invisible or bidirectional
/// characters are spelled out, and only `newlines` keeps line breaks.
pub fn literal(text: &str, newlines: bool) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        if character == '\n' && newlines {
            output.push(character);
        } else if character.is_control() || deceptive(character) {
            output.extend(character.escape_default());
        } else {
            output.push(character);
        }
    }
    output
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendReceipt {
    pub status: String,
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SendReceipt {
    fn new(status: &str, message_id: &str, reason: Option<&str>) -> Self {
        Self {
            status: status.to_owned(),
            message_id: message_id.to_owned(),
            reason: reason.map(str::to_owned),
        }
    }
}

/// One publication's outcome across the recipients frozen when it was issued.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublishReceipt {
    pub message_id: String,
    pub audience: PeerAudience,
    pub recipients: Vec<RecipientReceipt>,
    /// Matching sessions past `max_fanout`, which were not sent the message.
    pub skipped: usize,
    /// Work the publication queued for consumer groups, which keep it
    /// whether or not a member is live. Queued is not done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued: Vec<QueuedWork>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecipientReceipt {
    /// The address this sender reaches the recipient at; empty for a
    /// script, which can only name it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopicActivity {
    pub topic: String,
    pub messages: usize,
    pub last_ms: u64,
}

/// A stored topic or broadcast message. `seq` orders the history and pages
/// it; it identifies no session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredPeerMessage {
    pub seq: i64,
    /// The message's name in this session, which a thread reply answers by.
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// The replies in the thread this message is the root of.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub replies: u64,
    pub sender_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_handle: Option<String>,
    /// Sent by a script outside every session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub external: bool,
    pub sent_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerHistoryPage {
    /// The name of the root of the thread read, unless the page withholds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// The topic pattern read, the topic of the thread read, or none for
    /// broadcasts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    pub messages: Vec<StoredPeerMessage>,
    /// Messages on the page this session would not accept automatically,
    /// counted without their text.
    pub withheld: usize,
    /// Pass back as `before` to read older messages; none once the page
    /// reaches the oldest one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<i64>,
}

/// A stored message as the local user browses it: who sent it to which
/// audience, and what became of it for each recipient.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelMessage {
    pub seq: i64,
    pub audience: PeerAudience,
    pub sender_name: String,
    pub sender_handle: Option<String>,
    /// Sent by a script outside every session.
    pub external: bool,
    /// This session sent it.
    pub own: bool,
    pub sent_ms: u64,
    pub text: String,
    /// The replies in the topic thread this message starts.
    pub replies: u64,
    pub recipients: Vec<RecipientStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipientStatus {
    pub name: Option<String>,
    /// The messaging name the recipient last reported under.
    pub handle: Option<String>,
    /// This session is the recipient.
    pub own: bool,
    pub status: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelPage {
    pub channel: MessageChannel,
    /// Newest first.
    pub messages: Vec<ChannelMessage>,
    /// Pass back as `before` to read older messages; none once the page
    /// reaches the oldest one.
    pub before: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeldMessage {
    pub message_id: String,
    pub sender_name: String,
    pub text: String,
    pub reason: String,
    pub epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldMessageSummary {
    pub message_id: String,
    pub sender_name: String,
    /// The label of the sender's machine when it is not this one.
    pub sender_machine: Option<String>,
    /// Empty for a script, which nothing can reply to.
    pub reply_target: String,
    /// Sent by a script outside every session; its mode means nothing.
    pub external: bool,
    /// The hub ingress token an external sender posted with.
    pub ingress_token: Option<String>,
    /// Held whatever the inbound policy, as the sender's ingress token asks.
    pub external_hold: bool,
    pub workspace: Option<PathBuf>,
    pub mode: String,
    pub audience: PeerAudience,
    pub reason: String,
    pub epoch: u64,
    pub approval_blocker: Option<String>,
    /// The hub keeps the message until this session settles it, as taken
    /// or rejected, so it survives a restart.
    pub hub_queued: bool,
    /// What content screening found, for the owner's review.
    pub screening: Option<PeerScreening>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeerInboxSnapshot {
    pub messages: Vec<HeldMessageSummary>,
    pub inbound: InboundPolicy,
    pub inbound_override: Option<InboundPolicy>,
    pub project_floor: InboundPolicy,
    /// The persistent agent the session runs as.
    pub agent: Option<AgentId>,
    /// Settlements of the agent's hub-queued mail the hub has not
    /// acknowledged yet.
    pub unsettled: usize,
}

#[derive(Debug, Clone)]
pub struct HeldReview {
    pub summary: HeldMessageSummary,
    pub text: String,
    pub token: PeerReviewToken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerReviewToken {
    message_id: String,
    minted: Minted,
}

/// Where a review token was minted: by this process's registration, or by the host of a
/// session copy, which keeps the token itself and names it by id.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Minted {
    Here {
        registration: Route,
        sender: Route,
        epoch: u64,
    },
    Host(u64),
}

impl PeerReviewToken {
    /// The token a session copy's host minted under `id` for its review of `message_id`.
    pub fn hosted(message_id: String, id: u64) -> Self {
        Self {
            message_id,
            minted: Minted::Host(id),
        }
    }

    /// The id the host of a session copy keeps this token under, if it minted it.
    pub fn host_id(&self) -> Option<u64> {
        match self.minted {
            Minted::Host(id) => Some(id),
            Minted::Here { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerDecision {
    Approve,
    Reject,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerDecisionResult {
    Queued,
    Rejected,
}

#[derive(Clone)]
pub struct PeerHost(Arc<HostInner>);

struct HostInner {
    incarnation: String,
    /// Whether this process takes and sends messages, or only lists what its
    /// sessions do.
    messaging: bool,
    sessions: Mutex<HashMap<SessionId, Weak<SessionInner>>>,
    presences: Mutex<HashMap<SessionId, Presence>>,
    reserved: Mutex<HashMap<SessionId, (SpaceId, HandleClaim)>>,
    bytes: Arc<AtomicUsize>,
    changed: Event,
    /// Where what other processes ask this one to let go of goes, once a
    /// loop said it hears it.
    releases: Mutex<Option<flume::Sender<ReleaseRequest>>>,
    /// The hub messages go through, and whose history and consumer groups
    /// the sessions use, once one is linked.
    mail: Mutex<Option<Attached>>,
    /// The history of the hub in this process that the host is linked to,
    /// for tests that look at or hold it.
    #[cfg(debug_assertions)]
    hub_history: Mutex<Option<MessageHistory>>,
    /// This machine, as the hub attests it.
    node: Arc<ArcSwapOption<String>>,
    settlements: Arc<Settlements>,
    spends: Arc<Spends>,
    screener: Arc<Screener>,
    _screeners: Vec<Task<()>>,
}

/// A [`PeerHost`] that does not keep its host alive.
#[derive(Clone)]
pub struct WeakPeerHost(Weak<HostInner>);

struct Attached {
    link: Arc<dyn MailLink>,
    /// What tells the hub this host's roster, unless the hub reads it.
    pushing: Option<(Arc<RosterPush>, Task<()>)>,
    _settling: Task<()>,
    _reporting: Task<()>,
}

/// The link a host sends through, with what pushes its roster unless the
/// hub reads it.
type Mail = (Arc<dyn MailLink>, Option<Arc<RosterPush>>);

/// The roster the hub last heard, so a push that changes nothing is skipped.
#[derive(Default)]
struct RosterPush(async_lock::Mutex<Option<Vec<PeerInfo>>>);

/// A session this process holds, with what it does, until the presence
/// drops: a take-over can reach it, and its messaging roster says what it does.
pub struct PeerPresence {
    host: Arc<HostInner>,
    session: SessionId,
    generation: String,
    /// What was last listed, so reporting it again costs a comparison only.
    listed: Option<Presence>,
}

#[derive(Clone)]
struct Presence {
    generation: String,
    status: PeerStatus,
}

#[derive(Clone)]
pub struct PeerSession(Arc<SessionInner>);

struct SessionInner {
    space: SpaceContext,
    /// This registration, which a message waiting for screening reaches
    /// once it is screened.
    this: Weak<SessionInner>,
    route: Route,
    /// The persistent agent this registration runs as.
    agent: Option<AgentId>,
    /// Notified as the hub's outcome mail for a commission this session's agent requested
    /// arrives.
    commission_finished: Event,
    state: Mutex<SessionState>,
    /// Declared after `state`, so its history clone closes before the last
    /// host drop joins the history writer.
    host: Arc<HostInner>,
}

struct SessionState {
    descriptor: PeerDescriptor,
    canonical_cwd: Option<PathBuf>,
    floor: InboundPolicy,
    inbound_override: Option<InboundPolicy>,
    handle: Option<String>,
    /// The name the session took from its title, which it keeps.
    derived_handle: Option<String>,
    claim: Option<HandleClaim>,
    /// Names Caudra gave the registration that sessions on other machines
    /// hold, which it never claims again.
    conflicted: HashSet<String>,
    open: bool,
    wakes_suppressed: bool,
    /// The hub-chained peer message the current turn took in last, which
    /// what the session sends next follows.
    cause: Option<MessageKey>,
    /// The chain of `cause`, which the session's spend is charged to.
    cause_chain: Option<String>,
    /// What the current turn spent so far, in micro-USD at list price.
    turn_micros: u64,
    epoch: u64,
    next_claim: u64,
    inbound_rate: usize,
    sender_rate: usize,
    publish_rate: usize,
    topics: Vec<String>,
    broadcasts: bool,
    /// Consumer groups whose work this session takes.
    groups: Vec<String>,
    work: Assignments,
    bytes: usize,
    inbox: VecDeque<InboxItem>,
    dedup: HashMap<String, DedupEntry>,
    outgoing: HashMap<String, Outgoing>,
    publications: HashMap<String, Publication>,
    published: VecDeque<Instant>,
    peer_names: NameTable<String>,
    message_names: NameTable<MessageIdentity>,
    arrivals: VecDeque<Arrival>,
    reviews: HashMap<String, u64>,
    ledger: Ledger,
    observer: Option<Arc<dyn MessageObserver>>,
    node: Arc<ArcSwapOption<String>>,
    /// Where the session's content screening comes from; none screens
    /// nothing, as with no decision engine.
    screener: Option<ScreenerSource>,
    /// Where the commission markers this registration writes are published.
    span_sink: Option<SpanSink>,
    /// Saves the memberships the hub's owner changes through the session's
    /// own persistence; none keeps them only while the registration lives.
    control_saver: Option<hub::ControlSaver>,
}

struct Arrival {
    at: Instant,
    /// The sending session, which outlives its routes, so a restart or a
    /// new script run resets neither its rate nor its duplicates.
    session: SessionId,
    text: [u8; 32],
}

/// A messaging name a session of this host holds, unique within the host.
struct HandleClaim {
    handle: String,
    /// Caudra named the session, not its user.
    derived: bool,
    /// The session answers to it only until its title names it.
    provisional: bool,
}

impl HandleClaim {
    fn chosen(handle: String) -> Self {
        Self {
            handle,
            derived: false,
            provisional: false,
        }
    }

    fn sourced(self, source: NameSource) -> Self {
        Self {
            derived: true,
            provisional: source != NameSource::Title,
            ..self
        }
    }
}

/// Where a messaging name Caudra gives a session comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameSource {
    Title,
    Worktree,
    Phrase,
}

/// How a message enters a session's inbox.
#[derive(Default)]
struct Entry {
    passive: bool,
    settlement: Option<MailSettlement>,
}

struct InboxItem {
    delivery: Delivery,
    origin: PeerMessageOrigin,
    bytes: usize,
    state: ItemState,
    approved_epoch: Option<u64>,
    /// Caught up from the history rather than sent to this session. It
    /// rides along with the next turn but never starts one.
    passive: bool,
    /// The hub's queue entry, which it keeps until this session settles it.
    settlement: Option<MailSettlement>,
    /// Why content screening holds it for the owner, until the owner
    /// releases it.
    screen_hold: Option<&'static str>,
}

impl InboxItem {
    fn observation(&self) -> Message {
        Message::peer_observation(self.delivery.text.clone(), self.origin.clone())
    }

    fn is_waiting(&self) -> bool {
        !self.passive && matches!(self.state, ItemState::Pending)
    }

    /// Whether `history` holds the observation this item became.
    fn saved_in(&self, history: &[HistoryItem]) -> bool {
        let observation = self.observation();
        history.iter().any(|saved| matches!(
            &saved.kind,
            HistoryItemKind::User { text, origin: UserOrigin::Observation, peer_event: Some(origin), .. }
                if Some(&**origin) == observation.peer_event.as_ref()
                    && Some(text.as_str()) == observation.first_text_content()
        ))
    }

    fn receipt(&self) -> SendReceipt {
        match &self.state {
            ItemState::Held(reason) => SendReceipt::new(
                STATUS_HELD,
                &self.delivery.message_id,
                Some(outward(reason)),
            ),
            ItemState::Screening => {
                SendReceipt::new(STATUS_QUEUED, &self.delivery.message_id, Some(SCREENING))
            }
            ItemState::Pending | ItemState::Claimed(_) | ItemState::Staged => {
                SendReceipt::new(STATUS_QUEUED, &self.delivery.message_id, None)
            }
        }
    }

    /// Whether this message, waiting for a turn, asks nothing of one because
    /// its sender marked it quiet.
    fn needs_nothing(&self) -> bool {
        matches!(self.state, ItemState::Pending) && !self.passive && self.delivery.quiet
    }

    fn observed(&self) -> ObservedMessage {
        let sender = &self.delivery.sender;
        let handle = self.origin.reply_target.clone();
        ObservedMessage {
            key: MessageKey::of(&self.delivery),
            audience: self.delivery.audience.clone(),
            sender: match (self.delivery.unanswerable(), &sender.hook) {
                (true, _) => ObservedSender::Script {
                    label: sender.name.clone(),
                },
                (false, Some(hook)) => ObservedSender::Hook {
                    handle,
                    hook: hook.clone(),
                },
                (false, None) => ObservedSender::Session { handle },
            },
            title: sender.name.clone(),
            cwd: sender.canonical_cwd.clone(),
            text: self.delivery.text.clone(),
            reply_to: self.origin.reply_to.clone(),
            thread: self.delivery.thread.as_ref().map(ThreadStamp::observed),
            held: matches!(self.state, ItemState::Held(_)),
            catch_up: self.passive,
            delivery: StoredDelivery {
                delivery: self.delivery.clone(),
                catch_up: self.passive,
            },
            commission: self
                .delivery
                .commission
                .as_ref()
                .and_then(CommissionTag::finished),
        }
    }

    fn held_summary(
        &self,
        epoch: u64,
        approval_blocker: Option<&str>,
    ) -> Option<HeldMessageSummary> {
        let ItemState::Held(reason) = &self.state else {
            return None;
        };
        Some(HeldMessageSummary {
            message_id: self.origin.message_id.clone(),
            sender_name: self.delivery.sender.name.clone(),
            sender_machine: self.origin.sender_machine.clone(),
            reply_target: self.origin.reply_target.clone(),
            external: self.origin.external,
            ingress_token: self.delivery.sender.ingress_token.clone(),
            external_hold: self.delivery.sender.external_hold,
            workspace: self.delivery.sender.canonical_cwd.clone(),
            mode: self.delivery.sender.mode.as_str().into(),
            audience: self.delivery.audience.clone(),
            reason: reason.clone(),
            epoch,
            approval_blocker: approval_blocker.map(str::to_owned),
            hub_queued: self.settlement.is_some(),
            screening: self.origin.screening.as_deref().cloned(),
        })
    }

    /// Whether content screening found it clean in a mode that screens.
    fn cleared(&self) -> bool {
        self.origin.screening.is_none()
    }
}

/// What the sender of a message held for `reason` learns.
fn outward(reason: &str) -> &str {
    if reason == HELD_SCREENED || reason == HELD_UNSCREENED {
        HELD_FOR_REVIEW
    } else {
        reason
    }
}

/// Where a send goes: `address` is what the hub routes, an `@alias` or a
/// route, and `route` the live registration it reaches, when known.
struct Destination {
    address: String,
    route: Option<String>,
}

impl Destination {
    fn route(route: &str) -> Self {
        Self {
            address: route.to_owned(),
            route: Some(route.to_owned()),
        }
    }

    fn reaches(&self, identity: &MessageIdentity) -> bool {
        identity.involves(&self.address)
            || self
                .route
                .as_deref()
                .is_some_and(|route| identity.involves(route))
    }

    fn recipients(&self) -> Vec<String> {
        let alias =
            (self.route.as_deref() != Some(self.address.as_str())).then(|| self.address.clone());
        self.route.iter().cloned().chain(alias).collect()
    }
}

/// Fails a send the hub refused because no machine ever showed its alias,
/// as one to a name no live session holds always did.
fn unknown_alias(receipt: SendReceipt) -> Result<SendReceipt, SendFailure> {
    if receipt.status == STATUS_REFUSED && receipt.reason.as_deref() == Some(UNKNOWN_HANDLE) {
        return Err(SendFailure::new(
            SendFailureKind::UnknownRecipient,
            UNKNOWN_HANDLE,
        ));
    }
    Ok(receipt)
}

#[derive(Clone, PartialEq, Eq)]
struct MessageIdentity {
    sender: String,
    message_id: String,
    /// Who this session's own message went to, so replies correlate after
    /// the retry record is gone. A publication keeps its frozen recipients,
    /// at most `max_fanout` of them.
    recipients: Vec<String>,
    /// Where the message went, so a thread reply to it names its topic.
    audience: PeerAudience,
}

impl MessageIdentity {
    fn involves(&self, peer: &str) -> bool {
        self.sender == peer || self.recipients.iter().any(|recipient| recipient == peer)
    }

    fn is(&self, sender: &str, message_id: &str) -> bool {
        self.sender == sender && self.message_id == message_id
    }

    fn key(&self) -> MessageKey {
        MessageKey {
            sender_route: self.sender.clone(),
            message_id: self.message_id.clone(),
        }
    }
}

/// Live names for one kind of peer identity. A full table evicts the least
/// recently used entry that no queued message cites. The evicted name is
/// retired for the rest of the registration, so a stale name can miss but
/// never reach a different identity. A retired name costs one hash.
struct NameTable<T> {
    live: HashMap<String, Named<T>>,
    retired: HashSet<u64>,
    capacity: usize,
    clock: u64,
}

struct Named<T> {
    value: T,
    used: u64,
}

/// A name for an identity: already bound, or fresh and not yet bound.
enum Name {
    Bound(String),
    Fresh(String),
}

/// The names a received message goes by, which bind only once it is kept.
struct Naming {
    sender: String,
    identity: MessageIdentity,
    alias: Option<Name>,
    name: Name,
    thread: Option<ThreadNames>,
}

/// The names of a thread reply's root and parent, which the receiver may
/// never have seen. A reply to the root has no parent of its own.
struct ThreadNames {
    root: (Name, MessageIdentity),
    parent: Option<(Name, MessageIdentity)>,
}

impl ThreadNames {
    fn parent(&self) -> &str {
        self.parent.as_ref().unwrap_or(&self.root).0.as_str()
    }
}

impl Naming {
    fn origin(
        &self,
        delivery: &Delivery,
        reply_to: Option<String>,
        assignment: Option<PeerAssignment>,
        sender_machine: Option<String>,
    ) -> PeerMessageOrigin {
        let reply_target = match &delivery.sender.handle {
            Some(handle) => handle_address(handle),
            None => self.alias.as_ref().map_or("", Name::as_str).to_owned(),
        };
        PeerMessageOrigin {
            message_id: self.name.as_str().to_owned(),
            audience: delivery.audience.clone(),
            sender_name: delivery.sender.name.clone(),
            sender_handle: delivery.sender.handle.clone(),
            reply_target,
            reply_to: reply_to.or_else(|| {
                self.thread
                    .as_ref()
                    .map(|thread| thread.parent().to_owned())
            }),
            external: delivery.unanswerable(),
            ingress: delivery.sender.ingress_token.is_some(),
            automation: delivery.sender.hook.clone(),
            assignment: assignment.map(Box::new),
            sender_machine,
            delivery: None,
            thread: delivery.chain.as_ref().map(|chain| {
                Box::new(PeerThread {
                    chain_id: chain.chain_id.clone(),
                    hop: chain.hop,
                })
            }),
            topic_thread: self
                .thread
                .as_ref()
                .map(|thread| thread.root.0.as_str().to_owned()),
            commission: delivery.commission.as_ref().map(CommissionTag::origin),
            screening: None,
        }
    }
}

impl Name {
    fn as_str(&self) -> &str {
        match self {
            Self::Bound(name) | Self::Fresh(name) => name,
        }
    }
}

enum ItemState {
    /// Waits for content screening, which no turn, observer or wake sees.
    Screening,
    Pending,
    Held(String),
    Claimed(u64),
    Staged,
}

struct DedupEntry {
    fingerprint: [u8; 32],
    /// When no retry or hub redelivery can present the message any more.
    expires_ms: u64,
    receipt: SendReceipt,
}

/// A message this session issued. A retry must repeat its content within
/// the retry window, under the session state it was issued in.
#[derive(Clone)]
struct Issued {
    fingerprint: [u8; 32],
    message_id: String,
    issued_ms: u64,
    epoch: u64,
    sender: Sender,
    cause: Option<MessageKey>,
    quiet: bool,
}

impl Issued {
    /// Whether a retry of `request` reuses this issue. A keyed retry this
    /// session can no longer vouch for goes to the hub, which knows it.
    fn reusable(
        &self,
        request: &RequestIdentity,
        fingerprint: &[u8; 32],
        epoch: u64,
    ) -> Result<bool, SendFailure> {
        match request {
            RequestIdentity::Call(_) => self.check_retry(fingerprint, epoch).map(|()| true),
            RequestIdentity::Key(_)
                if wall_ms() > self.issued_ms.saturating_add(REQUEST_RETENTION_MS) =>
            {
                Ok(false)
            }
            RequestIdentity::Key(_) if &self.fingerprint != fingerprint => {
                Err(SendFailure::new(SendFailureKind::Refused, REQUEST_CONFLICT))
            }
            RequestIdentity::Key(_) => {
                Ok(self.epoch == epoch && !retry_expired(self.issued_ms, wall_ms()))
            }
        }
    }

    fn check_retry(&self, fingerprint: &[u8; 32], epoch: u64) -> Result<(), SendFailure> {
        if &self.fingerprint != fingerprint {
            Err(SendFailure::invalid(REUSED_REQUEST))
        } else if self.epoch != epoch {
            Err(SendFailure::new(
                SendFailureKind::Refused,
                RETRY_INVALIDATED,
            ))
        } else if retry_expired(self.issued_ms, wall_ms()) {
            Err(SendFailure::invalid(RETRY_EXPIRED))
        } else {
            Ok(())
        }
    }
}

/// What makes two sends or publications one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestIdentity {
    /// A tool call: only this session recognizes a retry, within the retry
    /// window of the session state it was issued in.
    Call(String),
    /// A retry key the caller chose, which the hub keeps for a day.
    Key(String),
}

impl RequestIdentity {
    /// The request's entry in the session's retry tables, a retry key's
    /// apart for each hook, as the hub keeps it.
    fn entry(&self, origin: &SendOrigin) -> Result<String, SendFailure> {
        match self {
            Self::Call(id) if id.is_empty() || id.len() > MAX_CORRELATION_BYTES => {
                Err(SendFailure::invalid(INVALID_CORRELATION))
            }
            Self::Call(id) => Ok(id.clone()),
            Self::Key(key) => {
                check_request_key(key).map_err(SendFailure::invalid)?;
                Ok(match origin.hook() {
                    Some(name) => {
                        format!("{HOOK_ENTRY_PREFIX}{name}:{KEY_ENTRY_PREFIX}{key}")
                    }
                    None => format!("{KEY_ENTRY_PREFIX}{key}"),
                })
            }
        }
    }

    fn key(&self) -> Option<String> {
        match self {
            Self::Call(_) => None,
            Self::Key(key) => Some(key.clone()),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn call(id: &str) -> Self {
        Self::Call(id.to_owned())
    }
}

struct Outgoing {
    issued: Issued,
    receipt: Option<SendReceipt>,
}

/// A publication ready to go to the hub, issued at `epoch`, and when it
/// counted against the publish rate, if this attempt issued it.
struct Prepared {
    delivery: Delivery,
    epoch: u64,
    charged: Option<Instant>,
}

/// A publication this session issued. The hub keeps its audience, so a
/// retry reaches only the recipients whose outcome it does not know yet.
struct Publication {
    issued: Issued,
    audience: PeerAudience,
    /// The message a thread reply answers, which the hub resolves.
    parent: Option<MessageKey>,
    /// What the hub last answered.
    receipt: Option<PublishReceipt>,
}

impl Publication {
    fn delivery(&self, text: &str) -> Delivery {
        Delivery {
            message_id: self.issued.message_id.clone(),
            issued_ms: self.issued.issued_ms,
            target: String::new(),
            sender: self.issued.sender.clone(),
            text: text.to_owned(),
            reply_to: self.parent.as_ref().map(|parent| parent.message_id.clone()),
            reply_sender: self
                .parent
                .as_ref()
                .map(|parent| parent.sender_route.clone()),
            audience: self.audience.clone(),
            cause: self.issued.cause.clone(),
            chain: None,
            commission: None,
            thread: None,
            quiet: self.issued.quiet,
        }
    }

    /// The receipt the hub settled every recipient of, if it did.
    fn settled(&self) -> Option<&PublishReceipt> {
        self.receipt.as_ref().filter(|receipt| {
            receipt
                .recipients
                .iter()
                .all(|recipient| recipient.status != STATUS_UNKNOWN)
        })
    }
}

pub struct PeerClaim {
    session: PeerSession,
    claim_id: u64,
    messages: Vec<Message>,
    committed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Route {
    host: String,
    session: SessionId,
    generation: String,
}

impl Route {
    fn target(&self) -> String {
        format!(
            "{ROUTE_SCHEME}:{}:{}:{}",
            self.host, self.session, self.generation
        )
    }

    fn parse(target: &str) -> Result<Self, String> {
        if target.len() > MAX_TARGET_BYTES {
            return Err(INVALID_TARGET.into());
        }
        let parts: Vec<_> = target.split(':').collect();
        if parts.len() != 4
            || parts[0] != ROUTE_SCHEME
            || !(valid_token(parts[1]) || parts[1] == OWNER_HOST)
            || !valid_token(parts[3])
        {
            return Err(INVALID_TARGET.into());
        }
        Ok(Self {
            host: parts[1].to_owned(),
            session: parts[2].parse().map_err(|_| INVALID_TARGET.to_owned())?,
            generation: parts[3].to_owned(),
        })
    }
}

/// What a retry compares of `target`: a route without its generation, so a
/// retry after the recipient restarted is the same request, else `target`
/// as written.
fn retry_destination(target: &str) -> String {
    Route::parse(target).map_or_else(
        |_| target.to_owned(),
        |route| format!("{ROUTE_SCHEME}:{}:{}", route.host, route.session),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireMode {
    Build,
    Plan,
    ReadOnly,
}

impl From<&AgentMode> for WireMode {
    fn from(mode: &AgentMode) -> Self {
        match mode {
            AgentMode::Build => Self::Build,
            AgentMode::Plan(_) => Self::Plan,
            AgentMode::ReadOnly => Self::ReadOnly,
        }
    }
}

impl WireMode {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Plan => "plan",
            Self::ReadOnly => "read_only",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        [Self::Build, Self::Plan, Self::ReadOnly]
            .into_iter()
            .find(|mode| mode.as_str() == value)
    }
}

fn permission_name(mode: &PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "ask",
        PermissionMode::Auto => "auto",
        PermissionMode::Yolo => "yolo",
    }
}

fn parse_permission(value: &str) -> Option<PermissionMode> {
    [
        PermissionMode::Ask,
        PermissionMode::Auto,
        PermissionMode::Yolo,
    ]
    .into_iter()
    .find(|mode| permission_name(mode) == value)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sender {
    #[serde(skip)]
    viewer: Option<SpaceId>,
    route: Route,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    canonical_cwd: Option<PathBuf>,
    mode: WireMode,
    permission_mode: PermissionMode,
    /// A script outside every session. Its route reaches nothing, so no
    /// reply can follow; older peers refuse the unknown field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    external: bool,
    /// The hook that sent the message on its session's behalf. Older
    /// peers refuse the unknown field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hook: Option<String>,
    /// The machine the hub attests it sent from; none for a sender on this
    /// machine that reached it without the hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    node: Option<SenderNode>,
    /// The hub ingress token an external sender posted with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ingress_token: Option<String>,
    /// The hub holds this external message for review even under the
    /// inbound policy `accept`, as its ingress token asks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    external_hold: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    message_id: String,
    issued_ms: u64,
    target: String,
    sender: Sender,
    text: String,
    reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_sender: Option<String>,
    /// Omitted from direct messages, which every protocol 1 peer reads.
    /// Older peers refuse the unknown field rather than read a publication
    /// as a direct message.
    #[serde(default, skip_serializing_if = "PeerAudience::is_direct")]
    audience: PeerAudience,
    /// The peer message the sending session's turn took in, which the hub
    /// places this one after. The host sets it, never the model, and the
    /// hub clears it once it has placed the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cause: Option<MessageKey>,
    /// Where the hub placed the message in its chain of agent turns. The
    /// hub overwrites whatever a sender put here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chain: Option<ChainStamp>,
    /// The commission the hub attests this message carries. The hub
    /// overwrites whatever a sender put here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commission: Option<CommissionTag>,
    /// Where the hub placed this publication in a topic thread. The hub
    /// overwrites whatever a sender put here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<ThreadStamp>,
    /// The sender marked the message as needing nothing, so it goes to the
    /// message history without starting a turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    quiet: bool,
}

/// A thread reply's root and the message it answers, as the hub resolved
/// them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadStamp {
    root: MessageRef,
    parent: MessageRef,
    /// This copy went to the root's author, who may not subscribe to the
    /// topic and takes it all the same.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    root_author: bool,
}

impl ThreadStamp {
    fn new(thread: &MessageThread) -> Self {
        Self {
            root: thread.root.clone(),
            parent: thread.parent.clone(),
            root_author: false,
        }
    }

    fn history_entry(&self) -> MessageThread {
        MessageThread {
            root: self.root.clone(),
            parent: self.parent.clone(),
        }
    }

    fn observed(&self) -> ObservedThread {
        let key = |message: &MessageRef| MessageKey {
            sender_route: message.sender_route.clone(),
            message_id: message.message_id.clone(),
        };
        ObservedThread {
            root: key(&self.root),
            parent: key(&self.parent),
        }
    }

    fn is_valid(&self) -> bool {
        [&self.root, &self.parent].into_iter().all(|message| {
            Route::parse(&message.sender_route).is_ok()
                && message.message_id.len() <= MAX_CORRELATION_BYTES
        })
    }
}

impl Sender {
    fn is_owner(&self) -> bool {
        self.external && self.route.host == OWNER_HOST
    }

    /// Leaves of a sender in another space only the `name` its reader's space
    /// knows it by, if any.
    fn redact(&mut self, name: Option<String>) {
        self.name = name.unwrap_or_default();
        self.canonical_cwd = None;
        self.hook = None;
        // A node must still be present for the receiver to recognize hub-attested mail.
        if let Some(node) = &mut self.node {
            node.id.clear();
            node.label.clear();
        }
    }

    fn redacted(&self) -> bool {
        self.node.as_ref().is_some_and(|node| node.id.is_empty())
    }

    fn history_entry(&self) -> MessageSender {
        MessageSender {
            route: self.route.target(),
            session: if self.is_owner() {
                OWNER_SESSION.to_owned()
            } else {
                self.route.session.to_string()
            },
            name: self.name.clone(),
            handle: self.handle.clone(),
            cwd: self
                .canonical_cwd
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            mode: self.mode.as_str().into(),
            permission: permission_name(&self.permission_mode).into(),
            external: self.external,
            hook: self.hook.clone(),
            node: self.node.as_ref().map(|node| node.id.clone()),
            token: self.ingress_token.clone(),
            node_label: self.node.as_ref().map(|node| node.label.clone()),
            hold: self.external_hold,
            space: self.viewer,
        }
    }

    fn from_history(sender: &MessageSender) -> Option<Self> {
        Some(Self {
            route: Route::parse(&sender.route).ok()?,
            name: sender.name.clone(),
            handle: sender.handle.clone(),
            canonical_cwd: sender.cwd.as_ref().map(PathBuf::from),
            mode: WireMode::parse(&sender.mode)?,
            permission_mode: parse_permission(&sender.permission)?,
            external: sender.external,
            hook: sender.hook.clone(),
            // A message recorded before labels were kept still names its
            // machine, so it never reads as one from this machine.
            node: sender.node.clone().map(|id| SenderNode {
                label: sender.node_label.clone().unwrap_or_else(|| id.clone()),
                id,
            }),
            ingress_token: sender.token.clone(),
            viewer: Some(sender.space.unwrap_or(GENERAL)),
            external_hold: sender.hold,
        })
    }
}

/// What the hub's inbox shows of a delivery it queued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedSummary {
    pub sender_name: String,
    pub sender_handle: Option<String>,
    /// The machine the hub attested the sender on.
    pub sender_machine: Option<SenderNode>,
    /// Sent from outside every session: by a script, or a webhook when it
    /// posted with an ingress token.
    pub external: bool,
    pub webhook: bool,
    pub text: String,
    /// The topic whose thread the message replies in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_topic: Option<String>,
}

impl QueuedSummary {
    /// The summary of a delivery the hub queued as `delivery`, unless it no
    /// longer reads.
    pub fn of(delivery: &str) -> Option<Self> {
        let delivery: Delivery = serde_json::from_str(delivery).ok()?;
        let thread_topic = match (&delivery.thread, delivery.audience) {
            (Some(_), PeerAudience::Topic { topic }) => Some(topic),
            _ => None,
        };
        Some(Self {
            sender_name: delivery.sender.name,
            sender_handle: delivery.sender.handle,
            sender_machine: delivery.sender.node,
            external: delivery.sender.external,
            webhook: delivery.sender.ingress_token.is_some(),
            text: delivery.text,
            thread_topic,
        })
    }
}

impl Delivery {
    /// The record of this message the hub keeps, stamped with the hub's
    /// time `recorded_ms` so work it queues waits on the hub's clock alone.
    fn history_entry(&self, recorded_ms: u64) -> NewMessage {
        NewMessage {
            message_id: self.message_id.clone(),
            audience: match &self.audience {
                PeerAudience::Direct => MessageAudience::Direct,
                PeerAudience::Topic { topic } => MessageAudience::Topic(topic.clone()),
                PeerAudience::Broadcast => MessageAudience::Broadcast,
            },
            sender: self.sender.history_entry(),
            text: self.text.clone(),
            reply_to: self.reply_to.clone(),
            created_ms: recorded_ms,
            thread: self.thread.as_ref().map(ThreadStamp::history_entry),
        }
    }

    fn dedup_key(&self) -> String {
        MessageKey::of(self).to_string()
    }

    fn same_message(&self, other: &Self) -> bool {
        self.message_id == other.message_id && self.sender.route == other.sender.route
    }

    /// Whether nothing can reply to the sender: a script outside every
    /// session, or the hub relaying commission mail.
    fn unanswerable(&self) -> bool {
        (self.sender.external && !self.sender.is_owner())
            || self.commission.as_ref().is_some_and(CommissionTag::relayed)
    }

    /// A stored topic message as `target` would have received it live.
    fn from_history(stored: StoredMessage, target: &Route) -> Option<Self> {
        let message = stored.message;
        let MessageAudience::Topic(topic) = message.audience else {
            return None;
        };
        let topic = split_scoped(&topic).1.to_owned();
        let delivery = Self {
            message_id: message.message_id,
            issued_ms: message.created_ms,
            target: target.target(),
            sender: Sender::from_history(&message.sender)?,
            text: message.text,
            reply_to: None,
            reply_sender: None,
            audience: PeerAudience::Topic { topic },
            cause: None,
            chain: None,
            commission: None,
            thread: None,
            quiet: false,
        };
        delivery.has_valid_metadata().then_some(delivery)
    }

    fn has_valid_metadata(&self) -> bool {
        (message_id(&self.message_id).is_some() || valid_token(&self.message_id))
            && (valid_token(&self.sender.route.host) || self.sender.is_owner())
            && valid_token(&self.sender.route.generation)
            && !self.text.is_empty()
            && self.text.len() <= MAX_BODY_BYTES
            && self.sender.name.len() <= MAX_LABEL_BYTES
            && self.sender.handle.as_deref().is_none_or(|handle| {
                parse_handle_address(handle).is_ok_and(|parsed| parsed == handle)
            })
            && self
                .sender
                .canonical_cwd
                .as_ref()
                .is_none_or(|path| path.is_absolute() && path.as_os_str().len() <= MAX_PATH_BYTES)
            && self
                .reply_to
                .as_ref()
                .is_none_or(|value| value.len() <= MAX_CORRELATION_BYTES)
            && self
                .reply_sender
                .as_deref()
                .is_none_or(|sender| self.reply_to.is_some() && Route::parse(sender).is_ok())
            && self
                .audience
                .topic()
                .is_none_or(|topic| parse_topic(topic).is_ok())
            && (self.audience.is_direct() || self.reply_to.is_none())
            && (!self.sender.external
                || (self.reply_to.is_none()
                    && self.reply_sender.is_none()
                    && self.sender.handle.is_none()
                    && self.sender.hook.is_none()))
            && (self.sender.external
                || (self.sender.ingress_token.is_none() && !self.sender.external_hold))
            && self
                .sender
                .ingress_token
                .as_deref()
                .is_none_or(|token| token.len() <= MAX_LABEL_BYTES)
            && self.sender.hook.as_deref().is_none_or(is_valid_name)
            && self.cause.as_ref().is_none_or(|cause| {
                Route::parse(&cause.sender_route).is_ok()
                    && cause.message_id.len() <= MAX_CORRELATION_BYTES
            })
            && self.chain.as_ref().is_none_or(|chain| {
                !chain.chain_id.is_empty() && chain.chain_id.len() <= MAX_CHAIN_ID_BYTES
            })
            && self.thread.as_ref().is_none_or(|thread| {
                self.audience.topic().is_some() && !self.sender.external && thread.is_valid()
            })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn process_bytes() -> Arc<AtomicUsize> {
    PROCESS_BYTES
        .get_or_init(|| Arc::new(AtomicUsize::new(0)))
        .clone()
}

fn registrations() -> &'static Mutex<HashMap<SessionId, Weak<SessionInner>>> {
    REGISTRATIONS.get_or_init(Mutex::default)
}

fn token() -> Result<String, String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("Peer randomness unavailable: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn valid_token(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn valid_name(value: &str, words: usize) -> bool {
    value.len() <= MAX_TARGET_BYTES
        && value.split('-').count() == words
        && value
            .split('-')
            .all(|word| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_lowercase()))
}

/// Whether `value` is a messaging name spelled canonically, with its `peer_`
/// prefix, as the hub and rosters carry it.
fn valid_handle(value: &str) -> bool {
    value
        .parse::<PeerNameId>()
        .is_ok_and(|name| name.as_str() == value)
}

/// Whether `value` is a consumer group name: 1 to [`MAX_GROUP_BYTES`]
/// lowercase letters, digits and hyphens, starting with a letter or digit.
fn valid_label(value: &str) -> bool {
    value.len() <= MAX_GROUP_BYTES
        && value
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The canonical spelling of a unique messaging name, as `--name` and
/// `@name` spell it: bare input gains the `peer_` prefix.
pub fn parse_handle(value: &str) -> Result<String, String> {
    value
        .parse::<PeerNameId>()
        .map(PeerNameId::into_string)
        .map_err(|_| INVALID_HANDLE.into())
}

/// Validates a messaging name written with or without its `@`, alone or
/// with the agent a reclaimed name needs named, as `name#agt_...`.
pub fn parse_handle_address(value: &str) -> Result<String, String> {
    let value = value.strip_prefix(HANDLE_PREFIX).unwrap_or(value);
    let Some((handle, agent)) = value.split_once(AGENT_SEPARATOR) else {
        return parse_handle(value);
    };
    let handle = parse_handle(handle)?;
    agent
        .parse::<AgentId>()
        .ok()
        .filter(|parsed| parsed.to_string() == agent)
        .ok_or_else(|| INVALID_AGENT.to_owned())?;
    Ok(format!("{handle}{AGENT_SEPARATOR}{agent}"))
}

fn handle_in_use(handle: &str) -> String {
    format!("Messaging name {HANDLE_PREFIX}{handle} {HANDLE_IN_USE}")
}

/// The names a session without a free stored name tries, in order: those
/// its title `label` spells while it has a real one, else those the name of
/// its `worktree` spells, then those its id derives, for a title and a
/// worktree that spell nothing a name may hold.
fn derived_handles(
    label: Option<&str>,
    worktree: &str,
    session: SessionId,
) -> impl Iterator<Item = (String, NameSource)> + use<> {
    label
        .filter(|label| !is_default_title(label))
        .and_then(|label| spelled_handles(split_fork_title(label).0, NameSource::Title))
        .or_else(|| spelled_handles(worktree, NameSource::Worktree))
        .into_iter()
        .flatten()
        .chain(phrase_handles(session).map(|handle| (handle, NameSource::Phrase)))
}

/// The names `label` spells: its meaningful words cut to
/// [`MAX_DERIVED_BASE`], then the same numbered. `None` when it spells none.
fn spelled_handles(
    label: &str,
    source: NameSource,
) -> Option<impl Iterator<Item = (String, NameSource)> + use<>> {
    let candidates = DescriptiveIdCandidates::short(label, MAX_DERIVED_BASE)?;
    Some(
        candidates
            .take(MAX_NAME_ATTEMPTS)
            .filter_map(move |candidate| Some((parse_handle(&candidate).ok()?, source))),
    )
}

/// The names a session's id derives, the same on every run.
fn phrase_handles(session: SessionId) -> impl Iterator<Item = String> {
    (0..MAX_NAME_ATTEMPTS as u64).map(move |attempt| generated_handle(session, attempt))
}

fn generated_handle(session: SessionId, attempt: u64) -> String {
    let phrase = derived_phrase(
        HANDLE_DOMAIN,
        &[session.as_bytes().as_slice(), &attempt.to_be_bytes()].concat(),
    );
    format!("{}{PREFIX_SEPARATOR}{phrase}", PeerName::PREFIX)
}

fn words() -> Result<String, String> {
    random_task_id().map_err(|error| format!("Peer randomness unavailable: {error}"))
}

fn message_name() -> Result<String, String> {
    PeerMessageId::from_body(&words()?)
        .map(PeerMessageId::into_string)
        .map_err(|error| error.to_string())
}

fn peer_name() -> Result<String, String> {
    Ok(format!("{}-{}", words()?, words()?))
}

/// `value` as the message name it spells, with or without the prefix older
/// peers send it without.
fn message_id(value: &str) -> Option<PeerMessageId> {
    value
        .parse::<PeerMessageId>()
        .ok()
        .filter(|id| valid_name(id.body(), MESSAGE_WORDS))
}

impl<T> NameTable<T> {
    fn new(capacity: usize) -> Self {
        Self {
            live: HashMap::new(),
            retired: HashSet::new(),
            capacity,
            clock: 0,
        }
    }

    fn get(&mut self, name: &str) -> Option<&T> {
        let named = self.live.get_mut(name)?;
        self.clock += 1;
        named.used = self.clock;
        Some(&named.value)
    }

    fn find(&mut self, matches: impl Fn(&T) -> bool) -> Option<String> {
        let (name, named) = self
            .live
            .iter_mut()
            .find(|(_, named)| matches(&named.value))?;
        self.clock += 1;
        named.used = self.clock;
        Some(name.clone())
    }

    fn count(&self, matches: impl Fn(&T) -> bool) -> usize {
        self.live
            .values()
            .filter(|named| matches(&named.value))
            .count()
    }

    /// The bound name for `value`, or a fresh one the caller must bind.
    fn name<Q: ?Sized>(
        &mut self,
        value: &Q,
        preferred: Option<&str>,
        candidate: impl FnMut() -> Result<String, String>,
    ) -> Result<Name, String>
    where
        T: PartialEq<Q>,
    {
        match self.find(|known| known == value) {
            Some(name) => Ok(Name::Bound(name)),
            None => self.fresh(preferred, candidate).map(Name::Fresh),
        }
    }

    /// A name that is neither live nor retired.
    fn fresh(
        &self,
        preferred: Option<&str>,
        candidate: impl FnMut() -> Result<String, String>,
    ) -> Result<String, String> {
        self.fresh_besides(preferred, candidate, &[])
    }

    /// [`Self::fresh`], other than each of `taken`, which the caller binds
    /// along with it.
    fn fresh_besides(
        &self,
        preferred: Option<&str>,
        mut candidate: impl FnMut() -> Result<String, String>,
        taken: &[&str],
    ) -> Result<String, String> {
        let free = |name: &str| {
            !self.live.contains_key(name)
                && !self.retired.contains(&retired_key(name))
                && !taken.contains(&name)
        };
        if let Some(preferred) = preferred.filter(|name| free(name)) {
            return Ok(preferred.to_owned());
        }
        for _ in 0..MAX_NAME_ATTEMPTS {
            let name = candidate()?;
            if free(&name) {
                return Ok(name);
            }
        }
        Err(NAME_COLLISION.into())
    }

    /// Binds a name from [`Self::fresh`]. Queued messages cite at most a few
    /// names per item, far below capacity, so an unpinned entry is always
    /// there to evict.
    fn bind(&mut self, name: String, value: T, pinned: impl Fn(&str, &T) -> bool) {
        if self.live.len() >= self.capacity
            && !self.live.contains_key(&name)
            && let Some(evicted) = self
                .live
                .iter()
                .filter(|(name, named)| !pinned(name, &named.value))
                .min_by_key(|(_, named)| named.used)
                .map(|(name, _)| name.clone())
        {
            self.live.remove(&evicted);
            self.retired.insert(retired_key(&evicted));
        }
        self.clock += 1;
        self.live.insert(
            name,
            Named {
                value,
                used: self.clock,
            },
        );
    }
}

fn retired_key(name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

fn retry_expiry(issued_ms: u64) -> u64 {
    issued_ms.saturating_add(RETRY_WINDOW.as_millis() as u64)
}

/// Whether a retry may answer with a receipt of `status` instead of sending
/// again: not while the outcome is unknown, nor after a refusal a retry may
/// outlast, such as a first attempt still in flight.
fn settles(status: &str) -> bool {
    ![STATUS_UNKNOWN, STATUS_UNAVAILABLE, STATUS_RATE_LIMITED].contains(&status)
}

fn retry_expired(issued_ms: u64, now_ms: u64) -> bool {
    now_ms > retry_expiry(issued_ms)
}

/// Forgets identities no retry can still present, once the table is full.
fn has_retry_room<V>(
    table: &mut HashMap<String, V>,
    now_ms: u64,
    expires_ms: impl Fn(&V) -> u64,
) -> bool {
    if table.len() >= MAX_DEDUP {
        table.retain(|_, value| now_ms <= expires_ms(value));
    }
    table.len() < MAX_DEDUP
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn check_text(text: &str) -> Result<(), String> {
    if text.is_empty() || text.len() > MAX_BODY_BYTES {
        Err(INVALID_TEXT.into())
    } else {
        Ok(())
    }
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

fn digest(content: &impl Serialize) -> Result<[u8; 32], String> {
    Ok(Sha256::digest(serde_json::to_vec(content).map_err(|error| error.to_string())?).into())
}

fn check_publication(audience: &PeerAudience, text: &str) -> Result<(), String> {
    match audience {
        PeerAudience::Direct => return Err(DIRECT_PUBLICATION.into()),
        PeerAudience::Topic { topic } => {
            parse_topic(topic)?;
        }
        PeerAudience::Broadcast => {}
    }
    check_text(text)
}

/// Whether a session with these subscriptions consents to be addressed.
fn subscribed(audience: &PeerAudience, topics: &[String], broadcasts: bool) -> bool {
    match audience {
        PeerAudience::Direct => true,
        PeerAudience::Topic { topic } => {
            topics.iter().any(|pattern| pattern_matches(pattern, topic))
        }
        PeerAudience::Broadcast => broadcasts,
    }
}

/// The sessions `audience` reaches: the first `max_fanout`, and how many
/// more matched.
fn audience_members(
    peers: Vec<PeerInfo>,
    audience: &PeerAudience,
    max_fanout: usize,
) -> (Vec<PeerInfo>, usize) {
    let mut matching = peers
        .into_iter()
        .filter(|peer| subscribed(audience, &peer.topics, peer.broadcasts));
    let selected = matching.by_ref().take(max_fanout).collect();
    (selected, matching.count())
}

/// How many live sessions a publication may reach once `groups` consumer
/// groups take their share of `max_fanout`. Groups are never cut short, so
/// more of them than that refuses the publication.
/// The messages of a history answer that lists some.
fn recalled_messages(answer: HistoryAnswer) -> Option<Vec<StoredMessage>> {
    match answer {
        HistoryAnswer::Messages { messages, .. } => Some(messages),
        _ => None,
    }
}

/// A page size as a history read asks for it.
fn page_limit(limit: usize) -> u32 {
    u32::try_from(limit).unwrap_or(u32::MAX)
}

fn recipient_room(groups: usize, max_fanout: usize) -> Result<usize, String> {
    max_fanout.checked_sub(groups).ok_or_else(|| {
        format!(
            "The topic feeds {groups} consumer groups, more than the {max_fanout} destinations one publication may reach"
        )
    })
}

/// Forgets the messaging names more than one of `peers` advertises: such a
/// name reaches none of them, so they are addressed by word target instead.
fn forget_shared_handles(peers: &mut [PeerInfo]) {
    let mut seen = HashSet::new();
    let shared: HashSet<_> = peers
        .iter()
        .filter_map(|peer| peer.handle.clone())
        .filter(|handle| !seen.insert(handle.clone()))
        .collect();
    for peer in peers {
        peer.handle
            .take_if(|handle| shared.contains(handle.as_str()));
    }
}

/// The one live session holding the messaging name `handle`.
fn holder(peers: Vec<PeerInfo>, handle: &str) -> Result<PeerInfo, String> {
    let mut holders = peers
        .into_iter()
        .filter(|peer| peer.handle.as_deref() == Some(handle));
    let holder = holders.next().ok_or(UNKNOWN_HANDLE)?;
    if holders.next().is_some() {
        return Err(AMBIGUOUS_HANDLE.into());
    }
    Ok(holder)
}

fn peer_audience(audience: MessageAudience) -> PeerAudience {
    match audience {
        MessageAudience::Direct => PeerAudience::Direct,
        MessageAudience::Topic(topic) => PeerAudience::Topic { topic },
        MessageAudience::Broadcast => PeerAudience::Broadcast,
    }
}

fn validate_descriptor(descriptor: &PeerDescriptor) -> Result<(), String> {
    if descriptor.name.len() > MAX_LABEL_BYTES || descriptor.cwd.as_os_str().len() > MAX_PATH_BYTES
    {
        return Err("Peer name or workspace path exceeds the metadata limit".into());
    }
    Ok(())
}

/// Whether `auto` admits `sender` without review: one owner links every
/// agent session to the hub, so any session the hub attests qualifies, on
/// any machine. A script or a machine's ingress runs outside every session,
/// and a ReadOnly session sends nothing.
fn attested_session(sender: &Sender) -> bool {
    !sender.external
        && sender.ingress_token.is_none()
        && !sender.external_hold
        && sender.mode != WireMode::ReadOnly
}

/// Whether `auto` reads a stored message from `sender` in the history.
fn automatically_readable(sender: &MessageSender) -> bool {
    Sender::from_history(sender).is_some_and(|sender| attested_session(&sender))
}

/// Why an inbound policy keeps what a sender sent from reaching the session
/// on its own, as a message or as consumer-group work.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyHold {
    /// `hold` and `refuse` admit nothing on their own.
    Policy,
    /// `auto` admits only agent sessions, never a script.
    Script,
}

impl PolicyHold {
    fn reason(&self) -> &'static str {
        match self {
            Self::Policy => HELD_POLICY,
            Self::Script => HELD_EXTERNAL,
        }
    }
}

/// Why `inbound` holds what `sender` sent for review, if it does. `auto`
/// admits a script or webhook once content screening `cleared` its text,
/// unless its ingress token holds everything.
fn policy_hold(inbound: &InboundPolicy, sender: &Sender, cleared: bool) -> Option<PolicyHold> {
    match inbound {
        InboundPolicy::Accept if sender.external_hold => Some(PolicyHold::Script),
        InboundPolicy::Accept => None,
        InboundPolicy::Hold | InboundPolicy::Refuse => Some(PolicyHold::Policy),
        InboundPolicy::Auto if attested_session(sender) => None,
        InboundPolicy::Auto
            if cleared && !sender.external_hold && sender.mode != WireMode::ReadOnly =>
        {
            None
        }
        InboundPolicy::Auto => Some(PolicyHold::Script),
    }
}

/// `controls` with what `agent`'s revision sets in place of the stored
/// inbound policy and name.
fn agent_controls(controls: Option<StoredPeerControls>, agent: &PeerAgent) -> StoredPeerControls {
    let mut controls = controls.unwrap_or_default();
    if let Some(inbound) = &agent.inbound {
        controls.inbound = Some(inbound.clone());
    }
    if let Some(alias) = &agent.alias {
        controls.handle = Some(alias.clone());
    }
    controls
}

fn stored_policy(policy: &InboundPolicy) -> StoredInboundPolicy {
    match policy {
        InboundPolicy::Accept => StoredInboundPolicy::Accept,
        InboundPolicy::Auto => StoredInboundPolicy::Auto,
        InboundPolicy::Hold => StoredInboundPolicy::Hold,
        InboundPolicy::Refuse => StoredInboundPolicy::Refuse,
    }
}

fn inbound_policy(policy: &StoredInboundPolicy) -> InboundPolicy {
    match policy {
        StoredInboundPolicy::Accept => InboundPolicy::Accept,
        StoredInboundPolicy::Auto => InboundPolicy::Auto,
        StoredInboundPolicy::Hold => InboundPolicy::Hold,
        StoredInboundPolicy::Refuse => InboundPolicy::Refuse,
    }
}

impl PeerHost {
    /// Starts messaging with the journal in the process's state directory.
    pub fn start() -> Result<Self, String> {
        let state = StateDir::resolve().map_err(|error| error.to_string())?;
        Self::new(process_bytes(), Some(state))
    }

    /// Without a state directory, still list sessions for take-over if possible.
    pub fn start_listed() -> Result<Option<Self>, String> {
        match StateDir::resolve() {
            Ok(state) => return Self::new(process_bytes(), Some(state)).map(Some),
            Err(error) => warn!(%error, "agent messaging unavailable"),
        }
        let listed = Self::new(process_bytes(), None);
        Ok(listed
            .inspect_err(|error| warn!(%error, "sessions not listed for take-over"))
            .ok())
    }

    /// A host that takes messages when it has the state directory `state`,
    /// whose database journals the hub mail it takes.
    fn new(bytes: Arc<AtomicUsize>, state: Option<StateDir>) -> Result<Self, String> {
        let messaging = state.is_some();
        let screener = Arc::new(Screener::default());
        let journal = Journal::new(state);
        Ok(Self(Arc::new(HostInner {
            incarnation: token()?,
            messaging,
            sessions: Mutex::default(),
            presences: Mutex::default(),
            reserved: Mutex::default(),
            bytes,
            changed: Event::new(),
            releases: Mutex::default(),
            mail: Mutex::default(),
            #[cfg(debug_assertions)]
            hub_history: Mutex::default(),
            node: Arc::default(),
            settlements: Settlements::new(Arc::clone(&journal)),
            spends: Spends::new(journal),
            _screeners: if messaging {
                Screener::start(&screener)
            } else {
                Vec::new()
            },
            screener,
        })))
    }

    /// Links hosts started in one directory to one in-memory hub, which
    /// keeps its message history under `directory`, as one machine's hosts
    /// share the hub of its `caudra serve`.
    #[cfg(debug_assertions)]
    pub fn start_in(directory: PathBuf, bytes: Arc<AtomicUsize>) -> Result<Self, String> {
        let hub = hub::loopback(&directory)?;
        let host = Self::unlinked_in(directory, bytes)?;
        hub::attach_local(&hub, &host)?;
        Ok(host)
    }

    /// [`Self::start_in`] without the in-memory hub, so it messages only once
    /// a hub links to it.
    #[cfg(debug_assertions)]
    pub fn unlinked_in(directory: PathBuf, bytes: Arc<AtomicUsize>) -> Result<Self, String> {
        Self::new(bytes, Some(Self::test_state(&directory)))
    }

    /// Where a host [`Self::start_in`] `directory` keeps its history and
    /// journal, which a session writer saving with it must share.
    #[cfg(debug_assertions)]
    pub fn test_state(directory: &Path) -> StateDir {
        StateDir::from_path(directory.join(TEST_HISTORY_DIRECTORY))
    }

    /// A build-mode session in `cwd` the hub granted `handle`.
    #[cfg(all(test, unix))]
    pub(crate) async fn named(&self, cwd: &Path, handle: &str) -> PeerSession {
        self.named_in(cwd, handle, SpaceContext::detached()).await
    }

    /// [`Self::named`] in `space`.
    #[cfg(all(test, unix))]
    pub(crate) async fn named_in(
        &self,
        cwd: &Path,
        handle: &str,
        space: SpaceContext,
    ) -> PeerSession {
        let session_id = SessionId::generate();
        self.reserve_in(session_id, handle, space.held().space())
            .await
            .unwrap();
        let session = self
            .register_in(
                PeerDescriptor {
                    session_id,
                    name: handle.into(),
                    cwd: cwd.to_owned(),
                    mode: AgentMode::Build,
                    permission_mode: PermissionMode::Ask,
                    inbound: InboundPolicy::Auto,
                    blocked: false,
                    busy: false,
                },
                &MessagingConfig::default(),
                Some(StoredPeerControls {
                    handle: Some(handle.into()),
                    ..StoredPeerControls::default()
                }),
                None,
                None,
                space,
            )
            .unwrap();
        session.claim_handle().unwrap();
        session
    }

    /// A host that lists sessions but takes no messages.
    #[cfg(debug_assertions)]
    pub fn listed() -> Result<Self, String> {
        Self::new(Arc::new(AtomicUsize::new(0)), None)
    }

    /// Whether this host takes and sends messages, rather than only knowing
    /// which sessions it holds.
    pub fn messaging(&self) -> bool {
        self.0.messaging
    }

    /// Lists `session` as held by this process until the presence drops,
    /// once [`PeerPresence::report`] says what it does.
    pub fn show(&self, session: SessionId) -> Result<PeerPresence, String> {
        Ok(PeerPresence {
            host: Arc::clone(&self.0),
            session,
            generation: token()?,
            listed: None,
        })
    }

    pub fn register(&self, descriptor: PeerDescriptor) -> Result<PeerSession, String> {
        self.register_with_controls(descriptor, &MessagingConfig::default(), None)
    }

    pub fn register_with_controls(
        &self,
        descriptor: PeerDescriptor,
        messaging: &MessagingConfig,
        controls: Option<StoredPeerControls>,
    ) -> Result<PeerSession, String> {
        self.register_as(
            descriptor,
            messaging,
            controls,
            None,
            None,
            SpaceContext::detached(),
        )
    }

    /// [`Self::register_with_controls`], or [`Self::register_agent`] for
    /// `agent`, for a session that screens what it receives through
    /// `screener` from the moment it registers.
    #[cfg(all(test, unix))]
    pub(crate) fn register_screened(
        &self,
        descriptor: PeerDescriptor,
        messaging: &MessagingConfig,
        controls: Option<StoredPeerControls>,
        agent: Option<&PeerAgent>,
        screener: ScreenerSource,
    ) -> Result<PeerSession, String> {
        self.register_in(
            descriptor,
            messaging,
            controls,
            agent,
            Some(screener),
            SpaceContext::detached(),
        )
    }

    pub(crate) fn register_in(
        &self,
        descriptor: PeerDescriptor,
        messaging: &MessagingConfig,
        controls: Option<StoredPeerControls>,
        agent: Option<&PeerAgent>,
        screener: Option<ScreenerSource>,
        space: SpaceContext,
    ) -> Result<PeerSession, String> {
        let Some(agent) = agent else {
            return self.register_as(descriptor, messaging, controls, None, screener, space);
        };
        let controls = agent_controls(controls, agent);
        self.register_as(
            descriptor,
            messaging,
            Some(controls),
            Some(agent.id),
            screener,
            space,
        )
    }

    /// [`Self::register_with_controls`] for a session that runs as the
    /// persistent `agent` in `space`, which the hub matches its wakes and
    /// queued mail to. The inbound policy the agent's revision sets replaces
    /// the stored one, and the agent's alias the stored name.
    pub fn register_agent(
        &self,
        descriptor: PeerDescriptor,
        messaging: &MessagingConfig,
        controls: Option<StoredPeerControls>,
        agent: &PeerAgent,
        space: SpaceContext,
    ) -> Result<PeerSession, String> {
        self.register_in(descriptor, messaging, controls, Some(agent), None, space)
    }

    fn register_as(
        &self,
        mut descriptor: PeerDescriptor,
        messaging: &MessagingConfig,
        controls: Option<StoredPeerControls>,
        agent: Option<AgentId>,
        screener: Option<ScreenerSource>,
        space: SpaceContext,
    ) -> Result<PeerSession, String> {
        if !self.0.messaging {
            return Err(MESSAGING_OFF.into());
        }
        space.current().map_err(|error| error.to_string())?;
        validate_descriptor(&descriptor)?;
        let floor = messaging
            .project_inbound
            .clone()
            .unwrap_or(InboundPolicy::Accept);
        let controls = controls.unwrap_or_default();
        validate_patterns(&controls.topics)?;
        check_memberships(&controls.groups)?;
        let inbound_override = controls
            .inbound
            .as_ref()
            .map(|policy| inbound_policy(policy).max(floor.clone()));
        descriptor.inbound = inbound_override
            .clone()
            .unwrap_or(descriptor.inbound)
            .max(floor.clone());
        let mut registry = lock(registrations());
        registry.retain(|_, session| session.strong_count() > 0);
        if registry
            .get(&descriptor.session_id)
            .and_then(Weak::upgrade)
            .is_some_and(|session| lock(&session.state).open)
        {
            return Err("This session already has a live peer registration".into());
        }
        let mut sessions = lock(&self.0.sessions);
        sessions.retain(|_, session| {
            session
                .upgrade()
                .is_some_and(|session| lock(&session.state).open)
        });
        if sessions.len() >= MAX_SESSIONS {
            return Err("Process peer registration limit reached".into());
        }
        if agent.is_some()
            && sessions
                .values()
                .filter_map(Weak::upgrade)
                .any(|session| session.agent == agent)
        {
            return Err(AGENT_REGISTERED.into());
        }
        let id = descriptor.session_id;
        let route = Route {
            host: self.0.incarnation.clone(),
            session: id,
            generation: token()?,
        };
        let session = Arc::new_cyclic(|this| SessionInner {
            space,
            this: Weak::clone(this),
            host: self.0.clone(),
            agent,
            commission_finished: Event::new(),
            state: Mutex::new(SessionState {
                canonical_cwd: descriptor.cwd.canonicalize().ok(),
                floor,
                inbound_override,
                handle: controls.handle,
                derived_handle: controls.derived_handle,
                claim: None,
                conflicted: HashSet::new(),
                descriptor,
                open: true,
                wakes_suppressed: false,
                cause: None,
                cause_chain: None,
                turn_micros: 0,
                epoch: 0,
                next_claim: 0,
                inbound_rate: messaging.inbound_per_minute,
                sender_rate: messaging.sender_per_minute,
                publish_rate: messaging.publish_per_minute,
                topics: controls.topics,
                broadcasts: controls.broadcasts,
                groups: controls.groups,
                work: Assignments::default(),
                bytes: 0,
                inbox: VecDeque::new(),
                dedup: HashMap::new(),
                outgoing: HashMap::new(),
                publications: HashMap::new(),
                published: VecDeque::new(),
                peer_names: NameTable::new(MAX_PEER_NAMES),
                message_names: NameTable::new(MAX_MESSAGE_NAMES),
                arrivals: VecDeque::new(),
                reviews: HashMap::new(),
                ledger: Ledger::new(&self.0, &route),
                observer: None,
                node: Arc::clone(&self.0.node),
                screener,
                span_sink: None,
                control_saver: None,
            }),
            route,
        });
        sessions.insert(id, Arc::downgrade(&session));
        registry.insert(id, Arc::downgrade(&session));
        drop((sessions, registry));
        if let Some(agent) = agent {
            self.0.settlements.adopt(agent);
        }
        self.0.changed.notify(usize::MAX);
        Ok(PeerSession(session))
    }

    pub fn notified(&self) -> impl Future<Output = ()> + Send + 'static {
        self.0.changed.listen()
    }

    /// What other processes of this user ask this one to let go of: a
    /// session this host lists, which the asker then takes over. Until a
    /// loop takes them, which only a terminal does, an asker is told this
    /// process cannot be asked; a later take replaces the earlier one.
    pub fn take_releases(&self) -> flume::Receiver<ReleaseRequest> {
        let (requests, releases) = flume::bounded(MAX_RELEASES);
        *lock(&self.0.releases) = Some(requests);
        releases
    }

    /// Hands `request`, a take-over of a session this host lists, to the
    /// loop that hears [`Self::take_releases`], or says why it cannot.
    pub fn hand_release(&self, request: ReleaseRequest) -> Result<(), &'static str> {
        self.0.hand_release(request)
    }

    /// Claims `handle` for `session` before it registers, so a conflict can stop
    /// startup. The session's [`PeerSession::claim_handle`] takes the claim over.
    pub async fn reserve_handle(&self, session: SessionId, handle: &str) -> Result<(), String> {
        self.reserve_in(session, handle, GENERAL).await
    }

    pub async fn reserve_in(
        &self,
        session: SessionId,
        handle: &str,
        space: SpaceId,
    ) -> Result<(), String> {
        let handle = &parse_handle(handle)?;
        let refusal = match self.0.mail() {
            Some((link, _)) => link.claim(session, handle.clone(), space).await.err(),
            None => None,
        };
        if refusal.is_none()
            && let Some(claim) = self.0.claim(session, handle, space)?
        {
            lock(&self.0.reserved).insert(session, (space, claim));
            return Ok(());
        }
        let holder = self
            .0
            .discover(session, space)
            .await
            .ok()
            .and_then(|directory| {
                directory
                    .peers
                    .into_iter()
                    .find(|peer| peer.handle.as_deref() == Some(handle))
            });
        Err(match (holder, refusal) {
            (Some(peer), _) => format!(
                "Messaging name {HANDLE_PREFIX}{handle} is in use by {:?} in {:?}",
                peer.name, peer.cwd
            ),
            (None, Some(refusal)) => format!("{}; {refusal}", handle_in_use(handle)),
            (None, None) => handle_in_use(handle),
        })
    }

    /// Sends and discovers through `link` from now on, in place of any
    /// earlier link, and keeps its hub told which sessions this host has.
    pub fn attach_mail(&self, link: Arc<dyn MailLink>) {
        self.0.node.store(Some(Arc::new(link.node().id.clone())));
        let pushing = (!link.reads_roster()).then(|| {
            let pushed = Arc::new(RosterPush::default());
            let task = smol::spawn(push_rosters(
                Arc::downgrade(&self.0),
                Arc::clone(&link),
                Arc::clone(&pushed),
            ));
            (pushed, task)
        });
        let settling = smol::spawn(settle_through(
            Arc::clone(&self.0.settlements),
            Arc::clone(&link),
        ));
        let reporting = smol::spawn(report_through(
            Arc::clone(&self.0.spends),
            Arc::clone(&link),
        ));
        let replaced = lock(&self.0.mail).replace(Attached {
            link,
            pushing,
            _settling: settling,
            _reporting: reporting,
        });
        drop(replaced);
        self.0.changed.notify(usize::MAX);
    }

    /// The link this host sends through, for a test that takes it away and gives it back.
    #[cfg(all(test, unix))]
    pub(crate) fn mail_link(&self) -> Option<Arc<dyn MailLink>> {
        lock(&self.0.mail)
            .as_ref()
            .map(|attached| Arc::clone(&attached.link))
    }

    /// Stops sending through `link`, unless another link replaced it.
    pub fn detach_mail(&self, link: &Arc<dyn MailLink>) {
        let detached = lock(&self.0.mail).take_if(|attached| {
            Arc::as_ptr(&attached.link).cast::<()>() == Arc::as_ptr(link).cast::<()>()
        });
        if detached.is_some() {
            drop(detached);
            self.0.changed.notify(usize::MAX);
        }
    }

    /// The first frame a mail channel for this host sends.
    pub fn mail_hello(&self) -> MailFrame {
        MailFrame::Hello {
            host: self.0.incarnation.clone(),
        }
    }

    /// The sessions of this host that take messages, as its hub lists them.
    pub fn mail_roster(&self) -> Vec<PeerInfo> {
        self.0.mail_roster()
    }

    /// Takes a delivery the hub hands this host and answers its receipt.
    /// Mail the hub queued comes with `queued_until_ms`, when its queue drops
    /// it, and with the `settlement` it waits for once a conversation took
    /// the message in. A redelivery the journal recorded is settled again
    /// rather than taken twice. Blocks on the journal for queued mail.
    pub fn receive_mail(
        &self,
        delivery: Delivery,
        queued_until_ms: Option<u64>,
        settlement: Option<MailSettlement>,
    ) -> SendReceipt {
        let message_id = delivery.message_id.clone();
        if delivery.sender.node.is_none() {
            return SendReceipt::new(STATUS_REFUSED, &message_id, Some(hub::NOT_ATTESTED));
        }
        self.0
            .accept(delivery, queued_until_ms, settlement)
            .unwrap_or_else(|reason| SendReceipt::new(STATUS_REFUSED, &message_id, Some(&reason)))
    }

    /// The review of the hub-queued message `message_id` that `session`
    /// holds, for the hub's owner to decide.
    pub fn review_hub_held(
        &self,
        session: SessionId,
        message_id: &str,
    ) -> Result<HeldReview, String> {
        let review = self.registered(session)?.review_held(message_id)?;
        if !review.summary.hub_queued {
            return Err(NOT_HELD.into());
        }
        Ok(review)
    }

    /// Decides the held message of `token`, a review of
    /// [`PeerHost::review_hub_held`], under `session`'s inbound policy.
    pub fn decide_hub_held(
        &self,
        session: SessionId,
        token: &PeerReviewToken,
        decision: PeerDecision,
    ) -> Result<PeerDecisionResult, String> {
        self.registered(session)?.decide_held(token, decision)
    }

    /// Moves `session` off `handle`, which a session on another machine
    /// holds, as [`PeerSession::yield_handle`] does.
    pub(super) fn yield_handle(
        &self,
        session: SessionId,
        handle: &str,
    ) -> Result<Option<String>, String> {
        self.registered(session)?.yield_handle(handle)
    }

    fn registered(&self, session: SessionId) -> Result<PeerSession, String> {
        lock(&self.0.sessions)
            .get(&session)
            .and_then(Weak::upgrade)
            .filter(|session| lock(&session.state).open)
            .map(PeerSession)
            .ok_or_else(|| NO_PEER.into())
    }

    pub fn downgrade(&self) -> WeakPeerHost {
        WeakPeerHost(Arc::downgrade(&self.0))
    }
}

impl WeakPeerHost {
    pub fn upgrade(&self) -> Option<PeerHost> {
        self.0.upgrade().map(PeerHost)
    }
}

/// Tells the hub this host's roster whenever it changes, and within
/// [`ROSTER_RESCAN`] where another process changed it.
async fn push_rosters(host: Weak<HostInner>, link: Arc<dyn MailLink>, pushed: Arc<RosterPush>) {
    loop {
        let Some(changed) = host.upgrade().map(|host| host.changed.listen()) else {
            return;
        };
        push_roster(&host, link.as_ref(), &pushed).await;
        let rescan = async {
            Timer::after(ROSTER_RESCAN).await;
        };
        future::or(changed, rescan).await;
    }
}

/// Tells the hub the roster of `host` unless it heard it last.
async fn push_roster(host: &Weak<HostInner>, link: &dyn MailLink, pushed: &RosterPush) {
    let mut last = pushed.0.lock().await;
    let Some(peers) = host.upgrade().map(|host| host.mail_roster()) else {
        return;
    };
    if last.as_ref() != Some(&peers) {
        link.roster(peers.clone()).await;
        *last = Some(peers);
    }
}

impl PeerPresence {
    pub fn session_id(&self) -> SessionId {
        self.session
    }

    /// Lists the session doing `status`. Reporting what is already listed
    /// only compares: it allocates nothing and takes no lock.
    pub fn report(&mut self, status: PeerStatus) {
        if self
            .listed
            .as_ref()
            .is_some_and(|listed| listed.status == status)
        {
            return;
        }
        let presence = Presence {
            generation: self.generation.clone(),
            status,
        };
        lock(&self.host.presences).insert(self.session, presence.clone());
        self.listed = Some(presence);
    }

    fn withdraw(&self, presences: &mut HashMap<SessionId, Presence>) {
        if presences
            .get(&self.session)
            .is_some_and(|listed| listed.generation == self.generation)
        {
            presences.remove(&self.session);
        }
    }
}

impl Drop for PeerPresence {
    fn drop(&mut self) {
        self.withdraw(&mut lock(&self.host.presences));
    }
}

impl PeerSession {
    pub fn lookup(id: SessionId) -> Option<Self> {
        let session = lock(registrations()).get(&id).and_then(Weak::upgrade)?;
        let open = lock(&session.state).open;
        open.then_some(Self(session))
    }

    pub fn session_id(&self) -> SessionId {
        self.0.route.session
    }

    /// Whether `other` is this very registration rather than another of the same session.
    pub fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Resolves once anything of the host this session registered with changes, as
    /// [`PeerHost::notified`] does.
    pub fn notified(&self) -> impl Future<Output = ()> + Send + 'static {
        self.0.host.changed.listen()
    }

    /// Resolves once the hub's outcome mail for any commission this session's agent requested
    /// reaches this registration.
    pub fn commission_finished(&self) -> impl Future<Output = ()> + Send + 'static {
        self.0.commission_finished.listen()
    }

    /// Holds the writer of the history of the in-process hub this session's
    /// host is linked to until the returned sender drops.
    #[cfg(debug_assertions)]
    pub fn hold_history(&self) -> flume::Sender<Infallible> {
        self.0.host.hub_history().hold()
    }

    pub fn descriptor(&self) -> PeerDescriptor {
        lock(&self.0.state).descriptor.clone()
    }

    pub fn controls(&self) -> StoredPeerControls {
        let state = lock(&self.0.state);
        StoredPeerControls {
            inbound: state.inbound_override.as_ref().map(stored_policy),
            handle: state.handle.clone(),
            derived_handle: state.derived_handle.clone(),
            topics: state.topics.clone(),
            broadcasts: state.broadcasts,
            groups: state.groups.clone(),
        }
    }

    /// Publishers select recipients from discovery, so one that has not
    /// rediscovered may still address this session; it then refuses what it
    /// no longer subscribes to.
    pub fn set_subscriptions(&self, topics: Vec<String>, broadcasts: bool) -> Result<(), String> {
        validate_patterns(&topics)?;
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        state.topics = topics;
        state.broadcasts = broadcasts;
        self.0.host.changed.notify(usize::MAX);
        Ok(())
    }

    /// Claims the messaging name this registration answers to: the stored
    /// name from `--name` while no other live session holds it, else the
    /// name the session took from its title while free, else the first free
    /// name its title, its worktree or its id spells. A stored name passed
    /// over stays stored, so a later registration reclaims it once it is
    /// free, and the error names the one the session answers to meanwhile.
    /// The first name the session's title gives it is stored and kept.
    pub fn claim_handle(&self) -> Result<(), String> {
        let (chosen, derived, label, cwd) = {
            let state = lock(&self.0.state);
            state.ensure_open()?;
            if state.claim.is_some() {
                return Ok(());
            }
            (
                state.handle.clone(),
                state.derived_handle.clone(),
                state.descriptor.name.clone(),
                state.descriptor.cwd.clone(),
            )
        };
        let session = self.session_id();
        let space = self
            .0
            .space
            .current()
            .map_err(|error| error.to_string())?
            .space();
        let stored = [(chosen, None), (derived, Some(NameSource::Title))];
        let mut passed_over = None;
        let mut claimed = None;
        for (handle, source) in stored
            .into_iter()
            .filter_map(|(handle, source)| Some((handle?, source)))
        {
            match self.0.host.claim(session, &handle, space) {
                Ok(Some(claim)) => {
                    claimed = Some(match source {
                        Some(source) => claim.sourced(source),
                        None => claim,
                    });
                    break;
                }
                Ok(None) => passed_over = passed_over.or_else(|| Some(handle_in_use(&handle))),
                Err(error) => passed_over = passed_over.or(Some(error)),
            }
        }
        let claim = match claimed {
            Some(claim) => claim,
            None => {
                match derived_handles(Some(&label), &project_label(&cwd), session).find_map(
                    |(handle, source)| {
                        self.0
                            .host
                            .claim(session, &handle, space)
                            .map(|claim| claim.map(|claim| claim.sourced(source)))
                            .transpose()
                    },
                ) {
                    Some(Ok(claim)) => claim,
                    Some(Err(error)) => return Err(format!("{error}; {UNNAMED}")),
                    None => return Err(format!("{NAME_COLLISION}; {UNNAMED}")),
                }
            }
        };
        let address = handle_address(&claim.handle);
        self.hold(claim)?;
        match passed_over {
            Some(reason) => Err(format!("{reason}; {ANSWERS_TO} {address} {UNTIL_RESUMED}")),
            None => Ok(()),
        }
    }

    /// Answers to a name the session's real title `label` spells in place
    /// of the one its worktree or its id gave it, and keeps it from then on.
    /// Nothing changes for a session that holds a name its user chose or its
    /// title already gave it.
    pub fn adopt_title(&self, label: &str) -> Result<(), String> {
        let current = {
            let state = lock(&self.0.state);
            let provisional = state.claim.as_ref().is_some_and(|claim| claim.provisional);
            if !state.open
                || !provisional
                || state.handle.is_some()
                || state.derived_handle.is_some()
                || is_default_title(label)
            {
                return Ok(());
            }
            state.claimed_handle()
        };
        let Some(candidates) = spelled_handles(split_fork_title(label).0, NameSource::Title) else {
            return Ok(());
        };
        let session = self.session_id();
        let space = self
            .0
            .space
            .current()
            .map_err(|error| error.to_string())?
            .space();
        let conflicted = lock(&self.0.state).conflicted.clone();
        let candidates = candidates.filter(|(handle, _)| !conflicted.contains(handle));
        for (handle, source) in candidates {
            let claim = if current.as_deref() == Some(handle.as_str()) {
                Some(HandleClaim::chosen(handle))
            } else {
                self.0.host.claim(session, &handle, space)?
            };
            if let Some(claim) = claim {
                return self.hold(claim.sourced(source));
            }
        }
        Err(NAME_COLLISION.into())
    }

    /// Moves off `handle`, which a session on another machine holds, when
    /// Caudra gave it: to the next free name the session's title, worktree or
    /// id spells, which it stores in place of `handle` when its title spells
    /// it. Answers the name it moved to, and `None` for a name its user
    /// chose, which it keeps.
    fn yield_handle(&self, handle: &str) -> Result<Option<String>, String> {
        let (label, cwd, conflicted) = {
            let mut state = lock(&self.0.state);
            state.ensure_open()?;
            if !state
                .claim
                .as_ref()
                .is_some_and(|claim| claim.derived && claim.handle == handle)
            {
                return Ok(None);
            }
            if state.conflicted.len() < MAX_NAME_ATTEMPTS {
                state.conflicted.insert(handle.to_owned());
            }
            (
                state.descriptor.name.clone(),
                state.descriptor.cwd.clone(),
                state.conflicted.clone(),
            )
        };
        let session = self.session_id();
        let space = self
            .0
            .space
            .current()
            .map_err(|error| error.to_string())?
            .space();
        let claim = derived_handles(Some(&label), &project_label(&cwd), session)
            .filter(|(candidate, _)| candidate != handle && !conflicted.contains(candidate))
            .find_map(|(candidate, source)| {
                self.0
                    .host
                    .claim(session, &candidate, space)
                    .map(|claim| claim.map(|claim| claim.sourced(source)))
                    .transpose()
            })
            .ok_or(NAME_COLLISION)??;
        let renamed = claim.handle.clone();
        {
            let mut state = lock(&self.0.state);
            if state.derived_handle.as_deref() == Some(handle) {
                state.derived_handle = None;
            }
        }
        self.hold(claim)?;
        Ok(Some(renamed))
    }

    /// Answers to `claim`, storing a name the session's title gave it unless
    /// it stores one already.
    fn hold(&self, claim: HandleClaim) -> Result<(), String> {
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        if claim.derived && !claim.provisional {
            state
                .derived_handle
                .get_or_insert_with(|| claim.handle.clone());
        }
        state.claim = Some(claim);
        self.0.host.changed.notify(usize::MAX);
        Ok(())
    }

    /// Answers to `handle`, which the hub granted this session, in place of
    /// the name it claimed, until the session registers again.
    pub(super) fn answer_to(&self, handle: &str) -> Result<(), String> {
        let handle = parse_handle(handle)?;
        if lock(&self.0.state).claimed_handle().as_deref() == Some(handle.as_str()) {
            return Ok(());
        }
        self.hold(HandleClaim {
            handle,
            derived: true,
            provisional: true,
        })
    }

    /// The messaging name this registration answers to, which may differ
    /// from the stored one in [`Self::controls`].
    pub fn handle(&self) -> Option<String> {
        lock(&self.0.state).claimed_handle()
    }

    pub fn own(&self) -> OwnSession {
        let state = lock(&self.0.state);
        OwnSession {
            session_id: state.descriptor.session_id,
            handle: state.claimed_handle(),
            inbound: state.descriptor.inbound.clone(),
            provisional: state.claim.as_ref().is_some_and(|claim| claim.provisional),
        }
    }

    pub fn wakes_suppressed(&self) -> bool {
        lock(&self.0.state).wakes_suppressed
    }

    pub fn suppress_wakes(&self) {
        let mut state = lock(&self.0.state);
        if state.open && !state.wakes_suppressed {
            state.wakes_suppressed = true;
            state.epoch += 1;
            state.reevaluate();
            self.0.host.changed.notify(usize::MAX);
        }
    }

    pub fn update(&self, descriptor: PeerDescriptor) -> Result<(), String> {
        validate_descriptor(&descriptor)?;
        let canonical_cwd = descriptor.cwd.canonicalize().ok();
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        if descriptor.session_id != self.session_id() {
            return Err("A peer registration cannot change session ID".into());
        }
        if descriptor.inbound < state.floor {
            return Err(POLICY_FLOOR.into());
        }
        if descriptor.mode != state.descriptor.mode
            || descriptor.permission_mode != state.descriptor.permission_mode
            || descriptor.cwd != state.descriptor.cwd
            || canonical_cwd != state.canonical_cwd
            || descriptor.inbound != state.descriptor.inbound
            || descriptor.blocked != state.descriptor.blocked
        {
            state.epoch += 1;
        }
        state.descriptor = descriptor;
        state.canonical_cwd = canonical_cwd;
        state.reevaluate();
        self.0.host.changed.notify(usize::MAX);
        Ok(())
    }

    pub fn set_inbound(&self, policy: InboundPolicy) -> Result<(), String> {
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        if policy < state.floor {
            return Err(POLICY_FLOOR.into());
        }
        if state.inbound_override.as_ref() != Some(&policy) || policy != state.descriptor.inbound {
            state.inbound_override = Some(policy.clone());
            state.epoch += 1;
            state.descriptor.inbound = policy;
            state.reevaluate();
        }
        self.0.host.changed.notify(usize::MAX);
        Ok(())
    }

    pub fn close(&self) {
        self.0.close();
    }

    /// Whether a message or claimed work waits to wake the session.
    /// Caught-up messages only ride along with a turn something else starts.
    pub fn has_pending(&self) -> bool {
        let mut state = lock(&self.0.state);
        state.reevaluate();
        state.open && state.has_waiting()
    }

    pub async fn list(&self) -> Result<Vec<PeerInfo>, String> {
        self.directory().await.map(|directory| directory.peers)
    }

    /// Each messaging name one live session holds, this one's among them, as `(name, session,
    /// title)`. A name several sessions show addresses no one of them and is left out.
    pub async fn name_holders(&self) -> Result<Vec<(String, SessionId, String)>, String> {
        let mut peers = self.list().await?;
        let own = self.handle();
        peers.retain(|peer| peer.handle.is_none() || peer.handle != own);
        forget_shared_handles(&mut peers);
        let mut holders: Vec<_> = peers
            .into_iter()
            .filter_map(|peer| Some((peer.handle?, peer.session_id, peer.name)))
            .collect();
        if let Some(own) = own {
            holders.push((own, self.session_id(), self.descriptor().name));
        }
        Ok(holders)
    }

    /// Where this session's mail goes, as the setup check reads it.
    pub async fn hub_reach(&self) -> HubReach {
        match self.0.space.current() {
            Ok(view) => self.0.host.hub_reach(self.session_id(), view.space()).await,
            Err(error) => HubReach::Failed {
                reason: error.to_string(),
            },
        }
    }

    /// The hub's directory without this session.
    async fn directory(&self) -> Result<Directory, String> {
        lock(&self.0.state).ensure_open()?;
        let mut directory = self
            .0
            .host
            .discover(
                self.session_id(),
                self.0.space.current().map_err(|e| e.to_string())?.space(),
            )
            .await?;
        lock(&self.0.state).ensure_open()?;
        directory
            .peers
            .retain(|peer| peer.target != self.0.route.target());
        if let Some(agent) = self.0.agent {
            directory.asleep.retain(|asleep| asleep.agent != agent);
        }
        Ok(directory)
    }

    pub async fn list_named(&self) -> Result<Vec<PeerSummary>, String> {
        self.list_named_without(&HashSet::new()).await
    }

    /// The live sessions as [`Self::list_named`] lists them, then the
    /// persistent agents no session holds now, whose mail the hub queues.
    pub async fn list_with_asleep(
        &self,
    ) -> Result<(Vec<PeerSummary>, Vec<RegisteredAgent>), String> {
        let directory = self.directory().await?;
        let sessions = self.named(directory.peers, &HashSet::new())?;
        Ok((sessions, directory.asleep))
    }

    /// [`Self::list_named`] without the sessions in `hidden`. A handle another session
    /// shares stays unlisted all the same, as it addresses no one session.
    pub async fn list_named_without(
        &self,
        hidden: &HashSet<SessionId>,
    ) -> Result<Vec<PeerSummary>, String> {
        let peers = self.list().await?;
        self.named(peers, hidden)
    }

    fn named(
        &self,
        mut peers: Vec<PeerInfo>,
        hidden: &HashSet<SessionId>,
    ) -> Result<Vec<PeerSummary>, String> {
        forget_shared_handles(&mut peers);
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        peers
            .into_iter()
            .filter(|peer| !hidden.contains(&peer.session_id))
            .map(|peer| {
                Ok(PeerSummary {
                    target: state.address(&peer)?,
                    title: peer.name,
                    handle: peer.handle,
                    cwd: peer.cwd,
                    busy: peer.busy,
                    blocked: peer.blocked,
                    inbound: peer.inbound,
                    topics: peer.topics,
                    broadcasts: peer.broadcasts,
                    groups: peer.groups,
                })
            })
            .collect()
    }

    pub async fn send_named(
        &self,
        target: &str,
        text: &str,
        reply_to: Option<&str>,
        quiet: bool,
        request: RequestIdentity,
    ) -> Result<SendReceipt, String> {
        let destination = self
            .route_to(target)
            .await
            .map_err(|failure| failure.reason)?;
        let reply_to = {
            let mut state = lock(&self.0.state);
            state.ensure_open()?;
            reply_to
                .map(|name| {
                    state
                        .message_names
                        .get(&canonical_slug::<PeerMessage>(name))
                        .filter(|identity| destination.reaches(identity))
                        .cloned()
                        .ok_or(UNKNOWN_REPLY)
                })
                .transpose()?
        };
        self.send_with_reply(
            &SendOrigin::Session,
            &destination,
            (text, quiet),
            reply_to
                .as_ref()
                .map(|identity| identity.message_id.as_str()),
            reply_to.as_ref().map(|identity| identity.sender.as_str()),
            request,
        )
        .await
        .and_then(unknown_alias)
        .map_err(|failure| failure.reason)
    }

    /// Sends `text` to `target`, an `@name` or a word target, as `origin`
    /// sends it. A refused, rate-limited, or unavailable delivery fails;
    /// `unknown` is a receipt, since the recipient may have taken it.
    pub async fn send_from(
        &self,
        origin: &SendOrigin,
        target: &str,
        text: &str,
        reply_to: Option<&MessageKey>,
        request: RequestIdentity,
    ) -> Result<SendReceipt, SendFailure> {
        origin.check()?;
        let destination = self.route_to(target).await?;
        if let Some(key) = reply_to {
            Route::parse(&key.sender_route).map_err(SendFailure::invalid)?;
        }
        let receipt = self
            .send_with_reply(
                origin,
                &destination,
                (text, false),
                reply_to.map(|key| key.message_id.as_str()),
                reply_to.map(|key| key.sender_route.as_str()),
                request,
            )
            .await
            .and_then(unknown_alias)?;
        let kind = match receipt.status.as_str() {
            STATUS_REFUSED => SendFailureKind::Refused,
            STATUS_RATE_LIMITED => SendFailureKind::RateLimited,
            STATUS_UNAVAILABLE => SendFailureKind::Unavailable,
            _ => return Ok(receipt),
        };
        Err(SendFailure::new(
            kind,
            receipt.reason.unwrap_or(receipt.status),
        ))
    }

    /// Where `target` goes: an `@name`, or a word target from this
    /// session's conversations.
    async fn route_to(&self, target: &str) -> Result<Destination, SendFailure> {
        match target.strip_prefix(HANDLE_PREFIX) {
            Some(handle) => self.resolve_handle(handle).await,
            None if valid_name(target, PEER_WORDS) => {
                let mut state = lock(&self.0.state);
                state.ensure_open().map_err(SendFailure::unavailable)?;
                state
                    .peer_names
                    .get(target)
                    .map(|route| Destination::route(route))
                    .ok_or_else(|| {
                        SendFailure::new(SendFailureKind::UnknownRecipient, UNKNOWN_TARGET)
                    })
            }
            None => Err(SendFailure::new(
                SendFailureKind::UnknownRecipient,
                UNKNOWN_TARGET,
            )),
        }
    }

    /// Names follow their session across restarts and machines, so the hub
    /// routes each send to whoever holds one, or keeps it until someone
    /// does. The directory says which live registration that is, if any.
    /// A name qualified with an agent reaches only that agent.
    async fn resolve_handle(&self, handle: &str) -> Result<Destination, SendFailure> {
        let address = parse_handle_address(handle).map_err(SendFailure::invalid)?;
        let (handle, agent) = match address.split_once(AGENT_SEPARATOR) {
            Some((handle, agent)) => (handle, agent.parse::<AgentId>().ok()),
            None => (address.as_str(), None),
        };
        let unknown = |reason| SendFailure::new(SendFailureKind::UnknownRecipient, reason);
        if lock(&self.0.state).claimed_handle().as_deref() == Some(handle)
            && agent.is_none_or(|agent| self.0.agent == Some(agent))
        {
            return Err(unknown(UNKNOWN_HANDLE.into()));
        }
        let peers = self.list().await.map_err(SendFailure::unavailable)?;
        let peers_qualified = peers
            .iter()
            .any(|peer| peer.handle.as_ref() == Some(&address));
        let route = match holder(
            peers,
            if agent.is_some() && peers_qualified {
                &address
            } else {
                handle
            },
        ) {
            Ok(peer) if agent.is_none_or(|agent| peer.agent == Some(agent)) => Some(peer.target),
            Ok(_) => None,
            Err(reason) if reason == UNKNOWN_HANDLE => None,
            Err(reason) => return Err(unknown(reason)),
        };
        Ok(Destination {
            address: handle_address(&address),
            route,
        })
    }

    pub async fn send(
        &self,
        target: &str,
        text: &str,
        reply_to: Option<&str>,
        request: RequestIdentity,
    ) -> Result<SendReceipt, String> {
        self.send_with_reply(
            &SendOrigin::Session,
            &Destination::route(target),
            (text, false),
            reply_to,
            None,
            request,
        )
        .await
        .map_err(|failure| failure.reason)
    }

    async fn send_with_reply(
        &self,
        origin: &SendOrigin,
        destination: &Destination,
        (text, quiet): (&str, bool),
        reply_to: Option<&str>,
        reply_sender: Option<&str>,
        request: RequestIdentity,
    ) -> Result<SendReceipt, SendFailure> {
        let target = destination.address.as_str();
        if let Some(route) = &destination.route {
            let parsed = Route::parse(route).map_err(SendFailure::invalid)?;
            if parsed.host == OWNER_HOST
                && (reply_sender != Some(route.as_str()) || reply_to.is_none())
            {
                return Err(SendFailure::invalid(UNKNOWN_REPLY));
            }
        }
        check_text(text).map_err(SendFailure::invalid)?;
        let entry = request.entry(origin)?;
        if reply_to.is_some_and(|value| value.len() > MAX_CORRELATION_BYTES) {
            return Err(SendFailure::invalid(INVALID_CORRELATION));
        }
        let fingerprint = digest(&(
            retry_destination(target),
            text,
            reply_to,
            reply_sender,
            origin.hook(),
            quiet,
        ))
        .map_err(SendFailure::invalid)?;
        let (delivery, epoch) = {
            let mut state = lock(&self.0.state);
            state.ensure_can_send(origin)?;
            let previous = match state.outgoing.get(&entry) {
                Some(previous)
                    if previous
                        .issued
                        .reusable(&request, &fingerprint, state.epoch)? =>
                {
                    Some(previous)
                }
                _ => None,
            };
            let issued = if let Some(previous) = previous {
                if let Some(receipt) = &previous.receipt
                    && settles(&receipt.status)
                    && self
                        .0
                        .space
                        .current()
                        .is_ok_and(|view| !view.tree().is_divided())
                {
                    return Ok(receipt.clone());
                }
                previous.issued.clone()
            } else {
                let issued_ms = wall_ms();
                if !has_retry_room(&mut state.outgoing, issued_ms, |outgoing| {
                    retry_expiry(outgoing.issued.issued_ms)
                }) {
                    return Err(SendFailure::new(SendFailureKind::RateLimited, RETRY_FULL));
                }
                let message_id = state
                    .message_names
                    .fresh(None, message_name)
                    .map_err(SendFailure::unavailable)?;
                state.bind_message(
                    message_id.clone(),
                    MessageIdentity {
                        sender: self.0.route.target(),
                        message_id: message_id.clone(),
                        recipients: destination.recipients(),
                        audience: PeerAudience::Direct,
                    },
                );
                let issued = Issued {
                    fingerprint,
                    message_id,
                    issued_ms,
                    epoch: state.epoch,
                    sender: state.sender(&self.0.route, origin),
                    cause: state.cause.clone(),
                    quiet,
                };
                state.outgoing.insert(
                    entry.clone(),
                    Outgoing {
                        issued: issued.clone(),
                        receipt: None,
                    },
                );
                issued
            };
            let delivery = Delivery {
                message_id: issued.message_id,
                issued_ms: issued.issued_ms,
                target: target.to_owned(),
                sender: issued.sender,
                text: text.to_owned(),
                reply_to: reply_to.map(str::to_owned),
                reply_sender: reply_sender.map(str::to_owned),
                audience: PeerAudience::Direct,
                cause: issued.cause,
                chain: None,
                commission: None,
                thread: None,
                quiet: issued.quiet,
            };
            (delivery, issued.epoch)
        };
        let answered = self.deliver(delivery, epoch, request.key()).await;
        let mut receipt = answered.answer;
        let message_id = receipt.message_id.clone();
        let mut state = lock(&self.0.state);
        receipt.message_id = state
            .sent_name(MessageIdentity {
                sender: answered.replay.unwrap_or_else(|| self.0.route.target()),
                message_id: message_id.clone(),
                recipients: destination.recipients(),
                audience: PeerAudience::Direct,
            })
            .map_err(SendFailure::unavailable)?;
        if let Some(outgoing) = state.outgoing.get_mut(&entry) {
            outgoing.issued.message_id = message_id;
            outgoing.receipt = Some(receipt.clone());
        }
        Ok(receipt)
    }

    /// Publishes one message through the hub, which records it and sends it
    /// to every session and persistent agent subscribed to `audience`, up to
    /// its fan-out. A retry of the same `request` reaches the audience the
    /// hub first chose and resends only unknown outcomes.
    pub async fn publish(
        &self,
        audience: PeerAudience,
        text: &str,
        request: RequestIdentity,
    ) -> Result<PublishReceipt, String> {
        self.publish_from(&SendOrigin::Session, audience, text, None, false, request)
            .await
            .map_err(|failure| failure.reason)
    }

    /// [`Self::publish`] as a reply in the thread of the message this
    /// session names `reply_to`, if any, which must be on the same topic.
    pub async fn publish_named(
        &self,
        audience: PeerAudience,
        text: &str,
        reply_to: Option<&str>,
        quiet: bool,
        request: RequestIdentity,
    ) -> Result<PublishReceipt, String> {
        let parent = reply_to
            .map(|name| lock(&self.0.state).thread_parent(name, &audience))
            .transpose()
            .map_err(|failure| failure.reason)?;
        self.publish_from(
            &SendOrigin::Session,
            audience,
            text,
            parent.as_ref(),
            quiet,
            request,
        )
        .await
        .map_err(|failure| failure.reason)
    }

    /// [`Self::publish`] as `origin` sends it, as a reply in the thread of
    /// the message `reply_to` keys, if any, which the hub checks is on the
    /// same topic. Each recipient's outcome stays in the receipt; only the
    /// publication as a whole fails.
    pub async fn publish_from(
        &self,
        origin: &SendOrigin,
        audience: PeerAudience,
        text: &str,
        reply_to: Option<&MessageKey>,
        quiet: bool,
        request: RequestIdentity,
    ) -> Result<PublishReceipt, SendFailure> {
        origin.check()?;
        check_publication(&audience, text).map_err(SendFailure::invalid)?;
        let entry = request.entry(origin)?;
        let parent = reply_to.cloned();
        if let Some(parent) = &parent {
            Route::parse(&parent.sender_route).map_err(SendFailure::invalid)?;
        }
        let fingerprint = digest(&(&audience, text, origin.hook(), &parent, quiet))
            .map_err(SendFailure::invalid)?;
        let prepared = self.prepare_publication(
            origin,
            (audience, parent),
            (text, quiet),
            &request,
            &entry,
            fingerprint,
        )?;
        let Prepared {
            delivery,
            epoch,
            charged,
        } = match prepared {
            Ok(prepared) => prepared,
            Err(settled) => return Ok(settled),
        };
        let Some((link, pushed)) = self.0.host.mail() else {
            return Err(SendFailure::unavailable(NO_HUB));
        };
        if let Some(pushed) = pushed {
            push_roster(&Arc::downgrade(&self.0.host), link.as_ref(), &pushed).await;
        }
        self.still_sendable(epoch, delivery.sender.hook.is_some())
            .map_err(SendFailure::unavailable)?;
        let message_id = delivery.message_id.clone();
        let key = request.key();
        let keyed = key.is_some();
        let answered = link.publish(delivery, key).await;
        let mut receipt = *answered.answer.map_err(SendFailure::from)?;
        if receipt.message_id != message_id && !(keyed && answered.replay.is_some()) {
            return Err(SendFailure::unavailable(FOREIGN_RECEIPT));
        }
        let mut state = lock(&self.0.state);
        if answered.replay.is_some()
            && let Some(charged) = charged
        {
            state.refund_publish(charged);
        }
        let routes = receipt
            .recipients
            .iter()
            .map(|recipient| recipient.target.clone())
            .collect();
        let earlier = state
            .publications
            .get(&entry)
            .and_then(|publication| publication.receipt.as_ref())
            .filter(|earlier| earlier.recipients.len() == receipt.recipients.len())
            .map(|earlier| earlier.recipients.clone());
        for (index, recipient) in receipt.recipients.iter_mut().enumerate() {
            recipient.target = match &recipient.handle {
                Some(handle) => handle_address(handle),
                // The hub no longer lists a recipient that went away since
                // the attempt that first reached it.
                None if recipient.target.is_empty() => earlier
                    .as_ref()
                    .map(|earlier| earlier[index].target.clone())
                    .unwrap_or_default(),
                None => state
                    .peer_name(&recipient.target)
                    .map_err(SendFailure::unavailable)?,
            };
        }
        let message_id = receipt.message_id.clone();
        receipt.message_id = state
            .sent_name(MessageIdentity {
                sender: answered.replay.unwrap_or_else(|| self.0.route.target()),
                message_id: message_id.clone(),
                recipients: routes,
                audience: receipt.audience.clone(),
            })
            .map_err(SendFailure::unavailable)?;
        if let Some(publication) = state.publications.get_mut(&entry) {
            publication.issued.message_id = message_id;
            publication.receipt = Some(receipt.clone());
        }
        Ok(receipt)
    }

    /// The delivery of the publication `request` names at `entry`, issued
    /// now unless an earlier attempt issued it, or the receipt the hub
    /// settled it with.
    fn prepare_publication(
        &self,
        origin: &SendOrigin,
        (audience, parent): (PeerAudience, Option<MessageKey>),
        (text, quiet): (&str, bool),
        request: &RequestIdentity,
        entry: &str,
        fingerprint: [u8; 32],
    ) -> Result<Result<Prepared, PublishReceipt>, SendFailure> {
        let mut state = lock(&self.0.state);
        state.ensure_can_send(origin)?;
        let epoch = state.epoch;
        if let Some(previous) = state.publications.get(entry)
            && previous.issued.reusable(request, &fingerprint, epoch)?
        {
            return Ok(match previous.settled() {
                Some(settled)
                    if self
                        .0
                        .space
                        .current()
                        .is_ok_and(|view| !view.tree().is_divided()) =>
                {
                    Err(settled.clone())
                }
                _ => Ok(Prepared {
                    delivery: previous.delivery(text),
                    epoch,
                    charged: None,
                }),
            });
        }
        let now = Instant::now();
        if !state.has_publish_room(now) {
            return Err(SendFailure::new(
                SendFailureKind::RateLimited,
                PUBLISH_RATE_EXCEEDED,
            ));
        }
        let issued_ms = wall_ms();
        if !has_retry_room(&mut state.publications, issued_ms, |publication| {
            retry_expiry(publication.issued.issued_ms)
        }) {
            return Err(SendFailure::new(SendFailureKind::RateLimited, RETRY_FULL));
        }
        let message_id = state
            .message_names
            .fresh(None, message_name)
            .map_err(SendFailure::unavailable)?;
        state.bind_message(
            message_id.clone(),
            MessageIdentity {
                sender: self.0.route.target(),
                message_id: message_id.clone(),
                recipients: Vec::new(),
                audience: audience.clone(),
            },
        );
        let publication = Publication {
            issued: Issued {
                fingerprint,
                message_id,
                issued_ms,
                epoch,
                sender: state.sender(&self.0.route, origin),
                cause: state.cause.clone(),
                quiet,
            },
            audience,
            parent,
            receipt: None,
        };
        let delivery = publication.delivery(text);
        state.published.push_back(now);
        state.publications.insert(entry.to_owned(), publication);
        Ok(Ok(Prepared {
            delivery,
            epoch,
            charged: Some(now),
        }))
    }

    /// Offers the newest unseen message on each subscribed topic. A
    /// caught-up message rides along with the next turn and never starts one.
    pub async fn catch_up(&self) -> Result<(), String> {
        let topics = {
            let state = lock(&self.0.state);
            state.ensure_open()?;
            state.topics.clone()
        };
        if topics.is_empty() {
            return Ok(());
        }
        let unseen = self.ledger().recall(HistoryRead::Unseen {
            patterns: topics,
            limit: MAX_CATCH_UP,
        });
        let unseen = picked(unseen.await, recalled_messages)?;
        for stored in unseen.into_iter().rev() {
            if let Some(delivery) = Delivery::from_history(stored, &self.0.route) {
                self.0.admit_passive(delivery)?;
            }
        }
        Ok(())
    }

    /// Every stored topic, most recently active first.
    pub async fn topic_directory(&self) -> Result<Vec<TopicActivity>, String> {
        lock(&self.0.state).reads_every_message()?;
        let directory = self.ledger().recall(HistoryRead::Directory).await;
        Ok(picked(directory, |answer| match answer {
            HistoryAnswer::Directory { topics } => Some(topics),
            _ => None,
        })?
        .into_iter()
        .map(|summary| TopicActivity {
            topic: summary.topic,
            messages: usize::try_from(summary.count).unwrap_or(usize::MAX),
            last_ms: summary.last_ms,
        })
        .collect())
    }

    /// Stored messages on every topic `topic` matches, or on broadcasts
    /// without one, newest first. Only messages this session would accept
    /// automatically now keep their text.
    pub async fn read_history(
        &self,
        topic: Option<String>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<PeerHistoryPage, String> {
        let topic = topic.as_deref().map(parse_pattern).transpose()?;
        let limit = limit.clamp(1, MAX_HISTORY_PAGE);
        lock(&self.0.state).reads_every_message()?;
        let stored = self.ledger().recall(HistoryRead::Topics {
            pattern: topic.clone(),
            before,
            limit: page_limit(limit + 1),
        });
        let mut stored = picked(stored.await, recalled_messages)?;
        let older = stored.len() > limit;
        stored.truncate(limit);
        let before = stored.last().filter(|_| older).map(|oldest| oldest.seq);
        let (messages, withheld) = lock(&self.0.state).readable(stored)?;
        Ok(PeerHistoryPage {
            thread: None,
            topic,
            messages,
            withheld,
            before,
        })
    }

    /// The thread of the message this session names `message`, its root
    /// and replies, newest first, filtered as [`Self::read_history`] does.
    /// Reading it moves no catch-up cursor.
    pub async fn read_thread(
        &self,
        message: &str,
        before: Option<i64>,
        limit: usize,
    ) -> Result<PeerHistoryPage, String> {
        let limit = limit.clamp(1, MAX_HISTORY_PAGE);
        let member = {
            let mut state = lock(&self.0.state);
            state.reads_every_message()?;
            state
                .message_names
                .get(message)
                .cloned()
                .ok_or(UNKNOWN_MESSAGE)?
        };
        if member.audience.topic().is_none() {
            return Err(NO_THREAD.into());
        }
        let read = self.ledger().recall(HistoryRead::Thread {
            sender_route: member.sender,
            message_id: member.message_id,
            before,
            limit: page_limit(limit + 1),
        });
        let (root, mut stored) = picked(read.await, |answer| match answer {
            HistoryAnswer::Thread { root, messages, .. } => Some((root, messages)),
            _ => None,
        })?;
        let root = root.ok_or(UNKNOWN_THREAD)?;
        let older = stored.len() > limit;
        stored.truncate(limit);
        let before = stored.last().filter(|_| older).map(|oldest| oldest.seq);
        let topic = root.message.audience.topic().map(str::to_owned);
        let mut state = lock(&self.0.state);
        let (messages, withheld) = state.readable(stored)?;
        let (mut roots, _) = state.readable(vec![*root])?;
        Ok(PeerHistoryPage {
            thread: roots.pop().map(|root| root.message),
            topic,
            messages,
            withheld,
            before,
        })
    }

    /// Every stored topic, the broadcasts, and this session's direct
    /// conversations, most recently active first. Only the local user browses
    /// these, so the inbound policy filters nothing.
    pub async fn message_channels(&self) -> Result<Vec<ChannelSummary>, String> {
        let channels = self.ledger().recall(HistoryRead::Channels).await;
        picked(channels, |answer| match answer {
            HistoryAnswer::Channels { channels } => Some(channels),
            _ => None,
        })
    }

    /// Messages on `channel`, newest first, each with every recipient's
    /// outcome.
    pub async fn channel_messages(
        &self,
        channel: MessageChannel,
        before: Option<i64>,
        limit: usize,
    ) -> Result<ChannelPage, String> {
        let read = match &channel {
            MessageChannel::Topic(topic) => ChannelRead::Topic {
                topic: parse_topic(topic)?,
            },
            MessageChannel::Broadcast => ChannelRead::Broadcast,
            MessageChannel::Direct(peer) => ChannelRead::Direct { peer: peer.clone() },
        };
        let (messages, before) = self.channel_page(read, before, limit).await?;
        Ok(ChannelPage {
            channel,
            messages,
            before,
        })
    }

    /// The thread on `topic` whose root has sequence number `root`, newest
    /// first, as [`Self::channel_messages`] pages its topic.
    pub async fn thread_messages(
        &self,
        topic: String,
        root: i64,
        before: Option<i64>,
        limit: usize,
    ) -> Result<ChannelPage, String> {
        let read = ChannelRead::Thread {
            topic: parse_topic(&topic)?,
            root,
        };
        let (messages, before) = self.channel_page(read, before, limit).await?;
        Ok(ChannelPage {
            channel: MessageChannel::Topic(topic),
            messages,
            before,
        })
    }

    async fn channel_page(
        &self,
        read: ChannelRead,
        before: Option<i64>,
        limit: usize,
    ) -> Result<(Vec<ChannelMessage>, Option<i64>), String> {
        let session = self.session_id().to_string();
        let limit = limit.clamp(1, MAX_HISTORY_PAGE);
        let page = self.ledger().recall(HistoryRead::Page {
            channel: read,
            before,
            limit: page_limit(limit + 1),
        });
        let (mut stored, deliveries) = picked(page.await, |answer| match answer {
            HistoryAnswer::Page {
                messages,
                deliveries,
                ..
            } => Some((messages, deliveries)),
            _ => None,
        })?;
        let older = stored.len() > limit;
        stored.truncate(limit);
        let before = stored.last().filter(|_| older).map(|oldest| oldest.seq);
        let mut recipients: HashMap<i64, Vec<RecipientStatus>> = HashMap::new();
        for delivery in deliveries {
            recipients
                .entry(delivery.seq)
                .or_default()
                .push(RecipientStatus {
                    own: delivery.recipient_session == session,
                    name: delivery.recipient_name,
                    handle: delivery.recipient_handle,
                    status: delivery.status,
                    reason: delivery.reason,
                });
        }
        let messages = stored
            .into_iter()
            .map(|stored| {
                let message = stored.message;
                ChannelMessage {
                    seq: stored.seq,
                    audience: peer_audience(message.audience),
                    own: message.sender.session == session,
                    sender_name: message.sender.name,
                    sender_handle: message.sender.handle,
                    external: message.sender.external,
                    sent_ms: message.created_ms,
                    text: message.text,
                    replies: stored.replies,
                    recipients: recipients.remove(&stored.seq).unwrap_or_default(),
                }
            })
            .collect();
        Ok((messages, before))
    }

    /// Changes whenever the shared history does, so a browser reloads only
    /// then.
    pub async fn history_version(&self) -> Result<HistoryVersion, String> {
        let version = self.ledger().recall(HistoryRead::Version).await;
        picked(version, |answer| match answer {
            HistoryAnswer::Version { version } => Some(version),
            _ => None,
        })
    }

    /// Sends `delivery` through the hub, telling it this host's roster
    /// first, since it attests the sender by it.
    async fn deliver(
        &self,
        delivery: Delivery,
        epoch: u64,
        key: Option<String>,
    ) -> Answered<SendReceipt> {
        let message_id = delivery.message_id.clone();
        let refused = |status: &str, reason: &str| {
            Answered::fresh(SendReceipt::new(status, &message_id, Some(reason)))
        };
        let Some((link, pushed)) = self.0.host.mail() else {
            return refused(STATUS_UNAVAILABLE, NO_HUB);
        };
        if let Some(pushed) = pushed {
            push_roster(&Arc::downgrade(&self.0.host), link.as_ref(), &pushed).await;
        }
        if let Err(reason) = self.still_sendable(epoch, delivery.sender.hook.is_some()) {
            return refused(STATUS_UNAVAILABLE, &reason);
        }
        let keyed = key.is_some();
        let answered = link.send(delivery.target.clone(), delivery, key).await;
        if answered.answer.message_id != message_id && !(keyed && answered.replay.is_some()) {
            return refused(STATUS_UNKNOWN, FOREIGN_RECEIPT);
        }
        answered
    }

    /// Whether a send issued at `epoch` may still go: the last moment a
    /// sender can withdraw it.
    fn still_sendable(&self, epoch: u64, hook: bool) -> Result<(), String> {
        let state = lock(&self.0.state);
        state.ensure_open()?;
        if state.epoch != epoch
            || (state.descriptor.blocked && !hook)
            || state.descriptor.mode.is_read_only()
        {
            return Err(SEND_INVALIDATED.into());
        }
        Ok(())
    }

    pub fn held_count(&self) -> usize {
        lock(&self.0.state)
            .inbox
            .iter()
            .filter(|item| matches!(item.state, ItemState::Held(_)))
            .count()
    }

    pub fn held(&self) -> Vec<HeldMessage> {
        let mut state = lock(&self.0.state);
        state.reevaluate();
        let epoch = state.epoch;
        let held: Vec<_> = state
            .inbox
            .iter()
            .filter_map(|item| match &item.state {
                ItemState::Held(reason) => Some(HeldMessage {
                    message_id: item.origin.message_id.clone(),
                    sender_name: item.delivery.sender.name.clone(),
                    text: item.delivery.text.clone(),
                    reason: reason.clone(),
                    epoch,
                }),
                _ => None,
            })
            .collect();
        state.reviews = held
            .iter()
            .map(|item| (item.message_id.clone(), epoch))
            .collect();
        held
    }

    pub fn inbox_snapshot(&self) -> Result<PeerInboxSnapshot, String> {
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        state.reevaluate();
        Ok(PeerInboxSnapshot {
            messages: state
                .inbox
                .iter()
                .filter_map(|item| item.held_summary(state.epoch, state.approval_blocker()))
                .collect(),
            inbound: state.descriptor.inbound.clone(),
            inbound_override: state.inbound_override.clone(),
            project_floor: state.floor.clone(),
            agent: self.0.agent,
            unsettled: self
                .0
                .agent
                .map_or(0, |agent| self.0.host.settlements.owed(agent)),
        })
    }

    pub fn review_held(&self, message_id: &str) -> Result<HeldReview, String> {
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        state.reevaluate();
        let item = &state.inbox[state.held_index(message_id)?];
        Ok(HeldReview {
            summary: item
                .held_summary(state.epoch, state.approval_blocker())
                .ok_or(NOT_HELD)?,
            text: item.delivery.text.clone(),
            token: PeerReviewToken {
                message_id: item.delivery.message_id.clone(),
                minted: Minted::Here {
                    registration: self.0.route.clone(),
                    sender: item.delivery.sender.route.clone(),
                    epoch: state.epoch,
                },
            },
        })
    }

    pub fn decide_held(
        &self,
        token: &PeerReviewToken,
        decision: PeerDecision,
    ) -> Result<PeerDecisionResult, String> {
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        let Minted::Here {
            registration,
            sender,
            epoch,
        } = &token.minted
        else {
            return Err(STALE_REVIEW.into());
        };
        if *registration != self.0.route || *epoch != state.epoch {
            return Err(STALE_REVIEW.into());
        }
        state.reevaluate();
        let index = state
            .inbox
            .iter()
            .position(|item| {
                item.delivery.sender.route == *sender
                    && item.delivery.message_id == token.message_id
                    && matches!(item.state, ItemState::Held(_))
            })
            .ok_or(NOT_HELD)?;
        if decision == PeerDecision::Approve
            && let Some(blocker) = state.approval_blocker()
        {
            return Err(blocker.into());
        }
        self.decide_locked(&mut state, index, decision)
    }

    pub fn approve(&self, message_id: &str) -> Result<(), String> {
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        if let Some(blocker) = state.approval_blocker() {
            return Err(blocker.into());
        }
        if state.reviews.get(message_id) != Some(&state.epoch) {
            return Err(STALE_REVIEW.into());
        }
        state.reevaluate();
        let index = state.held_index(message_id)?;
        self.decide_locked(&mut state, index, PeerDecision::Approve)?;
        Ok(())
    }

    pub fn reject(&self, message_id: &str) -> Result<(), String> {
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        state.reevaluate();
        let index = state.held_index(message_id)?;
        self.decide_locked(&mut state, index, PeerDecision::Reject)?;
        Ok(())
    }

    fn decide_locked(
        &self,
        state: &mut SessionState,
        index: usize,
        decision: PeerDecision,
    ) -> Result<PeerDecisionResult, String> {
        let result = match decision {
            PeerDecision::Approve => {
                state.inbox[index].approved_epoch = Some(state.epoch);
                state.inbox[index].screen_hold = None;
                state.reevaluate();

                // Local approval may start a turn even for a caught-up message.
                state.inbox[index].passive = false;
                PeerDecisionResult::Queued
            }
            PeerDecision::Reject => {
                let item = state.inbox.remove(index).ok_or(NOT_HELD)?;
                state.bytes -= item.bytes;
                self.0.host.bytes.fetch_sub(item.bytes, Ordering::AcqRel);
                if let Some(entry) = state.dedup.get_mut(&item.delivery.dedup_key()) {
                    entry.receipt =
                        SendReceipt::new(STATUS_REFUSED, &item.delivery.message_id, Some(REJECTED));
                }
                state.reviews.remove(&item.origin.message_id);
                state.report_rejected(&item);
                if let Some(settlement) = item.settlement {
                    self.0.host.settlements.journal_then_owe(
                        &settlement,
                        SettlementOutcome::Rejected {
                            reason: REJECTED.into(),
                        },
                    );
                }
                PeerDecisionResult::Rejected
            }
        };
        self.0.host.changed.notify(usize::MAX);
        Ok(result)
    }

    /// Genuine local input is the only way to clear a cancellation latch, and
    /// what the session sends after it starts a chain of its own.
    pub fn resume_wakes(&self) {
        let mut state = lock(&self.0.state);
        state.cause = None;
        state.cause_chain = None;
        if state.open && state.wakes_suppressed {
            state.wakes_suppressed = false;
            state.epoch += 1;
            state.reevaluate();
            self.0.host.changed.notify(usize::MAX);
        }
    }

    /// Counts what the current turn spent, `cost` in US dollars at list
    /// price, subscription turns included. An unpriced model counts nothing.
    pub fn spend(&self, cost: Option<f64>) {
        let Some(cost) = cost.filter(|cost| cost.is_finite() && *cost > 0.0) else {
            return;
        };
        let mut state = lock(&self.0.state);
        state.turn_micros = state
            .turn_micros
            .saturating_add((cost * MICROS_PER_USD).round() as u64);
    }

    /// Owes the hub the turn that ended, charged to the agent the session
    /// runs as and the chain of its cause. A turn of neither charges nothing.
    pub fn end_turn(&self) {
        let (micros, chain) = {
            let mut state = lock(&self.0.state);
            if let Some(owned) = &mut state.work.commission {
                owned.idle = true;
            }
            (mem::take(&mut state.turn_micros), state.cause_chain.clone())
        };
        if self.0.agent.is_none() && chain.is_none() {
            return;
        }
        let Ok(key) = token() else {
            return warn!("turn spend not reported: no randomness for its key");
        };
        let node = self.0.host.node.load().as_deref().cloned();
        self.0.host.spends.owe(
            TurnSpend {
                agent: self.0.agent,
                turn_key: format!("{}/{key}", self.0.route.session),
                chain,
                micros,
                turns: 1,
            },
            node,
        );
    }

    /// Claims queued messages for a turn that happens anyway, so caught-up
    /// messages ride along.
    pub fn claim(&self) -> Option<PeerClaim> {
        let mut state = lock(&self.0.state);
        self.claim_locked(&mut state, false)
    }

    /// Claims queued messages only when one may start a turn of its own.
    pub fn claim_wake(&self) -> Option<PeerClaim> {
        let mut state = lock(&self.0.state);
        self.claim_locked(&mut state, true)
    }

    pub fn claim_or_close(&self) -> Option<PeerClaim> {
        let mut state = lock(&self.0.state);
        let claim = self.claim_locked(&mut state, true);
        if claim.is_none() {
            let released = self.0.close_locked(&mut state);
            drop(state);
            self.0.mark_released(released);
        }
        claim
    }

    fn claim_locked(&self, state: &mut SessionState, wake: bool) -> Option<PeerClaim> {
        if !state.open {
            return None;
        }
        state.reevaluate();
        if wake && !state.has_waiting() {
            return None;
        }
        state.next_claim += 1;
        let claim_id = state.next_claim;
        // Work starts turns of its own; it never joins one mid-request.
        let mut messages: Vec<_> = wake
            .then(|| state.work.claim(claim_id))
            .flatten()
            .into_iter()
            .collect();
        for item in &mut state.inbox {
            if messages.len() == CLAIM_BATCH {
                break;
            }
            if matches!(item.state, ItemState::Pending) {
                item.state = ItemState::Claimed(claim_id);
                messages.push(item.observation());
            }
        }
        (!messages.is_empty()).then(|| PeerClaim {
            session: self.clone(),
            claim_id,
            messages,
            committed: false,
        })
    }

    /// What the save of `history` must journal: the hub-queued messages a
    /// turn took in whose observations `history` holds.
    pub fn journal(&self, history: &[HistoryItem]) -> Vec<JournalEntry> {
        let now_ms = wall_ms();
        lock(&self.0.state)
            .inbox
            .iter()
            .filter(|item| matches!(item.state, ItemState::Claimed(_) | ItemState::Staged))
            .filter_map(|item| Some((item, item.settlement.as_ref()?)))
            .filter(|(item, _)| item.saved_in(history))
            .map(|(_, settlement)| settlement::delivered(settlement, now_ms))
            .collect()
    }

    /// Lets go of the messages a turn took in once `history`, which holds
    /// their observations, is saved. A hub-queued one goes only once that
    /// save `journaled` it, and its hub is then told it was taken.
    pub fn checkpoint(&self, history: &[HistoryItem], journaled: &[JournalEntry]) {
        let mut state = lock(&self.0.state);
        let mut released = 0;
        let settlements = &self.0.host.settlements;
        state.inbox.retain(|item| {
            if !matches!(item.state, ItemState::Staged) || !item.saved_in(history) {
                return true;
            }
            if let Some(settlement) = &item.settlement {
                if !journaled.iter().any(|entry| {
                    entry.identity == settlement.token.agent
                        && entry.sender_route == settlement.sender_route
                        && entry.message_id == settlement.message_id
                }) {
                    return true;
                }
                settlements.owe(settlement.token.clone(), SettlementOutcome::Settled);
            }
            released += item.bytes;
            false
        });
        state.bytes -= released;
        self.0.host.bytes.fetch_sub(released, Ordering::AcqRel);
    }

    /// Owes the hub again what this agent's journal still owes it, and
    /// admits again what it admitted from its hub's queue and no
    /// conversation took before the process stopped, under the inbound
    /// policy in force now.
    pub async fn restore_admitted(&self) -> Result<(), String> {
        let Some(agent) = self.0.agent else {
            return Ok(());
        };
        self.0.host.settlements.replay([agent]).await;
        let admitted = self.0.host.settlements.kept(agent).await?;
        for (
            AdmittedMail {
                delivery,
                settlement,
                queued_until_ms,
            },
            verdict,
        ) in admitted
        {
            if let Some(verdict) = verdict {
                self.0
                    .host
                    .screener
                    .remember(ScreenKey::of(&delivery), verdict);
            }

            let delivery = Delivery {
                target: self.0.route.target(),
                ..delivery
            };
            let receipt = self.0.receive(
                delivery,
                queued_until_ms,
                Some(settlement),
                Instant::now(),
                wall_ms(),
            )?;
            if receipt.status != STATUS_QUEUED && receipt.status != STATUS_HELD {
                warn!(
                    session = %self.session_id(),
                    message = receipt.message_id,
                    status = receipt.status,
                    reason = receipt.reason,
                    "kept hub mail not admitted again; the hub delivers it again"
                );
            }
        }
        Ok(())
    }

    /// Waits until no message or work here waits for content screening.
    #[cfg(all(test, unix))]
    pub(crate) async fn screened(&self) {
        loop {
            let changed = self.0.host.changed.listen();
            let waiting = {
                let state = lock(&self.0.state);
                state.work.screening()
                    || state
                        .inbox
                        .iter()
                        .any(|item| matches!(item.state, ItemState::Screening))
            };
            if !waiting {
                return;
            }
            changed.await;
        }
    }

    /// Installs `observer`, which first sees every message already waiting
    /// for review or a turn.
    pub fn set_observer(&self, observer: Option<Arc<dyn MessageObserver>>) {
        let mut state = lock(&self.0.state);
        if !state.open {
            return;
        }
        state.observer = observer;
        state.offer_waiting();
        self.0.host.changed.notify(usize::MAX);
    }

    /// Offers the installed observer every message still waiting for review
    /// or a turn again, as installing it did.
    pub fn offer_waiting(&self) {
        let mut state = lock(&self.0.state);
        if !state.open {
            return;
        }
        state.offer_waiting();
        self.0.host.changed.notify(usize::MAX);
    }
}

impl SessionState {
    fn claimed_handle(&self) -> Option<String> {
        self.claim.as_ref().map(|claim| claim.handle.clone())
    }

    /// The name of the message `sender` answers, which went to its route
    /// or, when queued for it, to its messaging name.
    fn reply_name(
        &mut self,
        sender: &Sender,
        message_id: &str,
        reply_sender: Option<&str>,
    ) -> Result<String, String> {
        let route = sender.route.target();
        let alias = sender.handle.as_deref().map(handle_address);
        let replied = |identity: &MessageIdentity| {
            identity.message_id == message_id
                && reply_sender.is_none_or(|reply_sender| reply_sender == identity.sender)
                && (identity.involves(&route)
                    || alias
                        .as_deref()
                        .is_some_and(|alias| identity.involves(alias)))
        };
        if self.message_names.count(replied) > 1 {
            return Err(AMBIGUOUS_REPLY.into());
        }
        self.message_names
            .find(replied)
            .ok_or_else(|| UNKNOWN_REPLY.into())
    }

    /// The message this session names `name`, which a reply published to
    /// `audience` extends the thread of.
    fn thread_parent(
        &mut self,
        name: &str,
        audience: &PeerAudience,
    ) -> Result<MessageKey, SendFailure> {
        let parent = self
            .message_names
            .get(name)
            .ok_or_else(|| SendFailure::invalid(UNKNOWN_REPLY))?;
        match parent.audience.topic() {
            None => Err(SendFailure::invalid(NO_THREAD)),
            Some(topic) if audience.topic() != Some(topic) => {
                Err(SendFailure::invalid(THREAD_TOPIC_MISMATCH))
            }
            Some(_) => Ok(parent.key()),
        }
    }

    /// How this session addresses `peer`: by its messaging name, or by a
    /// word target local to this registration when it has none.
    fn address(&mut self, peer: &PeerInfo) -> Result<String, String> {
        match &peer.handle {
            Some(handle) => Ok(handle_address(handle)),
            None => self.peer_name(&peer.target),
        }
    }

    fn peer_name(&mut self, route: &str) -> Result<String, String> {
        Ok(match self.peer_names.name(route, None, peer_name)? {
            Name::Bound(name) => name,
            Name::Fresh(name) => {
                self.bind_peer(name.clone(), route.to_owned());
                name
            }
        })
    }

    fn bind_peer(&mut self, name: String, route: String) {
        let inbox = &self.inbox;
        self.peer_names.bind(name, route, |name, _| {
            inbox.iter().any(|item| item.origin.reply_target == name)
        });
    }

    fn bind_message(&mut self, name: String, identity: MessageIdentity) {
        let inbox = &self.inbox;
        self.message_names.bind(name, identity, |name, identity| {
            inbox.iter().any(|item| {
                item.origin.message_id == name
                    || item.origin.reply_to.as_deref() == Some(name)
                    || item.delivery.thread.as_ref().is_some_and(|thread| {
                        identity.is(&thread.root.sender_route, &thread.root.message_id)
                    })
            })
        });
    }

    /// The name of the message `sender` sent as `message_id` to `audience`:
    /// bound already, else fresh and not one of `taken`, with the identity
    /// the caller binds it to.
    fn message_naming(
        &mut self,
        sender: &str,
        message_id: &str,
        audience: &PeerAudience,
        taken: &[&str],
    ) -> Result<(Name, MessageIdentity), String> {
        let identity = MessageIdentity {
            sender: sender.to_owned(),
            message_id: message_id.to_owned(),
            recipients: Vec::new(),
            audience: audience.clone(),
        };
        if let Some(name) = self
            .message_names
            .find(|known| known.is(sender, message_id))
        {
            return Ok((Name::Bound(name), identity));
        }
        let preferred = self::message_id(message_id);
        let name = self.message_names.fresh_besides(
            preferred.as_ref().map(PeerMessageId::as_str),
            message_name,
            taken,
        )?;
        Ok((Name::Fresh(name), identity))
    }

    /// [`Self::message_naming`], bound at once.
    fn bound_message_name(
        &mut self,
        sender: &str,
        message_id: &str,
        audience: &PeerAudience,
    ) -> Result<String, String> {
        let (name, identity) = self.message_naming(sender, message_id, audience, &[])?;
        if let Name::Fresh(fresh) = &name {
            self.bind_message(fresh.clone(), identity);
        }
        Ok(name.as_str().to_owned())
    }

    /// The names `delivery` goes by in this registration's conversation.
    fn naming(&mut self, delivery: &Delivery) -> Result<Naming, String> {
        let sender = delivery.sender.route.target();
        let identity = MessageIdentity {
            sender: sender.clone(),
            message_id: delivery.message_id.clone(),
            recipients: Vec::new(),
            audience: delivery.audience.clone(),
        };
        let preferred = message_id(&delivery.message_id);
        let alias = (!delivery.unanswerable() && delivery.sender.handle.is_none())
            .then(|| self.peer_names.name(sender.as_str(), None, peer_name))
            .transpose()?;
        let name = self.message_names.name(
            &identity,
            preferred.as_ref().map(PeerMessageId::as_str),
            message_name,
        )?;
        let thread = delivery
            .thread
            .as_ref()
            .map(|thread| self.thread_naming(thread, &delivery.audience, name.as_str()))
            .transpose()?;
        Ok(Naming {
            sender,
            identity,
            alias,
            name,
            thread,
        })
    }

    /// The names of the root and parent `thread` stamps on a reply this
    /// session names `reply`.
    fn thread_naming(
        &mut self,
        thread: &ThreadStamp,
        audience: &PeerAudience,
        reply: &str,
    ) -> Result<ThreadNames, String> {
        let root = self.message_naming(
            &thread.root.sender_route,
            &thread.root.message_id,
            audience,
            &[reply],
        )?;
        let parent = (thread.parent != thread.root)
            .then(|| {
                self.message_naming(
                    &thread.parent.sender_route,
                    &thread.parent.message_id,
                    audience,
                    &[reply, root.0.as_str()],
                )
            })
            .transpose()?;
        Ok(ThreadNames { root, parent })
    }

    fn bind_names(&mut self, naming: Naming) {
        if let Some(Name::Fresh(alias)) = naming.alias {
            self.bind_peer(alias, naming.sender);
        }
        if let Name::Fresh(name) = naming.name {
            self.bind_message(name, naming.identity);
        }
        if let Some(thread) = naming.thread {
            for (name, identity) in iter::once(thread.root).chain(thread.parent) {
                if let Name::Fresh(name) = name {
                    self.bind_message(name, identity);
                }
            }
        }
    }

    fn ensure_open(&self) -> Result<(), String> {
        if self.open {
            Ok(())
        } else {
            Err(CLOSED.into())
        }
    }

    fn has_publish_room(&mut self, now: Instant) -> bool {
        while self
            .published
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= RATE_WINDOW)
        {
            self.published.pop_front();
        }
        self.published.len() < self.publish_rate
    }

    /// Takes back the publication counted at `charged`, which the hub
    /// answered from an earlier attempt without sending anything new.
    fn refund_publish(&mut self, charged: Instant) {
        if let Some(index) = self.published.iter().position(|at| *at == charged) {
            self.published.remove(index);
        }
    }

    /// The name this session gives a message it sent, bound to `identity`:
    /// the one it already goes by, else a fresh one no other message holds,
    /// so a message an earlier attempt sent never takes another's name.
    fn sent_name(&mut self, identity: MessageIdentity) -> Result<String, String> {
        let (name, _) = self.message_naming(
            &identity.sender,
            &identity.message_id,
            &identity.audience,
            &[],
        )?;
        let name = name.as_str().to_owned();
        self.bind_message(name.clone(), identity);
        Ok(name)
    }

    /// A hook sends while its session is blocked or its wakes are
    /// suppressed, since errors never pause hooks.
    fn ensure_can_send(&self, origin: &SendOrigin) -> Result<(), SendFailure> {
        self.ensure_open().map_err(SendFailure::unavailable)?;
        if self.descriptor.mode.is_read_only() {
            return Err(SendFailure::new(SendFailureKind::ReadOnly, SEND_BLOCKED));
        }
        if origin.hook().is_none() && (self.wakes_suppressed || self.descriptor.blocked) {
            return Err(SendFailure::new(SendFailureKind::Refused, SEND_BLOCKED));
        }
        Ok(())
    }

    fn sender(&self, route: &Route, origin: &SendOrigin) -> Sender {
        Sender {
            route: route.clone(),
            name: self.descriptor.name.clone(),
            handle: self.claimed_handle(),
            canonical_cwd: self.canonical_cwd.clone(),
            mode: WireMode::from(&self.descriptor.mode),
            permission_mode: self.descriptor.permission_mode.clone(),
            external: false,
            hook: origin.hook().map(str::to_owned),
            node: None,
            ingress_token: None,
            viewer: None,
            external_hold: false,
        }
    }

    fn held_index(&self, message_id: &str) -> Result<usize, String> {
        self.inbox
            .iter()
            .position(|item| {
                item.origin.message_id == message_id && matches!(item.state, ItemState::Held(_))
            })
            .ok_or_else(|| NOT_HELD.into())
    }

    fn approval_blocker(&self) -> Option<&'static str> {
        if self.descriptor.inbound == InboundPolicy::Refuse {
            Some(REFUSED_POLICY)
        } else if self.wakes_suppressed || self.descriptor.blocked {
            Some(HELD_BLOCKED)
        } else {
            None
        }
    }

    /// Why `item` waits for review, if it does. A screening hold outlasts
    /// every approval but the owner's release of it.
    fn hold_reason(&self, item: &InboxItem) -> Option<&'static str> {
        if let Some(blocker) = self.approval_blocker() {
            return Some(blocker);
        }
        if let Some(hold) = item.screen_hold {
            return Some(hold);
        }
        let delivery = &item.delivery;
        if item.approved_epoch == Some(self.epoch)
            || delivery
                .commission
                .as_ref()
                .is_some_and(|tag| tag.approved || tag.relayed())
        {
            return None;
        }
        policy_hold(&self.descriptor.inbound, &delivery.sender, item.cleared()).map(|hold| {
            match hold {
                PolicyHold::Script if delivery.sender.external_hold => HELD_INGRESS,
                hold => hold.reason(),
            }
        })
    }

    /// The decision engine the session screens with and its mode, unless
    /// screening is off or has no engine.
    fn screening(&self) -> Option<((Decisions, DecisionContext), FeatureMode)> {
        let (decisions, context) = self.screener.as_ref().and_then(|source| source())?;
        let mode = screening_mode(&decisions)?;
        Some(((decisions, context), mode))
    }

    /// Whether stored messages may be read without checking their senders:
    /// `accept` reads every message, `auto` only what it would admit without
    /// review.
    fn reads_every_message(&self) -> Result<bool, String> {
        self.ensure_open()?;
        match self.descriptor.inbound {
            InboundPolicy::Accept => Ok(true),
            InboundPolicy::Auto => Ok(false),
            InboundPolicy::Hold | InboundPolicy::Refuse => Err(HISTORY_HELD.into()),
        }
    }

    /// What this session may read of `stored` under its inbound policy now,
    /// each message under a name a thread reply can answer, and how many
    /// it withholds, with neither text, sender nor name.
    fn readable(
        &mut self,
        stored: Vec<StoredMessage>,
    ) -> Result<(Vec<StoredPeerMessage>, usize), String> {
        let every_message = self.reads_every_message()?;
        let mut withheld = 0;
        let mut messages = Vec::with_capacity(stored.len());
        for StoredMessage {
            seq,
            message,
            replies,
        } in stored
        {
            if !every_message && !automatically_readable(&message.sender) {
                withheld += 1;
                continue;
            }
            let audience = peer_audience(message.audience);
            let name =
                self.bound_message_name(&message.sender.route, &message.message_id, &audience)?;
            messages.push(StoredPeerMessage {
                seq,
                message: name,
                topic: audience.topic().map(str::to_owned),
                replies,
                sender_name: message.sender.name,
                sender_handle: message.sender.handle,
                external: message.sender.external,
                sent_ms: message.created_ms,
                text: message.text,
            });
        }
        Ok((messages, withheld))
    }

    /// Whether `sender` is on this machine: the hub attests it is, or it
    /// came from the history this machine keeps.
    fn same_node(&self, sender: &Sender) -> bool {
        sender.node.as_ref().is_none_or(|node| {
            self.node
                .load()
                .as_deref()
                .is_some_and(|own| *own == node.id)
        })
    }

    /// The label of `sender`'s machine when it is not this one.
    fn sender_machine(&self, sender: &Sender) -> Option<String> {
        sender
            .node
            .as_ref()
            .filter(|node| !node.label.is_empty() && !self.same_node(sender))
            .map(|node| node.label.clone())
    }

    fn has_waiting(&self) -> bool {
        self.inbox.iter().any(InboxItem::is_waiting) || self.work.offered()
    }

    fn reevaluate(&mut self) {
        self.reevaluate_work();
        // Moving pending messages to held must not evict accepted messages. Admission
        // caps the combined queue at MAX_HELD so later policy tightening always fits.
        for index in 0..self.inbox.len() {
            let item = &self.inbox[index];
            if matches!(
                item.state,
                ItemState::Screening | ItemState::Claimed(_) | ItemState::Staged
            ) {
                continue;
            }
            let reason = self.hold_reason(item);
            let unchanged = match (&item.state, reason) {
                (ItemState::Pending, None) => true,
                (ItemState::Held(held), Some(reason)) => held == reason,
                _ => false,
            };
            if !unchanged {
                let was_held = matches!(item.state, ItemState::Held(_));
                self.inbox[index].state =
                    reason.map_or(ItemState::Pending, |reason| ItemState::Held(reason.into()));
                self.report_state(&self.inbox[index]);
                if was_held != reason.is_some() {
                    self.offer(index);
                }
            }
        }
    }

    fn offer_waiting(&mut self) {
        for index in 0..self.inbox.len() {
            if matches!(
                self.inbox[index].state,
                ItemState::Pending | ItemState::Held(_)
            ) {
                self.offer(index);
            }
        }
    }

    /// Shows the observer the message at `index` as it becomes held or
    /// queued.
    fn offer(&self, index: usize) {
        self.observe(&self.inbox[index]);
    }

    fn observe(&self, item: &InboxItem) {
        if let Some(observer) = self
            .observer
            .as_ref()
            .filter(|_| item.screen_hold.is_none() && !matches!(item.state, ItemState::Screening))
        {
            observer.observe(&item.observed());
        }
    }

    /// Settles what screening means for `item`: the label it carries, the
    /// hold only its owner may release, and whether it waits for a turn or
    /// for review.
    fn admit_screened(&mut self, item: &mut InboxItem, judgement: Judgement) {
        item.origin.screening = judgement.screening;
        item.screen_hold = judgement.hold;
        item.state = self
            .hold_reason(item)
            .map_or(ItemState::Pending, |reason| ItemState::Held(reason.into()));
        self.interrupt_for(item);
    }

    /// Asks the turn working on this session's commission to stop its step
    /// once guidance that interrupts it waits for that turn, never while
    /// the guidance is held.
    fn interrupt_for(&mut self, item: &InboxItem) {
        let Some(held) = self.work.commission.as_ref().map(|owned| owned.id) else {
            return;
        };
        if matches!(item.state, ItemState::Pending)
            && item
                .delivery
                .commission
                .as_ref()
                .is_some_and(|tag| tag.interrupts(held))
        {
            self.work.interrupt(INTERRUPTED_BY_GUIDANCE.into());
        }
    }

    /// Reports whether a received message waits for a turn or for review.
    fn report_state(&self, item: &InboxItem) {
        match &item.state {
            ItemState::Held(reason) => {
                self.report(&item.delivery, STATUS_HELD, Some(outward(reason)));
            }
            ItemState::Screening => self.report(&item.delivery, STATUS_QUEUED, Some(SCREENING)),
            ItemState::Pending | ItemState::Claimed(_) | ItemState::Staged => {
                self.report(&item.delivery, STATUS_QUEUED, None)
            }
        }
    }

    /// Reports what became of a message this session received.
    fn report(&self, delivery: &Delivery, status: &'static str, reason: Option<&str>) {
        self.ledger.note(HistoryNote::Reached {
            sender_route: delivery.sender.route.target(),
            message_id: delivery.message_id.clone(),
            name: self.descriptor.name.clone(),
            handle: self.claimed_handle(),
            status: status.into(),
            reason: reason.map(str::to_owned),
        });
    }

    /// Reports a message the conversation took in.
    fn report_delivered(&self, item: &InboxItem) {
        self.report(&item.delivery, STATUS_DELIVERED, None);
        self.report_seen(item);
    }

    /// Reports a message the user rejected, so catch-up never offers it again.
    fn report_rejected(&self, item: &InboxItem) {
        self.report(&item.delivery, STATUS_REJECTED, Some(REJECTED));
        self.report_seen(item);
    }

    fn report_seen(&self, item: &InboxItem) {
        if item.delivery.audience.topic().is_some() {
            self.ledger.note(HistoryNote::Seen {
                sender_route: item.delivery.sender.route.target(),
                message_id: item.delivery.message_id.clone(),
            });
        }
    }
}

impl SessionInner {
    fn close(&self) {
        let released = self.close_locked(&mut lock(&self.state));
        self.mark_released(released);
    }

    /// Answers the commission the session let go, which the caller marks
    /// through [`Self::mark_released`] once it unlocked `state`.
    fn close_locked(&self, state: &mut SessionState) -> Option<OwnedCommission> {
        let commission = state.close_work();
        state.open = false;
        state.epoch += 1;
        let mut released = 0;
        for item in mem::take(&mut state.inbox) {
            match item.state {
                ItemState::Claimed(_) => state.inbox.push_back(item),
                ItemState::Staged => released += item.bytes,
                ItemState::Screening | ItemState::Pending | ItemState::Held(_) => {
                    released += item.bytes;
                    state.report(&item.delivery, STATUS_DROPPED, Some(CLOSED));
                }
            }
        }
        self.host.bytes.fetch_sub(released, Ordering::AcqRel);
        state.bytes -= released;
        state.outgoing.clear();
        state.publications.clear();
        state.dedup.clear();
        state.reviews.clear();
        state.claim = None;
        state.observer = None;
        if let Some(agent) = self.agent {
            self.host.settlements.release(agent);
        }
        self.host.changed.notify(usize::MAX);
        commission
    }

    fn mark_released(&self, released: Option<OwnedCommission>) {
        if let Some(owned) = released {
            self.mark_commission(owned.id, owned.attempt, SpanKind::Release);
        }
    }

    /// Queues `delivery`, held when policy says so, and shows it to the
    /// observer. `None` when it would
    /// exceed the session or process byte limit.
    fn enqueue(
        &self,
        state: &mut SessionState,
        delivery: Delivery,
        encoded: usize,
        reply_to: Option<String>,
        entry: Entry,
    ) -> Result<Option<SendReceipt>, String> {
        let naming = state.naming(&delivery)?;
        let origin = PeerMessageOrigin {
            delivery: entry.settlement.as_ref().map(settlement::delivery_identity),
            ..naming.origin(
                &delivery,
                reply_to,
                None,
                state.sender_machine(&delivery.sender),
            )
        };
        let bytes = encoded
            + serde_json::to_vec(&Message::peer_observation(
                delivery.text.clone(),
                origin.clone(),
            ))
            .map_err(|error| error.to_string())?
            .len();
        if state.bytes + bytes > MAX_SESSION_BYTES
            || self
                .host
                .bytes
                .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                    current
                        .checked_add(bytes)
                        .filter(|next| *next <= MAX_PROCESS_BYTES)
                })
                .is_err()
        {
            return Ok(None);
        }
        state.bind_names(naming);
        self.supersede(state, &delivery);
        let mut item = InboxItem {
            delivery,
            origin,
            bytes,
            state: ItemState::Screening,
            approved_epoch: None,
            passive: entry.passive,
            settlement: entry.settlement,
            screen_hold: None,
        };
        state.bytes += bytes;
        if let Some(judgement) = self.judgement(state, &item.delivery) {
            state.admit_screened(&mut item, judgement);
            if item.needs_nothing() {
                return Ok(Some(self.file(state, item)));
            }
        }
        let receipt = item.receipt();
        let finished = item
            .delivery
            .commission
            .as_ref()
            .is_some_and(CommissionTag::is_outcome);
        state.report_state(&item);
        state.inbox.push_back(item);
        state.offer(state.inbox.len() - 1);
        self.host.changed.notify(usize::MAX);
        if finished {
            self.commission_finished.notify(usize::MAX);
        }
        Ok(Some(receipt))
    }

    /// Files `item`, which needs nothing from this session, in the message
    /// history without a turn, shows it to hooks, and settles it with the
    /// hub.
    fn file(&self, state: &mut SessionState, item: InboxItem) -> SendReceipt {
        let receipt = SendReceipt::new(STATUS_DELIVERED, &item.delivery.message_id, Some(FILED));
        state.observe(&item);
        state.report(&item.delivery, STATUS_DELIVERED, Some(FILED));
        state.report_seen(&item);
        if let Some(entry) = state.dedup.get_mut(&item.delivery.dedup_key()) {
            entry.receipt = receipt.clone();
        }
        if let Some(settlement) = &item.settlement {
            self.host
                .settlements
                .journal_then_owe(settlement, SettlementOutcome::Settled);
        }
        state.bytes -= item.bytes;
        self.host.bytes.fetch_sub(item.bytes, Ordering::AcqRel);
        self.host.changed.notify(usize::MAX);
        receipt
    }

    /// Drops the progress reports `delivery` replaces that no turn or
    /// hook took yet, settling each with the hub.
    fn supersede(&self, state: &mut SessionState, delivery: &Delivery) {
        if let Some(newer) = &delivery.commission {
            self.drop_unread(state, |older| older.superseded_by(newer), SUPERSEDED);
        }
    }

    /// Drops the guidance on commission `id` that no turn or hook took
    /// yet, once this session no longer works on it, settling each with the
    /// hub, which told the requester it went unread.
    fn drop_guidance(&self, state: &mut SessionState, id: CommissionId) {
        self.drop_unread(
            state,
            |tag| tag.id == id && tag.guidance.is_some(),
            GUIDANCE_DROPPED,
        );
    }

    /// Drops the commission mail `dropped` picks that no turn or hook
    /// took yet, settling each with the hub and reporting it dropped.
    fn drop_unread(
        &self,
        state: &mut SessionState,
        dropped: impl Fn(&CommissionTag) -> bool,
        reason: &str,
    ) {
        let mut released = 0;
        let mut gone = Vec::new();
        state.inbox.retain(|item| {
            let drops = matches!(
                item.state,
                ItemState::Screening | ItemState::Pending | ItemState::Held(_)
            ) && item.delivery.commission.as_ref().is_some_and(&dropped);
            if drops {
                released += item.bytes;
                if let Some(settlement) = &item.settlement {
                    self.host
                        .settlements
                        .journal_then_owe(settlement, SettlementOutcome::Settled);
                }
                gone.push(item.delivery.clone());
            }
            !drops
        });
        for delivery in &gone {
            state.report(delivery, STATUS_DROPPED, Some(reason));
        }
        state.bytes -= released;
        self.host.bytes.fetch_sub(released, Ordering::AcqRel);
    }

    /// What screening means for `delivery` now: its cached verdict, or none
    /// while a screener checks it and tells this session once it is done.
    fn judgement(&self, state: &SessionState, delivery: &Delivery) -> Option<Judgement> {
        if delivery
            .commission
            .as_ref()
            .is_some_and(CommissionTag::owner_sent)
        {
            return Some(Judgement {
                screening: None,
                hold: None,
            });
        }
        let key = ScreenKey::of(delivery);
        match state.screening() {
            None => Some(judge(None, None)),
            Some((_, mode)) if let Some(verdict) = self.host.screener.cached(&key) => {
                Some(judge(Some(&verdict), Some(&mode)))
            }
            Some((screener, mode)) => {
                match self
                    .host
                    .screener
                    .submit(key, delivery, screener, Weak::clone(&self.this))
                {
                    Submitted::Waiting => None,
                    Submitted::Refused(verdict) => Some(judge(Some(&verdict), Some(&mode))),
                }
            }
        }
    }

    /// Moves the message `key` names from screening to a turn or to the
    /// owner's review, as `verdict` means under the mode in force now. A
    /// `verdict` of `None` means screening turned off before it found one.
    fn screened(&self, key: &ScreenKey, verdict: Option<&MailVerdict>) {
        let mut state = lock(&self.state);
        let mode = state.screening().map(|(_, mode)| mode);
        if state.screened_work(key, judge(verdict, mode.as_ref())) {
            self.host.changed.notify(usize::MAX);
        }
        let Some(index) = state.inbox.iter().position(|item| {
            matches!(item.state, ItemState::Screening) && ScreenKey::of(&item.delivery) == *key
        }) else {
            return;
        };
        let Some(mut item) = state.inbox.remove(index) else {
            return;
        };
        state.admit_screened(&mut item, judge(verdict, mode.as_ref()));
        if item.needs_nothing() {
            let settlement = item.settlement.clone();
            let receipt = self.file(&mut state, item);
            if let Some(settlement) = settlement
                && let Some((link, _)) = self.host.mail()
            {
                link.admitted(settlement.token, receipt.status, receipt.reason);
            }
            return;
        }
        let receipt = item.receipt();
        if let Some(entry) = state.dedup.get_mut(&item.delivery.dedup_key()) {
            entry.receipt = receipt.clone();
        }
        state.report_state(&item);
        if let Some(settlement) = &item.settlement {
            if let Some(verdict) = verdict {
                self.host.settlements.screened(settlement, verdict);
            }
            if let Some((link, _)) = self.host.mail() {
                link.admitted(settlement.token.clone(), receipt.status, receipt.reason);
            }
        }
        state.inbox.insert(index, item);
        state.offer(index);
        self.host.changed.notify(usize::MAX);
    }

    /// Queues a caught-up topic message as a passive item, unless this
    /// registration already has it or would not accept it live.
    fn admit_passive(&self, delivery: Delivery) -> Result<(), String> {
        let encoded = serde_json::to_vec(&delivery)
            .map_err(|error| error.to_string())?
            .len();
        let mut state = lock(&self.state);
        if !state.open
            || state.dedup.contains_key(&delivery.dedup_key())
            || state
                .inbox
                .iter()
                .any(|item| item.delivery.same_message(&delivery))
            || !subscribed(&delivery.audience, &state.topics, state.broadcasts)
            || state.descriptor.inbound == InboundPolicy::Refuse
            || delivery.sender.mode == WireMode::ReadOnly
            || state.inbox.len() >= MAX_PENDING.min(MAX_HELD)
        {
            return Ok(());
        }
        let entry = Entry {
            passive: true,
            ..Entry::default()
        };
        self.enqueue(&mut state, delivery, encoded, None, entry)?;
        Ok(())
    }

    /// Admits `delivery` while its sender may still retry it, or while the
    /// hub's queue keeps it when it comes with `queued_until_ms`. Mail the
    /// hub keeps until its `settlement` is kept here too until a
    /// conversation takes it in.
    fn receive(
        &self,
        delivery: Delivery,
        queued_until_ms: Option<u64>,
        settlement: Option<MailSettlement>,
        now: Instant,
        now_ms: u64,
    ) -> Result<SendReceipt, String> {
        let route = Route::parse(&delivery.target)?;
        if route.host != self.route.host
            || route.generation != self.route.generation
            || route.session != self.route.session
        {
            return Ok(SendReceipt::new(
                STATUS_REFUSED,
                &delivery.message_id,
                Some(STALE_TARGET),
            ));
        }
        if !delivery.has_valid_metadata() {
            return Err("Invalid peer message metadata or text bounds".into());
        }
        let skew_ms = CLOCK_SKEW.as_millis() as u64;
        let retry_expires_ms = retry_expiry(delivery.issued_ms);
        let valid_until_ms = queued_until_ms.map_or(retry_expires_ms, |until_ms| {
            until_ms.saturating_add(skew_ms)
        });
        if now_ms > valid_until_ms || delivery.issued_ms.saturating_sub(now_ms) > skew_ms {
            return Ok(SendReceipt::new(
                STATUS_REFUSED,
                &delivery.message_id,
                Some(EXPIRED_DELIVERY),
            ));
        }
        // A queued redelivery comes back soon after the hub lost its answer,
        // so its identity is kept no longer than a live one's.
        let dedup_expires_ms = valid_until_ms.min(retry_expiry(now_ms.max(delivery.issued_ms)));
        let encoded = serde_json::to_vec(&delivery).map_err(|error| error.to_string())?;
        let fingerprint = Sha256::digest(&encoded).into();
        let text: [u8; 32] = Sha256::digest(delivery.text.as_bytes()).into();
        let dedup_key = delivery.dedup_key();
        let mut state = lock(&self.state);
        if !state.open {
            return Ok(SendReceipt::new(
                STATUS_REFUSED,
                &delivery.message_id,
                Some(CLOSED),
            ));
        }
        if let Some(previous) = state.dedup.get(&dedup_key) {
            if previous.fingerprint != fingerprint {
                return Err(IDENTITY_REUSED.into());
            }
            let receipt = previous.receipt.clone();
            // The hub offers mail again under a fresh token once it lost the
            // answer to the last offer, and takes only that one's settlement.
            if let Some(settlement) = settlement
                && let Some(item) = state
                    .inbox
                    .iter_mut()
                    .find(|item| item.delivery.same_message(&delivery))
            {
                item.settlement = Some(settlement);
            }
            return Ok(receipt);
        }
        if !has_retry_room(&mut state.dedup, now_ms, |entry| entry.expires_ms) {
            return Ok(SendReceipt::new(
                STATUS_RATE_LIMITED,
                &delivery.message_id,
                Some(RETRY_FULL),
            ));
        }
        let session = delivery.sender.route.session;
        let reply_to = delivery
            .reply_to
            .as_deref()
            .map(|message_id| {
                state.reply_name(
                    &delivery.sender,
                    message_id,
                    delivery.reply_sender.as_deref(),
                )
            })
            .transpose()?;
        while state
            .arrivals
            .front()
            .is_some_and(|arrival| now.saturating_duration_since(arrival.at) >= RATE_WINDOW)
        {
            state.arrivals.pop_front();
        }
        let caught_up = state
            .inbox
            .iter()
            .position(|item| item.delivery.same_message(&delivery));
        let receipt = if let Some(index) = caught_up {
            // Caught up before it arrived; sent live, it may now start a turn.
            let item = &mut state.inbox[index];
            item.passive = false;
            let receipt = item.receipt();
            self.host.changed.notify(usize::MAX);
            receipt
        } else if !subscribed(&delivery.audience, &state.topics, state.broadcasts)
            && !delivery
                .thread
                .as_ref()
                .is_some_and(|thread| thread.root_author)
        {
            SendReceipt::new(STATUS_REFUSED, &delivery.message_id, Some(NOT_SUBSCRIBED))
        } else if state.descriptor.inbound == InboundPolicy::Refuse
            || delivery.sender.mode == WireMode::ReadOnly
        {
            SendReceipt::new(STATUS_REFUSED, &delivery.message_id, Some(REFUSED_POLICY))
        } else if state
            .arrivals
            .iter()
            .any(|arrival| arrival.session == session && arrival.text == text)
        {
            SendReceipt::new(STATUS_REFUSED, &delivery.message_id, Some(DUPLICATE))
        } else if state.arrivals.len() >= state.inbound_rate
            || state
                .arrivals
                .iter()
                .filter(|arrival| arrival.session == session)
                .count()
                >= state.sender_rate
        {
            SendReceipt::new(
                STATUS_RATE_LIMITED,
                &delivery.message_id,
                Some(RATE_EXCEEDED),
            )
        } else if state.inbox.len() >= MAX_PENDING.min(MAX_HELD) {
            SendReceipt::new(STATUS_RATE_LIMITED, &delivery.message_id, Some(FULL))
        } else {
            let entry = Entry {
                settlement: settlement.clone(),
                ..Entry::default()
            };
            let enqueued =
                self.enqueue(&mut state, delivery.clone(), encoded.len(), reply_to, entry)?;
            match enqueued {
                Some(receipt) => {
                    state.arrivals.push_back(Arrival {
                        at: now,
                        session,
                        text,
                    });
                    if let Some(settlement) = settlement
                        && receipt.status != STATUS_DELIVERED
                    {
                        let verdict = self.host.screener.cached(&ScreenKey::of(&delivery));
                        self.host.settlements.keep(
                            &AdmittedMail {
                                delivery,
                                settlement,
                                queued_until_ms,
                            },
                            verdict.as_ref(),
                        );
                    }
                    receipt
                }
                None => SendReceipt::new(STATUS_RATE_LIMITED, &delivery.message_id, Some(FULL)),
            }
        };
        // A message refused for now was never taken: its retry is judged again.
        if receipt.status != STATUS_RATE_LIMITED {
            state.dedup.insert(
                dedup_key,
                DedupEntry {
                    fingerprint,
                    expires_ms: dedup_expires_ms,
                    receipt: receipt.clone(),
                },
            );
        }
        Ok(receipt)
    }
}

impl Drop for SessionInner {
    fn drop(&mut self) {
        self.close();
    }
}

impl PeerClaim {
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn commit(self) {
        self.finish(false);
    }

    pub fn stage(self) {
        self.finish(true);
    }

    fn finish(mut self, stage: bool) {
        let mut state = lock(&self.session.0.state);
        let mut bytes = 0;
        let retain = stage && state.open;
        if let Some((cause, chain)) = state
            .inbox
            .iter()
            .filter(|item| matches!(item.state, ItemState::Claimed(id) if id == self.claim_id))
            .filter_map(|item| Some((item.delivery.chain.as_ref()?, &item.delivery)))
            .max_by_key(|(chain, _)| chain.hop)
            .map(|(chain, delivery)| (MessageKey::of(delivery), chain.chain_id.clone()))
        {
            state.cause = Some(cause);
            state.cause_chain = Some(chain);
        }
        for mut item in mem::take(&mut state.inbox) {
            if matches!(item.state, ItemState::Claimed(id) if id == self.claim_id) {
                state.report_delivered(&item);
                if !retain {
                    bytes += item.bytes;
                    // Nothing saves a conversation that commits without staging.
                    if let Some(settlement) = item.settlement {
                        self.session
                            .0
                            .host
                            .settlements
                            .journal_then_owe(&settlement, SettlementOutcome::Settled);
                    }
                    continue;
                }
                item.state = ItemState::Staged;
            }
            state.inbox.push_back(item);
        }
        state.bytes -= bytes;
        self.session.0.host.bytes.fetch_sub(bytes, Ordering::AcqRel);
        state.work.settle_claim(self.claim_id, true);
        state.reevaluate();
        self.committed = true;
        self.session.0.host.changed.notify(usize::MAX);
    }
}

impl Drop for PeerClaim {
    fn drop(&mut self) {
        if !self.committed {
            let mut state = lock(&self.session.0.state);
            if state.open {
                for item in &mut state.inbox {
                    if matches!(item.state, ItemState::Claimed(id) if id == self.claim_id) {
                        item.state = ItemState::Pending;
                    }
                }
            } else {
                let mut released = 0;
                for item in mem::take(&mut state.inbox) {
                    if matches!(item.state, ItemState::Claimed(id) if id == self.claim_id) {
                        released += item.bytes;
                        state.report(&item.delivery, STATUS_DROPPED, Some(CLOSED));
                    } else {
                        state.inbox.push_back(item);
                    }
                }
                state.bytes -= released;
                self.session
                    .0
                    .host
                    .bytes
                    .fetch_sub(released, Ordering::AcqRel);
            }
            state.work.settle_claim(self.claim_id, false);
            state.reevaluate();
            self.session.0.host.changed.notify(usize::MAX);
        }
    }
}

impl HostInner {
    /// `None` when another live session of this host holds the name. The
    /// hub keeps a name unique across processes.
    fn claim(
        &self,
        session: SessionId,
        handle: &str,
        space: SpaceId,
    ) -> Result<Option<HandleClaim>, String> {
        let handle = parse_handle(handle)?;
        if let Some((reserved, claim)) = lock(&self.reserved).remove(&session)
            && reserved == space
            && claim.handle == handle
        {
            return Ok(Some(claim));
        }
        Ok(self
            .unclaimed_here(&handle, space)
            .then_some(HandleClaim::chosen(handle)))
    }

    /// Whether no session of this host holds or reserved `handle`.
    fn unclaimed_here(&self, handle: &str, space: SpaceId) -> bool {
        let reserved = lock(&self.reserved)
            .values()
            .any(|(held, claim)| *held == space && claim.handle == handle);
        !reserved
            && !lock(&self.sessions)
                .values()
                .filter_map(Weak::upgrade)
                .any(|session| {
                    session
                        .space
                        .current()
                        .is_ok_and(|view| view.space() == space)
                        && lock(&session.state).claimed_handle().as_deref() == Some(handle)
                })
    }

    /// The sessions that take messages and the agents asleep, as the hub's
    /// directory lists them.
    async fn discover(
        self: &Arc<Self>,
        session: SessionId,
        space: SpaceId,
    ) -> Result<Directory, String> {
        if !self.messaging {
            return Err(MESSAGING_OFF.into());
        }
        let (link, pushed) = self.mail().ok_or(NO_HUB)?;
        if let Some(pushed) = pushed {
            push_roster(&Arc::downgrade(self), link.as_ref(), &pushed).await;
        }
        link.directory(session, space).await
    }

    /// Where this host's mail goes: the hub of this machine's own server
    /// when the hub names the machine it welcomed this host on, else a
    /// paired hub. From General it asks as a hub that knows no spaces reads
    /// it.
    async fn hub_reach(&self, session: SessionId, space: SpaceId) -> HubReach {
        let Some((link, _)) = self.mail() else {
            return HubReach::Missing;
        };
        let status = if space == GENERAL {
            MailCommand::Status
        } else {
            MailCommand::As {
                actor: MailActor::Session { session, space },
                request: Box::new(MailCommand::Status),
            }
        };
        match link.command(status).await {
            CommandAnswer::Status { status } if status.hub.id == link.node().id => {
                HubReach::Local { status: *status }
            }
            CommandAnswer::Status { status } => HubReach::Paired { status: *status },
            CommandAnswer::Refused { reason } => HubReach::Failed { reason },
            _ => HubReach::Failed {
                reason: NO_HUB_STATUS.to_owned(),
            },
        }
    }

    /// What this host asks of its hub's history outside every session, under
    /// a route of its own that no session holds.
    fn ledger(self: &Arc<Self>) -> Result<Ledger, String> {
        let route = Route {
            host: self.incarnation.clone(),
            session: SessionId::generate(),
            generation: token()?,
        };
        Ok(Ledger::new(self, &route))
    }

    /// The history of the in-process hub this host is linked to.
    #[cfg(debug_assertions)]
    fn hub_history(&self) -> MessageHistory {
        lock(&self.hub_history)
            .clone()
            .unwrap_or_else(|| MessageHistory::stopped().0)
    }

    #[cfg(debug_assertions)]
    fn keep_hub_history(&self, history: Option<MessageHistory>) {
        *lock(&self.hub_history) = history;
    }

    fn mail(&self) -> Option<Mail> {
        lock(&self.mail).as_ref().map(|attached| {
            let pushed = attached
                .pushing
                .as_ref()
                .map(|(pushed, _)| Arc::clone(pushed));
            (Arc::clone(&attached.link), pushed)
        })
    }

    /// The sessions registered for messaging, each with what it does where
    /// the process said.
    fn mail_roster(&self) -> Vec<PeerInfo> {
        let sessions: Vec<_> = lock(&self.sessions)
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        let presences = lock(&self.presences);
        sessions
            .iter()
            .filter_map(|session| {
                let space = session.space.current().ok()?.space();
                let state = lock(&session.state);
                state.open.then(|| PeerInfo {
                    space: (space != GENERAL).then_some(space),
                    target: session.route.target(),
                    session_id: session.route.session,
                    name: state.descriptor.name.clone(),
                    handle: state.claimed_handle(),
                    derived: state.claim.as_ref().is_some_and(|claim| claim.derived),
                    cwd: state.descriptor.cwd.clone(),
                    busy: state.descriptor.busy,
                    blocked: state.wakes_suppressed || state.descriptor.blocked,
                    inbound: state.descriptor.inbound.clone(),
                    topics: state.topics.clone(),
                    broadcasts: state.broadcasts,
                    groups: state.groups.clone(),
                    status: presences
                        .get(&session.route.session)
                        .map(|presence| presence.status.clone()),
                    agent: session.agent,
                })
            })
            .collect()
    }

    /// Whether this host holds `session`, for messaging or only for a
    /// take-over.
    fn lists(&self, session: SessionId) -> bool {
        lock(&self.presences).contains_key(&session)
            || lock(&self.sessions)
                .get(&session)
                .and_then(Weak::upgrade)
                .is_some_and(|registered| lock(&registered.state).open)
    }

    /// Hands `request` to the loop that hears [`PeerHost::take_releases`],
    /// or says why it cannot.
    fn hand_release(&self, request: ReleaseRequest) -> Result<(), &'static str> {
        let Some(requests) = lock(&self.releases).clone() else {
            return Err(NOT_LISTED);
        };
        if !self.lists(request.session()) {
            return Err(UNKNOWN_SESSION);
        }
        requests.try_send(request).map_err(|refused| match refused {
            flume::TrySendError::Full(_) => TOO_MANY_RELEASES,
            flume::TrySendError::Disconnected(_) => NOT_LISTED,
        })
    }

    /// Hands `delivery` to the session its target names.
    fn accept(
        &self,
        delivery: Delivery,
        queued_until_ms: Option<u64>,
        settlement: Option<MailSettlement>,
    ) -> Result<SendReceipt, String> {
        if !self.messaging {
            return Err(MESSAGING_OFF.into());
        }
        let route = Route::parse(&delivery.target)?;
        let session = lock(&self.sessions)
            .get(&route.session)
            .and_then(Weak::upgrade);
        let Some(session) = session else {
            return Ok(SendReceipt::new(
                STATUS_REFUSED,
                &delivery.message_id,
                Some(STALE_TARGET),
            ));
        };
        if let Some(settlement) = &settlement
            && let Some(answered) = self.answered(&session, &delivery, settlement)
        {
            return Ok(answered);
        }
        session.receive(
            delivery,
            queued_until_ms,
            settlement,
            Instant::now(),
            wall_ms(),
        )
    }

    /// What this host answers queued mail it need not admit: mail for
    /// another agent or message, and mail the journal already answered,
    /// whose settlement it owes the hub again.
    fn answered(
        &self,
        session: &SessionInner,
        delivery: &Delivery,
        settlement: &MailSettlement,
    ) -> Option<SendReceipt> {
        let refused = |reason| {
            Some(SendReceipt::new(
                STATUS_REFUSED,
                &delivery.message_id,
                Some(reason),
            ))
        };
        if settlement.message_id != delivery.message_id
            || settlement.sender_route != delivery.sender.route.target()
        {
            return refused(FOREIGN_SETTLEMENT);
        }
        if session
            .agent
            .is_some_and(|agent| agent != settlement.token.agent)
        {
            return refused(OTHER_AGENT);
        }
        let record = match self.settlements.lookup(settlement) {
            Ok(record) => record?,
            Err(error) => {
                warn!(%error, message = delivery.message_id, "delivery journal unavailable");
                return Some(SendReceipt::new(
                    STATUS_RATE_LIMITED,
                    &delivery.message_id,
                    Some(JOURNAL_UNAVAILABLE),
                ));
            }
        };
        if record.digest != settlement.digest {
            return refused(IDENTITY_REUSED);
        }
        let (receipt, outcome) = match record.status {
            JournalStatus::Delivered => (
                SendReceipt::new(STATUS_QUEUED, &delivery.message_id, None),
                SettlementOutcome::Settled,
            ),
            JournalStatus::Refused => (
                SendReceipt::new(STATUS_REFUSED, &delivery.message_id, Some(REJECTED)),
                SettlementOutcome::Rejected {
                    reason: REJECTED.into(),
                },
            ),
            JournalStatus::Held | JournalStatus::Queued => return None,
        };
        self.settlements.journal_then_owe(settlement, outcome);
        Some(receipt)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::slice::from_ref;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Instant;

    use caudra_apps::meta::is_messaging_name;
    use caudra_apps::sessions::MAX_MESSAGE_BYTES;
    use caudra_config::{
        DEFAULT_INBOUND_PER_MINUTE, DEFAULT_SENDER_PER_MINUTE, InboundPolicy, MessagingConfig,
    };
    use caudra_hooks::meta::INVALID_NAME;
    use caudra_providers::{Message, PeerAudience, PeerMessageOrigin, expand_message};
    use caudra_storage::agents::DEFAULT_MAX_HOPS;
    use caudra_storage::id::{
        AgentId, CommissionId, MAX_PEER_NAME_BODY, PeerNameId, SessionId, SpaceId,
    };
    use caudra_storage::messages::{
        CommissionState, HistoryChannel, MessageRef, MessageThread, ReportKind,
    };
    use caudra_storage::projects::project_label;
    use caudra_storage::sessions::{
        DEFAULT_TITLE, PermissionMode, StoredInboundPolicy, StoredPeerControls,
    };
    use caudra_terminal_host::status::{PaneShell, PaneState, PaneSubagent};
    use futures_lite::future::poll_once;
    use tempfile::{Builder, TempDir};
    use test_case::test_case;

    use crate::native::WirePeerCommand;

    use super::commission::{CommissionTag, GuidanceFrom, GuidanceTag};
    use super::hub::{
        ALIAS_HELD, HOP_LIMIT, HubHistory, LOOPBACK_LABEL, LOOPBACK_NODE, MAIL_RETENTION,
        MailRouter, MemoryMailStore, RouterOptions,
    };
    use super::mail::{
        Answered, CommandAnswer, Directory, HUB_LOST, HubStatus, MailCommand, MailFuture, MailLink,
    };
    use super::script::tests::{hosted, script, script_hub, script_publish, script_send};
    use super::setup::HubReach;
    use super::{
        AGENT_SEPARATOR, AMBIGUOUS_REPLY, ANSWERS_TO, CLAIM_BATCH, CLOCK_SKEW, CLOSED,
        DIRECT_PUBLICATION, DUPLICATE, DedupEntry, Delivery, EXPIRED_DELIVERY, FULL, HANDLE_PREFIX,
        HELD_BLOCKED, HELD_EXTERNAL, HELD_INGRESS, HELD_POLICY, HISTORY_HELD, HandleClaim,
        INVALID_HANDLE, INVALID_TARGET, INVALID_TEXT, Issued, MAX_BODY_BYTES, MAX_DEDUP, MAX_HELD,
        MAX_HISTORY_PAGE, MAX_MESSAGE_NAMES, MAX_NAME_ATTEMPTS, MAX_PEER_NAMES, MAX_PROCESS_BYTES,
        MAX_SESSION_BYTES, MESSAGE_WORDS, MESSAGING_OFF, MessageChannel, MessageIdentity,
        MessageKey, MessageObserver, NAME_COLLISION, NO_HUB, NOT_HELD, NOT_RECORDED,
        NOT_SUBSCRIBED, NameSource, NameTable, ObservedMessage, ObservedSender, ObservedThread,
        Outgoing, PEER_WORDS, POLICY_FLOOR, PUBLISH_RATE_EXCEEDED, PeerCommand, PeerDecision,
        PeerDecisionResult, PeerDescriptor, PeerHistoryPage, PeerHost, PeerInfo, PeerSession,
        PeerStatus, PeerSummary, PublishReceipt, QueuedSummary, RATE_EXCEEDED, RATE_WINDOW,
        REFUSED_POLICY, REJECTED, REQUEST_CONFLICT, RETRY_EXPIRED, RETRY_FULL, RETRY_WINDOW,
        REUSED_REQUEST, RecipientStatus, RequestIdentity, Route, SEND_BLOCKED, STALE_REVIEW,
        STALE_TARGET, STATUS_DROPPED, STATUS_HELD, STATUS_QUEUED, STATUS_RATE_LIMITED,
        STATUS_REFUSED, STATUS_UNAVAILABLE, STATUS_UNKNOWN, SendFailure, SendFailureKind,
        SendOrigin, SendReceipt, Sender, SenderNode, ThreadStamp, UNKNOWN_HANDLE, UNKNOWN_REPLY,
        UNKNOWN_TARGET, UNTIL_RESUMED, WireMode, automatically_readable, derived_handles,
        handle_address, handle_in_use, literal, lock, message_name, parse_handle,
        parse_handle_address, phrase_handles, token,
        topics::{INVALID_PATTERN, INVALID_TOPIC},
        valid_handle, valid_name, wall_ms,
    };
    use crate::AgentMode;
    use crate::types::{TodoItem, TodoPriority, TodoStatus};

    const TEXT: &str = "/compact !not-a-command @not-an-attachment";
    const TODO_TEXT: &str = "Write the parser";
    const OTHER_TEXT: &str = "A separate request with its own text";
    const INGRESS_TOKEN: &str = "mtk_brisk-calm-otter";
    const REPLY_TEXT: &str = "A reply to the original request";
    const QUEUED: &str = "queued";
    const HELD: &str = "held";
    const REFUSED: &str = "refused";
    const RATE_LIMITED: &str = "rate_limited";
    const UNKNOWN: &str = "unknown";
    const MESSAGE_NAME: &str = "pmsg_brisk-calm-otter";
    const OTHER_MESSAGE_NAME: &str = "pmsg_gentle-bright-falcon";
    const THIRD_MESSAGE_NAME: &str = "pmsg_quiet-keen-wren";
    const FOURTH_MESSAGE_NAME: &str = "pmsg_steady-warm-heron";
    const FREE_MESSAGE_NAME: &str = "pmsg_amber-swift-lark";
    const PEER_NAME: &str = "brisk-calm-otter-gentle-bright-falcon";
    const OTHER_PEER_NAME: &str = "gentle-bright-falcon-brisk-calm-otter";
    const REQUEST_ID: &str = "named-request";
    const RETRY_KEY: &str = "deploy-42";
    const REPLY_REQUEST_ID: &str = "named-reply";
    const ORIGINAL_REQUEST_ID: &str = "original-request";
    const OWN_HUB_NODE: &str = "own-hub";
    const BUILD_MODE: &str = "build";
    const PLAN_MODE: &str = "plan";
    const HANDLE: &str = "peer_ci-watcher";
    const SENDER_HANDLE: &str = "peer_deployer";
    const MISSING_HANDLE: &str = "peer_nobody-here";
    const MALFORMED_HANDLE: &str = "CI_Watcher";
    /// Pinned, not computed. A resumed session answers to the name derived
    /// from its id, so drift here renames every session out from under the
    /// agents and scripts that know it.
    const GENERATED_HANDLE: &str = "peer_charmed-logical-mudfish";
    const PINNED_SESSION: [u8; 16] = [7; 16];
    const TITLE: &str = "Nightly triage";
    const TITLED_HANDLE: &str = "peer_nightly-triage";
    const SECOND_TITLED_HANDLE: &str = "peer_nightly-triage-2";
    const OTHER_TITLE: &str = "Release checklist";
    const FORK_TITLE: &str = "Nightly triage (fork #2)";
    const FILLER_TITLE: &str = "Write the notes for the release";
    const FILLER_HANDLE: &str = "peer_write-notes-release";
    const LONG_TITLE: &str = "Investigate flaky integration tests on CI";
    const LONG_HANDLE: &str = "peer_investigate-flaky";
    const LONG_WORD_TITLE: &str = "Supercalifragilisticexpialidocious";
    const LONG_WORD_HANDLE: &str = "peer_supercalifragilisticexpi";
    const UNSPELLED_TITLE: &str = "日本語";
    const WORKTREE: &str = "a2a";
    const WORKTREE_HANDLE: &str = "peer_a2a";
    const UNSPELLED_WORKTREE: &str = "__";
    const LOW_RATE: usize = 2;
    const LOW_FANOUT: usize = 1;
    const TOPIC: &str = "ci.failures";
    const TOPIC_PATTERN: &str = "ci.*";
    const OTHER_PATTERN: &str = "deploy.**";
    const MALFORMED_PATTERN: &str = "CI";
    /// Delivers more than the removed sixteen-message budget while staying
    /// under the default recipient rate.
    const UNBUDGETED_ROUNDS: usize = 8;
    const HOOK: &str = "nightly-digest";
    const OTHER_HOOK: &str = "release-notes";
    const MALFORMED_HOOK: &str = "Nightly Digest";
    const MALFORMED_ROUTE: &str = "not-a-route";
    const SCRIPT_LABEL: &str = "nightly-ci";
    const SINGLE_RATE: usize = 1;
    const SUBAGENT_ID: &str = "task-1";
    const SUBAGENT_NAME: &str = "explore";
    const SUBAGENTS_NOT_LISTED: usize = 3;
    const REMOTE_NODE: &str = "desktop";
    const RETRY_MS: i64 = RETRY_WINDOW.as_millis() as i64;
    const SKEW_MS: i64 = CLOCK_SKEW.as_millis() as i64;
    const QUEUE_MS: i64 = MAIL_RETENTION.as_millis() as i64;
    const SHELLS_NOT_LISTED: usize = 2;

    pub(super) fn directory() -> TempDir {
        Builder::new()
            .prefix("cp-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(Path::new("/tmp").canonicalize().unwrap())
            .unwrap()
    }

    pub(super) fn host(directory: &Path) -> PeerHost {
        PeerHost::start_in(directory.to_owned(), Arc::new(AtomicUsize::new(0))).unwrap()
    }

    pub(super) fn descriptor(cwd: &Path, inbound: InboundPolicy) -> PeerDescriptor {
        PeerDescriptor {
            session_id: SessionId::generate(),
            name: "peer".into(),
            cwd: cwd.to_owned(),
            mode: AgentMode::Build,
            permission_mode: PermissionMode::Ask,
            inbound,
            blocked: false,
            busy: false,
        }
    }

    fn messaging(floor: Option<InboundPolicy>) -> MessagingConfig {
        MessagingConfig {
            project_inbound: floor,
            ..MessagingConfig::default()
        }
    }

    fn fixture(inbound: InboundPolicy) -> (TempDir, PeerHost, PeerSession) {
        let directory = directory();
        let host = host(directory.path());
        let session = host
            .register(descriptor(directory.path(), inbound))
            .unwrap();
        (directory, host, session)
    }

    fn minted_message_name(name: &str) -> bool {
        name.strip_prefix("pmsg_")
            .is_some_and(|words| valid_name(words, MESSAGE_WORDS))
    }

    pub(super) fn delivery(session: &PeerSession) -> Delivery {
        let message_id = lock(&session.0.state)
            .message_names
            .fresh(None, message_name)
            .unwrap();
        Delivery {
            message_id,
            issued_ms: wall_ms(),
            target: session.0.route.target(),
            text: TEXT.into(),
            reply_to: None,
            reply_sender: None,
            audience: PeerAudience::Direct,
            sender: Sender {
                route: Route {
                    host: token().unwrap(),
                    session: SessionId::generate(),
                    generation: token().unwrap(),
                },
                name: "sender".into(),
                handle: None,
                canonical_cwd: session.descriptor().cwd.canonicalize().ok(),
                mode: WireMode::Build,
                permission_mode: PermissionMode::Ask,
                external: false,
                hook: None,
                node: None,
                ingress_token: None,
                viewer: None,
                external_hold: false,
            },
            cause: None,
            chain: None,
            commission: None,
            thread: None,
            quiet: false,
        }
    }

    /// A review the session minted itself never leaves it: a remote tab's copy only decides
    /// on one its host kept.
    #[test]
    fn a_review_this_session_minted_is_stale_across_a_link() {
        let (_directory, _host, session) = fixture(InboundPolicy::Hold);
        session
            .0
            .receive(delivery(&session), None, None, Instant::now(), wall_ms())
            .unwrap();
        let message_id = session.inbox_snapshot().unwrap().messages[0]
            .message_id
            .clone();
        let review = session.review_held(&message_id).unwrap();

        let sent = WirePeerCommand::of(PeerCommand::Decide {
            token: review.token,
            decision: PeerDecision::Approve,
        });

        assert_eq!(sent, Err(STALE_REVIEW.to_owned()));
    }

    fn record_outgoing(session: &PeerSession, target: &str, message_id: &str) -> Delivery {
        let mut delivery = delivery(session);
        delivery.message_id = message_id.into();
        delivery.target = target.into();
        delivery.sender.route = session.0.route.clone();
        let mut state = lock(&session.0.state);
        assert!(state.message_names.get(message_id).is_none());
        state.bind_message(
            message_id.into(),
            MessageIdentity {
                sender: session.0.route.target(),
                message_id: message_id.into(),
                recipients: vec![target.into()],
                audience: PeerAudience::Direct,
            },
        );
        let epoch = state.epoch;
        state.outgoing.insert(
            ORIGINAL_REQUEST_ID.into(),
            Outgoing {
                issued: Issued {
                    fingerprint: [0; 32],
                    message_id: message_id.into(),
                    issued_ms: delivery.issued_ms,
                    epoch,
                    sender: delivery.sender.clone(),
                    cause: None,
                    quiet: false,
                },
                receipt: None,
            },
        );
        delivery
    }

    #[test_case(MESSAGE_NAME, OTHER_MESSAGE_NAME; "message_names")]
    #[test_case(PEER_NAME, OTHER_PEER_NAME; "peer_names")]
    fn name_allocation_skips_forced_collisions(used: &str, free: &str) {
        let mut names = NameTable::new(MAX_PEER_NAMES);
        names.bind(used.to_owned(), TEXT, |_, _| false);
        let mut candidates = [used, free].into_iter();
        assert_eq!(
            names
                .fresh(Some(used), || Ok(candidates.next().unwrap().to_owned()))
                .unwrap(),
            free
        );
        assert!(candidates.next().is_none());
        assert_eq!(names.get(used), Some(&TEXT));
    }

    #[test_case(false; "live_name")]
    #[test_case(true; "retired_name")]
    fn name_allocation_exhaustion_preserves_bindings(retired: bool) {
        let mut names = NameTable::new(MAX_PEER_NAMES);
        names.bind(PEER_NAME.to_owned(), TEXT, |_, _| false);
        if retired {
            names.capacity = names.live.len();
            names.bind(OTHER_PEER_NAME.to_owned(), TEXT, |_, _| false);
        }
        let mut attempts = 0;
        let error = names
            .fresh(Some(PEER_NAME), || {
                attempts += 1;
                Ok(PEER_NAME.to_owned())
            })
            .unwrap_err();
        assert_eq!(error, NAME_COLLISION);
        assert_eq!(attempts, MAX_NAME_ATTEMPTS);
        assert_eq!(names.get(PEER_NAME).is_none(), retired);
    }

    #[test_case(None, OTHER_MESSAGE_NAME; "least_recently_used")]
    #[test_case(Some(OTHER_MESSAGE_NAME), THIRD_MESSAGE_NAME; "queued_citation_pins")]
    fn full_name_tables_evict_and_retire_one_unpinned_name(pinned: Option<&str>, evicted: &str) {
        let bound = [MESSAGE_NAME, OTHER_MESSAGE_NAME, THIRD_MESSAGE_NAME];
        let mut names = NameTable::new(bound.len());
        for name in bound {
            names.bind(name.to_owned(), name, |_, _| false);
        }
        assert_eq!(names.get(MESSAGE_NAME), Some(&MESSAGE_NAME));
        names.bind(
            FOURTH_MESSAGE_NAME.to_owned(),
            FOURTH_MESSAGE_NAME,
            |name, _| Some(name) == pinned,
        );
        assert_eq!(names.live.len(), bound.len());
        assert!(names.get(evicted).is_none());
        for name in bound.into_iter().chain([FOURTH_MESSAGE_NAME]) {
            if name != evicted {
                assert_eq!(names.get(name), Some(&name));
            }
        }
        let mut candidates = [evicted, FREE_MESSAGE_NAME].into_iter();
        assert_eq!(
            names
                .fresh(Some(evicted), || Ok(candidates.next().unwrap().to_owned()))
                .unwrap(),
            FREE_MESSAGE_NAME
        );
    }

    #[test_case(""; "empty")]
    #[test_case("peer"; "title")]
    #[test_case(MESSAGE_NAME; "message_not_address")]
    #[test_case(PEER_NAME; "unknown_address")]
    #[test_case("Brisk-calm-otter-gentle-bright-falcon"; "case_sensitive")]
    #[test_case("brisk-calm-otter-gentle-bright-falcon!"; "punctuation")]
    fn invalid_named_targets_never_issue_a_delivery(target: &str) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        assert_eq!(
            smol::block_on(session.send_named(
                target,
                TEXT,
                None,
                false,
                RequestIdentity::call(REQUEST_ID)
            ))
            .unwrap_err(),
            UNKNOWN_TARGET
        );
        assert_eq!(
            smol::block_on(session.send_named(
                &session.0.route.target(),
                TEXT,
                None,
                false,
                RequestIdentity::call(REQUEST_ID)
            ))
            .unwrap_err(),
            UNKNOWN_TARGET
        );
        let state = lock(&session.0.state);
        assert!(state.outgoing.is_empty());
        assert!(state.message_names.live.is_empty());
    }

    fn cap_name_tables(session: &PeerSession) {
        let mut state = lock(&session.0.state);
        state.peer_names.capacity = state.peer_names.live.len();
        state.message_names.capacity = state.message_names.live.len();
    }

    fn receive_and_commit(session: &PeerSession, delivery: Delivery) -> PeerMessageOrigin {
        let receipt = session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(receipt.status, QUEUED);
        let claim = session.claim().unwrap();
        let origin = claim.messages()[0].peer_event.clone().unwrap();
        claim.commit();
        origin
    }

    #[test]
    fn evicted_names_are_refused_and_never_rebound() {
        smol::block_on(async {
            let (_directory, _host, session) = fixture(InboundPolicy::Auto);
            let evicted = receive_and_commit(&session, delivery(&session));
            cap_name_tables(&session);
            let kept = receive_and_commit(&session, delivery(&session));
            assert_eq!(
                session
                    .send_named(
                        &evicted.reply_target,
                        OTHER_TEXT,
                        None,
                        false,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .unwrap_err(),
                UNKNOWN_TARGET
            );
            assert_eq!(
                session
                    .send_named(
                        &kept.reply_target,
                        OTHER_TEXT,
                        Some(&evicted.message_id),
                        false,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .unwrap_err(),
                UNKNOWN_REPLY
            );
            let mut reused = delivery(&session);
            reused.message_id = evicted.message_id.clone();
            let renamed = receive_and_commit(&session, reused);
            assert_ne!(renamed.message_id, evicted.message_id);
            assert!(minted_message_name(&renamed.message_id));
            assert!(lock(&session.0.state).outgoing.is_empty());
        });
    }

    #[test_case(true => Some(TOPIC.to_owned()); "thread_reply")]
    #[test_case(false => None; "thread_starter")]
    fn a_queued_summary_names_the_topic_of_the_thread_it_replies_in(reply: bool) -> Option<String> {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let mut delivery = delivery(&session);
        delivery.audience = PeerAudience::Topic {
            topic: TOPIC.into(),
        };
        let root = MessageRef {
            seq: 1,
            sender_route: delivery.sender.route.target(),
            message_id: delivery.message_id.clone(),
        };
        delivery.thread = reply.then(|| {
            ThreadStamp::new(&MessageThread {
                parent: root.clone(),
                root,
            })
        });
        QueuedSummary::of(&serde_json::to_string(&delivery).unwrap())
            .unwrap()
            .thread_topic
    }

    #[test]
    fn queued_messages_keep_the_names_they_cite() {
        let (_directory, _host, session) = fixture(InboundPolicy::Hold);
        let held = delivery(&session);
        for delivery in [held.clone(), delivery(&session)] {
            let receipt = session
                .0
                .receive(delivery, None, None, Instant::now(), wall_ms())
                .unwrap();
            assert_eq!(receipt.status, HELD);
        }
        let summaries = session.inbox_snapshot().unwrap().messages;
        session.reject(&summaries[1].message_id).unwrap();
        cap_name_tables(&session);
        let receipt = session
            .0
            .receive(delivery(&session), None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(receipt.status, HELD);
        {
            let mut state = lock(&session.0.state);
            assert_eq!(
                state.peer_names.get(&summaries[0].reply_target),
                Some(&held.sender.route.target())
            );
            assert!(state.message_names.get(&summaries[0].message_id).is_some());
            assert!(state.peer_names.get(&summaries[1].reply_target).is_none());
            assert!(state.message_names.get(&summaries[1].message_id).is_none());
        }
        let review = session.review_held(&summaries[0].message_id).unwrap();
        assert_eq!(review.summary.reply_target, summaries[0].reply_target);
    }

    #[test_case(InboundPolicy::Refuse, WireMode::Build, false, REFUSED; "receiver_policy")]
    #[test_case(InboundPolicy::Auto, WireMode::ReadOnly, false, REFUSED; "read_only_sender")]
    #[test_case(InboundPolicy::Auto, WireMode::Build, true, RATE_LIMITED; "process_bytes_full")]
    fn refused_messages_bind_no_names(
        inbound: InboundPolicy,
        mode: WireMode,
        process_full: bool,
        status: &str,
    ) {
        let (_directory, host, session) = fixture(inbound);
        let mut delivery = delivery(&session);
        delivery.sender.mode = mode;
        if process_full {
            host.0.bytes.store(MAX_PROCESS_BYTES, Ordering::Release);
        }
        let receipt = session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(receipt.status, status);
        let state = lock(&session.0.state);
        assert!(state.peer_names.live.is_empty());
        assert!(state.message_names.live.is_empty());
    }

    #[test_case(false, None; "after_retry_record_is_forgotten")]
    #[test_case(true, Some(UNKNOWN_REPLY); "after_name_is_evicted")]
    fn replies_to_own_messages_need_only_the_message_name(evict: bool, error: Option<&str>) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let mut reply = delivery(&session);
        let recipient = reply.sender.route.target();
        record_outgoing(&session, &recipient, MESSAGE_NAME);
        {
            let mut state = lock(&session.0.state);
            state.outgoing.clear();
            if evict {
                state.message_names.capacity = state.message_names.live.len();
                let identity = MessageIdentity {
                    sender: recipient,
                    message_id: OTHER_MESSAGE_NAME.into(),
                    recipients: Vec::new(),
                    audience: PeerAudience::Direct,
                };
                state.bind_message(OTHER_MESSAGE_NAME.into(), identity);
            }
        }
        reply.reply_to = Some(MESSAGE_NAME.into());
        let result = session
            .0
            .receive(reply, None, None, Instant::now(), wall_ms());
        if let Some(error) = error {
            assert_eq!(result.unwrap_err(), error);
            assert!(lock(&session.0.state).peer_names.live.is_empty());
        } else {
            assert_eq!(result.unwrap().status, QUEUED);
            let claim = session.claim().unwrap();
            let origin = claim.messages()[0].peer_event.as_ref().unwrap();
            assert_eq!(origin.reply_to.as_deref(), Some(MESSAGE_NAME));
        }
    }

    #[test]
    fn legacy_incoming_identifiers_are_named_and_framing_is_stable() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let mut delivery = delivery(&session);
        delivery.message_id = token().unwrap();
        delivery.reply_to = Some(token().unwrap());
        let mut original = delivery.clone();
        original.message_id = delivery.reply_to.clone().unwrap();
        original.reply_to = None;
        original.text = OTHER_TEXT.into();
        session
            .0
            .receive(original, None, None, Instant::now(), wall_ms())
            .unwrap();
        session.claim().unwrap().commit();
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        let observation = claim.messages()[0].clone();
        let origin = observation.peer_event.as_ref().unwrap();
        assert!(minted_message_name(&origin.message_id));
        assert!(valid_name(&origin.reply_target, PEER_WORDS));
        assert!(minted_message_name(origin.reply_to.as_deref().unwrap()));
        let framed = observation.first_text_content().unwrap();
        for raw in [
            delivery.message_id.clone(),
            delivery.sender.route.target(),
            delivery.sender.route.session.to_string(),
            delivery.sender.route.host.clone(),
            delivery.sender.route.generation.clone(),
            delivery.reply_to.clone().unwrap(),
        ] {
            assert!(!framed.contains(&raw));
        }
        drop(claim);
        let claim = session.claim().unwrap();
        assert_eq!(claim.messages()[0].peer_event, observation.peer_event);
        assert_eq!(claim.messages()[0].first_text_content(), Some(framed));
        claim.stage();
        session.checkpoint(&expand_message(&observation, None), &[]);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
    }

    #[test_case(true; "same_host_different_generation")]
    #[test_case(false; "different_hosts")]
    fn colliding_sender_message_names_have_unambiguous_reviews(same_host: bool) {
        let (_directory, host, session) = fixture(InboundPolicy::Hold);
        let mut first = delivery(&session);
        first.message_id = MESSAGE_NAME.into();
        let mut second = first.clone();
        second.text = OTHER_TEXT.into();
        if same_host {
            second.sender.route.generation = token().unwrap();
        } else {
            second.sender.route.host = token().unwrap();
        }
        let first_receipt = session
            .0
            .receive(first.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let second_receipt = session
            .0
            .receive(second.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(first_receipt.status, HELD);
        assert_eq!(second_receipt.status, HELD);
        let held = session.held();
        assert_eq!(held.len(), 2);
        assert_eq!(held[0].message_id, MESSAGE_NAME);
        assert_ne!(held[0].message_id, held[1].message_id);
        assert!(minted_message_name(&held[1].message_id));
        session.approve(&held[1].message_id).unwrap();
        let claim = session.claim().unwrap();
        let origin = claim.messages()[0].peer_event.as_ref().unwrap();
        assert_eq!(origin.message_id, held[1].message_id);
        assert_eq!(
            lock(&session.0.state).peer_names.get(&origin.reply_target),
            Some(&second.sender.route.target())
        );
        claim.commit();
        session.reject(&held[0].message_id).unwrap();
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
        assert_eq!(
            session
                .0
                .receive(second, None, None, Instant::now(), wall_ms())
                .unwrap(),
            second_receipt
        );
        let rejected = session
            .0
            .receive(first, None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(rejected.status, REFUSED);
        assert_eq!(rejected.message_id, MESSAGE_NAME);
        assert!(session.claim().is_none());
    }

    #[test]
    fn issued_and_received_message_names_share_collision_checks() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let mut delivery = delivery(&session);
        delivery.message_id = MESSAGE_NAME.into();
        record_outgoing(&session, &delivery.sender.route.target(), MESSAGE_NAME);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        let received = &claim.messages()[0].peer_event.as_ref().unwrap().message_id;
        assert_ne!(received, MESSAGE_NAME);
        let mut state = lock(&session.0.state);
        let free = [OTHER_MESSAGE_NAME, THIRD_MESSAGE_NAME]
            .into_iter()
            .find(|name| !state.message_names.live.contains_key(*name))
            .unwrap();
        let mut candidates = [MESSAGE_NAME, received, free].into_iter();
        let next = state
            .message_names
            .fresh(None, || Ok(candidates.next().unwrap().to_owned()))
            .unwrap();
        assert_eq!(next, free);
        assert_eq!(
            state.message_names.get(received).unwrap().message_id,
            MESSAGE_NAME
        );
    }

    #[test]
    fn listing_without_messaging_takes_no_message() {
        let listed = PeerHost::listed().unwrap();
        assert!(!listed.messaging());
    }

    #[test]
    fn suppression_survives_frontend_updates_until_local_input() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        session
            .0
            .receive(delivery(&session), None, None, Instant::now(), wall_ms())
            .unwrap();
        session.suppress_wakes();
        let mut descriptor = session.descriptor();
        descriptor.busy = false;
        descriptor.blocked = false;
        session.update(descriptor).unwrap();
        session.set_inbound(InboundPolicy::Accept).unwrap();
        assert!(session.wakes_suppressed());
        assert!(!session.has_pending());
        assert!(session.claim().is_none());
        let held = session.held();
        assert_eq!(held[0].reason, HELD_BLOCKED);
        assert_eq!(
            session.approve(&held[0].message_id).unwrap_err(),
            HELD_BLOCKED
        );
        session.resume_wakes();
        assert!(!session.wakes_suppressed());
        assert!(session.claim().is_some());
    }

    /// Who sent a message, as the hub attests it.
    #[derive(Clone, Copy)]
    pub(super) enum Origin {
        SameWorkspace,
        OtherWorkspaceAndMode,
        RemoteMachine,
        ReadOnlySession,
        IngressToken,
        HeldIngressToken,
        Script,
        CommissionRequest,
        ApprovedCommissionRequest,
        CommissionOutcome,
        CommissionReport,
        RequesterGuidance,
        OwnerGuidance,
    }

    /// `delivery` as the hub delivers it from `origin`.
    pub(super) fn sent_from(mut delivery: Delivery, origin: Origin) -> Delivery {
        let remote = SenderNode {
            id: REMOTE_NODE.into(),
            label: REMOTE_NODE.into(),
        };
        let commission = |approved, outcome| CommissionTag {
            id: CommissionId::generate(),
            deadline_ms: None,
            outcome,
            report: None,
            approved,
            finish: None,
            guidance: None,
        };
        match origin {
            Origin::SameWorkspace => {}
            Origin::OtherWorkspaceAndMode => {
                delivery.sender.canonical_cwd = None;
                delivery.sender.mode = WireMode::Plan;
                delivery.sender.permission_mode = PermissionMode::Yolo;
            }
            Origin::RemoteMachine => delivery.sender.node = Some(remote),
            Origin::ReadOnlySession => delivery.sender.mode = WireMode::ReadOnly,
            Origin::IngressToken | Origin::HeldIngressToken => {
                delivery.sender.external = true;
                delivery.sender.ingress_token = Some(INGRESS_TOKEN.into());
                delivery.sender.external_hold = matches!(origin, Origin::HeldIngressToken);
            }
            Origin::Script => delivery.sender.external = true,
            Origin::CommissionRequest | Origin::ApprovedCommissionRequest => {
                delivery.sender.node = Some(remote);
                delivery.commission = Some(commission(
                    matches!(origin, Origin::ApprovedCommissionRequest),
                    None,
                ));
            }
            Origin::CommissionOutcome => {
                delivery.sender.node = Some(remote);
                delivery.sender.canonical_cwd = None;
                delivery.commission = Some(commission(false, Some(CommissionState::Completed)));
            }
            Origin::CommissionReport => {
                delivery.sender.node = Some(remote);
                delivery.sender.canonical_cwd = None;
                delivery.commission = Some(CommissionTag {
                    report: Some(ReportKind::Progress),
                    ..commission(false, None)
                });
            }
            Origin::RequesterGuidance | Origin::OwnerGuidance => {
                delivery.sender.node = Some(remote);
                delivery.sender.canonical_cwd = None;
                let from = match origin {
                    Origin::OwnerGuidance => GuidanceFrom::Owner,
                    _ => GuidanceFrom::Requester,
                };
                delivery.commission = Some(CommissionTag {
                    guidance: Some(GuidanceTag {
                        from,
                        interrupt: true,
                    }),
                    ..commission(false, None)
                });
            }
        }
        delivery
    }

    #[test_case(InboundPolicy::Auto, Origin::SameWorkspace, QUEUED, None; "auto_same_workspace")]
    #[test_case(InboundPolicy::Auto, Origin::OtherWorkspaceAndMode, QUEUED, None; "auto_other_workspace_and_mode")]
    #[test_case(InboundPolicy::Auto, Origin::RemoteMachine, QUEUED, None; "auto_remote_machine")]
    #[test_case(InboundPolicy::Auto, Origin::ReadOnlySession, REFUSED, Some(REFUSED_POLICY); "auto_read_only_session")]
    #[test_case(InboundPolicy::Auto, Origin::IngressToken, HELD, Some(HELD_EXTERNAL); "auto_ingress_token")]
    #[test_case(InboundPolicy::Auto, Origin::HeldIngressToken, HELD, Some(HELD_INGRESS); "auto_held_ingress_token")]
    #[test_case(InboundPolicy::Auto, Origin::Script, HELD, Some(HELD_EXTERNAL); "auto_script")]
    #[test_case(InboundPolicy::Auto, Origin::CommissionRequest, QUEUED, None; "auto_commission_request")]
    #[test_case(InboundPolicy::Auto, Origin::ApprovedCommissionRequest, QUEUED, None; "auto_approved_commission_request")]
    #[test_case(InboundPolicy::Auto, Origin::CommissionOutcome, QUEUED, None; "auto_commission_outcome")]
    #[test_case(InboundPolicy::Auto, Origin::CommissionReport, QUEUED, None; "auto_commission_report")]
    #[test_case(InboundPolicy::Hold, Origin::RequesterGuidance, QUEUED, None; "hold_requester_guidance")]
    #[test_case(InboundPolicy::Hold, Origin::OwnerGuidance, QUEUED, None; "hold_owner_guidance")]
    #[test_case(InboundPolicy::Accept, Origin::SameWorkspace, QUEUED, None; "accept_same_workspace")]
    #[test_case(InboundPolicy::Accept, Origin::OtherWorkspaceAndMode, QUEUED, None; "accept_other_workspace_and_mode")]
    #[test_case(InboundPolicy::Accept, Origin::RemoteMachine, QUEUED, None; "accept_remote_machine")]
    #[test_case(InboundPolicy::Accept, Origin::ReadOnlySession, REFUSED, Some(REFUSED_POLICY); "accept_read_only_session")]
    #[test_case(InboundPolicy::Accept, Origin::IngressToken, QUEUED, None; "accept_ingress_token")]
    #[test_case(InboundPolicy::Accept, Origin::HeldIngressToken, HELD, Some(HELD_INGRESS); "accept_held_ingress_token")]
    #[test_case(InboundPolicy::Accept, Origin::Script, QUEUED, None; "accept_script")]
    #[test_case(InboundPolicy::Accept, Origin::CommissionRequest, QUEUED, None; "accept_commission_request")]
    #[test_case(InboundPolicy::Accept, Origin::ApprovedCommissionRequest, QUEUED, None; "accept_approved_commission_request")]
    #[test_case(InboundPolicy::Accept, Origin::CommissionOutcome, QUEUED, None; "accept_commission_outcome")]
    #[test_case(InboundPolicy::Accept, Origin::CommissionReport, QUEUED, None; "accept_commission_report")]
    #[test_case(InboundPolicy::Hold, Origin::SameWorkspace, HELD, Some(HELD_POLICY); "hold_same_workspace")]
    #[test_case(InboundPolicy::Hold, Origin::OtherWorkspaceAndMode, HELD, Some(HELD_POLICY); "hold_other_workspace_and_mode")]
    #[test_case(InboundPolicy::Hold, Origin::RemoteMachine, HELD, Some(HELD_POLICY); "hold_remote_machine")]
    #[test_case(InboundPolicy::Hold, Origin::ReadOnlySession, REFUSED, Some(REFUSED_POLICY); "hold_read_only_session")]
    #[test_case(InboundPolicy::Hold, Origin::IngressToken, HELD, Some(HELD_POLICY); "hold_ingress_token")]
    #[test_case(InboundPolicy::Hold, Origin::HeldIngressToken, HELD, Some(HELD_POLICY); "hold_held_ingress_token")]
    #[test_case(InboundPolicy::Hold, Origin::Script, HELD, Some(HELD_POLICY); "hold_script")]
    #[test_case(InboundPolicy::Hold, Origin::CommissionRequest, HELD, Some(HELD_POLICY); "hold_commission_request")]
    #[test_case(InboundPolicy::Hold, Origin::ApprovedCommissionRequest, QUEUED, None; "hold_approved_commission_request")]
    #[test_case(InboundPolicy::Hold, Origin::CommissionOutcome, QUEUED, None; "hold_commission_outcome")]
    #[test_case(InboundPolicy::Hold, Origin::CommissionReport, QUEUED, None; "hold_commission_report")]
    #[test_case(InboundPolicy::Refuse, Origin::SameWorkspace, REFUSED, Some(REFUSED_POLICY); "refuse_same_workspace")]
    #[test_case(InboundPolicy::Refuse, Origin::OtherWorkspaceAndMode, REFUSED, Some(REFUSED_POLICY); "refuse_other_workspace_and_mode")]
    #[test_case(InboundPolicy::Refuse, Origin::RemoteMachine, REFUSED, Some(REFUSED_POLICY); "refuse_remote_machine")]
    #[test_case(InboundPolicy::Refuse, Origin::ReadOnlySession, REFUSED, Some(REFUSED_POLICY); "refuse_read_only_session")]
    #[test_case(InboundPolicy::Refuse, Origin::IngressToken, REFUSED, Some(REFUSED_POLICY); "refuse_ingress_token")]
    #[test_case(InboundPolicy::Refuse, Origin::HeldIngressToken, REFUSED, Some(REFUSED_POLICY); "refuse_held_ingress_token")]
    #[test_case(InboundPolicy::Refuse, Origin::Script, REFUSED, Some(REFUSED_POLICY); "refuse_script")]
    #[test_case(InboundPolicy::Refuse, Origin::CommissionRequest, REFUSED, Some(REFUSED_POLICY); "refuse_commission_request")]
    #[test_case(InboundPolicy::Refuse, Origin::ApprovedCommissionRequest, REFUSED, Some(REFUSED_POLICY); "refuse_approved_commission_request")]
    #[test_case(InboundPolicy::Refuse, Origin::CommissionOutcome, REFUSED, Some(REFUSED_POLICY); "refuse_commission_outcome")]
    #[test_case(InboundPolicy::Refuse, Origin::CommissionReport, REFUSED, Some(REFUSED_POLICY); "refuse_commission_report")]
    fn inbound_policy_admits_by_origin(
        policy: InboundPolicy,
        origin: Origin,
        expected: &str,
        reason: Option<&str>,
    ) {
        let (_directory, _host, session) = fixture(policy);
        let delivery = sent_from(delivery(&session), origin);
        let receipt = session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(
            (receipt.status.as_str(), receipt.reason.as_deref()),
            (expected, reason)
        );
    }

    #[test_case(AgentMode::Build; "build")]
    #[test_case(AgentMode::Plan(PathBuf::from("plan")); "plan")]
    #[test_case(AgentMode::ReadOnly; "read_only")]
    fn auto_admits_a_session_whatever_the_receiver_mode(receiver: AgentMode) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let mut descriptor = session.descriptor();
        descriptor.mode = receiver;
        session.update(descriptor).unwrap();
        session
            .0
            .receive(delivery(&session), None, None, Instant::now(), wall_ms())
            .unwrap();
        assert!(session.has_pending());
    }

    #[test]
    fn commission_outcome_names_no_reply_target() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let delivery = sent_from(delivery(&session), Origin::CommissionOutcome);
        session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        let origin = claim.messages()[0].peer_event.clone().unwrap();
        assert!(origin.external && origin.reply_target.is_empty());
    }

    #[test_case(&[ReportKind::Progress, ReportKind::Progress], &[1]; "progress_replaces_progress")]
    #[test_case(&[ReportKind::Question, ReportKind::Question], &[0, 1]; "questions_never_coalesce")]
    #[test_case(&[ReportKind::Blocked, ReportKind::Progress, ReportKind::Progress], &[0, 2]; "a_blocker_stays")]
    #[test_case(&[ReportKind::Progress, ReportKind::Question, ReportKind::Progress], &[1, 2]; "a_question_stays_between_progress")]
    fn a_newer_progress_report_replaces_the_unclaimed_one(kinds: &[ReportKind], kept: &[usize]) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let commission = CommissionId::generate();
        let sender = sent_from(delivery(&session), Origin::CommissionReport).sender;
        for (index, kind) in kinds.iter().enumerate() {
            let mut report = sent_from(delivery(&session), Origin::CommissionReport);
            report.sender = sender.clone();
            report.text = index.to_string();
            report.commission = report.commission.map(|tag| CommissionTag {
                id: commission,
                report: Some(*kind),
                ..tag
            });
            session
                .0
                .receive(report, None, None, Instant::now(), wall_ms())
                .unwrap();
        }
        let claim = session.claim().unwrap();
        let texts: Vec<String> = claim
            .messages()
            .iter()
            .map(|message| message.display_text.clone().unwrap())
            .collect();
        assert_eq!(
            texts,
            kept.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_claimed_progress_report_is_never_replaced() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let first = sent_from(delivery(&session), Origin::CommissionReport);
        let mut second = sent_from(delivery(&session), Origin::CommissionReport);
        (second.sender, second.commission, second.text) = (
            first.sender.clone(),
            first.commission.clone(),
            OTHER_TEXT.into(),
        );
        session
            .0
            .receive(first, None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        session
            .0
            .receive(second, None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(claim.messages().len(), 1);
        claim.commit();
        assert_eq!(session.claim().unwrap().messages().len(), 1);
    }

    #[test_case(Origin::SameWorkspace, true; "same_workspace")]
    #[test_case(Origin::OtherWorkspaceAndMode, true; "other_workspace_and_mode")]
    #[test_case(Origin::RemoteMachine, true; "remote_machine")]
    #[test_case(Origin::ReadOnlySession, false; "read_only_session")]
    #[test_case(Origin::IngressToken, false; "ingress_token")]
    #[test_case(Origin::HeldIngressToken, false; "held_ingress_token")]
    #[test_case(Origin::Script, false; "script")]
    #[test_case(Origin::CommissionRequest, true; "commission_request")]
    #[test_case(Origin::CommissionOutcome, true; "commission_outcome")]
    #[test_case(Origin::CommissionReport, true; "commission_report")]
    fn auto_reads_history_by_origin(origin: Origin, readable: bool) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let stored = sent_from(delivery(&session), origin).sender.history_entry();
        assert_eq!(automatically_readable(&stored), readable);
    }

    #[test]
    fn claim_release_commit_and_retry_are_lossless() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let delivery = delivery(&session);
        let expected = session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let bytes = host.0.bytes.load(Ordering::Acquire);
        let claim = session.claim().unwrap();
        assert_eq!(claim.messages().len(), 1);
        assert_eq!(
            claim.messages()[0].peer_event.as_ref().unwrap().message_id,
            delivery.message_id
        );
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
        assert!(session.claim().is_none());
        drop(claim);
        assert!(session.has_pending());
        session.claim().unwrap().commit();
        assert!(!session.has_pending());
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
        assert_eq!(
            session
                .0
                .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
                .unwrap(),
            expected
        );
        assert!(!session.has_pending());
        let mut changed = delivery;
        changed.text.push('!');
        assert!(
            session
                .0
                .receive(changed, None, None, Instant::now(), wall_ms())
                .is_err()
        );
    }

    #[test]
    fn policy_rechecked_at_claim_and_reviews_fenced() {
        let directory = directory();
        let host = host(directory.path());
        let session = host
            .register_with_controls(
                descriptor(directory.path(), InboundPolicy::Auto),
                &messaging(Some(InboundPolicy::Auto)),
                None,
            )
            .unwrap();
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        session.set_inbound(InboundPolicy::Hold).unwrap();
        assert!(session.claim().is_none());
        session.held();
        let mut descriptor = session.descriptor();
        descriptor.mode = AgentMode::Plan(PathBuf::from("new-plan"));
        session.update(descriptor).unwrap();
        assert!(session.approve(&delivery.message_id).is_err());
        session.held();
        session.approve(&delivery.message_id).unwrap();
        assert!(session.has_pending());
        session.set_inbound(InboundPolicy::Refuse).unwrap();
        assert!(session.claim().is_none());
        assert_eq!(
            session.approve(&delivery.message_id).unwrap_err(),
            REFUSED_POLICY
        );
        assert_eq!(
            session.set_inbound(InboundPolicy::Accept).unwrap_err(),
            POLICY_FLOOR
        );
    }

    #[test]
    fn rejection_is_terminal_and_releases_storage() {
        let (_directory, host, session) = fixture(InboundPolicy::Hold);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        session.reject(&delivery.message_id).unwrap();
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
        assert_eq!(
            session
                .0
                .receive(delivery, None, None, Instant::now(), wall_ms())
                .unwrap()
                .status,
            REFUSED
        );
        assert!(session.held().is_empty());
    }

    #[test]
    fn blocked_receiver_never_claims_or_approves() {
        let (_directory, _host, session) = fixture(InboundPolicy::Accept);
        let mut descriptor = session.descriptor();
        descriptor.blocked = true;
        session.update(descriptor).unwrap();
        let delivery = delivery(&session);
        assert_eq!(
            session
                .0
                .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
                .unwrap()
                .reason
                .as_deref(),
            Some(HELD_BLOCKED)
        );
        session.held();
        assert_eq!(
            session.approve(&delivery.message_id).unwrap_err(),
            HELD_BLOCKED
        );
        assert!(session.claim().is_none());
    }

    #[test]
    fn full_queue_does_not_evict_and_claimed_items_count() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let now = Instant::now();
        let first = delivery(&session);
        session
            .0
            .receive(first.clone(), None, None, now, wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        for index in 1..MAX_HELD {
            let receipt = session
                .0
                .receive(
                    delivery(&session),
                    None,
                    None,
                    now + RATE_WINDOW * index as u32,
                    wall_ms(),
                )
                .unwrap();
            assert_eq!(receipt.status, QUEUED);
        }
        let receipt = session
            .0
            .receive(
                delivery(&session),
                None,
                None,
                now + RATE_WINDOW * MAX_HELD as u32,
                wall_ms(),
            )
            .unwrap();
        assert_eq!(receipt.status, RATE_LIMITED);
        assert_eq!(receipt.reason.as_deref(), Some(FULL));
        assert_eq!(lock(&session.0.state).inbox.len(), MAX_HELD);
        assert_eq!(
            claim.messages()[0].peer_event.as_ref().unwrap().message_id,
            first.message_id
        );
        drop(claim);
        session.set_inbound(InboundPolicy::Hold).unwrap();
        assert_eq!(session.held().len(), MAX_HELD);
    }

    #[test]
    fn session_and_process_byte_budgets_include_claims() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let mut count = 0;
        loop {
            let mut delivery = delivery(&session);
            delivery.text = "x".repeat(MAX_BODY_BYTES);
            let receipt = session
                .0
                .receive(delivery, None, None, Instant::now(), wall_ms())
                .unwrap();
            if receipt.status == RATE_LIMITED {
                break;
            }
            count += 1;
            assert!(count < MAX_HELD);
        }
        let bytes = host.0.bytes.load(Ordering::Acquire);
        assert!(bytes <= MAX_SESSION_BYTES);
        let claim = session.claim().unwrap();
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
        drop(claim);
        session.close();
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);

        let other = host
            .register(descriptor(
                session.descriptor().cwd.as_path(),
                InboundPolicy::Auto,
            ))
            .unwrap();
        host.0.bytes.store(MAX_PROCESS_BYTES, Ordering::Release);
        assert_eq!(
            other
                .0
                .receive(delivery(&other), None, None, Instant::now(), wall_ms())
                .unwrap()
                .reason
                .as_deref(),
            Some(FULL)
        );
        host.0.bytes.store(0, Ordering::Release);
    }

    #[test]
    fn committed_deliveries_never_exhaust_automatic_delivery() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        for _ in 0..UNBUDGETED_ROUNDS {
            for _ in 0..CLAIM_BATCH {
                let receipt = session
                    .0
                    .receive(delivery(&session), None, None, Instant::now(), wall_ms())
                    .unwrap();
                assert_eq!(receipt.status, QUEUED);
            }
            let claim = session.claim().unwrap();
            assert_eq!(claim.messages().len(), CLAIM_BATCH);
            claim.commit();
            assert!(session.held().is_empty());
        }
        assert!(!session.has_pending());
    }

    fn rated(inbound_per_minute: usize, sender_per_minute: usize) -> (TempDir, PeerSession) {
        let directory = directory();
        let session = host(directory.path())
            .register_with_controls(
                descriptor(directory.path(), InboundPolicy::Auto),
                &MessagingConfig {
                    inbound_per_minute,
                    sender_per_minute,
                    ..MessagingConfig::default()
                },
                None,
            )
            .unwrap();
        (directory, session)
    }

    #[test_case(LOW_RATE, DEFAULT_SENDER_PER_MINUTE, false; "recipient_rate")]
    #[test_case(DEFAULT_INBOUND_PER_MINUTE, LOW_RATE, true; "sender_rate")]
    fn configured_rates_bound_admission_until_the_window_passes(
        inbound_per_minute: usize,
        sender_per_minute: usize,
        one_sender: bool,
    ) {
        let (_directory, session) = rated(inbound_per_minute, sender_per_minute);
        let initial = delivery(&session);
        let now = Instant::now();
        let next = |index: usize| {
            let mut next = if one_sender {
                initial.clone()
            } else {
                delivery(&session)
            };
            next.message_id = token().unwrap();
            next.text = format!("{TEXT} {index}");
            next
        };
        for index in 0..LOW_RATE {
            assert_eq!(
                session
                    .0
                    .receive(next(index), None, None, now, wall_ms())
                    .unwrap()
                    .status,
                QUEUED
            );
        }
        let limited = session
            .0
            .receive(next(LOW_RATE), None, None, now, wall_ms())
            .unwrap();
        assert_eq!(limited.status, RATE_LIMITED);
        assert_eq!(limited.reason.as_deref(), Some(RATE_EXCEEDED));
        if one_sender {
            let other = session
                .0
                .receive(delivery(&session), None, None, now, wall_ms());
            assert_eq!(other.unwrap().status, QUEUED);
        }
        assert_eq!(
            session
                .0
                .receive(next(LOW_RATE + 1), None, None, now + RATE_WINDOW, wall_ms())
                .unwrap()
                .status,
            QUEUED
        );
    }

    fn fill_dedup(session: &PeerSession, count: usize, expires_ms: u64) {
        lock(&session.0.state).dedup.extend((0..count).map(|index| {
            let key = index.to_string();
            let receipt = SendReceipt::new(QUEUED, &key, None);
            let entry = DedupEntry {
                fingerprint: [0; 32],
                expires_ms,
                receipt,
            };
            (key, entry)
        }));
    }

    #[test_case(None, RETRY_MS + 1, REFUSED, Some(EXPIRED_DELIVERY); "a_live_delivery_past_the_retry_window")]
    #[test_case(Some(QUEUE_MS), RETRY_MS + 1, QUEUED, None; "queued_mail_older_than_the_retry_window")]
    #[test_case(Some(RETRY_MS), RETRY_MS + SKEW_MS, QUEUED, None; "queued_mail_within_clock_skew_of_its_expiry")]
    #[test_case(Some(RETRY_MS), RETRY_MS + SKEW_MS + 1, REFUSED, Some(EXPIRED_DELIVERY); "queued_mail_past_its_expiry")]
    #[test_case(Some(QUEUE_MS), -SKEW_MS - 1, REFUSED, Some(EXPIRED_DELIVERY); "queued_mail_issued_ahead_of_the_clock")]
    fn deliveries_are_taken_only_until_they_expire(
        queued_for_ms: Option<i64>,
        age_ms: i64,
        status: &str,
        reason: Option<&str>,
    ) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let delivery = delivery(&session);
        let issued_ms = delivery.issued_ms;
        let queued_until_ms =
            queued_for_ms.map(|for_ms| issued_ms.checked_add_signed(for_ms).unwrap());
        let now_ms = issued_ms.checked_add_signed(age_ms).unwrap();
        let receipt = session
            .0
            .receive(delivery, queued_until_ms, None, Instant::now(), now_ms)
            .unwrap();
        assert_eq!(
            (receipt.status.as_str(), receipt.reason.as_deref()),
            (status, reason)
        );
    }

    #[test]
    fn queued_mail_keeps_its_identity_while_a_full_table_forgets_expired_ones() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let mut queued = delivery(&session);
        let now_ms = queued.issued_ms;
        queued.issued_ms = now_ms.checked_add_signed(-2 * RETRY_MS).unwrap();
        let queued_until_ms = now_ms.checked_add_signed(QUEUE_MS);
        let first = session
            .0
            .receive(
                queued.clone(),
                queued_until_ms,
                None,
                Instant::now(),
                now_ms,
            )
            .unwrap();
        fill_dedup(&session, MAX_DEDUP - 1, now_ms - 1);
        let mut fresh = delivery(&session);
        fresh.text = OTHER_TEXT.into();
        session
            .0
            .receive(fresh, None, None, Instant::now(), now_ms)
            .unwrap();

        assert!(
            lock(&session.0.state)
                .dedup
                .contains_key(&queued.dedup_key())
        );
        let again = session
            .0
            .receive(queued, queued_until_ms, None, Instant::now(), now_ms)
            .unwrap();
        assert_eq!(again, first);
    }

    /// The hub offers queued mail again once the recipient has room, and
    /// the recipient takes it then rather than answering as before.
    #[test]
    fn a_delivery_refused_for_now_is_judged_again() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let delivery = delivery(&session);
        host.0.bytes.store(MAX_PROCESS_BYTES, Ordering::Release);
        let full = session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        host.0.bytes.store(0, Ordering::Release);
        let taken = session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(
            (full.status.as_str(), full.reason.as_deref()),
            (RATE_LIMITED, Some(FULL))
        );
        assert_eq!(taken.status, QUEUED);
    }

    #[test_case(true, QUEUED; "expired_identities_are_forgotten")]
    #[test_case(false, RATE_LIMITED; "live_identities_are_kept")]
    fn full_receipt_tables_forget_only_expired_identities(expired: bool, status: &str) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let delivery = delivery(&session);
        let now_ms = delivery.issued_ms;
        let expires_ms = if expired { now_ms - 1 } else { now_ms };
        fill_dedup(&session, MAX_DEDUP, expires_ms);
        let receipt = session
            .0
            .receive(delivery, None, None, Instant::now(), now_ms)
            .unwrap();
        assert_eq!(receipt.status, status);
        let state = lock(&session.0.state);
        if expired {
            assert_eq!(state.dedup.len(), state.inbox.len());
        } else {
            assert_eq!(receipt.reason.as_deref(), Some(RETRY_FULL));
            assert_eq!(state.dedup.len(), MAX_DEDUP);
        }
    }

    #[test]
    fn repeated_text_from_one_sender_is_refused_within_the_window() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let first = delivery(&session);
        let now = Instant::now();
        let receipt = session
            .0
            .receive(first.clone(), None, None, now, wall_ms())
            .unwrap();
        assert_eq!(receipt.status, QUEUED);
        assert_eq!(
            session
                .0
                .receive(first.clone(), None, None, now, wall_ms())
                .unwrap(),
            receipt
        );
        let mut repeated = first.clone();
        repeated.message_id = token().unwrap();
        let duplicate = session
            .0
            .receive(repeated.clone(), None, None, now, wall_ms())
            .unwrap();
        assert_eq!(duplicate.status, REFUSED);
        assert_eq!(duplicate.reason.as_deref(), Some(DUPLICATE));
        let mut restarted = repeated.clone();
        restarted.message_id = token().unwrap();
        restarted.sender.route.generation = token().unwrap();
        let restarted = session
            .0
            .receive(restarted, None, None, now, wall_ms())
            .unwrap();
        assert_eq!(restarted.reason.as_deref(), Some(DUPLICATE));
        let mut other_sender = delivery(&session);
        other_sender.text = first.text.clone();
        let other = session
            .0
            .receive(other_sender, None, None, now, wall_ms())
            .unwrap();
        assert_eq!(other.status, QUEUED);
        repeated.message_id = token().unwrap();
        let later = session
            .0
            .receive(repeated, None, None, now + RATE_WINDOW, wall_ms());
        assert_eq!(later.unwrap().status, QUEUED);
    }

    #[test]
    fn independent_hosts_discover_exchange_and_refuse_stale_routes() {
        smol::block_on(async {
            let directory = directory();
            let first = host(directory.path());
            let second = host(directory.path());
            let sender = first
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let receiver = second
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let listed = sender.list().await.unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].session_id, receiver.session_id());
            let target = &listed[0].target;
            let notified = second.notified();
            let receipt = sender
                .send(target, TEXT, None, RequestIdentity::call("first"))
                .await
                .unwrap();
            notified.await;
            assert_eq!(receipt.status, QUEUED);
            assert_eq!(
                sender
                    .send(target, TEXT, None, RequestIdentity::call("first"))
                    .await
                    .unwrap(),
                receipt
            );
            assert!(
                sender
                    .send(target, "changed", None, RequestIdentity::call("first"))
                    .await
                    .is_err()
            );
            receiver.claim().unwrap().commit();
            let descriptor = receiver.descriptor();
            receiver.close();
            assert!(PeerSession::lookup(descriptor.session_id).is_none());
            let replacement = second.register(descriptor).unwrap();
            assert_ne!(replacement.0.route.target(), *target);
            assert_eq!(
                sender
                    .send(target, TEXT, None, RequestIdentity::call("stale"))
                    .await
                    .unwrap()
                    .status,
                REFUSED
            );
            assert!(replacement.claim().is_none());
            assert_eq!(receiver.list().await.unwrap_err(), CLOSED);
            assert_eq!(
                receiver
                    .send(target, TEXT, None, RequestIdentity::call("closed"))
                    .await
                    .unwrap_err(),
                CLOSED
            );
        });
    }

    /// Two sessions answering each other stop where the hub's hop limit
    /// does, unless a person speaks, which starts a chain of its own.
    #[test_case(false, STATUS_REFUSED, Some(HOP_LIMIT); "agents_alone_stop_at_the_limit")]
    #[test_case(true, STATUS_QUEUED, None; "a_person_starts_a_new_chain")]
    fn sessions_answering_each_other_stop_at_the_hop_limit(
        person_speaks: bool,
        status: &str,
        why: Option<&str>,
    ) {
        smol::block_on(async {
            let directory = directory();
            let first_host = host(directory.path());
            let second_host = host(directory.path());
            let first = first_host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let second = second_host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let toward_second = first.list_named().await.unwrap().remove(0).target;
            let toward_first = second.list_named().await.unwrap().remove(0).target;
            let turns = [
                (&first, &toward_second, &second),
                (&second, &toward_first, &first),
            ];
            for hop in 0..=DEFAULT_MAX_HOPS {
                let (sender, target, receiver) = turns[hop as usize % turns.len()];
                let receipt = sender
                    .send_named(
                        target,
                        &format!("{TEXT} {hop}"),
                        None,
                        false,
                        RequestIdentity::call(&format!("{REQUEST_ID}-{hop}")),
                    )
                    .await
                    .unwrap();
                assert_eq!(receipt.status, QUEUED);
                let claim = receiver.claim().unwrap();
                let thread = claim.messages()[0]
                    .peer_event
                    .as_ref()
                    .and_then(|origin| origin.thread.clone())
                    .unwrap();
                assert_eq!(thread.hop, hop);
                claim.commit();
            }
            let (sender, target, _) = turns[(DEFAULT_MAX_HOPS as usize + 1) % turns.len()];
            if person_speaks {
                sender.resume_wakes();
            }

            let receipt = sender
                .send_named(
                    target,
                    OTHER_TEXT,
                    None,
                    false,
                    RequestIdentity::call(ORIGINAL_REQUEST_ID),
                )
                .await
                .unwrap();

            assert_eq!(
                (receipt.status.as_str(), receipt.reason.as_deref()),
                (status, why)
            );
        });
    }

    #[test]
    fn independent_hosts_exchange_named_messages_and_reply_before_discovery() {
        smol::block_on(async {
            let directory = directory();
            let first = host(directory.path());
            let second = host(directory.path());
            let sender = first
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let receiver = second
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let listed = sender.list_named().await.unwrap();
            assert_eq!(listed.len(), 1);
            let target = &listed[0].target;
            assert!(valid_name(target, PEER_WORDS));
            let serialized = serde_json::to_string(&listed[0]).unwrap();
            assert!(!serialized.contains("session_id"));
            assert!(!serialized.contains(&receiver.session_id().to_string()));
            assert!(!serialized.contains(&receiver.0.route.target()));
            let decoded: PeerSummary = serde_json::from_str(&serialized).unwrap();
            assert_eq!(&decoded.target, target);
            assert_eq!(sender.list_named().await.unwrap()[0].target, *target);
            assert_eq!(
                sender
                    .send_named(
                        target,
                        TEXT,
                        Some(MESSAGE_NAME),
                        false,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .unwrap_err(),
                UNKNOWN_REPLY
            );
            let receipt = sender
                .send_named(target, TEXT, None, false, RequestIdentity::call(REQUEST_ID))
                .await
                .unwrap();
            assert_eq!(receipt.status, QUEUED);
            assert!(minted_message_name(&receipt.message_id));
            assert_eq!(
                sender
                    .send_named(target, TEXT, None, false, RequestIdentity::call(REQUEST_ID))
                    .await
                    .unwrap(),
                receipt
            );
            let claim = receiver.claim().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            assert_eq!(origin.message_id, receipt.message_id);
            assert!(valid_name(&origin.reply_target, PEER_WORDS));
            claim.commit();
            let reply = receiver
                .send_named(
                    &origin.reply_target,
                    TEXT,
                    Some(&origin.message_id),
                    false,
                    RequestIdentity::call(REPLY_REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(reply.status, QUEUED);
            assert_ne!(reply.message_id, receipt.message_id);
            let claim = sender.claim().unwrap();
            let received = claim.messages()[0].peer_event.as_ref().unwrap();
            assert_eq!(received.reply_target, *target);
            assert_eq!(received.message_id, reply.message_id);
            assert_eq!(
                received.reply_to.as_deref(),
                Some(receipt.message_id.as_str())
            );
            claim.commit();
            assert_eq!(
                receiver.list_named().await.unwrap()[0].target,
                origin.reply_target
            );
            let mut changed = receiver.descriptor();
            changed.name = TEXT.into();
            receiver.update(changed).unwrap();
            let listed = sender.list_named().await.unwrap();
            assert_eq!(listed[0].target, *target);
            assert_eq!(listed[0].title, TEXT);
            let descriptor = receiver.descriptor();
            receiver.close();
            let replacement = second.register(descriptor).unwrap();
            let listed = sender.list_named().await.unwrap();
            assert_ne!(listed[0].target, *target);
            let stale = sender
                .send_named(
                    target,
                    TEXT,
                    None,
                    false,
                    RequestIdentity::call(REPLY_REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(stale.status, REFUSED);
            assert_eq!(stale.reason.as_deref(), Some(STALE_TARGET));
            assert!(replacement.claim().is_none());
            assert_eq!(receiver.list_named().await.unwrap_err(), CLOSED);
            assert_eq!(
                receiver
                    .send_named(
                        &origin.reply_target,
                        TEXT,
                        None,
                        false,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .unwrap_err(),
                CLOSED
            );
        });
    }

    #[test]
    fn unknown_named_retry_retains_message_identity_and_sender_snapshot() {
        smol::block_on(async {
            let (_directory, host, sender) = fixture(InboundPolicy::Auto);
            let receiver = host
                .register(descriptor(&sender.descriptor().cwd, InboundPolicy::Auto))
                .unwrap();
            let target = sender.list_named().await.unwrap().remove(0).target;
            let receipt = sender
                .send_named(
                    &target,
                    TEXT,
                    None,
                    false,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(receipt.status, QUEUED);
            let (issued_ms, names) = {
                let mut state = lock(&sender.0.state);
                let outgoing = state.outgoing.get_mut(REQUEST_ID).unwrap();
                outgoing.receipt = Some(SendReceipt::new(UNKNOWN, &receipt.message_id, None));
                (outgoing.issued.issued_ms, state.message_names.live.len())
            };
            let mut changed = sender.descriptor();
            let previous_name = changed.name.clone();
            changed.name = TEXT.into();
            sender.update(changed).unwrap();
            assert_eq!(
                sender
                    .send_named(
                        &target,
                        TEXT,
                        None,
                        false,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .unwrap(),
                receipt
            );
            assert!(
                sender
                    .send_named(
                        &target,
                        OTHER_MESSAGE_NAME,
                        None,
                        false,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .is_err()
            );
            let claim = receiver.claim().unwrap();
            assert_eq!(claim.messages().len(), 1);
            let origin = claim.messages()[0].peer_event.as_ref().unwrap();
            assert_eq!(origin.message_id, receipt.message_id);
            assert_eq!(origin.sender_name, previous_name);
            claim.commit();
            assert!(receiver.claim().is_none());
            let state = lock(&sender.0.state);
            let outgoing = state.outgoing.get(REQUEST_ID).unwrap();
            assert_eq!(outgoing.issued.issued_ms, issued_ms);
            assert_eq!(state.message_names.live.len(), names);
        });
    }

    #[test]
    fn replies_translate_colliding_incoming_names_to_wire_identity() {
        smol::block_on(async {
            let directory = directory();
            let first = host(directory.path());
            let second = host(directory.path());
            let sender = first
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let receiver = second
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let mut collision = delivery(&receiver);
            collision.message_id = MESSAGE_NAME.into();
            receiver
                .0
                .receive(collision.clone(), None, None, Instant::now(), wall_ms())
                .unwrap();
            receiver.claim().unwrap().commit();
            let delivery = record_outgoing(&sender, &receiver.0.route.target(), MESSAGE_NAME);
            let receipt = sender.deliver(delivery, 0, None).await.answer;
            assert_eq!(receipt.status, QUEUED);
            let claim = receiver.claim().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            assert_ne!(origin.message_id, MESSAGE_NAME);
            claim.commit();
            assert_eq!(
                receiver
                    .send_named(
                        &origin.reply_target,
                        TEXT,
                        Some(&origin.message_id),
                        false,
                        RequestIdentity::call(REPLY_REQUEST_ID),
                    )
                    .await
                    .unwrap()
                    .status,
                QUEUED
            );
            let state = lock(&sender.0.state);
            assert_eq!(
                state.inbox[0].delivery.reply_to.as_deref(),
                Some(MESSAGE_NAME)
            );
        });
    }

    #[test_case(true, None, Some(AMBIGUOUS_REPLY); "unqualified_opposite_directions_are_ambiguous")]
    #[test_case(true, Some(true), None; "qualified_sender_followup")]
    #[test_case(true, Some(false), None; "qualified_recipient_reply")]
    #[test_case(false, None, None; "legacy_ignores_other_counterpart")]
    #[test_case(false, Some(true), None; "qualified_ignores_other_counterpart")]
    #[test_case(false, Some(false), Some(UNKNOWN_REPLY); "qualified_wrong_counterpart_refused")]
    fn colliding_reply_ids_require_exact_counterpart_and_sender(
        same_counterpart: bool,
        original_sender: Option<bool>,
        error: Option<&str>,
    ) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let mut incoming = delivery(&session);
        incoming.message_id = MESSAGE_NAME.into();
        let counterpart = if same_counterpart {
            incoming.sender.route.target()
        } else {
            delivery(&session).sender.route.target()
        };
        record_outgoing(&session, &counterpart, MESSAGE_NAME);
        session
            .0
            .receive(incoming.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        let incoming_name = claim.messages()[0]
            .peer_event
            .as_ref()
            .unwrap()
            .message_id
            .clone();
        assert_ne!(incoming_name, MESSAGE_NAME);
        claim.commit();
        let mut followup = incoming;
        followup.message_id = OTHER_MESSAGE_NAME.into();
        followup.reply_to = Some(MESSAGE_NAME.into());
        followup.text = OTHER_TEXT.into();
        followup.reply_sender = original_sender.map(|sender| {
            if sender {
                followup.sender.route.target()
            } else {
                session.0.route.target()
            }
        });
        let result = session
            .0
            .receive(followup, None, None, Instant::now(), wall_ms());
        if let Some(error) = error {
            assert_eq!(result.unwrap_err(), error);
            assert!(session.claim().is_none());
        } else {
            assert_eq!(result.unwrap().status, QUEUED);
            let claim = session.claim().unwrap();
            let expected = if original_sender == Some(false) {
                MESSAGE_NAME
            } else {
                &incoming_name
            };
            assert_eq!(
                claim.messages()[0]
                    .peer_event
                    .as_ref()
                    .unwrap()
                    .reply_to
                    .as_deref(),
                Some(expected)
            );
        }
    }

    #[test_case(false; "unknown_legacy_reply")]
    #[test_case(true; "unknown_qualified_reply")]
    fn unknown_correlations_are_not_assigned_an_identity(qualified: bool) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let mut incoming = delivery(&session);
        incoming.reply_to = Some(MESSAGE_NAME.into());
        incoming.reply_sender = qualified.then(|| incoming.sender.route.target());
        let encoded = serde_json::to_vec(&incoming).unwrap();
        let restored: Delivery = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored.reply_sender, incoming.reply_sender);
        assert_eq!(
            session
                .0
                .receive(restored, None, None, Instant::now(), wall_ms())
                .unwrap_err(),
            UNKNOWN_REPLY
        );
        let state = lock(&session.0.state);
        assert!(state.peer_names.live.is_empty());
        assert!(state.message_names.live.is_empty());
        assert!(state.inbox.is_empty());
    }

    #[test]
    fn named_bidirectional_collisions_preserve_reply_qualification_and_retries() {
        smol::block_on(async {
            let (directory, _first, first) = fixture(InboundPolicy::Auto);
            let second_host = host(directory.path());
            let second = second_host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let forward = record_outgoing(&first, &second.0.route.target(), MESSAGE_NAME);
            let backward = record_outgoing(&second, &first.0.route.target(), MESSAGE_NAME);
            assert_eq!(first.deliver(forward, 0, None).await.answer.status, QUEUED);
            assert_eq!(
                second.deliver(backward, 0, None).await.answer.status,
                QUEUED
            );
            let claim = first.claim().unwrap();
            let incoming_first = claim.messages()[0].peer_event.clone().unwrap();
            claim.commit();
            let claim = second.claim().unwrap();
            let incoming_second = claim.messages()[0].peer_event.clone().unwrap();
            claim.commit();
            let followup = second
                .send_named(
                    &incoming_second.reply_target,
                    OTHER_TEXT,
                    Some(MESSAGE_NAME),
                    false,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(followup.status, QUEUED);
            let claim = first.claim().unwrap();
            assert_eq!(
                claim.messages()[0]
                    .peer_event
                    .as_ref()
                    .unwrap()
                    .reply_to
                    .as_deref(),
                Some(incoming_first.message_id.as_str())
            );
            let wire = lock(&first.0.state).inbox[0].delivery.clone();
            assert_eq!(
                wire.reply_sender.as_deref(),
                Some(second.0.route.target().as_str())
            );
            for route in [first.0.route.target(), second.0.route.target()] {
                assert!(
                    !claim.messages()[0]
                        .first_text_content()
                        .unwrap()
                        .contains(&route)
                );
            }
            claim.commit();
            let mut changed = wire;
            changed.reply_sender = Some(first.0.route.target());
            assert!(
                first
                    .0
                    .receive(changed, None, None, Instant::now(), wall_ms())
                    .is_err()
            );
            {
                let mut state = lock(&second.0.state);
                state.outgoing.get_mut(REQUEST_ID).unwrap().receipt =
                    Some(SendReceipt::new(UNKNOWN, &followup.message_id, None));
            }
            assert_eq!(
                second
                    .send_named(
                        &incoming_second.reply_target,
                        OTHER_TEXT,
                        Some(MESSAGE_NAME),
                        false,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .unwrap(),
                followup
            );
            assert!(first.claim().is_none());
            assert!(
                second
                    .send_named(
                        &incoming_second.reply_target,
                        OTHER_TEXT,
                        Some(&incoming_second.message_id),
                        false,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                second
                    .send_named(
                        &incoming_second.reply_target,
                        REPLY_TEXT,
                        Some(&incoming_second.message_id),
                        false,
                        RequestIdentity::call(REPLY_REQUEST_ID)
                    )
                    .await
                    .unwrap()
                    .status,
                QUEUED
            );
            let claim = first.claim().unwrap();
            assert_eq!(
                claim.messages()[0]
                    .peer_event
                    .as_ref()
                    .unwrap()
                    .reply_to
                    .as_deref(),
                Some(MESSAGE_NAME)
            );
        });
    }

    #[test]
    fn named_correlations_reject_both_incoming_and_outgoing_wrong_peers() {
        smol::block_on(async {
            let (_directory, _host, session) = fixture(InboundPolicy::Auto);
            let mut incoming = delivery(&session);
            incoming.message_id = MESSAGE_NAME.into();
            let other = delivery(&session).sender.route.target();
            record_outgoing(&session, &other, MESSAGE_NAME);
            session
                .0
                .receive(incoming, None, None, Instant::now(), wall_ms())
                .unwrap();
            let claim = session.claim().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            claim.commit();
            let other = lock(&session.0.state).peer_name(&other).unwrap();
            for (target, reply_to) in [
                (&origin.reply_target, MESSAGE_NAME),
                (&other, origin.message_id.as_str()),
            ] {
                assert_eq!(
                    session
                        .send_named(
                            target,
                            TEXT,
                            Some(reply_to),
                            false,
                            RequestIdentity::call(REQUEST_ID)
                        )
                        .await
                        .unwrap_err(),
                    UNKNOWN_REPLY
                );
            }
            assert_eq!(lock(&session.0.state).outgoing.len(), 1);
        });
    }

    fn fill_retry_records(session: &PeerSession, issued_ms: u64) {
        let sender = delivery(session).sender;
        let mut state = lock(&session.0.state);
        let epoch = state.epoch;
        state.outgoing = (0..MAX_DEDUP)
            .map(|index| {
                let outgoing = Outgoing {
                    issued: Issued {
                        fingerprint: [0; 32],
                        message_id: MESSAGE_NAME.into(),
                        issued_ms,
                        epoch,
                        sender: sender.clone(),
                        cause: None,
                        quiet: false,
                    },
                    receipt: None,
                };
                (index.to_string(), outgoing)
            })
            .collect();
    }

    #[test]
    fn retry_capacity_rejections_never_consume_message_names() {
        smol::block_on(async {
            let (_directory, host, sender) = fixture(InboundPolicy::Auto);
            let _receiver = host
                .register(descriptor(&sender.descriptor().cwd, InboundPolicy::Auto))
                .unwrap();
            let target = sender.list_named().await.unwrap().remove(0).target;
            fill_retry_records(&sender, wall_ms());
            for _ in 0..=MAX_MESSAGE_NAMES {
                assert_eq!(
                    sender
                        .send_named(
                            &target,
                            TEXT,
                            None,
                            false,
                            RequestIdentity::call(REQUEST_ID)
                        )
                        .await
                        .unwrap_err(),
                    RETRY_FULL
                );
            }
            assert!(lock(&sender.0.state).message_names.live.is_empty());
        });
    }

    #[test]
    fn expired_retry_records_free_send_capacity() {
        smol::block_on(async {
            let (_directory, host, sender) = fixture(InboundPolicy::Auto);
            let _receiver = host
                .register(descriptor(&sender.descriptor().cwd, InboundPolicy::Auto))
                .unwrap();
            let target = sender.list_named().await.unwrap().remove(0).target;
            fill_retry_records(&sender, wall_ms() - 2 * RETRY_WINDOW.as_millis() as u64);
            let receipt = sender
                .send_named(
                    &target,
                    TEXT,
                    None,
                    false,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(receipt.status, QUEUED);
            let state = lock(&sender.0.state);
            assert_eq!(state.outgoing.len(), 1);
            assert!(state.outgoing.contains_key(REQUEST_ID));
        });
    }

    #[test]
    fn outbound_volume_is_bounded_per_recipient_not_per_session() {
        smol::block_on(async {
            let (_directory, host, sender) = fixture(InboundPolicy::Auto);
            let cwd = sender.descriptor().cwd;
            let first = host
                .register(descriptor(&cwd, InboundPolicy::Auto))
                .unwrap();
            let second = host
                .register(descriptor(&cwd, InboundPolicy::Auto))
                .unwrap();
            let send = async |target: &PeerSession, index: usize| {
                let text = format!("{TEXT} {index}");
                let request = format!("{}-{index}", target.session_id());
                let route = target.0.route.target();
                sender
                    .send(&route, &text, None, RequestIdentity::call(&request))
                    .await
                    .unwrap()
            };
            for index in 0..DEFAULT_SENDER_PER_MINUTE {
                assert_eq!(send(&first, index).await.status, QUEUED);
            }
            let limited = send(&first, DEFAULT_SENDER_PER_MINUTE).await;
            assert_eq!(limited.status, RATE_LIMITED);
            assert_eq!(limited.reason.as_deref(), Some(RATE_EXCEEDED));
            for index in 0..DEFAULT_SENDER_PER_MINUTE {
                assert_eq!(send(&second, index).await.status, QUEUED);
            }
        });
    }

    #[test]
    fn closing_keeps_claim_storage_accounted_until_release() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        session
            .0
            .receive(delivery(&session), None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        let bytes = host.0.bytes.load(Ordering::Acquire);
        session.close();
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
        assert!(PeerSession::lookup(session.session_id()).is_none());
        drop(claim);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
    }

    #[test]
    fn an_oversized_directory_lists_what_fits_one_frame() {
        smol::block_on(async {
            let (directory, host, session) = fixture(InboundPolicy::Auto);
            let mut registrations = Vec::new();
            for _ in 0..super::MAX_SESSIONS - 1 {
                let mut descriptor = descriptor(directory.path(), InboundPolicy::Auto);
                descriptor.cwd = PathBuf::from("x".repeat(super::MAX_PATH_BYTES));
                registrations.push(host.register(descriptor).unwrap());
            }
            let listed = session.list().await.unwrap();
            assert!(!listed.is_empty());
            assert!(listed.len() < registrations.len());
        });
    }

    fn todo_items(states: &[TodoStatus]) -> Vec<TodoItem> {
        states
            .iter()
            .map(|&status| TodoItem {
                content: TODO_TEXT.into(),
                status,
                priority: TodoPriority::default(),
            })
            .collect()
    }

    fn working() -> PeerStatus {
        PeerStatus::new(
            PaneState::Working,
            vec![PaneSubagent {
                id: SUBAGENT_ID.into(),
                name: SUBAGENT_NAME.into(),
                started_at_ms: 0,
                background: None,
            }],
            Vec::new(),
        )
    }

    #[test]
    fn a_host_without_messaging_takes_no_registration() {
        let directory = directory();
        let listed = PeerHost::listed().unwrap();

        assert_eq!(
            listed
                .register(descriptor(directory.path(), InboundPolicy::Accept))
                .err()
                .as_deref(),
            Some(MESSAGING_OFF)
        );
    }

    fn running_shells(count: usize) -> Vec<PaneShell> {
        (0..count)
            .map(|index| PaneShell {
                call_id: index.to_string(),
                subagent: None,
                task: None,
                started_at_ms: 0,
            })
            .collect()
    }

    #[test]
    fn a_messaging_roster_says_what_each_session_does() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let mut presence = host.show(session.session_id()).unwrap();
        presence.report(working());

        let roster = host.mail_roster();

        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].status, Some(working()));
    }

    #[test]
    fn a_status_without_running_shells_reads_as_one_from_an_older_terminal() {
        let idle = PeerStatus::new(PaneState::Idle, Vec::new(), Vec::new());

        let written = serde_json::to_value(&idle).unwrap();

        assert!(written.get("shells").is_none());
        assert!(written.get("running_shells").is_none());
        assert_eq!(serde_json::from_value::<PeerStatus>(written).unwrap(), idle);
    }

    #[test_case(&[] ; "no_list_as_from_an_older_terminal")]
    #[test_case(&[TodoStatus::Completed, TodoStatus::InProgress] ; "a_list")]
    fn a_status_reads_back_with_its_todo_list(states: &[TodoStatus]) {
        let status = working().with_todos(&todo_items(states));

        let written = serde_json::to_value(&status).unwrap();

        assert_eq!(written.get("todos").is_some(), !states.is_empty());
        assert_eq!(
            serde_json::from_value::<PeerStatus>(written).unwrap(),
            status
        );
    }

    #[test]
    fn a_status_counts_the_subagents_it_does_not_list() {
        let running = super::MAX_LISTED_SUBAGENTS + SUBAGENTS_NOT_LISTED;
        let subagents = (0..running)
            .map(|index| PaneSubagent {
                id: index.to_string(),
                name: SUBAGENT_NAME.into(),
                started_at_ms: 0,
                background: None,
            })
            .collect();

        let status = PeerStatus::new(PaneState::Working, subagents, Vec::new());

        assert_eq!(status.subagents.len(), super::MAX_LISTED_SUBAGENTS);
        assert_eq!(status.more, SUBAGENTS_NOT_LISTED);
    }

    #[test]
    fn a_status_counts_every_shell_and_lists_the_newest() {
        let running = running_shells(super::MAX_LISTED_SHELLS + SHELLS_NOT_LISTED);

        let status = PeerStatus::new(PaneState::Working, Vec::new(), running.clone());

        assert_eq!(status.shells, running.len());
        assert_eq!(status.running_shells, running[SHELLS_NOT_LISTED..].to_vec());
    }

    #[test_case(working(); "a_new_subagent")]
    #[test_case(PeerStatus::new(PaneState::Idle, Vec::new(), Vec::new()); "a_new_state")]
    #[test_case(PeerStatus::new(PaneState::Working, Vec::new(), running_shells(2)); "running_shells")]
    #[test_case(working().with_todos(&todo_items(&[TodoStatus::InProgress])); "a_todo_list")]
    fn a_presence_lists_each_change(status: PeerStatus) {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let mut presence = host.show(session.session_id()).unwrap();
        presence.report(PeerStatus::new(PaneState::Working, Vec::new(), Vec::new()));

        presence.report(status.clone());

        assert_eq!(host.mail_roster()[0].status, Some(status));
    }

    /// A newer presence of the same session stays listed when an older one
    /// drops, as when a tab reopens a session before the old one closes.
    #[test]
    fn dropping_an_older_presence_keeps_the_newer_one() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let mut older = host.show(session.session_id()).unwrap();
        older.report(working());
        let mut newer = host.show(session.session_id()).unwrap();
        newer.report(working());

        drop(older);

        assert_eq!(host.mail_roster()[0].status, Some(working()));
    }

    #[test_case(None, true; "global_auto_is_overridable")]
    #[test_case(Some(InboundPolicy::Auto), false; "project_auto_is_a_floor")]
    #[test_case(Some(InboundPolicy::Hold), false; "project_hold_is_a_floor")]
    #[test_case(Some(InboundPolicy::Refuse), false; "project_refuse_is_a_floor")]
    fn explicit_inbound_override_obeys_only_project_floor(
        floor: Option<InboundPolicy>,
        allowed: bool,
    ) {
        let directory = directory();
        let host = host(directory.path());
        let session = host
            .register_with_controls(
                descriptor(directory.path(), InboundPolicy::Auto),
                &messaging(floor),
                None,
            )
            .unwrap();
        assert_eq!(session.controls().inbound, None);
        let result = session.set_inbound(InboundPolicy::Accept);
        if allowed {
            result.unwrap();
            assert_eq!(session.descriptor().inbound, InboundPolicy::Accept);
            assert_eq!(
                session.controls().inbound,
                Some(StoredInboundPolicy::Accept)
            );
        } else {
            assert_eq!(result.unwrap_err(), POLICY_FLOOR);
            assert_eq!(session.controls().inbound, None);
        }
    }

    #[test]
    fn descriptor_updates_do_not_create_session_policy_overrides() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let mut descriptor = session.descriptor();
        descriptor.inbound = InboundPolicy::Hold;
        session.update(descriptor).unwrap();
        assert_eq!(session.controls().inbound, None);
        session.set_inbound(InboundPolicy::Hold).unwrap();
        assert_eq!(session.controls().inbound, Some(StoredInboundPolicy::Hold));
    }

    #[test_case(None, StoredInboundPolicy::Accept, InboundPolicy::Accept; "restored_accept_overrides_global_hold")]
    #[test_case(Some(InboundPolicy::Auto), StoredInboundPolicy::Accept, InboundPolicy::Auto; "restored_accept_clamped_to_project_auto")]
    #[test_case(Some(InboundPolicy::Refuse), StoredInboundPolicy::Hold, InboundPolicy::Refuse; "restored_hold_clamped_to_project_refuse")]
    fn restored_controls_preserve_the_clamped_override(
        floor: Option<InboundPolicy>,
        restored: StoredInboundPolicy,
        expected: InboundPolicy,
    ) {
        let directory = directory();
        let host = host(directory.path());
        let session = host
            .register_with_controls(
                descriptor(directory.path(), InboundPolicy::Hold),
                &messaging(floor),
                Some(StoredPeerControls {
                    inbound: Some(restored),
                    ..StoredPeerControls::default()
                }),
            )
            .unwrap();
        assert_eq!(session.descriptor().inbound, expected);
        assert_eq!(
            session.controls(),
            StoredPeerControls {
                inbound: Some(super::stored_policy(&expected)),
                ..StoredPeerControls::default()
            }
        );
    }

    fn named(host: &PeerHost, descriptor: PeerDescriptor, handle: &str) -> PeerSession {
        host.register_with_controls(
            descriptor,
            &MessagingConfig::default(),
            Some(StoredPeerControls {
                handle: Some(handle.into()),
                ..StoredPeerControls::default()
            }),
        )
        .unwrap()
    }

    /// The names `descriptor`'s session tries without a stored one, in order.
    fn derived_names(descriptor: &PeerDescriptor) -> impl Iterator<Item = String> {
        derived_handles(
            Some(&descriptor.name),
            &project_label(&descriptor.cwd),
            descriptor.session_id,
        )
        .map(|(handle, _)| handle)
    }

    fn advertised(peers: &[PeerInfo], session: &PeerSession) -> Option<String> {
        peers
            .iter()
            .find(|peer| peer.session_id == session.session_id())
            .and_then(|peer| peer.handle.clone())
    }

    #[test]
    fn generated_names_are_pinned_to_their_session() {
        let session = SessionId::from_bytes(PINNED_SESSION);
        assert_eq!(
            phrase_handles(session).next().as_deref(),
            Some(GENERATED_HANDLE)
        );
    }

    #[test]
    fn generated_names_are_distinct_three_word_messaging_names() {
        let names: Vec<_> = phrase_handles(SessionId::from_bytes(PINNED_SESSION)).collect();
        assert_eq!(names.len(), MAX_NAME_ATTEMPTS);
        assert!(names.iter().all(|name| {
            valid_handle(name)
                && name
                    .parse::<PeerNameId>()
                    .is_ok_and(|id| valid_name(id.body(), MESSAGE_WORDS))
        }));
        assert_eq!(names.iter().collect::<HashSet<_>>().len(), names.len());
    }

    #[test_case("peer_ci-watch" ; "a_name")]
    #[test_case("peer_0ops" ; "a_leading_digit")]
    #[test_case("ci-watch" ; "a_bare_name")]
    #[test_case("peer_-ci" ; "a_leading_hyphen")]
    #[test_case("peer_ci--watch" ; "a_double_hyphen")]
    #[test_case("peer_CI" ; "upper_case")]
    #[test_case("peer_ci_watch" ; "an_underscore")]
    #[test_case("tsk_ci-watch" ; "another_kind")]
    #[test_case("" ; "empty")]
    #[test_case(&format!("peer_{}", "a".repeat(MAX_PEER_NAME_BODY)) ; "the_longest")]
    #[test_case(&format!("peer_{}", "a".repeat(MAX_PEER_NAME_BODY + 1)) ; "past_the_longest")]
    fn an_app_header_takes_the_messaging_names_a_session_may_hold(name: &str) {
        assert_eq!(is_messaging_name(&handle_address(name)), valid_handle(name));
    }

    #[test_case("ci-watcher", Ok(HANDLE) ; "bare")]
    #[test_case("@ci-watcher", Ok(HANDLE) ; "bare_with_at")]
    #[test_case(HANDLE, Ok(HANDLE) ; "prefixed")]
    #[test_case("@peer_ci-watcher", Ok(HANDLE) ; "prefixed_with_at")]
    #[test_case(MALFORMED_HANDLE, Err(INVALID_HANDLE) ; "malformed")]
    #[test_case("tsk_ci-watcher", Err(INVALID_HANDLE) ; "another_kind")]
    fn bare_name_input_gains_the_prefix(input: &str, expected: Result<&str, &str>) {
        let expected = expected.map(str::to_owned).map_err(str::to_owned);
        assert_eq!(parse_handle_address(input), expected);
        let agent = AgentId::generate();
        assert_eq!(
            parse_handle_address(&format!("{input}{AGENT_SEPARATOR}{agent}")),
            expected.map(|handle| format!("{handle}{AGENT_SEPARATOR}{agent}"))
        );
        if !input.starts_with(HANDLE_PREFIX) {
            assert_eq!(parse_handle(input), parse_handle_address(input), "{input}");
        }
    }

    #[test]
    fn an_app_message_fits_the_body_of_one() {
        assert_eq!(MAX_MESSAGE_BYTES, MAX_BODY_BYTES);
    }

    #[test]
    fn sessions_answer_to_their_derived_name_while_it_is_free() {
        smol::block_on(async {
            let directory = directory();
            let host = host(directory.path());
            let session = descriptor(directory.path(), InboundPolicy::Auto);
            let generated: Vec<_> = derived_names(&session).collect();
            let register = || {
                let registered = host.register(session.clone()).unwrap();
                registered.claim_handle().unwrap();
                registered
            };
            let first = register();
            assert_eq!(first.handle().as_ref(), Some(&generated[0]));
            assert_eq!(first.controls().handle, None);
            first.close();
            let resumed = register();
            assert_eq!(resumed.handle().as_ref(), Some(&generated[0]));
            resumed.close();
            let squatter = named(
                &host,
                descriptor(directory.path(), InboundPolicy::Auto),
                &generated[0],
            );
            squatter.claim_handle().unwrap();
            let displaced = register();
            assert_eq!(displaced.handle().as_ref(), Some(&generated[1]));
            let listed = squatter.list_named().await.unwrap();
            assert_eq!(listed[0].target, handle_address(&generated[1]));
        });
    }

    #[test_case(|session| { session.close(); Some(session) }; "closed")]
    #[test_case(|_| None; "dropped")]
    fn a_taken_stored_name_gives_way_to_the_generated_one_until_a_later_registration(
        release: fn(PeerSession) -> Option<PeerSession>,
    ) {
        smol::block_on(async {
            let directory = directory();
            let host = host(directory.path());
            let holder = named(
                &host,
                descriptor(directory.path(), InboundPolicy::Auto),
                HANDLE,
            );
            holder.claim_handle().unwrap();
            let session = descriptor(directory.path(), InboundPolicy::Auto);
            let generated = derived_names(&session).next().unwrap();
            let waiting = named(&host, session.clone(), HANDLE);
            assert_eq!(
                waiting.claim_handle().unwrap_err(),
                format!(
                    "{}; {ANSWERS_TO} {} {UNTIL_RESUMED}",
                    handle_in_use(HANDLE),
                    handle_address(&generated)
                )
            );
            assert_eq!(waiting.controls().handle.as_deref(), Some(HANDLE));
            assert_eq!(waiting.handle().as_ref(), Some(&generated));
            let peers = waiting.list().await.unwrap();
            assert_eq!(advertised(&peers, &holder).as_deref(), Some(HANDLE));
            let peers = holder.list().await.unwrap();
            assert_eq!(advertised(&peers, &waiting), Some(generated));
            let _released = release(holder);
            waiting.close();
            let resumed = named(&host, session, HANDLE);
            resumed.claim_handle().unwrap();
            let observer = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let peers = observer.list().await.unwrap();
            assert_eq!(advertised(&peers, &resumed).as_deref(), Some(HANDLE));
        });
    }

    fn titled(cwd: &Path, title: &str) -> PeerDescriptor {
        PeerDescriptor {
            name: title.into(),
            ..descriptor(cwd, InboundPolicy::Auto)
        }
    }

    fn claimed(
        host: &PeerHost,
        descriptor: PeerDescriptor,
        controls: Option<StoredPeerControls>,
    ) -> PeerSession {
        let session = host
            .register_with_controls(descriptor, &MessagingConfig::default(), controls)
            .unwrap();
        session.claim_handle().unwrap();
        session
    }

    fn stored_names(chosen: Option<&str>, derived: Option<&str>) -> Option<StoredPeerControls> {
        Some(StoredPeerControls {
            handle: chosen.map(str::to_owned),
            derived_handle: derived.map(str::to_owned),
            ..StoredPeerControls::default()
        })
    }

    #[test_case(Some(TITLE), TITLED_HANDLE, NameSource::Title ; "a_title")]
    #[test_case(Some(FORK_TITLE), TITLED_HANDLE, NameSource::Title ; "a_fork_title_by_its_base")]
    #[test_case(Some(FILLER_TITLE), FILLER_HANDLE, NameSource::Title ; "a_title_without_its_filler_words")]
    #[test_case(Some(LONG_TITLE), LONG_HANDLE, NameSource::Title ; "a_long_title_cut_at_a_word")]
    #[test_case(Some(LONG_WORD_TITLE), LONG_WORD_HANDLE, NameSource::Title ; "a_long_word_cut_mid_word")]
    #[test_case(Some(DEFAULT_TITLE), WORKTREE_HANDLE, NameSource::Worktree ; "the_default_title")]
    #[test_case(None, WORKTREE_HANDLE, NameSource::Worktree ; "no_title")]
    #[test_case(Some(UNSPELLED_TITLE), WORKTREE_HANDLE, NameSource::Worktree ; "a_title_that_spells_nothing")]
    fn derived_names_come_from_the_title_else_the_worktree(
        label: Option<&str>,
        expected: &str,
        source: NameSource,
    ) {
        let session = SessionId::from_bytes(PINNED_SESSION);
        let mut names = derived_handles(label, WORKTREE, session);
        assert_eq!(names.next(), Some((expected.to_owned(), source)));
        assert_eq!(names.next(), Some((format!("{expected}-2"), source)));
    }

    #[test]
    fn derived_names_fall_back_to_the_phrase_when_nothing_spells_one() {
        let session = SessionId::from_bytes(PINNED_SESSION);
        let names: Vec<_> =
            derived_handles(Some(UNSPELLED_TITLE), UNSPELLED_WORKTREE, session).collect();
        assert_eq!(
            names.first(),
            Some(&(GENERATED_HANDLE.to_owned(), NameSource::Phrase))
        );
        assert_eq!(names.len(), MAX_NAME_ATTEMPTS);
    }

    #[test]
    fn fresh_session_answers_to_its_worktree_name() {
        let directory = directory();
        let host = host(directory.path());
        let session = claimed(
            &host,
            titled(&directory.path().join(WORKTREE), DEFAULT_TITLE),
            None,
        );
        assert_eq!(session.handle().as_deref(), Some(WORKTREE_HANDLE));
        assert_eq!(session.controls().derived_handle, None);
    }

    #[test]
    fn first_real_title_renames_once_and_pins() {
        let directory = directory();
        let host = host(directory.path());
        let session = claimed(
            &host,
            titled(&directory.path().join(WORKTREE), DEFAULT_TITLE),
            None,
        );
        session.adopt_title(TITLE).unwrap();
        assert_eq!(session.handle().as_deref(), Some(TITLED_HANDLE));
        assert_eq!(
            session.controls().derived_handle.as_deref(),
            Some(TITLED_HANDLE)
        );
    }

    #[test_case(OTHER_TITLE ; "a_new_title")]
    #[test_case(DEFAULT_TITLE ; "the_default_title")]
    fn later_title_change_keeps_the_pinned_name(later: &str) {
        let directory = directory();
        let host = host(directory.path());
        let session = claimed(&host, titled(directory.path(), DEFAULT_TITLE), None);
        session.adopt_title(TITLE).unwrap();
        session.adopt_title(later).unwrap();
        assert_eq!(session.handle().as_deref(), Some(TITLED_HANDLE));
        assert_eq!(
            session.controls().derived_handle.as_deref(),
            Some(TITLED_HANDLE)
        );
    }

    #[test_case(DEFAULT_TITLE ; "the_default")]
    #[test_case("" ; "an_empty_one")]
    fn default_title_keeps_the_worktree_name(title: &str) {
        let directory = directory();
        let host = host(directory.path());
        let session = claimed(
            &host,
            titled(&directory.path().join(WORKTREE), DEFAULT_TITLE),
            None,
        );
        session.adopt_title(title).unwrap();
        assert_eq!(session.handle().as_deref(), Some(WORKTREE_HANDLE));
        assert_eq!(session.controls().derived_handle, None);
    }

    #[test_case(true ; "at_registration")]
    #[test_case(false ; "on_the_first_title")]
    fn colliding_titles_take_a_numbered_suffix(at_registration: bool) {
        let directory = directory();
        let host = host(directory.path());
        let first = claimed(&host, titled(directory.path(), TITLE), None);
        let second = if at_registration {
            claimed(&host, titled(directory.path(), TITLE), None)
        } else {
            let second = claimed(&host, titled(directory.path(), DEFAULT_TITLE), None);
            second.adopt_title(TITLE).unwrap();
            second
        };
        assert_eq!(first.handle().as_deref(), Some(TITLED_HANDLE));
        assert_eq!(second.handle().as_deref(), Some(SECOND_TITLED_HANDLE));
        assert_eq!(
            second.controls().derived_handle.as_deref(),
            Some(SECOND_TITLED_HANDLE)
        );
    }

    #[test_case(None ; "over_the_title")]
    #[test_case(Some(TITLED_HANDLE) ; "over_a_stored_derived_name")]
    fn chosen_name_wins_over_derived(derived: Option<&str>) {
        let directory = directory();
        let host = host(directory.path());
        let session = claimed(
            &host,
            titled(directory.path(), DEFAULT_TITLE),
            stored_names(Some(HANDLE), derived),
        );
        session.adopt_title(TITLE).unwrap();
        assert_eq!(session.handle().as_deref(), Some(HANDLE));
        assert_eq!(session.controls().derived_handle.as_deref(), derived);
    }

    #[test]
    fn resume_reclaims_the_stored_derived_name() {
        let directory = directory();
        let host = host(directory.path());
        let session = claimed(
            &host,
            titled(directory.path(), OTHER_TITLE),
            stored_names(None, Some(TITLED_HANDLE)),
        );
        assert_eq!(session.handle().as_deref(), Some(TITLED_HANDLE));
        session.adopt_title(OTHER_TITLE).unwrap();
        assert_eq!(session.handle().as_deref(), Some(TITLED_HANDLE));
    }

    /// A stored derived name another session holds is passed over like a chosen one: the
    /// session answers to another until a later registration finds it free.
    #[test]
    fn a_taken_derived_name_stays_stored() {
        let directory = directory();
        let host = host(directory.path());
        let _holder = claimed(
            &host,
            titled(directory.path(), DEFAULT_TITLE),
            stored_names(Some(TITLED_HANDLE), None),
        );
        let session = host
            .register_with_controls(
                titled(directory.path(), TITLE),
                &MessagingConfig::default(),
                stored_names(None, Some(TITLED_HANDLE)),
            )
            .unwrap();
        assert_eq!(
            session.claim_handle().unwrap_err(),
            format!(
                "{}; {ANSWERS_TO} {} {UNTIL_RESUMED}",
                handle_in_use(TITLED_HANDLE),
                handle_address(SECOND_TITLED_HANDLE)
            )
        );
        assert_eq!(
            session.controls().derived_handle.as_deref(),
            Some(TITLED_HANDLE)
        );
    }

    #[test]
    fn titled_session_pins_at_registration() {
        let directory = directory();
        let host = host(directory.path());
        let session = claimed(&host, titled(directory.path(), TITLE), None);
        assert_eq!(session.handle().as_deref(), Some(TITLED_HANDLE));
        assert_eq!(
            session.controls().derived_handle.as_deref(),
            Some(TITLED_HANDLE)
        );
    }

    #[test]
    fn named_sessions_address_and_reply_to_each_other_by_name() {
        smol::block_on(async {
            let directory = directory();
            let host = host(directory.path());
            let claimed = |handle| {
                let session = named(
                    &host,
                    descriptor(directory.path(), InboundPolicy::Auto),
                    handle,
                );
                session.claim_handle().unwrap();
                session
            };
            let sender = claimed(SENDER_HANDLE);
            let receiver = claimed(HANDLE);
            let listed = sender.list_named().await.unwrap();
            assert_eq!(listed[0].target, handle_address(HANDLE));
            assert!(lock(&sender.0.state).peer_names.live.is_empty());
            let sent = sender
                .send_named(
                    &listed[0].target,
                    TEXT,
                    None,
                    false,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(sent.status, QUEUED);
            let claim = receiver.claim().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            claim.commit();
            assert_eq!(origin.reply_target, handle_address(SENDER_HANDLE));
            assert!(lock(&receiver.0.state).peer_names.live.is_empty());
            let reply = receiver
                .send_named(
                    &origin.reply_target,
                    REPLY_TEXT,
                    Some(&origin.message_id),
                    false,
                    RequestIdentity::call(REPLY_REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(reply.status, QUEUED);
            let claim = sender.claim().unwrap();
            let replied = claim.messages()[0].peer_event.clone().unwrap();
            claim.commit();
            assert_eq!(replied.reply_to.as_deref(), Some(sent.message_id.as_str()));
        });
    }

    #[test]
    fn reserved_names_pass_to_their_session_and_conflicts_name_the_holder() {
        smol::block_on(async {
            let directory = directory();
            let first = host(directory.path());
            let second = host(directory.path());
            let descriptor = descriptor(directory.path(), InboundPolicy::Auto);
            first
                .reserve_handle(descriptor.session_id, HANDLE)
                .await
                .unwrap();
            assert_eq!(
                second
                    .reserve_handle(SessionId::generate(), HANDLE)
                    .await
                    .unwrap_err(),
                format!("{}; {ALIAS_HELD} {LOOPBACK_LABEL}", handle_in_use(HANDLE))
            );
            let holder = named(&first, descriptor.clone(), HANDLE);
            holder.claim_handle().unwrap();
            assert!(lock(&first.0.reserved).is_empty());
            let conflict = second
                .reserve_handle(SessionId::generate(), HANDLE)
                .await
                .unwrap_err();
            assert!(conflict.contains(&descriptor.name), "{conflict}");
            assert!(
                conflict.contains(descriptor.cwd.to_str().unwrap()),
                "{conflict}"
            );
        });
    }

    #[test_case(HANDLE, None; "live_name")]
    #[test_case(MISSING_HANDLE, Some(UNKNOWN_HANDLE); "unknown_name")]
    #[test_case(MALFORMED_HANDLE, Some(INVALID_HANDLE); "malformed_name")]
    #[test_case("", Some(INVALID_HANDLE); "empty_name")]
    fn messaging_names_address_live_sessions(handle: &str, refusal: Option<&str>) {
        smol::block_on(async {
            let directory = directory();
            let first = host(directory.path());
            let second = host(directory.path());
            let sender = named(
                &first,
                descriptor(directory.path(), InboundPolicy::Auto),
                SENDER_HANDLE,
            );
            sender.claim_handle().unwrap();
            let receiver = named(
                &second,
                descriptor(directory.path(), InboundPolicy::Auto),
                HANDLE,
            );
            receiver.claim_handle().unwrap();
            let sent = sender
                .send_named(
                    &format!("{HANDLE_PREFIX}{handle}"),
                    TEXT,
                    None,
                    false,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await;
            let Some(refusal) = refusal else {
                assert_eq!(sent.unwrap().status, QUEUED);
                let claim = receiver.claim().unwrap();
                let origin = claim.messages()[0].peer_event.clone().unwrap();
                assert_eq!(origin.sender_handle.as_deref(), Some(SENDER_HANDLE));
                claim.commit();
                return;
            };
            assert_eq!(sent.unwrap_err(), refusal);
            assert!(receiver.claim().is_none());
        });
    }

    #[test]
    fn names_advertised_twice_reach_only_the_holder_the_hub_granted() {
        smol::block_on(async {
            let (directory, host, sender) = fixture(InboundPolicy::Auto);
            let receivers: Vec<_> = (0..2)
                .map(|_| {
                    let receiver = host
                        .register(descriptor(directory.path(), InboundPolicy::Auto))
                        .unwrap();
                    lock(&receiver.0.state).claim = Some(HandleClaim::chosen(HANDLE.into()));
                    receiver
                })
                .collect();
            let sent = sender
                .send_named(
                    &format!("{HANDLE_PREFIX}{HANDLE}"),
                    TEXT,
                    None,
                    false,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(sent.status, QUEUED);
            let claims: Vec<_> = receivers.iter().filter_map(PeerSession::claim).collect();
            assert_eq!(claims.len(), 1);
            let listed = sender.list_named().await.unwrap();
            assert_eq!(listed.len(), receivers.len());
            let holders: Vec<_> = listed.iter().filter(|peer| peer.handle.is_some()).collect();
            assert_eq!(holders.len(), 1);
            assert_eq!(holders[0].target, handle_address(HANDLE));
        });
    }

    #[test_case(InboundPolicy::Accept, false, None; "accept_admits_what_its_token_accepts")]
    #[test_case(InboundPolicy::Accept, true, Some(HELD_INGRESS); "accept_still_holds_what_its_token_holds")]
    #[test_case(InboundPolicy::Auto, false, Some(HELD_EXTERNAL); "auto_holds_every_machine")]
    #[test_case(InboundPolicy::Auto, true, Some(HELD_INGRESS); "auto_names_the_token_hold")]
    #[test_case(InboundPolicy::Hold, false, Some(HELD_POLICY); "hold_holds_whatever_the_token")]
    fn ingress_mail_waits_for_review_unless_token_and_recipient_both_accept(
        inbound: InboundPolicy,
        external_hold: bool,
        reason: Option<&str>,
    ) {
        let (_directory, _host, session) = fixture(inbound);
        let mut delivery = delivery(&session);
        delivery.sender.external = true;
        delivery.sender.ingress_token = Some(INGRESS_TOKEN.into());
        delivery.sender.external_hold = external_hold;
        session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        let held = session.held();
        assert_eq!(held.first().map(|held| held.reason.as_str()), reason);
        let summaries = session.inbox_snapshot().unwrap().messages;
        assert_eq!(summaries.len(), held.len());
        for summary in summaries {
            assert_eq!(summary.ingress_token.as_deref(), Some(INGRESS_TOKEN));
            assert_eq!(summary.external_hold, external_hold);
        }
    }

    #[test_case(None, false; "script")]
    #[test_case(Some(INGRESS_TOKEN), true; "webhook")]
    fn delivered_machine_mail_says_whether_a_webhook_posted_it(
        ingress_token: Option<&str>,
        ingress: bool,
    ) {
        let (_directory, _host, session) = fixture(InboundPolicy::Accept);
        let mut delivery = delivery(&session);
        delivery.sender.external = true;
        delivery.sender.ingress_token = ingress_token.map(str::to_owned);
        let origin = receive_and_commit(&session, delivery);
        assert!(origin.external);
        assert_eq!(origin.ingress, ingress);
    }

    #[test]
    fn held_count_does_not_grant_or_refresh_review() {
        let (_directory, _host, session) = fixture(InboundPolicy::Hold);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(session.held_count(), 1);
        assert!(session.approve(&delivery.message_id).is_err());
        session.held();
        let mut descriptor = session.descriptor();
        descriptor.mode = AgentMode::Plan(PathBuf::from("another-plan"));
        session.update(descriptor).unwrap();
        assert_eq!(session.held_count(), 1);
        assert!(session.approve(&delivery.message_id).is_err());
        session.held();
        session.approve(&delivery.message_id).unwrap();
    }

    #[test_case(WireMode::Build, true, BUILD_MODE; "build_workspace")]
    #[test_case(WireMode::Plan, false, PLAN_MODE; "plan_workspace_unavailable")]
    fn inbox_snapshot_retains_metadata_without_authorizing(
        mode: WireMode,
        workspace: bool,
        expected_mode: &str,
    ) {
        let (_directory, _host, session) = fixture(InboundPolicy::Hold);
        let mut delivery = delivery(&session);
        delivery.message_id = token().unwrap();
        delivery.sender.mode = mode;
        if !workspace {
            delivery.sender.canonical_cwd = None;
        }
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let snapshot = session.inbox_snapshot().unwrap();
        assert_eq!(snapshot.messages.len(), 1);
        let summary = &snapshot.messages[0];
        assert!(minted_message_name(&summary.message_id));
        assert_ne!(summary.message_id, delivery.message_id);
        assert_eq!(summary.sender_name, delivery.sender.name);
        assert_eq!(summary.workspace, delivery.sender.canonical_cwd);
        assert_eq!(summary.mode, expected_mode);
        assert_eq!(summary.reason, HELD_POLICY);
        assert_eq!(summary.approval_blocker, None);
        assert_eq!(snapshot.inbound, InboundPolicy::Hold);
        assert_eq!(snapshot.inbound_override, None);
        assert_eq!(snapshot.project_floor, InboundPolicy::Accept);
        assert_eq!(
            lock(&session.0.state).peer_names.get(&summary.reply_target),
            Some(&delivery.sender.route.target())
        );
        assert_eq!(session.inbox_snapshot().unwrap(), snapshot);
        assert_eq!(
            session.approve(&summary.message_id).unwrap_err(),
            STALE_REVIEW
        );
        let review = session.review_held(&summary.message_id).unwrap();
        assert_eq!(review.summary, *summary);
        assert_eq!(review.text, delivery.text);
        assert_eq!(session.inbox_snapshot().unwrap(), snapshot);
        assert!(lock(&session.0.state).reviews.is_empty());
        assert!(!session.has_pending());
    }

    #[test_case(PeerDecision::Approve, true; "approve_colliding_names")]
    #[test_case(PeerDecision::Reject, true; "reject_colliding_names")]
    #[test_case(PeerDecision::Approve, false; "approve_same_sender")]
    #[test_case(PeerDecision::Reject, false; "reject_same_sender")]
    fn single_review_does_not_authorize_other_messages(decision: PeerDecision, colliding: bool) {
        let (_directory, host, session) = fixture(InboundPolicy::Hold);
        let mut first = delivery(&session);
        first.message_id = MESSAGE_NAME.into();
        let mut second = first.clone();
        second.text = OTHER_TEXT.into();
        if colliding {
            second.sender.route.generation = token().unwrap();
        } else {
            second.message_id = OTHER_MESSAGE_NAME.into();
        }
        session
            .0
            .receive(first, None, None, Instant::now(), wall_ms())
            .unwrap();
        let receipt = session
            .0
            .receive(second.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let snapshot = session.inbox_snapshot().unwrap();
        let first_summary = &snapshot.messages[0];
        let second_summary = &snapshot.messages[1];
        assert_ne!(first_summary.message_id, second_summary.message_id);
        let review = session.review_held(&second_summary.message_id).unwrap();
        assert_eq!(review.summary, *second_summary);
        assert_eq!(
            session.approve(&first_summary.message_id).unwrap_err(),
            STALE_REVIEW
        );
        let notified = host.notified();
        assert_eq!(
            session
                .decide_held(&review.token, decision.clone())
                .unwrap(),
            if decision == PeerDecision::Approve {
                PeerDecisionResult::Queued
            } else {
                PeerDecisionResult::Rejected
            }
        );
        assert!(smol::block_on(poll_once(notified)).is_some());
        assert_eq!(
            session.inbox_snapshot().unwrap().messages,
            from_ref(first_summary)
        );
        for decision in [PeerDecision::Approve, PeerDecision::Reject] {
            assert_eq!(
                session.decide_held(&review.token, decision).unwrap_err(),
                NOT_HELD
            );
        }
        let retry = session
            .0
            .receive(second.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        if decision == PeerDecision::Approve {
            assert_eq!(retry, receipt);
            let claim = session.claim().unwrap();
            assert_eq!(claim.messages().len(), 1);
            assert_eq!(
                claim.messages()[0].peer_event.as_ref().unwrap().message_id,
                second_summary.message_id
            );
            claim.commit();
        } else {
            assert_eq!(
                retry,
                SendReceipt::new(REFUSED, &second.message_id, Some(REJECTED))
            );
            assert!(session.claim().is_none());
        }
        {
            let state = lock(&session.0.state);
            assert_eq!(state.inbox.len(), 1);
            assert_eq!(state.bytes, state.inbox[0].bytes);
            assert_eq!(host.0.bytes.load(Ordering::Acquire), state.bytes);
            assert!(state.inbox[0].approved_epoch.is_none());
        }
        let review = session.review_held(&first_summary.message_id).unwrap();
        assert_eq!(
            session
                .decide_held(&review.token, PeerDecision::Reject)
                .unwrap(),
            PeerDecisionResult::Rejected
        );
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
        assert_eq!(lock(&session.0.state).bytes, 0);
        assert_eq!(
            session.review_held(&first_summary.message_id).unwrap_err(),
            NOT_HELD
        );
    }

    #[test_case(|session| { let mut descriptor = session.descriptor(); descriptor.mode = AgentMode::ReadOnly; session.update(descriptor).unwrap(); }; "mode")]
    #[test_case(|session| { let mut descriptor = session.descriptor(); descriptor.permission_mode = PermissionMode::Yolo; session.update(descriptor).unwrap(); }; "permission_mode")]
    #[test_case(|session| { let mut descriptor = session.descriptor(); descriptor.cwd = descriptor.cwd.join(MESSAGE_NAME); session.update(descriptor).unwrap(); }; "workspace")]
    #[test_case(|session| { session.set_inbound(InboundPolicy::Refuse).unwrap(); session.set_inbound(InboundPolicy::Hold).unwrap(); }; "policy_round_trip")]
    #[test_case(|session| session.set_inbound(InboundPolicy::Hold).unwrap(); "explicit_override")]
    #[test_case(|session| { let mut descriptor = session.descriptor(); descriptor.blocked = true; session.update(descriptor).unwrap(); }; "blocked")]
    #[test_case(PeerSession::suppress_wakes; "cancellation")]
    fn snapshot_refresh_does_not_refresh_stale_review(change: fn(&PeerSession)) {
        let (_directory, _host, session) = fixture(InboundPolicy::Hold);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let review = session.review_held(&delivery.message_id).unwrap();
        change(&session);
        let snapshot = session.inbox_snapshot().unwrap();
        assert!(snapshot.messages[0].epoch > review.summary.epoch);
        for decision in [PeerDecision::Approve, PeerDecision::Reject] {
            assert_eq!(
                session.decide_held(&review.token, decision).unwrap_err(),
                STALE_REVIEW
            );
        }
        assert_eq!(session.inbox_snapshot().unwrap(), snapshot);
        let current = session.review_held(&delivery.message_id).unwrap();
        assert_ne!(review.token, current.token);
        assert_eq!(
            session
                .decide_held(&current.token, PeerDecision::Reject)
                .unwrap(),
            PeerDecisionResult::Rejected
        );
    }

    #[test_case(PeerDecision::Approve; "approve")]
    #[test_case(PeerDecision::Reject; "reject")]
    fn review_token_cannot_cross_registration(decision: PeerDecision) {
        let (_directory, host, session) = fixture(InboundPolicy::Hold);
        let mut delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let review = session.review_held(&delivery.message_id).unwrap();
        session.close();
        assert_eq!(session.inbox_snapshot().unwrap_err(), CLOSED);
        assert_eq!(
            session.review_held(&delivery.message_id).unwrap_err(),
            CLOSED
        );
        assert_eq!(
            session
                .decide_held(&review.token, decision.clone())
                .unwrap_err(),
            CLOSED
        );
        let replacement = host.register(session.descriptor()).unwrap();
        delivery.target = replacement.0.route.target();
        replacement
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let current = replacement.review_held(&delivery.message_id).unwrap();
        assert_eq!(review.summary.message_id, current.summary.message_id);
        assert_eq!(review.summary.epoch, current.summary.epoch);
        assert_ne!(review.token, current.token);
        assert_eq!(
            replacement
                .decide_held(&review.token, decision.clone())
                .unwrap_err(),
            STALE_REVIEW
        );
        assert!(replacement.decide_held(&current.token, decision).is_ok());
    }

    #[test_case(|session| session.set_inbound(InboundPolicy::Refuse).unwrap(), REFUSED_POLICY; "refused")]
    #[test_case(|session| { let mut descriptor = session.descriptor(); descriptor.blocked = true; session.update(descriptor).unwrap(); }, HELD_BLOCKED; "blocked")]
    #[test_case(PeerSession::suppress_wakes, HELD_BLOCKED; "cancelled")]
    fn review_reports_hard_approval_blockers_without_resuming(
        block: fn(&PeerSession),
        reason: &str,
    ) {
        let (_directory, host, session) = fixture(InboundPolicy::Hold);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        block(&session);
        let controls = session.controls();
        let suppressed = session.wakes_suppressed();
        let snapshot = session.inbox_snapshot().unwrap();
        let review = session.review_held(&delivery.message_id).unwrap();
        assert_eq!(review.summary, snapshot.messages[0]);
        assert_eq!(review.summary.reason, reason);
        assert_eq!(review.summary.approval_blocker.as_deref(), Some(reason));
        assert_eq!(
            session
                .decide_held(&review.token, PeerDecision::Approve)
                .unwrap_err(),
            reason
        );
        assert_eq!(session.inbox_snapshot().unwrap(), snapshot);
        assert!(session.claim().is_none());
        assert_eq!(
            session
                .decide_held(&review.token, PeerDecision::Reject)
                .unwrap(),
            PeerDecisionResult::Rejected
        );
        assert_eq!(session.controls(), controls);
        assert_eq!(session.wakes_suppressed(), suppressed);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
    }

    #[test_case(PeerDecision::Approve; "approve_after_resume")]
    #[test_case(PeerDecision::Reject; "reject_after_resume")]
    fn resuming_cancellation_invalidates_blocked_review(decision: PeerDecision) {
        let (_directory, _host, session) = fixture(InboundPolicy::Hold);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        session.suppress_wakes();
        let review = session.review_held(&delivery.message_id).unwrap();
        session.resume_wakes();
        assert_eq!(
            session.decide_held(&review.token, decision).unwrap_err(),
            STALE_REVIEW
        );
        assert_eq!(
            session.inbox_snapshot().unwrap().messages[0].approval_blocker,
            None
        );
    }

    #[test_case(InboundPolicy::Hold; "hold_floor")]
    #[test_case(InboundPolicy::Auto; "auto_floor")]
    fn approval_under_a_restored_hold_queues_exactly_the_reviewed_message(floor: InboundPolicy) {
        let directory = directory();
        let host = host(directory.path());
        let session = host
            .register_with_controls(
                descriptor(directory.path(), InboundPolicy::Auto),
                &messaging(Some(floor.clone())),
                Some(StoredPeerControls {
                    inbound: Some(StoredInboundPolicy::Hold),
                    ..StoredPeerControls::default()
                }),
            )
            .unwrap();
        for _ in 0..2 {
            session
                .0
                .receive(delivery(&session), None, None, Instant::now(), wall_ms())
                .unwrap();
        }
        let controls = session.controls();
        let snapshot = session.inbox_snapshot().unwrap();
        assert_eq!(snapshot.project_floor, floor);
        assert_eq!(snapshot.inbound, InboundPolicy::Hold);
        assert_eq!(snapshot.inbound_override, Some(InboundPolicy::Hold));
        assert_eq!(
            session.set_inbound(InboundPolicy::Accept).unwrap_err(),
            POLICY_FLOOR
        );
        let review = session
            .review_held(&snapshot.messages[0].message_id)
            .unwrap();
        assert_eq!(review.summary.reason, HELD_POLICY);
        assert_eq!(review.summary.approval_blocker, None);
        assert_eq!(
            session
                .decide_held(&review.token, PeerDecision::Approve)
                .unwrap(),
            PeerDecisionResult::Queued
        );
        assert_eq!(session.controls(), controls);
        assert_eq!(session.inbox_snapshot().unwrap().messages.len(), 1);
        let claim = session.claim().unwrap();
        assert_eq!(claim.messages().len(), 1);
        assert_eq!(
            claim.messages()[0].peer_event.as_ref().unwrap().message_id,
            review.summary.message_id
        );
        claim.commit();
        assert!(session.claim().is_none());
    }

    #[test_case(PeerDecision::Approve, true; "controls_before_approve")]
    #[test_case(PeerDecision::Approve, false; "approve_before_controls")]
    #[test_case(PeerDecision::Reject, true; "controls_before_reject")]
    #[test_case(PeerDecision::Reject, false; "reject_before_controls")]
    fn review_decisions_and_control_changes_are_serialized(
        decision: PeerDecision,
        controls_first: bool,
    ) {
        let (_directory, _host, session) = fixture(InboundPolicy::Hold);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let review = session.review_held(&delivery.message_id).unwrap();
        let (proceed_tx, proceed_rx) = flume::bounded(1);
        let (changed_tx, changed_rx) = flume::bounded(1);
        let other = session.clone();
        let change = thread::spawn(move || {
            proceed_rx.recv().unwrap();
            other.set_inbound(InboundPolicy::Refuse).unwrap();
            changed_tx.send(()).unwrap();
        });
        if controls_first {
            proceed_tx.send(()).unwrap();
            changed_rx.recv().unwrap();
            assert_eq!(
                session.decide_held(&review.token, decision).unwrap_err(),
                STALE_REVIEW
            );
            assert_eq!(session.held_count(), 1);
        } else {
            let result = session
                .decide_held(&review.token, decision.clone())
                .unwrap();
            assert_eq!(
                result,
                if decision == PeerDecision::Approve {
                    PeerDecisionResult::Queued
                } else {
                    PeerDecisionResult::Rejected
                }
            );
            proceed_tx.send(()).unwrap();
            changed_rx.recv().unwrap();
            assert_eq!(
                session.held_count(),
                usize::from(decision == PeerDecision::Approve)
            );
        }
        change.join().unwrap();
        assert!(session.claim().is_none());
    }

    #[test]
    fn staging_waits_for_exact_checkpoint_without_reinjection() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        let saved = expand_message(&claim.messages()[0], None);
        let bytes = host.0.bytes.load(Ordering::Acquire);
        session.checkpoint(&saved, &[]);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
        claim.stage();
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
        assert!(session.claim().is_none());
        assert_eq!(session.held_count(), 0);
        session.checkpoint(&[], &[]);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
        session.set_inbound(InboundPolicy::Hold).unwrap();
        assert_eq!(session.held_count(), 0);
        assert!(session.claim().is_none());
        session.checkpoint(&saved, &[]);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
        session.checkpoint(&saved, &[]);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
        assert_eq!(
            session
                .0
                .receive(delivery, None, None, Instant::now(), wall_ms())
                .unwrap()
                .status,
            QUEUED
        );
        assert!(session.claim().is_none());
    }

    #[test_case(|origin| origin.message_id.push('x'); "different_message")]
    #[test_case(|origin| origin.sender_handle = Some(TEXT.into()); "different_sender")]
    #[test_case(|origin| origin.sender_name.push('x'); "different_name")]
    #[test_case(|origin| origin.reply_target.push('x'); "different_incarnation")]
    #[test_case(|origin| origin.reply_to = Some(TEXT.into()); "different_correlation")]
    fn stale_provenance_cannot_acknowledge_staged_items(mutate: fn(&mut PeerMessageOrigin)) {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        let mut stale = claim.messages()[0].clone();
        mutate(stale.peer_event.as_mut().unwrap());
        let bytes = host.0.bytes.load(Ordering::Acquire);
        claim.stage();
        session.checkpoint(&expand_message(&stale, None), &[]);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
        assert!(session.claim().is_none());
        session.close();
        assert_eq!(host.0.bytes.load(Ordering::Acquire), 0);
    }

    #[test]
    fn mismatched_body_or_human_history_cannot_acknowledge_staged_items() {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        let claim = session.claim().unwrap();
        let observation = claim.messages()[0].clone();
        let origin = observation.peer_event.clone().unwrap();
        let changed = Message::peer_observation(String::new(), origin.clone());
        let mut human = Message::user(observation.first_text_content().unwrap().into());
        human.peer_event = Some(origin);
        let bytes = host.0.bytes.load(Ordering::Acquire);
        claim.stage();
        session.checkpoint(&expand_message(&changed, None), &[]);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
        session.checkpoint(&expand_message(&human, None), &[]);
        assert_eq!(host.0.bytes.load(Ordering::Acquire), bytes);
    }

    #[test_case(true; "enqueue_wins_final_boundary")]
    #[test_case(false; "final_boundary_wins_enqueue")]
    fn final_claim_and_enqueue_are_serialized(enqueue_first: bool) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let delivery = delivery(&session);
        let (proceed_tx, proceed_rx) = flume::bounded(1);
        let (arrived_tx, arrived_rx) = flume::bounded(1);
        let sender = session.clone();
        let receiver = thread::spawn(move || {
            proceed_rx.recv().unwrap();
            let receipt = sender
                .0
                .receive(delivery, None, None, Instant::now(), wall_ms())
                .unwrap();
            arrived_tx.send(receipt).unwrap();
        });
        if enqueue_first {
            proceed_tx.send(()).unwrap();
            assert_eq!(arrived_rx.recv().unwrap().status, QUEUED);
            session.claim_or_close().unwrap().commit();
            assert!(session.claim_or_close().is_none());
        } else {
            assert!(session.claim_or_close().is_none());
            proceed_tx.send(()).unwrap();
            assert_eq!(arrived_rx.recv().unwrap().status, REFUSED);
        }
        receiver.join().unwrap();
        assert!(PeerSession::lookup(session.session_id()).is_none());
        assert!(session.claim().is_none());
    }

    fn topic_audience() -> PeerAudience {
        PeerAudience::Topic {
            topic: TOPIC.into(),
        }
    }

    fn patterns(values: &[&str]) -> Vec<String> {
        values.iter().copied().map(str::to_owned).collect()
    }

    fn publisher_fixture(messaging: MessagingConfig) -> (TempDir, PeerHost, PeerSession) {
        let directory = directory();
        let host = host(directory.path());
        let session = host
            .register_with_controls(
                descriptor(directory.path(), InboundPolicy::Auto),
                &messaging,
                None,
            )
            .unwrap();
        (directory, host, session)
    }

    fn subscriber(host: &PeerHost, cwd: &Path, topics: &[&str], broadcasts: bool) -> PeerSession {
        host.register_with_controls(
            descriptor(cwd, InboundPolicy::Auto),
            &MessagingConfig::default(),
            Some(StoredPeerControls {
                topics: patterns(topics),
                broadcasts,
                ..StoredPeerControls::default()
            }),
        )
        .unwrap()
    }

    #[test_case(topic_audience(), 0; "topic_subscribers")]
    #[test_case(PeerAudience::Broadcast, 1; "broadcast_opt_ins")]
    fn publications_reach_only_subscribed_sessions(audience: PeerAudience, reached: usize) {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            publisher
                .set_subscriptions(patterns(&[TOPIC_PATTERN]), true)
                .unwrap();
            let receivers = [
                subscriber(&host, directory.path(), &[TOPIC_PATTERN], false),
                subscriber(&host, directory.path(), &[OTHER_PATTERN], true),
                subscriber(&host, directory.path(), &[], false),
            ];
            let receipt = publisher
                .publish(audience.clone(), TEXT, RequestIdentity::call(REQUEST_ID))
                .await
                .unwrap();
            assert_eq!(receipt.audience, audience);
            assert_eq!(receipt.skipped, 0);
            assert_eq!(receipt.recipients.len(), 1);
            assert_eq!(receipt.recipients[0].status, QUEUED);
            assert!(publisher.claim().is_none());
            for (index, receiver) in receivers.iter().enumerate() {
                let claim = receiver.claim();
                assert_eq!(claim.is_some(), index == reached);
                if let Some(claim) = claim {
                    let origin = claim.messages()[0].peer_event.clone().unwrap();
                    assert_eq!(origin.message_id, receipt.message_id);
                    assert_eq!(origin.audience, audience);
                    claim.commit();
                }
            }
        });
    }

    #[test_case(topic_audience(), &[TOPIC_PATTERN], false; "topic")]
    #[test_case(PeerAudience::Broadcast, &[], true; "broadcast")]
    fn recipients_recheck_their_subscriptions_on_arrival(
        audience: PeerAudience,
        topics: &[&str],
        broadcasts: bool,
    ) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        session
            .set_subscriptions(patterns(&[OTHER_PATTERN]), false)
            .unwrap();
        let mut publication = delivery(&session);
        publication.audience = audience;
        let now = Instant::now();
        let mut arrive = |text: &str| {
            publication.message_id = token().unwrap();
            publication.text = text.into();
            session
                .0
                .receive(publication.clone(), None, None, now, wall_ms())
                .unwrap()
        };
        let refused = arrive(TEXT);
        assert_eq!(refused.status, REFUSED);
        assert_eq!(refused.reason.as_deref(), Some(NOT_SUBSCRIBED));
        session
            .set_subscriptions(patterns(topics), broadcasts)
            .unwrap();
        assert_eq!(arrive(TEXT).status, QUEUED);
        session.set_subscriptions(Vec::new(), false).unwrap();
        assert_eq!(arrive(OTHER_TEXT).reason.as_deref(), Some(NOT_SUBSCRIBED));
    }

    #[test]
    fn publications_beyond_the_fanout_limit_are_counted_as_skipped() {
        smol::block_on(async {
            let directory = directory();
            let messaging = MessagingConfig {
                max_fanout: LOW_FANOUT,
                ..MessagingConfig::default()
            };
            let (_hub, host) = configured_host(directory.path(), &messaging);
            let publisher = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let receivers: Vec<_> = (0..=LOW_FANOUT)
                .map(|_| subscriber(&host, directory.path(), &[TOPIC_PATTERN], false))
                .collect();
            let receipt = publisher
                .publish(topic_audience(), TEXT, RequestIdentity::call(REQUEST_ID))
                .await
                .unwrap();
            assert_eq!(receipt.recipients.len(), LOW_FANOUT);
            assert_eq!(receipt.skipped, receivers.len() - LOW_FANOUT);
            let reached = receivers.iter().filter_map(PeerSession::claim).count();
            assert_eq!(reached, LOW_FANOUT);
        });
    }

    #[test]
    fn publication_rate_bounds_new_publications_but_not_retries() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig {
                publish_per_minute: LOW_RATE,
                ..MessagingConfig::default()
            });
            let _receiver = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            let attempt =
                |index: usize| (format!("{TEXT} {index}"), format!("{REQUEST_ID}-{index}"));
            let mut receipts = Vec::new();
            for index in 0..LOW_RATE {
                let (text, request_id) = attempt(index);
                receipts.push(
                    publisher
                        .publish(topic_audience(), &text, RequestIdentity::call(&request_id))
                        .await
                        .unwrap(),
                );
            }
            let (text, request_id) = attempt(LOW_RATE);
            assert_eq!(
                publisher
                    .publish(topic_audience(), &text, RequestIdentity::call(&request_id))
                    .await
                    .unwrap_err(),
                PUBLISH_RATE_EXCEEDED
            );
            let (text, request_id) = attempt(0);
            assert_eq!(
                publisher
                    .publish(topic_audience(), &text, RequestIdentity::call(&request_id))
                    .await
                    .unwrap(),
                receipts[0]
            );
            let mut state = lock(&publisher.0.state);
            assert_eq!(state.publications.len(), LOW_RATE);
            assert!(!state.has_publish_room(Instant::now()));
            assert!(state.has_publish_room(Instant::now() + RATE_WINDOW));
        });
    }

    #[test]
    fn publication_retries_resend_only_what_the_hub_does_not_know() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            let resolved = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            let unresolved = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            let receipt = publisher
                .publish(topic_audience(), TEXT, RequestIdentity::call(REQUEST_ID))
                .await
                .unwrap();
            assert!(
                receipt
                    .recipients
                    .iter()
                    .all(|recipient| recipient.status == QUEUED)
            );
            {
                let mut state = lock(&publisher.0.state);
                let publication = state.publications.get_mut(REQUEST_ID).unwrap();
                for recipient in &mut publication.receipt.as_mut().unwrap().recipients {
                    recipient.status = UNKNOWN.into();
                }
            }
            resolved.close();
            assert_eq!(
                publisher
                    .publish(
                        topic_audience(),
                        OTHER_TEXT,
                        RequestIdentity::call(REQUEST_ID)
                    )
                    .await
                    .unwrap_err(),
                REUSED_REQUEST
            );
            let retried = publisher
                .publish(topic_audience(), TEXT, RequestIdentity::call(REQUEST_ID))
                .await
                .unwrap();
            let outcomes = |receipt: &PublishReceipt| -> HashMap<String, String> {
                receipt
                    .recipients
                    .iter()
                    .map(|recipient| (recipient.target.clone(), recipient.status.clone()))
                    .collect()
            };
            let closed = word_target(&publisher, &resolved.0.route);
            let mut expected = outcomes(&receipt);
            expected.insert(closed, STATUS_DROPPED.into());
            assert_eq!(outcomes(&retried), expected);
            assert_eq!(unresolved.claim().unwrap().messages().len(), 1);
        });
    }

    #[test]
    fn publication_recipients_reply_directly_to_the_publisher() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            let receiver = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            let receipt = publisher
                .publish(topic_audience(), TEXT, RequestIdentity::call(REQUEST_ID))
                .await
                .unwrap();
            let claim = receiver.claim().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            claim.commit();
            let reply = receiver
                .send_named(
                    &origin.reply_target,
                    REPLY_TEXT,
                    Some(&origin.message_id),
                    false,
                    RequestIdentity::call(REPLY_REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(reply.status, QUEUED);
            let claim = publisher.claim().unwrap();
            let received = claim.messages()[0].peer_event.clone().unwrap();
            assert_eq!(received.audience, PeerAudience::Direct);
            assert_eq!(
                received.reply_to.as_deref(),
                Some(receipt.message_id.as_str())
            );
            assert_eq!(received.reply_target, receipt.recipients[0].target);
            claim.commit();
        });
    }

    #[test_case(&[TOPIC_PATTERN, OTHER_PATTERN], true, None; "patterns_and_broadcasts")]
    #[test_case(&[TOPIC], false, None; "concrete_topic")]
    #[test_case(&[MALFORMED_PATTERN], true, Some(INVALID_PATTERN); "malformed_pattern")]
    fn subscriptions_are_validated_and_survive_reregistration(
        topics: &[&str],
        broadcasts: bool,
        error: Option<&str>,
    ) {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        assert_eq!(
            session
                .set_subscriptions(patterns(topics), broadcasts)
                .err()
                .as_deref(),
            error
        );
        let controls = session.controls();
        if error.is_none() {
            assert_eq!(controls.topics, patterns(topics));
            assert_eq!(controls.broadcasts, broadcasts);
        } else {
            assert_eq!(controls, StoredPeerControls::default());
        }
        let descriptor = session.descriptor();
        session.close();
        let messaging = MessagingConfig::default();
        let restored = host
            .register_with_controls(descriptor.clone(), &messaging, Some(controls.clone()))
            .unwrap();
        assert_eq!(restored.controls(), controls);
        restored.close();
        let corrupted = StoredPeerControls {
            topics: patterns(&[MALFORMED_PATTERN]),
            ..controls
        };
        assert_eq!(
            host.register_with_controls(descriptor, &messaging, Some(corrupted))
                .err()
                .as_deref(),
            Some(INVALID_PATTERN)
        );
    }

    #[test_case(PeerAudience::Direct, DIRECT_PUBLICATION; "direct")]
    #[test_case(PeerAudience::Topic { topic: TOPIC_PATTERN.into() }, INVALID_TOPIC; "wildcard_topic")]
    fn publications_need_a_concrete_topic_or_broadcasts(audience: PeerAudience, error: &str) {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        assert_eq!(
            smol::block_on(session.publish(audience, TEXT, RequestIdentity::call(REQUEST_ID)))
                .unwrap_err(),
            error
        );
        assert!(lock(&session.0.state).publications.is_empty());
    }

    fn planner(host: &PeerHost, cwd: &Path) -> PeerSession {
        host.register(PeerDescriptor {
            mode: AgentMode::Plan(cwd.join(PLAN_MODE)),
            ..descriptor(cwd, InboundPolicy::Auto)
        })
        .unwrap()
    }

    async fn publish_each(publisher: &PeerSession, texts: &[&str]) {
        for (index, text) in texts.iter().enumerate() {
            publisher
                .publish(
                    topic_audience(),
                    text,
                    RequestIdentity::call(&format!("{REQUEST_ID}-{index}")),
                )
                .await
                .unwrap();
        }
    }

    #[test]
    fn catch_up_offers_the_newest_unseen_message_per_topic_without_waking() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            publish_each(&publisher, &[TEXT, OTHER_TEXT]).await;
            publisher
                .set_subscriptions(patterns(&[TOPIC_PATTERN]), false)
                .unwrap();
            publisher.catch_up().await.unwrap();
            assert!(publisher.claim().is_none());
            let late = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            late.catch_up().await.unwrap();
            assert!(!late.has_pending());
            assert!(late.claim_wake().is_none());
            let claim = late.claim().unwrap();
            assert_eq!(claim.messages().len(), 1);
            let framed = claim.messages()[0].first_text_content().unwrap();
            assert!(
                framed.contains(OTHER_TEXT) && !framed.contains(TEXT),
                "{framed}"
            );
            claim.commit();
            late.catch_up().await.unwrap();
            assert!(late.claim().is_none());
        });
    }

    #[test]
    fn a_caught_up_message_sent_live_may_wake_the_session() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            publish_each(&publisher, &[TEXT]).await;
            let late = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            late.catch_up().await.unwrap();
            let delivery = lock(&late.0.state).inbox[0].delivery.clone();
            let receipt = late
                .0
                .receive(delivery, None, None, Instant::now(), wall_ms())
                .unwrap();
            assert_eq!(receipt.status, QUEUED);
            assert!(late.has_pending());
            assert_eq!(late.claim_wake().unwrap().messages().len(), 1);
        });
    }

    #[test_case(PeerDecision::Approve, true; "approval_may_wake")]
    #[test_case(PeerDecision::Reject, false; "rejection_counts_as_seen")]
    fn a_held_caught_up_message_follows_its_review(decision: PeerDecision, wakes: bool) {
        smol::block_on(async {
            let (directory, host, session) = fixture(InboundPolicy::Hold);
            session
                .set_subscriptions(patterns(&[TOPIC_PATTERN]), false)
                .unwrap();
            publish_each(&planner(&host, directory.path()), &[TEXT]).await;
            session.catch_up().await.unwrap();
            let held = session.held();
            assert_eq!(held[0].reason, HELD_POLICY);
            let review = session.review_held(&held[0].message_id).unwrap();
            session.decide_held(&review.token, decision).unwrap();
            assert_eq!(session.has_pending(), wakes);
            session.catch_up().await.unwrap();
            assert_eq!(session.held_count(), 0);
            assert_eq!(session.claim().is_some(), wakes);
        });
    }

    #[test]
    fn messages_the_history_cannot_record_are_never_sent() {
        smol::block_on(async {
            let directory = directory();
            let recorded = host(directory.path());
            let receiver = subscriber(&recorded, directory.path(), &[TOPIC_PATTERN], false);
            let (_hub, unrecorded) = unrecorded_host(directory.path());
            let sender = unrecorded
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let sent = sender
                .send(
                    &receiver.0.route.target(),
                    TEXT,
                    None,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(sent.status, STATUS_UNAVAILABLE);
            let published = sender
                .publish(
                    topic_audience(),
                    OTHER_TEXT,
                    RequestIdentity::call(ORIGINAL_REQUEST_ID),
                )
                .await;
            for error in [sent.reason.unwrap(), published.unwrap_err()] {
                assert!(error.starts_with(NOT_RECORDED), "{error}");
            }
            assert!(receiver.claim().is_none());
        });
    }

    #[test_case(InboundPolicy::Accept, Ok((3, 0)); "accept_reads_every_message")]
    #[test_case(InboundPolicy::Auto, Ok((2, 1)); "auto_withholds_only_scripts")]
    #[test_case(InboundPolicy::Hold, Err(HISTORY_HELD); "hold_reads_nothing")]
    #[test_case(InboundPolicy::Refuse, Err(HISTORY_HELD); "refuse_reads_nothing")]
    fn stored_messages_are_read_under_the_inbound_policy(
        inbound: InboundPolicy,
        expected: Result<(usize, usize), &str>,
    ) {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            publish_each(&publisher, &[TEXT]).await;
            publish_each(&planner(&host, directory.path()), &[OTHER_TEXT]).await;
            let hub = script_hub(directory.path(), &MessagingConfig::default());
            script(&hub, script_publish(SCRIPT_LABEL, TOPIC, TEXT))
                .await
                .unwrap();
            let reader = host
                .register(descriptor(directory.path(), inbound))
                .unwrap();
            let read = reader
                .read_history(Some(TOPIC_PATTERN.into()), None, MAX_HISTORY_PAGE)
                .await
                .map(|page| (page.messages.len(), page.withheld));
            assert_eq!(read, expected.map_err(str::to_owned));
            let topics = reader.topic_directory().await;
            assert_eq!(
                topics
                    .ok()
                    .map(|topics| (topics[0].topic.clone(), topics[0].messages)),
                expected.ok().map(|_| (TOPIC.to_owned(), 3))
            );
        });
    }

    #[test]
    fn history_pages_from_the_newest_message_to_the_oldest() {
        smol::block_on(async {
            let (_directory, _host, publisher) = publisher_fixture(MessagingConfig::default());
            publish_each(&publisher, &[TEXT, OTHER_TEXT]).await;
            let read = async |before| {
                publisher
                    .read_history(Some(TOPIC.into()), before, 1)
                    .await
                    .unwrap()
            };
            let newest = read(None).await;
            assert_eq!(newest.messages[0].text, OTHER_TEXT);
            assert!(newest.before.is_some());
            let oldest = read(newest.before).await;
            assert_eq!(oldest.messages[0].text, TEXT);
            assert_eq!(oldest.before, None);
        });
    }

    /// Publishes `text` on `TOPIC` from `session` as a reply in the thread
    /// of the message it names `parent`.
    async fn reply_in_thread(
        session: &PeerSession,
        parent: &str,
        text: &str,
        request: &str,
    ) -> PublishReceipt {
        session
            .publish_named(
                topic_audience(),
                text,
                Some(parent),
                false,
                RequestIdentity::call(request),
            )
            .await
            .unwrap()
    }

    /// The name `reader` reads the newest message on `TOPIC` by.
    async fn newest_name(reader: &PeerSession) -> String {
        reader
            .read_history(Some(TOPIC.into()), None, MAX_HISTORY_PAGE)
            .await
            .unwrap()
            .messages[0]
            .message
            .clone()
    }

    fn texts(page: &PeerHistoryPage) -> Vec<&str> {
        page.messages
            .iter()
            .map(|message| message.text.as_str())
            .collect()
    }

    #[test]
    fn topic_reads_return_roots_with_reply_counts() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            publish_each(&publisher, &[TEXT]).await;
            let replier = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let root = newest_name(&replier).await;
            reply_in_thread(&replier, &root, REPLY_TEXT, REQUEST_ID).await;
            reply_in_thread(&replier, &root, OTHER_TEXT, REPLY_REQUEST_ID).await;

            let page = publisher
                .read_history(Some(TOPIC.into()), None, MAX_HISTORY_PAGE)
                .await
                .unwrap();

            let roots: Vec<_> = page
                .messages
                .iter()
                .map(|message| (message.text.as_str(), message.replies))
                .collect();
            assert_eq!(roots, [(TEXT, 2)]);
        });
    }

    #[test]
    fn read_results_carry_names_that_reply_in_thread() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            publish_each(&publisher, &[TEXT]).await;
            let reader = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let root = newest_name(&reader).await;

            reply_in_thread(&reader, &root, REPLY_TEXT, REQUEST_ID).await;

            let page = reader
                .read_thread(&root, None, MAX_HISTORY_PAGE)
                .await
                .unwrap();
            assert_eq!(texts(&page), [REPLY_TEXT, TEXT]);
            assert_eq!(
                (page.thread.as_deref(), page.topic.as_deref()),
                (Some(root.as_str()), Some(TOPIC))
            );
            assert!(
                publisher.claim().is_some(),
                "the root's author takes the reply"
            );
        });
    }

    #[test]
    fn observers_see_the_root_and_parent_of_a_thread_reply() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            publish_each(&publisher, &[TEXT]).await;
            let recorder = observe(&publisher, Recorder::default());
            let replier = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let root = newest_name(&replier).await;
            reply_in_thread(&replier, &root, REPLY_TEXT, REQUEST_ID).await;
            let first_reply = replier
                .read_thread(&root, None, MAX_HISTORY_PAGE)
                .await
                .unwrap()
                .messages[0]
                .message
                .clone();

            reply_in_thread(&replier, &first_reply, OTHER_TEXT, REPLY_REQUEST_ID).await;

            let seen = recorder.seen();
            let [first, second] = seen.as_slice() else {
                panic!("expected two replies, saw {seen:?}");
            };
            let first_thread = first.thread.clone().unwrap();
            assert_eq!(first_thread.parent, first_thread.root);
            assert_eq!(
                second.thread,
                Some(ObservedThread {
                    root: first_thread.root,
                    parent: first.key.clone(),
                })
            );
        });
    }

    #[test]
    fn a_thread_reply_from_an_unseen_parent_binds_fresh_names() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            publish_each(&publisher, &[TEXT]).await;
            let replier = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let root = newest_name(&replier).await;
            let first = reply_in_thread(&replier, &root, REPLY_TEXT, REQUEST_ID).await;
            let late = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);

            reply_in_thread(&replier, &first.message_id, OTHER_TEXT, REPLY_REQUEST_ID).await;

            let parent = lock(&late.0.state).inbox[0]
                .origin
                .reply_to
                .clone()
                .unwrap();
            let page = late
                .read_thread(&parent, None, MAX_HISTORY_PAGE)
                .await
                .unwrap();
            assert_eq!(texts(&page), [OTHER_TEXT, REPLY_TEXT, TEXT]);
            let thread = page.thread.unwrap();
            assert!(minted_message_name(&thread) && thread != parent);
            reply_in_thread(&late, &thread, TODO_TEXT, REQUEST_ID).await;
        });
    }

    #[test]
    fn a_thread_read_withholds_untrusted_senders_under_auto() {
        smol::block_on(async {
            let (directory, host, _publisher) = publisher_fixture(MessagingConfig::default());
            let hub = script_hub(directory.path(), &MessagingConfig::default());
            script(&hub, script_publish(SCRIPT_LABEL, TOPIC, TEXT))
                .await
                .unwrap();
            let trusting = host
                .register(descriptor(directory.path(), InboundPolicy::Accept))
                .unwrap();
            let reader = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            let root = newest_name(&trusting).await;
            reply_in_thread(&trusting, &root, REPLY_TEXT, REQUEST_ID).await;
            let reply = lock(&reader.0.state).inbox[0].origin.message_id.clone();

            let page = reader
                .read_thread(&reply, None, MAX_HISTORY_PAGE)
                .await
                .unwrap();

            assert_eq!(
                (texts(&page), page.withheld, page.thread.as_deref()),
                (vec![REPLY_TEXT], 1, None)
            );
        });
    }

    #[test]
    fn the_manager_lists_topics_and_only_this_sessions_conversations() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            let watcher = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            let bystander = subscriber(&host, directory.path(), &[], false);
            publish_each(&publisher, &[TEXT]).await;
            for (target, text, request) in [
                (&publisher, OTHER_TEXT, REQUEST_ID),
                (&bystander, REPLY_TEXT, REPLY_REQUEST_ID),
            ] {
                watcher
                    .send(
                        &target.0.route.target(),
                        text,
                        None,
                        RequestIdentity::call(request),
                    )
                    .await
                    .unwrap();
            }
            let channels = publisher.message_channels().await.unwrap();
            assert_eq!(
                channels
                    .iter()
                    .map(|summary| (&summary.channel, summary.count))
                    .collect::<Vec<_>>(),
                [
                    (&MessageChannel::Direct(watcher.session_id().to_string()), 1),
                    (&MessageChannel::Topic(TOPIC.into()), 1),
                ]
            );
            assert_eq!(channels[0].name, Some(watcher.descriptor().name));
        });
    }

    #[test]
    fn channel_pages_show_who_sent_each_message_and_every_recipient_outcome() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            let watcher = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            publish_each(&publisher, &[TEXT, OTHER_TEXT]).await;
            watcher
                .send(
                    &publisher.0.route.target(),
                    REPLY_TEXT,
                    None,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            let topic = MessageChannel::Topic(TOPIC.into());
            let newest = publisher
                .channel_messages(topic.clone(), None, 1)
                .await
                .unwrap();
            let published = &newest.messages[0];
            assert_eq!((published.text.as_str(), published.own), (OTHER_TEXT, true));
            assert_eq!(published.audience, topic_audience());
            assert_eq!(
                published.recipients,
                [RecipientStatus {
                    name: Some(watcher.descriptor().name),
                    handle: None,
                    own: false,
                    status: QUEUED.into(),
                    reason: None,
                }]
            );
            let oldest = publisher
                .channel_messages(topic, newest.before, 1)
                .await
                .unwrap();
            assert_eq!(oldest.messages[0].text, TEXT);
            assert_eq!(oldest.before, None);
            let conversation = publisher
                .channel_messages(
                    MessageChannel::Direct(watcher.session_id().to_string()),
                    None,
                    MAX_HISTORY_PAGE,
                )
                .await
                .unwrap();
            let reply = &conversation.messages[0];
            assert_eq!((reply.text.as_str(), reply.own), (REPLY_TEXT, false));
            assert_eq!(reply.audience, PeerAudience::Direct);
            assert!(reply.recipients.iter().all(|recipient| recipient.own));
        });
    }

    #[test]
    fn the_history_version_moves_when_this_process_records_a_message() {
        smol::block_on(async {
            let (_directory, _host, publisher) = publisher_fixture(MessagingConfig::default());
            let initial = publisher.history_version().await.unwrap();
            assert_eq!(publisher.history_version().await.unwrap(), initial);
            publish_each(&publisher, &[TEXT]).await;
            assert_ne!(publisher.history_version().await.unwrap(), initial);
        });
    }

    #[test_case(false, "line\\n\\r\\t\\u{1b}\\u{85}\\u{202e}\\u{2066}\\u{200f}終" ; "metadata")]
    #[test_case(true, "line\n\\r\\t\\u{1b}\\u{85}\\u{202e}\\u{2066}\\u{200f}終" ; "body")]
    fn terminal_controls_and_bidi_are_literal_but_body_newlines_survive(
        newlines: bool,
        expected: &str,
    ) {
        assert_eq!(
            literal("line\n\r\t\u{1b}\u{85}\u{202e}\u{2066}\u{200f}終", newlines),
            expected
        );
    }

    /// Sees every message.
    #[derive(Default)]
    pub(super) struct Recorder {
        seen: Mutex<Vec<ObservedMessage>>,
    }

    impl Recorder {
        pub(super) fn seen(&self) -> Vec<ObservedMessage> {
            lock(&self.seen).clone()
        }

        fn keys(&self) -> Vec<(MessageKey, bool)> {
            self.seen()
                .into_iter()
                .map(|message| (message.key, message.held))
                .collect()
        }
    }

    impl MessageObserver for Recorder {
        fn observe(&self, message: &ObservedMessage) {
            lock(&self.seen).push(message.clone());
        }
    }

    pub(super) fn observe(session: &PeerSession, recorder: Recorder) -> Arc<Recorder> {
        let recorder = Arc::new(recorder);
        session.set_observer(Some(recorder.clone()));
        recorder
    }

    /// Two sessions of one host in one workspace.
    fn conversation(inbound: InboundPolicy) -> (TempDir, PeerHost, PeerSession, PeerSession) {
        let directory = directory();
        let host = host(directory.path());
        let sender = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        let receiver = host
            .register(descriptor(directory.path(), inbound))
            .unwrap();
        (directory, host, sender, receiver)
    }

    fn word_target(sender: &PeerSession, route: &Route) -> String {
        lock(&sender.0.state).peer_name(&route.target()).unwrap()
    }

    fn block(session: &PeerSession) {
        let blocked = PeerDescriptor {
            blocked: true,
            ..session.descriptor()
        };
        session.update(blocked).unwrap();
    }

    fn unblock(session: &PeerSession) {
        let unblocked = PeerDescriptor {
            blocked: false,
            ..session.descriptor()
        };
        session.update(unblocked).unwrap();
    }

    fn approve_held(session: &PeerSession) {
        let held = session.held();
        session.approve(&held[0].message_id).unwrap();
    }

    fn hold_everything(session: &PeerSession) {
        session.set_inbound(InboundPolicy::Hold).unwrap();
    }

    fn unchanged(_: &PeerSession) {}

    #[test_case(InboundPolicy::Accept, unchanged, unchanged, &[false]; "queued_on_arrival")]
    #[test_case(InboundPolicy::Hold, unchanged, unchanged, &[true]; "held_on_arrival")]
    #[test_case(InboundPolicy::Hold, unchanged, approve_held, &[true, false]; "approved_after_review")]
    #[test_case(InboundPolicy::Accept, block, unblock, &[true, false]; "held_while_blocked_then_queued")]
    #[test_case(InboundPolicy::Accept, PeerSession::suppress_wakes, PeerSession::resume_wakes, &[true, false]; "held_while_wakes_were_suppressed_then_queued")]
    #[test_case(InboundPolicy::Accept, unchanged, hold_everything, &[false, true]; "held_by_a_later_policy")]
    fn observers_see_each_move_to_held_or_queued_once(
        inbound: InboundPolicy,
        before: fn(&PeerSession),
        after: fn(&PeerSession),
        held: &[bool],
    ) {
        let (_directory, _host, session) = fixture(inbound);
        before(&session);
        let recorder = observe(&session, Recorder::default());
        let delivery = delivery(&session);
        session
            .0
            .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
            .unwrap();
        after(&session);
        session.has_pending();
        session.held();
        let seen = recorder.seen();
        assert_eq!(
            seen.iter().map(|message| message.held).collect::<Vec<_>>(),
            held
        );
        assert!(
            seen.iter()
                .all(|message| message.key == MessageKey::of(&delivery) && !message.catch_up)
        );
    }

    #[test]
    fn caught_up_messages_carry_their_live_key() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            let published = publisher
                .publish(topic_audience(), TEXT, RequestIdentity::call(REQUEST_ID))
                .await
                .unwrap();
            let late = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            let recorder = observe(&late, Recorder::default());
            late.catch_up().await.unwrap();
            let caught_up = recorder.seen().remove(0);
            assert!(caught_up.catch_up && !caught_up.held);
            assert_eq!(
                caught_up.key,
                MessageKey {
                    sender_route: publisher.0.route.target(),
                    message_id: published.message_id,
                }
            );
        });
    }

    #[test]
    fn new_observers_see_what_waits_and_take_nothing() {
        let (_directory, _host, session) = fixture(InboundPolicy::Auto);
        let receive = |delivery: &Delivery| {
            session
                .0
                .receive(delivery.clone(), None, None, Instant::now(), wall_ms())
                .unwrap();
        };
        receive(&delivery(&session));
        session.claim().unwrap().stage();
        receive(&delivery(&session));
        let _claimed = session.claim().unwrap();
        let queued = delivery(&session);
        receive(&queued);
        let held = sent_from(delivery(&session), Origin::Script);
        receive(&held);
        let waiting = [
            (MessageKey::of(&queued), false),
            (MessageKey::of(&held), true),
        ];
        let first = observe(&session, Recorder::default());
        assert_eq!(first.keys(), waiting);
        assert!(session.has_pending());
        let replacement = observe(&session, Recorder::default());
        assert_eq!(replacement.keys(), waiting);
        assert!(session.has_pending());
        assert_eq!(first.keys(), waiting);
    }

    #[test]
    fn marked_messages_name_their_hook_to_the_model_and_the_history() {
        smol::block_on(async {
            let (_directory, _host, sender, receiver) = conversation(InboundPolicy::Auto);
            let origin = SendOrigin::Hook(HOOK.into());
            let target = word_target(&sender, &receiver.0.route);
            sender
                .send_from(
                    &origin,
                    &target,
                    TEXT,
                    None,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            let claim = receiver.claim().unwrap();
            let message = &claim.messages()[0];
            let event = message.peer_event.as_ref().unwrap();
            assert_eq!(event.automation.as_deref(), Some(HOOK));
            let framed = message.first_text_content().unwrap();
            assert!(framed.contains(HOOK), "{framed}");
            let channel = HistoryChannel::Direct {
                session: receiver.session_id().to_string(),
                peer: sender.session_id().to_string(),
            };
            let stored = receiver
                .0
                .host
                .hub_history()
                .query(move |log| log.history(&channel, None, 1))
                .await
                .unwrap();
            assert_eq!(stored[0].message.sender.hook.as_deref(), Some(HOOK));
        });
    }

    #[test]
    fn hooks_answer_the_messages_they_observe() {
        smol::block_on(async {
            let (_directory, _host, sender, receiver) = conversation(InboundPolicy::Auto);
            let recorder = observe(&receiver, Recorder::default());
            let sent = sender
                .send(
                    &receiver.0.route.target(),
                    TEXT,
                    None,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            let observed = recorder.seen().remove(0);
            let ObservedSender::Session { handle } = &observed.sender else {
                panic!("expected a session sender, got {:?}", observed.sender);
            };
            let origin = SendOrigin::Hook(HOOK.into());
            let reply = receiver
                .send_from(
                    &origin,
                    handle,
                    REPLY_TEXT,
                    Some(&observed.key),
                    RequestIdentity::call(REPLY_REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(reply.status, STATUS_QUEUED);
            let claim = sender.claim().unwrap();
            let replied = claim.messages()[0].peer_event.clone().unwrap();
            assert_eq!(replied.reply_to.as_deref(), Some(sent.message_id.as_str()));
            assert_eq!(replied.automation.as_deref(), Some(HOOK));
        });
    }

    #[test_case(InboundPolicy::Auto, true, STATUS_QUEUED, None; "auto_admits_its_workspace")]
    #[test_case(InboundPolicy::Auto, false, STATUS_QUEUED, None; "auto_admits_other_workspaces")]
    #[test_case(InboundPolicy::Hold, true, STATUS_HELD, Some(HELD_POLICY); "hold_holds_every_sender")]
    #[test_case(InboundPolicy::Accept, false, STATUS_QUEUED, None; "accept_admits_every_sender")]
    fn marked_senders_are_judged_as_their_session(
        inbound: InboundPolicy,
        same_cwd: bool,
        status: &str,
        reason: Option<&str>,
    ) {
        let (_directory, _host, session) = fixture(inbound);
        let mut delivery = delivery(&session);
        delivery.sender.hook = Some(HOOK.into());
        if !same_cwd {
            delivery.sender.canonical_cwd = None;
        }
        let receipt = session
            .0
            .receive(delivery, None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(
            (receipt.status.as_str(), receipt.reason.as_deref()),
            (status, reason)
        );
    }

    #[test_case(false, Some(HOOK), true; "marked_session")]
    #[test_case(true, Some(HOOK), false; "marked_script")]
    #[test_case(false, Some(MALFORMED_HOOK), false; "malformed_marker")]
    #[test_case(true, None, true; "script")]
    fn only_sessions_carry_a_well_formed_hook_marker(
        external: bool,
        hook: Option<&str>,
        valid: bool,
    ) {
        let (_directory, _host, session) = fixture(InboundPolicy::Accept);
        let mut delivery = delivery(&session);
        delivery.sender.external = external;
        delivery.sender.hook = hook.map(str::to_owned);
        assert_eq!(delivery.has_valid_metadata(), valid);
    }

    #[test]
    fn scripts_are_observed_by_their_label() {
        smol::block_on(async {
            let directory = directory();
            let hub = script_hub(directory.path(), &MessagingConfig::default());
            let host = hosted(directory.path(), &hub);
            let receiver = named(
                &host,
                descriptor(directory.path(), InboundPolicy::Accept),
                HANDLE,
            );
            receiver.claim_handle().unwrap();
            let recorder = observe(&receiver, Recorder::default());
            script(&hub, script_send(SCRIPT_LABEL, HANDLE, TEXT))
                .await
                .unwrap();
            assert_eq!(
                recorder.seen()[0].sender,
                ObservedSender::Script {
                    label: SCRIPT_LABEL.into()
                }
            );
        });
    }

    #[test_case(block, SendOrigin::Session, Err(SendFailureKind::Refused); "blocked_session")]
    #[test_case(block, SendOrigin::Hook(HOOK.into()), Ok(STATUS_QUEUED); "blocked_hook")]
    #[test_case(PeerSession::suppress_wakes, SendOrigin::Session, Err(SendFailureKind::Refused); "suppressed_session")]
    #[test_case(PeerSession::suppress_wakes, SendOrigin::Hook(HOOK.into()), Ok(STATUS_QUEUED); "suppressed_hook")]
    fn only_hooks_send_while_their_session_is_stopped(
        stop: fn(&PeerSession),
        origin: SendOrigin,
        expected: Result<&str, SendFailureKind>,
    ) {
        smol::block_on(async {
            let (_directory, _host, sender, receiver) = conversation(InboundPolicy::Accept);
            receiver
                .set_subscriptions(patterns(&[TOPIC_PATTERN]), false)
                .unwrap();
            let target = word_target(&sender, &receiver.0.route);
            stop(&sender);
            let sent = sender
                .send_from(
                    &origin,
                    &target,
                    TEXT,
                    None,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .map(|receipt| receipt.status);
            let published = sender
                .publish_from(
                    &origin,
                    topic_audience(),
                    OTHER_TEXT,
                    None,
                    false,
                    RequestIdentity::call(ORIGINAL_REQUEST_ID),
                )
                .await
                .map(|receipt| receipt.recipients[0].status.clone());
            let expected = expected
                .map(str::to_owned)
                .map_err(|kind| (kind, SEND_BLOCKED.to_owned()));
            for outcome in [sent, published] {
                assert_eq!(
                    outcome.map_err(|failure| (failure.kind, failure.reason)),
                    expected
                );
            }
        });
    }

    #[test]
    fn hook_retries_return_the_first_receipt_and_keep_their_origin() {
        smol::block_on(async {
            let (_directory, _host, sender, receiver) = conversation(InboundPolicy::Accept);
            let target = word_target(&sender, &receiver.0.route);
            let origin = SendOrigin::Hook(HOOK.into());
            let first = sender
                .send_from(
                    &origin,
                    &target,
                    TEXT,
                    None,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            let retried = sender
                .send_from(
                    &origin,
                    &target,
                    TEXT,
                    None,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await
                .unwrap();
            assert_eq!(retried, first);
            for origin in [SendOrigin::Session, SendOrigin::Hook(OTHER_HOOK.into())] {
                let reused = sender
                    .send_from(
                        &origin,
                        &target,
                        TEXT,
                        None,
                        RequestIdentity::call(REQUEST_ID),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    (reused.kind, reused.reason.as_str()),
                    (SendFailureKind::Invalid, REUSED_REQUEST)
                );
            }
            assert_eq!(receiver.claim().unwrap().messages().len(), 1);
        });
    }

    fn keyed() -> RequestIdentity {
        RequestIdentity::Key(RETRY_KEY.into())
    }

    /// Makes every send `session` issued one it can no longer vouch for.
    fn outlive_retries(session: &PeerSession, outlive: fn(&mut Issued)) {
        for outgoing in lock(&session.0.state).outgoing.values_mut() {
            outlive(&mut outgoing.issued);
        }
    }

    fn past_the_window(issued: &mut Issued) {
        issued.issued_ms -= 2 * RETRY_WINDOW.as_millis() as u64;
    }

    fn under_another_policy(issued: &mut Issued) {
        issued.epoch += 1;
    }

    #[test_case(past_the_window; "past_the_window")]
    #[test_case(under_another_policy; "under_another_policy")]
    fn a_keyed_retry_past_the_local_window_asks_the_hub(outlive: fn(&mut Issued)) {
        smol::block_on(async {
            let (_directory, _host, sender, receiver) = conversation(InboundPolicy::Accept);
            let target = word_target(&sender, &receiver.0.route);
            let first = sender
                .send_named(&target, TEXT, None, false, keyed())
                .await
                .unwrap();
            outlive_retries(&sender, outlive);

            let retried = sender
                .send_named(&target, TEXT, None, false, keyed())
                .await
                .unwrap();

            assert_eq!(retried, first);
            assert_eq!(receiver.claim().unwrap().messages().len(), 1);
        });
    }

    #[test]
    fn a_keyed_retry_with_other_text_is_a_conflict_before_it_leaves() {
        smol::block_on(async {
            let (_directory, _host, sender, receiver) = conversation(InboundPolicy::Accept);
            let target = word_target(&sender, &receiver.0.route);
            sender
                .send_named(&target, TEXT, None, false, keyed())
                .await
                .unwrap();

            let reused = sender
                .send_named(&target, OTHER_TEXT, None, false, keyed())
                .await
                .unwrap_err();

            assert_eq!(reused, REQUEST_CONFLICT);
            assert_eq!(receiver.claim().unwrap().messages().len(), 1);
        });
    }

    #[test]
    fn a_call_without_a_key_keeps_the_run_and_call_identity() {
        smol::block_on(async {
            let (_directory, _host, sender, receiver) = conversation(InboundPolicy::Accept);
            let target = word_target(&sender, &receiver.0.route);
            let call = || RequestIdentity::call(REQUEST_ID);
            let first = sender
                .send_named(&target, TEXT, None, false, call())
                .await
                .unwrap();
            let retried = sender
                .send_named(&target, TEXT, None, false, call())
                .await
                .unwrap();
            assert_eq!(retried, first);
            assert!(lock(&sender.0.state).outgoing.contains_key(REQUEST_ID));
            outlive_retries(&sender, past_the_window);

            let expired = sender.send_named(&target, TEXT, None, false, call()).await;

            assert_eq!(expired.unwrap_err(), RETRY_EXPIRED);
            assert_eq!(receiver.claim().unwrap().messages().len(), 1);
        });
    }

    #[test]
    fn a_keyed_publication_replayed_after_a_restart_keeps_its_first_receipt() {
        smol::block_on(async {
            let (directory, host, publisher) = publisher_fixture(MessagingConfig::default());
            let receiver = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            let first = publisher
                .publish(topic_audience(), TEXT, keyed())
                .await
                .unwrap();
            let descriptor = publisher.descriptor();
            publisher.close();
            let restarted = host.register(descriptor).unwrap();

            let replayed = restarted
                .publish(topic_audience(), TEXT, keyed())
                .await
                .unwrap();

            assert_eq!(replayed.message_id, first.message_id);
            assert_eq!(replayed.recipients.len(), first.recipients.len());
            assert_eq!(receiver.claim().unwrap().messages().len(), 1);
        });
    }

    #[test]
    fn a_keyed_publication_whose_answer_was_lost_replays_what_its_fanout_skipped() {
        smol::block_on(async {
            let directory = directory();
            let messaging = MessagingConfig {
                max_fanout: LOW_FANOUT,
                ..MessagingConfig::default()
            };
            let (_hub, host) = configured_host(directory.path(), &messaging);
            let publisher = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let receivers: Vec<_> = (0..=LOW_FANOUT)
                .map(|_| subscriber(&host, directory.path(), &[TOPIC_PATTERN], false))
                .collect();
            let first = publisher
                .publish(topic_audience(), TEXT, keyed())
                .await
                .unwrap();
            let descriptor = publisher.descriptor();
            publisher.close();
            let restarted = host.register(descriptor).unwrap();

            let replayed = restarted
                .publish(topic_audience(), TEXT, keyed())
                .await
                .unwrap();

            let statuses = |receipt: &PublishReceipt| {
                receipt
                    .recipients
                    .iter()
                    .map(|recipient| recipient.status.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(first.skipped, receivers.len() - LOW_FANOUT);
            assert_eq!(
                (&replayed.message_id, replayed.skipped, statuses(&replayed)),
                (&first.message_id, first.skipped, statuses(&first))
            );
        });
    }

    #[test]
    fn a_keyed_publication_the_hub_replays_spends_no_publish_rate() {
        smol::block_on(async {
            let messaging = MessagingConfig {
                publish_per_minute: SINGLE_RATE,
                ..MessagingConfig::default()
            };
            let (directory, host, publisher) = publisher_fixture(messaging.clone());
            let _receiver = subscriber(&host, directory.path(), &[TOPIC_PATTERN], false);
            publisher
                .publish(topic_audience(), TEXT, keyed())
                .await
                .unwrap();
            let descriptor = publisher.descriptor();
            publisher.close();
            let restarted = host
                .register_with_controls(descriptor, &messaging, None)
                .unwrap();
            restarted
                .publish(topic_audience(), TEXT, keyed())
                .await
                .unwrap();

            let fresh = restarted
                .publish(
                    topic_audience(),
                    OTHER_TEXT,
                    RequestIdentity::call(REQUEST_ID),
                )
                .await;

            assert!(fresh.is_ok(), "{fresh:?}");
        });
    }

    #[test]
    fn one_key_from_two_hooks_of_a_session_sends_twice() {
        smol::block_on(async {
            let (_directory, _host, sender, receiver) = conversation(InboundPolicy::Accept);
            let target = word_target(&sender, &receiver.0.route);
            let mut message_ids = Vec::new();
            for hook in [HOOK, OTHER_HOOK] {
                let receipt = sender
                    .send_from(
                        &SendOrigin::Hook(hook.into()),
                        &target,
                        &format!("{TEXT} {hook}"),
                        None,
                        keyed(),
                    )
                    .await
                    .unwrap();
                message_ids.push(receipt.message_id);
            }

            assert_ne!(message_ids[0], message_ids[1]);
            assert_eq!(receiver.claim().unwrap().messages().len(), 2);
        });
    }

    /// What stops a hook's message.
    enum Cause {
        RecipientRefuses,
        RecipientRate,
        PublishRate,
        SenderClosed,
        SenderReadOnly,
        RecipientGone,
        Unrecorded,
        UnknownName,
        UnknownWords,
        EmptyText,
        WildcardTopic,
        MalformedMarker,
        MalformedReply,
    }

    /// A host linked to a hub of its own that keeps `history`.
    pub(crate) fn hub_host(
        directory: &Path,
        history: HubHistory,
    ) -> (MailRouter<MemoryMailStore>, PeerHost) {
        let hub = MailRouter::with_history(
            MemoryMailStore::default(),
            SenderNode {
                id: OWN_HUB_NODE.into(),
                label: OWN_HUB_NODE.into(),
            },
            RouterOptions::default(),
            history,
        );
        let host =
            PeerHost::unlinked_in(directory.to_owned(), Arc::new(AtomicUsize::new(0))).unwrap();
        super::hub::attach_local(&hub, &host).unwrap();
        (hub, host)
    }

    /// A host linked to a hub of its own whose history keeps `messaging`'s limits.
    pub(crate) fn configured_host(
        directory: &Path,
        messaging: &MessagingConfig,
    ) -> (MailRouter<MemoryMailStore>, PeerHost) {
        let state = PeerHost::test_state(directory);
        hub_host(directory, HubHistory::open(&state, messaging).unwrap())
    }

    /// A host linked to a hub whose history records nothing.
    fn unrecorded_host(directory: &Path) -> (MailRouter<MemoryMailStore>, PeerHost) {
        hub_host(directory, HubHistory::stopped())
    }

    async fn failure(cause: Cause) -> SendFailure {
        let directory = directory();
        let host = host(directory.path());
        let (_hub, unrecorded) = unrecorded_host(directory.path());
        let limited = MessagingConfig {
            sender_per_minute: SINGLE_RATE,
            publish_per_minute: SINGLE_RATE,
            ..MessagingConfig::default()
        };
        let register = |host: &PeerHost, inbound| {
            host.register_with_controls(descriptor(directory.path(), inbound), &limited, None)
                .unwrap()
        };
        let receiver = register(
            &host,
            match cause {
                Cause::RecipientRefuses => InboundPolicy::Refuse,
                _ => InboundPolicy::Accept,
            },
        );
        let sender = match cause {
            Cause::Unrecorded => register(&unrecorded, InboundPolicy::Auto),
            _ => register(&host, InboundPolicy::Auto),
        };
        let hook = SendOrigin::Hook(HOOK.into());
        let target = word_target(&sender, &receiver.0.route);
        let (origin, target, text, reply_to) = match cause {
            Cause::PublishRate => {
                sender
                    .publish_from(
                        &hook,
                        topic_audience(),
                        OTHER_TEXT,
                        None,
                        false,
                        RequestIdentity::call(ORIGINAL_REQUEST_ID),
                    )
                    .await
                    .unwrap();
                return sender
                    .publish_from(
                        &hook,
                        topic_audience(),
                        TEXT,
                        None,
                        false,
                        RequestIdentity::call(REQUEST_ID),
                    )
                    .await
                    .unwrap_err();
            }
            Cause::WildcardTopic => {
                let wildcard = PeerAudience::Topic {
                    topic: TOPIC_PATTERN.into(),
                };
                return sender
                    .publish_from(
                        &hook,
                        wildcard,
                        TEXT,
                        None,
                        false,
                        RequestIdentity::call(REQUEST_ID),
                    )
                    .await
                    .unwrap_err();
            }
            Cause::RecipientRate => {
                sender
                    .send_from(
                        &hook,
                        &target,
                        OTHER_TEXT,
                        None,
                        RequestIdentity::call(ORIGINAL_REQUEST_ID),
                    )
                    .await
                    .unwrap();
                (hook, target, TEXT, None)
            }
            Cause::SenderClosed => {
                sender.close();
                (hook, target, TEXT, None)
            }
            Cause::SenderReadOnly => {
                let read_only = PeerDescriptor {
                    mode: AgentMode::ReadOnly,
                    ..sender.descriptor()
                };
                sender.update(read_only).unwrap();
                (hook, target, TEXT, None)
            }
            Cause::RecipientGone => {
                let gone = Route {
                    host: token().unwrap(),
                    session: SessionId::generate(),
                    generation: token().unwrap(),
                };
                (hook, word_target(&sender, &gone), TEXT, None)
            }
            Cause::UnknownName => (hook, format!("{HANDLE_PREFIX}{MISSING_HANDLE}"), TEXT, None),
            Cause::UnknownWords => (hook, PEER_NAME.to_owned(), TEXT, None),
            Cause::EmptyText => (hook, target, "", None),
            Cause::MalformedMarker => (SendOrigin::Hook(MALFORMED_HOOK.into()), target, TEXT, None),
            Cause::MalformedReply => {
                let reply_to = MessageKey {
                    sender_route: MALFORMED_ROUTE.into(),
                    message_id: MESSAGE_NAME.into(),
                };
                (hook, target, TEXT, Some(reply_to))
            }
            Cause::RecipientRefuses | Cause::Unrecorded => (hook, target, TEXT, None),
        };
        sender
            .send_from(
                &origin,
                &target,
                text,
                reply_to.as_ref(),
                RequestIdentity::call(REQUEST_ID),
            )
            .await
            .unwrap_err()
    }

    #[test_case(Cause::RecipientRefuses, SendFailureKind::Refused, Some(REFUSED_POLICY); "recipient_refuses")]
    #[test_case(Cause::RecipientRate, SendFailureKind::RateLimited, Some(RATE_EXCEEDED); "recipient_rate")]
    #[test_case(Cause::PublishRate, SendFailureKind::RateLimited, Some(PUBLISH_RATE_EXCEEDED); "publish_rate")]
    #[test_case(Cause::SenderClosed, SendFailureKind::Unavailable, Some(CLOSED); "sender_closed")]
    #[test_case(Cause::SenderReadOnly, SendFailureKind::ReadOnly, Some(SEND_BLOCKED); "sender_read_only")]
    #[test_case(Cause::RecipientGone, SendFailureKind::Refused, Some(STALE_TARGET); "recipient_not_running")]
    #[test_case(Cause::Unrecorded, SendFailureKind::Unavailable, Some(NOT_RECORDED); "unrecorded")]
    #[test_case(Cause::UnknownName, SendFailureKind::UnknownRecipient, Some(UNKNOWN_HANDLE); "unknown_name")]
    #[test_case(Cause::UnknownWords, SendFailureKind::UnknownRecipient, Some(UNKNOWN_TARGET); "unknown_word_target")]
    #[test_case(Cause::EmptyText, SendFailureKind::Invalid, Some(INVALID_TEXT); "empty_text")]
    #[test_case(Cause::WildcardTopic, SendFailureKind::Invalid, Some(INVALID_TOPIC); "wildcard_topic")]
    #[test_case(Cause::MalformedMarker, SendFailureKind::Invalid, Some(INVALID_NAME); "malformed_marker")]
    #[test_case(Cause::MalformedReply, SendFailureKind::Invalid, Some(INVALID_TARGET); "malformed_reply")]
    fn hook_sends_fail_with_the_kind_of_their_cause(
        cause: Cause,
        kind: SendFailureKind,
        reason: Option<&str>,
    ) {
        let failure = smol::block_on(failure(cause));
        assert_eq!(failure.kind, kind, "{failure:?}");
        assert!(
            reason.is_none_or(|reason| failure.reason.contains(reason)),
            "{failure:?}"
        );
    }

    #[test_case(None, InboundPolicy::Auto; "unattested_local_sender_under_auto")]
    #[test_case(Some(LOOPBACK_NODE), InboundPolicy::Auto; "sender_on_this_machine_under_auto")]
    #[test_case(Some(REMOTE_NODE), InboundPolicy::Auto; "sender_on_another_machine_under_auto")]
    #[test_case(Some(REMOTE_NODE), InboundPolicy::Accept; "sender_on_another_machine_under_accept")]
    fn automatic_delivery_admits_every_machine(node: Option<&str>, inbound: InboundPolicy) {
        let (_directory, _host, session) = fixture(inbound);
        let mut incoming = delivery(&session);
        incoming.sender.node = node.map(|id| SenderNode {
            id: id.into(),
            label: id.into(),
        });
        let receipt = session
            .0
            .receive(incoming, None, None, Instant::now(), wall_ms())
            .unwrap();
        assert_eq!(receipt.status, QUEUED);
        assert!(session.held().is_empty());
    }

    #[test_case(None, None; "unattested_local_sender")]
    #[test_case(Some(LOOPBACK_NODE), None; "sender_on_this_machine")]
    #[test_case(Some(REMOTE_NODE), Some(REMOTE_NODE); "sender_on_another_machine")]
    fn only_a_sender_on_another_machine_names_its_machine(
        node: Option<&str>,
        machine: Option<&str>,
    ) {
        let sent = |session: &PeerSession| {
            let mut incoming = delivery(session);
            incoming.sender.node = node.map(|id| SenderNode {
                id: id.into(),
                label: id.into(),
            });
            incoming
        };
        let (_directory, _host, accepting) = fixture(InboundPolicy::Accept);
        let origin = receive_and_commit(&accepting, sent(&accepting));
        assert_eq!(origin.sender_machine.as_deref(), machine);
        let (_directory, _host, holding) = fixture(InboundPolicy::Hold);
        holding
            .0
            .receive(sent(&holding), None, None, Instant::now(), wall_ms())
            .unwrap();
        let held = holding.inbox_snapshot().unwrap().messages;
        assert_eq!(held[0].sender_machine.as_deref(), machine);
    }

    /// How the scripted hub answers one send.
    enum HubAnswer {
        Status(&'static str),
        /// A receipt for some other message.
        Mismatched,
    }

    struct ScriptedHub {
        node: SenderNode,
        answers: Mutex<VecDeque<HubAnswer>>,
        sent: Mutex<Vec<Delivery>>,
    }

    impl MailLink for ScriptedHub {
        fn node(&self) -> &SenderNode {
            &self.node
        }

        fn directory(
            &self,
            _session: SessionId,
            _space: SpaceId,
        ) -> MailFuture<'_, Result<Directory, String>> {
            Box::pin(async { Ok(Directory::default()) })
        }

        fn send(
            &self,
            _target: String,
            delivery: Delivery,
            _key: Option<String>,
        ) -> MailFuture<'_, Answered<SendReceipt>> {
            let (status, message_id) = match lock(&self.answers).pop_front().unwrap() {
                HubAnswer::Status(status) => (status, delivery.message_id.clone()),
                HubAnswer::Mismatched => (STATUS_QUEUED, token().unwrap()),
            };
            lock(&self.sent).push(delivery);
            Box::pin(async move { Answered::fresh(SendReceipt::new(status, &message_id, None)) })
        }

        fn roster(&self, _peers: Vec<PeerInfo>) -> MailFuture<'_, ()> {
            Box::pin(async {})
        }

        fn claim(
            &self,
            _session: SessionId,
            _handle: String,
            _space: SpaceId,
        ) -> MailFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn reads_roster(&self) -> bool {
            true
        }
    }

    /// A session whose host sends through a hub answering `answers` in
    /// turn, and a word target it knows.
    fn scripted(
        answers: impl IntoIterator<Item = HubAnswer>,
    ) -> (TempDir, Arc<ScriptedHub>, PeerSession, String) {
        let (directory, host, session) = fixture(InboundPolicy::Auto);
        let hub = Arc::new(ScriptedHub {
            node: SenderNode {
                id: LOOPBACK_NODE.into(),
                label: LOOPBACK_NODE.into(),
            },
            answers: Mutex::new(answers.into_iter().collect()),
            sent: Mutex::default(),
        });
        host.attach_mail(hub.clone());
        let route = Route {
            host: token().unwrap(),
            session: SessionId::generate(),
            generation: token().unwrap(),
        };
        let target = lock(&session.0.state).peer_name(&route.target()).unwrap();
        (directory, hub, session, target)
    }

    #[test_case(HubAnswer::Status(STATUS_QUEUED), Ok(STATUS_QUEUED); "queued")]
    #[test_case(HubAnswer::Status(STATUS_HELD), Ok(STATUS_HELD); "held")]
    #[test_case(HubAnswer::Mismatched, Ok(STATUS_UNKNOWN); "mismatched")]
    #[test_case(HubAnswer::Status(STATUS_REFUSED), Err(SendFailureKind::Refused); "refused")]
    #[test_case(HubAnswer::Status(STATUS_RATE_LIMITED), Err(SendFailureKind::RateLimited); "rate_limited")]
    #[test_case(HubAnswer::Status(STATUS_UNAVAILABLE), Err(SendFailureKind::Unavailable); "unavailable")]
    fn hook_sends_report_what_the_hub_answered(
        answer: HubAnswer,
        expected: Result<&str, SendFailureKind>,
    ) {
        let (_directory, _hub, session, target) = scripted([answer]);
        let sent = smol::block_on(session.send_from(
            &SendOrigin::Hook(HOOK.into()),
            &target,
            TEXT,
            None,
            RequestIdentity::call(REQUEST_ID),
        ));
        assert_eq!(
            sent.map(|receipt| receipt.status)
                .map_err(|failure| failure.kind),
            expected.map(str::to_owned)
        );
    }

    #[test]
    fn an_unanswered_send_is_unknown_and_its_retry_keeps_its_identity() {
        let answers = [STATUS_UNKNOWN, STATUS_UNKNOWN].map(HubAnswer::Status);
        let (_directory, hub, session, target) = scripted(answers);
        for _ in 0..2 {
            let receipt = smol::block_on(session.send_named(
                &target,
                TEXT,
                None,
                false,
                RequestIdentity::call(REQUEST_ID),
            ))
            .unwrap();
            assert_eq!(receipt.status, UNKNOWN);
        }
        let sent = lock(&hub.sent);
        assert_eq!(sent[0].message_id, sent[1].message_id);
        assert!(minted_message_name(&sent[0].message_id));
    }

    /// A hub that knows no spaces and answers every command it reads with
    /// `answer`.
    struct StatusHub {
        node: SenderNode,
        answer: CommandAnswer,
    }

    impl MailLink for StatusHub {
        fn node(&self) -> &SenderNode {
            &self.node
        }

        fn directory(
            &self,
            _session: SessionId,
            _space: SpaceId,
        ) -> MailFuture<'_, Result<Directory, String>> {
            Box::pin(async { Ok(Directory::default()) })
        }

        fn send(
            &self,
            _target: String,
            delivery: Delivery,
            _key: Option<String>,
        ) -> MailFuture<'_, Answered<SendReceipt>> {
            Box::pin(async move {
                Answered::fresh(SendReceipt::new(STATUS_UNKNOWN, &delivery.message_id, None))
            })
        }

        fn roster(&self, _peers: Vec<PeerInfo>) -> MailFuture<'_, ()> {
            Box::pin(async {})
        }

        fn claim(
            &self,
            _session: SessionId,
            _handle: String,
            _space: SpaceId,
        ) -> MailFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn command(&self, command: MailCommand) -> MailFuture<'_, CommandAnswer> {
            let answer = match command {
                MailCommand::As { .. } => CommandAnswer::refused(CLOSED),
                _ => self.answer.clone(),
            };
            Box::pin(async move { answer })
        }
    }

    fn hub_status(hub: &str) -> HubStatus {
        HubStatus {
            hub: SenderNode {
                id: hub.into(),
                label: hub.into(),
            },
            paused: false,
            agents: Vec::new(),
        }
    }

    #[test_case(
        CommandAnswer::Status { status: Box::new(hub_status(LOOPBACK_NODE)) },
        HubReach::Local { status: hub_status(LOOPBACK_NODE) };
        "this_machines_own"
    )]
    #[test_case(
        CommandAnswer::Status { status: Box::new(hub_status(OWN_HUB_NODE)) },
        HubReach::Paired { status: hub_status(OWN_HUB_NODE) };
        "a_paired_one"
    )]
    #[test_case(
        CommandAnswer::refused(HUB_LOST),
        HubReach::Failed { reason: HUB_LOST.into() };
        "one_that_refused"
    )]
    fn a_session_reads_which_hub_holds_its_mail(answer: CommandAnswer, reach: HubReach) {
        let (_directory, host, session) = fixture(InboundPolicy::Auto);
        let node = SenderNode {
            id: LOOPBACK_NODE.into(),
            label: LOOPBACK_NODE.into(),
        };
        host.attach_mail(Arc::new(StatusHub { node, answer }));

        assert_eq!(smol::block_on(session.hub_reach()), reach);
    }

    #[test]
    fn without_a_hub_messaging_is_unavailable() {
        smol::block_on(async {
            let directory = directory();
            let host =
                PeerHost::unlinked_in(directory.path().to_owned(), Arc::new(AtomicUsize::new(0)))
                    .unwrap();
            let session = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            assert_eq!(session.list().await.unwrap_err(), NO_HUB);
            assert_eq!(session.hub_reach().await, HubReach::Missing);
            let target = Route {
                host: token().unwrap(),
                session: SessionId::generate(),
                generation: token().unwrap(),
            }
            .target();
            let receipt = session
                .send(&target, TEXT, None, RequestIdentity::call(REQUEST_ID))
                .await
                .unwrap();
            assert_eq!(
                (receipt.status.as_str(), receipt.reason.as_deref()),
                (STATUS_UNAVAILABLE, Some(NO_HUB))
            );
        });
    }
}
