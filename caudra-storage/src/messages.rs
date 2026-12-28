//! The local history of peer messages: every message a session sends, what
//! became of it for each recipient, and how far each session has caught up
//! on every topic. One database serves every project, so retention is global.

mod activity;
mod catalog;
mod commissions;
mod groups;
pub(crate) mod requests;

pub use activity::{
    Activity, ActivityFilter, ActivityPage, OWNER_SESSION, Trace, TraceDelivery, TraceWork,
};
pub(crate) use catalog::CONTROL_SCHEMA;
pub use catalog::{MAX_TOPIC_DESCRIPTION_BYTES, TopicEntry};
pub(crate) use commissions::{
    ANSWER_SCHEMA as COMMISSION_ANSWER_SCHEMA, TABLE as COMMISSIONS_TABLE,
};
pub use commissions::{
    Approval, COMMISSION_RETENTION_MS, Claimed, Commission, CommissionError, CommissionLive,
    CommissionNote, CommissionPage, CommissionQuery, CommissionState, Commissions,
    DEADLINE_EXCEEDED, GUIDANCE_EXHAUSTED, GUIDANCE_TOO_FAST, GUIDANCE_UNREAD, INTERRUPT_UNREAD,
    KeptRequest, LONG_GUIDANCE, LONG_REPORT, ListedCommission, MAX_COMMISSION_PAGE,
    MAX_EVIDENCE_REF_BYTES, MAX_EVIDENCE_REFS, MAX_GUIDANCE, MAX_GUIDANCE_BYTES,
    MAX_GUIDANCE_PER_MINUTE, MAX_KEY_BYTES, MAX_OPEN_COMMISSIONS, MAX_OPEN_PER_ASSIGNEE,
    MAX_OWNER_GUIDANCE_PER_MINUTE, MAX_PRUNED_KEYS, MAX_REASON_BYTES, MAX_REPORT_BYTES,
    MAX_REPORTS, MAX_REPORTS_PER_MINUTE, MAX_RESULT_BYTES, MAX_SHOWN_NOTES, MAX_UNREAD_GUIDANCE,
    NewCommission, NewGuidance, NewReport, NoteKind, Placement, REPORTS_EXHAUSTED,
    REPORTS_TOO_FAST, REQUEST_EXPIRED, REQUEST_UNDELIVERED, Replay, ReportKind, Requested,
    request_digest,
};
pub use groups::{
    Assignment, DEFAULT_CONCURRENCY, DEFAULT_MAX_ATTEMPTS, GroupChange, GroupPolicy, LEASE_MS,
    MAX_ATTEMPTS, MAX_BACKLOG, MAX_CONCURRENCY, MAX_GROUPS, MAX_OUTSTANDING, PAUSED_BY_USER,
    QueuedWork, Recorded, WorkAttempt, WorkCounts, WorkDetail, WorkFence, WorkFilter, WorkGroup,
    WorkItem, WorkOutcome, WorkOwner, WorkRefusal, WorkState, Worker,
};
pub(crate) use groups::{COMMISSION_GROUP_SCHEMA, SCHEMA as GROUP_SCHEMA};
pub use requests::{
    Attempt, Freeze, INVALID_REQUEST_KEY, MAX_MAIL_REQUESTS, MAX_PRINCIPAL_REQUESTS,
    MAX_REQUEST_KEY_BYTES, MailRequests, PRINCIPAL_NODE_SEPARATOR, REQUEST_RETENTION_MS,
    RequestEnvelope, RequestError, RequestKey, RequestNamespace, Reserved, SCRIPT_PRINCIPAL,
    SESSION_PRINCIPAL, STALE_ATTEMPT_MS, check_request_key, process_run,
};

use crate::StateDir;
use crate::id::{IdParseError, SpaceId};
use crate::mail_events::{self, EventKind, MAX_EVENT_TEXT_BYTES, NewMailEvent};
use crate::sessions::{SESSIONS_DB_FILE, SessionDatabase, SessionError, to_i64};
use crate::spaces::{GENERAL, PATH_SEPARATOR, SpaceError, split_scoped};
use rusqlite::types::{ToSql, Type, Value};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::PathBuf;

const MS_PER_DAY: u64 = 86_400_000;
const DIRECT: &str = "direct";
const TOPIC: &str = "topic";
const BROADCAST: &str = "broadcast";
const SKIPPED_FIELD: &str = "messages.skipped";
/// The status of a recipient nothing reported on yet.
pub const PENDING: &str = "pending";
/// Replies one thread holds at most, besides its root.
pub const MAX_THREAD_REPLIES: u64 = 100;
/// Every message column of `messages m` joined with [`THREAD_JOINS`], in the
/// order [`stored_message`] reads them. Only a topic thread root counts its
/// replies.
const MESSAGE_COLUMNS: &str = "m.seq, m.sender_route, m.message_id, m.kind, m.topic, \
    m.sender_session, m.sender_name, m.sender_handle, m.sender_cwd, m.sender_mode, \
    m.sender_permission, m.external, m.text, m.reply_to, m.created_ms, m.sender_automation, \
    m.sender_node, m.sender_token, m.sender_node_label, m.sender_hold, m.root_seq, \
    thread_root.sender_route, thread_root.message_id, m.parent_seq, \
    thread_parent.sender_route, thread_parent.message_id, \
    CASE WHEN m.kind = 'topic' AND m.root_seq IS NULL \
        THEN (SELECT COUNT(*) FROM messages t WHERE t.root_seq = m.seq) ELSE 0 END, \
    m.space_id";
/// The root and parent of a reply that [`MESSAGE_COLUMNS`] name.
const THREAD_JOINS: &str = "LEFT JOIN messages thread_root \
    ON thread_root.seq = m.root_seq \
    LEFT JOIN messages thread_parent ON thread_parent.seq = m.parent_seq";
/// How many columns [`MESSAGE_COLUMNS`] names.
const MESSAGE_COLUMN_COUNT: usize = 28;
/// The columns of `deliveries` in the order [`delivery_record`] reads them.
const DELIVERY_COLUMNS: &str = "seq, recipient_session, recipient_name, recipient_handle, status, \
    reason, updated_ms, space_id";
/// Topics arrive as one JSON array rather than a parameter each, so a pattern
/// may match more topics than SQLite allows parameters. A topic page lists
/// thread roots only.
const TOPICS_FILTER: &str = "m.kind = 'topic' AND m.root_seq IS NULL \
    AND m.topic IN (SELECT value FROM json_each(?3))";
const THREAD_FILTER: &str = "(m.seq = ?3 OR m.root_seq = ?3)";
/// Which thread a message belongs to: its root's sequence number.
const THREAD_OF: &str = "COALESCE(root_seq, seq)";
const BROADCAST_FILTER: &str = "m.kind = 'broadcast'";
const DIRECT_FILTER: &str = "m.kind = 'direct' AND EXISTS (
    SELECT 1 FROM deliveries d WHERE d.seq = m.seq AND (
        (m.sender_session = ?3 AND d.recipient_session = ?4)
        OR (m.sender_session = ?4 AND d.recipient_session = ?3)))";
const NAMED_FILTER: &str = "m.kind = 'direct' AND (
    (m.sender_handle = ?3 AND (?4 IS NULL OR coalesce(m.space_id, ?5) = ?4))
    OR EXISTS (SELECT 1 FROM deliveries d WHERE d.seq = m.seq AND d.recipient_handle = ?3
        AND (?4 IS NULL OR coalesce(d.space_id, ?5) = ?4)))";
const ALL_FILTER: &str = "1";
/// Schema 58: the provenance the hub attests on a recorded message, kept so
/// a message read back from history still carries it.
pub(crate) const PROVENANCE_COLUMNS: &str = "
ALTER TABLE messages ADD COLUMN sender_node TEXT;
ALTER TABLE messages ADD COLUMN sender_token TEXT;
ALTER TABLE messages ADD COLUMN sender_node_label TEXT;
ALTER TABLE messages ADD COLUMN sender_hold INTEGER NOT NULL DEFAULT 0;
";
/// Schema 64: a thread reply names its root and immediate parent by sequence
/// number. Retention prunes a thread whole, so neither cascades. A
/// publication keeps how many matching recipients its fan-out left out, and
/// who the hub attested sent it.
pub(crate) const THREAD_COLUMNS: &str = "
ALTER TABLE messages ADD COLUMN root_seq INTEGER;
ALTER TABLE messages ADD COLUMN parent_seq INTEGER;
ALTER TABLE messages ADD COLUMN skipped INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN sender_principal TEXT;
CREATE INDEX messages_thread ON messages(root_seq, seq) WHERE root_seq IS NOT NULL;
";
pub(crate) const SCHEMA: &str = "
CREATE TABLE messages (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    sender_route TEXT NOT NULL,
    message_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('direct', 'topic', 'broadcast')),
    topic TEXT,
    sender_session TEXT NOT NULL,
    sender_name TEXT NOT NULL,
    sender_handle TEXT,
    sender_cwd TEXT,
    sender_mode TEXT NOT NULL,
    sender_permission TEXT NOT NULL,
    external INTEGER NOT NULL,
    text TEXT NOT NULL,
    reply_to TEXT,
    created_ms INTEGER NOT NULL,
    UNIQUE (sender_route, message_id),
    CHECK ((kind = 'topic') = (topic IS NOT NULL))
);
CREATE INDEX messages_topic ON messages(topic, seq) WHERE topic IS NOT NULL;
CREATE INDEX messages_kind ON messages(kind, seq);
CREATE INDEX messages_created ON messages(created_ms);
CREATE TABLE deliveries (
    seq INTEGER NOT NULL REFERENCES messages(seq) ON DELETE CASCADE,
    recipient_session TEXT NOT NULL,
    recipient_name TEXT,
    recipient_handle TEXT,
    status TEXT NOT NULL,
    reason TEXT,
    updated_ms INTEGER NOT NULL,
    PRIMARY KEY (seq, recipient_session)
);
CREATE TABLE cursors (
    session TEXT NOT NULL,
    topic TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY (session, topic)
);
CREATE TABLE message_history_revision (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;
INSERT INTO message_history_revision (id, revision) VALUES (1, 0);
CREATE TRIGGER messages_insert_revision AFTER INSERT ON messages BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER messages_update_revision AFTER UPDATE ON messages BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER messages_delete_revision AFTER DELETE ON messages BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER deliveries_insert_revision AFTER INSERT ON deliveries BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER deliveries_update_revision AFTER UPDATE ON deliveries BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER deliveries_delete_revision AFTER DELETE ON deliveries BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER cursors_insert_revision AFTER INSERT ON cursors BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER cursors_update_revision AFTER UPDATE ON cursors BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
CREATE TRIGGER cursors_delete_revision AFTER DELETE ON cursors BEGIN
    UPDATE message_history_revision SET revision = revision + 1 WHERE id = 1;
END;
";

#[derive(Debug, thiserror::Error)]
pub enum MessageLogError {
    #[error("message history storage operation failed: {0}")]
    Session(#[from] SessionError),
    #[error("message history database operation failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("invalid message history field: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Refused(#[from] WorkRefusal),
    #[error("could not draw a random lease token: {0}")]
    Random(getrandom::Error),
    #[error(transparent)]
    Request(#[from] RequestError),
    #[error(transparent)]
    Space(#[from] SpaceError),
    #[error("the thread a reply names is not a topic thread in the history")]
    UnknownThread,
    #[error("the thread holds {MAX_THREAD_REPLIES} replies already")]
    ThreadFull,
    #[error("this topic is archived; restore it before posting or replying")]
    TopicArchived,
    #[error("the topic or its matching groups changed; refresh and try again")]
    TopicConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageAudience {
    Direct,
    Topic(String),
    Broadcast,
}

impl MessageAudience {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Direct => DIRECT,
            Self::Topic(_) => TOPIC,
            Self::Broadcast => BROADCAST,
        }
    }

    pub fn topic(&self) -> Option<&str> {
        match self {
            Self::Topic(topic) => Some(topic),
            Self::Direct | Self::Broadcast => None,
        }
    }
}

/// The sender as its recipients judged it when the message arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSender {
    /// Unique to one live registration, so it keys a message with its id.
    pub route: String,
    /// The sending session. A script sends under the session its label
    /// names, so each label keeps one conversation.
    pub session: String,
    pub name: String,
    pub handle: Option<String>,
    pub cwd: Option<String>,
    pub mode: String,
    pub permission: String,
    /// Sent by a script outside every session, which nothing can reply to.
    pub external: bool,
    /// The hook that sent the message on its session's behalf. Peers and hubs of every version
    /// read it under the name hooks had before.
    #[serde(rename = "automation")]
    pub hook: Option<String>,
    /// The machine the hub attests the sender is on, by node id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The ingress token a machine outside every session posted it with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The label of the machine `node` names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_label: Option<String>,
    /// The hub holds the message for review even under the inbound policy
    /// `accept`, as its ingress token asks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold: bool,
    /// The space the message was sent from, `None` for General. Only the hub
    /// knows it.
    #[serde(skip)]
    pub space: Option<SpaceId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewMessage {
    pub message_id: String,
    pub audience: MessageAudience,
    pub sender: MessageSender,
    pub text: String,
    pub reply_to: Option<String>,
    pub created_ms: u64,
    /// Set on a reply in a topic thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<MessageThread>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredMessage {
    pub seq: i64,
    pub message: NewMessage,
    /// The replies in the thread this message is the root of.
    #[serde(default)]
    pub replies: u64,
}

/// One recorded message, as a thread names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRef {
    pub seq: i64,
    pub sender_route: String,
    pub message_id: String,
}

/// Where a reply sits in a topic thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageThread {
    pub root: MessageRef,
    /// The message the reply answers: the root or another reply.
    pub parent: MessageRef,
}

/// A recorded message and the thread it would open or extend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadPosition {
    pub seq: i64,
    pub audience: MessageAudience,
    /// The message itself when it is no reply.
    pub root: StoredMessage,
    /// Whom the hub attested sent the root, when a session sent it.
    pub root_principal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRecipient {
    pub session: String,
    pub name: Option<String>,
    pub handle: Option<String>,
    /// The space the message reached it in, `None` for General.
    pub space: Option<SpaceId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicSummary {
    pub topic: String,
    pub count: u64,
    pub last_seq: i64,
    pub last_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retention {
    pub days: u64,
    pub max_messages: u64,
}

/// Which messages a history read returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryChannel {
    /// Messages on any of these exact topics.
    Topics(Vec<String>),
    Broadcast,
    BroadcastIn(SpaceId),
    /// Direct messages between `session` and `peer`, in either direction.
    Direct {
        session: String,
        peer: String,
    },
    /// Direct messages to or from whichever session held this messaging
    /// name at the time, in any space unless its key names one.
    Named(String),
    /// The root with this sequence number and its replies.
    Thread(i64),
    /// Every message.
    All,
}

/// One channel of the history as a session browses it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageChannel {
    Topic(String),
    Broadcast,
    /// The session's direct conversation with the other party's session.
    Direct(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSummary {
    pub channel: MessageChannel,
    /// The other party's newest known title, in a direct conversation.
    pub name: Option<String>,
    /// The other party's newest known messaging name.
    pub handle: Option<String>,
    pub count: u64,
    pub last_seq: i64,
    pub last_ms: u64,
}

/// What became of a message for one recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub seq: i64,
    pub recipient_session: String,
    pub recipient_name: Option<String>,
    pub recipient_handle: Option<String>,
    pub status: String,
    pub reason: Option<String>,
    pub updated_ms: u64,
    /// The space the message reached the recipient in, `None` for General.
    /// Only the hub knows it.
    #[serde(skip)]
    pub space: Option<SpaceId>,
}

/// Changes whenever the history does, whichever connection wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HistoryVersion {
    revision: i64,
}

pub struct MessageLog {
    database: SessionDatabase,
}

impl MessageLog {
    pub fn file_path(state_dir: &StateDir) -> PathBuf {
        state_dir.path().join(SESSIONS_DB_FILE)
    }

    /// Creates the history on first use and prunes it to `retention`.
    pub fn open(
        state_dir: &StateDir,
        retention: &Retention,
        now_ms: u64,
    ) -> Result<Self, MessageLogError> {
        let log = Self::open_existing(state_dir)?;
        log.prune(retention, now_ms)?;
        Ok(log)
    }

    /// Opens the shared database as usual, without running retention on reads.
    pub fn open_existing(state_dir: &StateDir) -> Result<Self, MessageLogError> {
        Ok(Self {
            database: SessionDatabase::open_state(state_dir)?,
        })
    }

    /// Records `message` with a pending row for each recipient. Recording a
    /// message again returns its first sequence number and adds only the
    /// recipients it lacks, unless the topic has since been archived.
    pub fn record(
        &mut self,
        message: &NewMessage,
        recipients: &[MessageRecipient],
    ) -> Result<i64, MessageLogError> {
        Ok(self
            .record_publication(message, recipients, usize::MAX)?
            .seq)
    }

    /// [`Self::record`], which also queues one work item for every consumer
    /// group a topic message matches, or records nothing when a group is
    /// full or more than `max_work` groups match. Recording the message
    /// again reports the work it first queued.
    pub fn record_publication(
        &mut self,
        message: &NewMessage,
        recipients: &[MessageRecipient],
        max_work: usize,
    ) -> Result<Recorded, MessageLogError> {
        self.record_fan_out(message, None, recipients, max_work, 0, None)
    }

    /// [`Self::record_publication`] of a fan-out that left `skipped`
    /// matching recipients out, from the sender the hub attested as
    /// `principal`, freezing what the first attempt of a keyed request
    /// resolved in the same transaction, so a key never holds an envelope
    /// its history lacks.
    pub fn record_fan_out(
        &mut self,
        message: &NewMessage,
        principal: Option<&str>,
        recipients: &[MessageRecipient],
        max_work: usize,
        skipped: usize,
        freeze: Option<Freeze<'_>>,
    ) -> Result<Recorded, MessageLogError> {
        self.record_routed_fan_out(
            message,
            principal,
            recipients.iter().map(|recipient| (recipient, None)),
            max_work,
            skipped,
            freeze,
            None,
        )
    }

    /// Like [`Self::record_fan_out`], but a new message must queue work for
    /// exactly the groups the owner confirmed. A retry keeps its first audience.
    #[allow(clippy::too_many_arguments)]
    pub fn record_confirmed_fan_out(
        &mut self,
        message: &NewMessage,
        principal: Option<&str>,
        recipients: &[MessageRecipient],
        max_work: usize,
        skipped: usize,
        freeze: Option<Freeze<'_>>,
        expected_groups: &[String],
    ) -> Result<Recorded, MessageLogError> {
        self.record_routed_fan_out(
            message,
            principal,
            recipients.iter().map(|recipient| (recipient, None)),
            max_work,
            skipped,
            freeze,
            Some(expected_groups),
        )
    }

    /// Pairs every destination with the node attested at routing time, if known.
    /// A replay or a later status report never changes this historical node.
    #[allow(clippy::too_many_arguments)]
    pub fn record_routed_fan_out<'a>(
        &mut self,
        message: &NewMessage,
        principal: Option<&str>,
        recipients: impl IntoIterator<Item = (&'a MessageRecipient, Option<&'a str>)>,
        max_work: usize,
        skipped: usize,
        freeze: Option<Freeze<'_>>,
        expected_groups: Option<&[String]>,
    ) -> Result<Recorded, MessageLogError> {
        let created = sql_ms(message.created_ms)?;
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(freeze) = freeze
            && !requests::freeze(&transaction, freeze.key, freeze.run, freeze.envelope)?
        {
            return Err(RequestError::Taken.into());
        }
        let (seq, inserted, skipped) = insert_message(&transaction, message, principal, skipped)?;
        let topic = message.audience.topic();
        let space = message.sender.space.unwrap_or(GENERAL);
        if inserted {
            if let Some(thread) = &message.thread {
                check_thread(&transaction, thread, topic)?;
            }
            if (topic.is_none() || message.thread.is_some())
                && expected_groups.is_some_and(|g| !g.is_empty())
            {
                return Err(MessageLogError::TopicConflict);
            }
            insert_deliveries(&transaction, seq, recipients, created)?;
        } else if !same_channel(&transaction, seq, &message.audience, space)? {
            return Err(MessageLogError::TopicConflict);
        } else if expected_groups.is_none()
            && !transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM messages m JOIN message_topics t ON t.name = m.topic
                            WHERE m.seq = ?1 AND t.archived = 1)",
                [seq],
                |row| row.get::<_, bool>(0),
            )?
        {
            insert_deliveries(&transaction, seq, recipients, created)?;
        }
        let work = match topic {
            Some(topic) if inserted => {
                append_topic_event(&transaction, seq, topic, message)?;
                if message.thread.is_some() {
                    Vec::new()
                } else {
                    groups::enqueue(&transaction, seq, topic, created, max_work, expected_groups)?
                }
            }
            Some(_) => groups::queued(&transaction, seq)?,
            None => Vec::new(),
        };
        transaction.commit()?;
        Ok(Recorded { seq, work, skipped })
    }

    /// Where the message `sender_route` sent as `message_id` sits: its own
    /// audience and the root of its thread, once recorded.
    pub fn thread_of(
        &self,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<ThreadPosition>, MessageLogError> {
        let connection = self.database.connection();
        let Some((seq, kind, topic, root_seq)) = connection
            .query_row(
                &format!(
                    "SELECT seq, kind, topic, {THREAD_OF} FROM messages
                     WHERE sender_route = ?1 AND message_id = ?2"
                ),
                [sender_route, message_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        let audience = audience(kind, topic, 1)?;
        let (root, root_principal) = connection.query_row(
            &format!(
                "SELECT {MESSAGE_COLUMNS}, m.sender_principal
                 FROM messages m {THREAD_JOINS} WHERE m.seq = ?1"
            ),
            [root_seq],
            |row| Ok((stored_message(row)?, row.get(MESSAGE_COLUMN_COUNT)?)),
        )?;
        Ok(Some(ThreadPosition {
            seq,
            audience,
            root,
            root_principal,
        }))
    }

    /// The message `sender_route` sent as `message_id`, once recorded.
    pub fn message(
        &self,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<StoredMessage>, MessageLogError> {
        Ok(self
            .database
            .connection()
            .query_row(
                &format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages m {THREAD_JOINS}
                     WHERE m.sender_route = ?1 AND m.message_id = ?2"
                ),
                [sender_route, message_id],
                stored_message,
            )
            .optional()?)
    }

    /// The sequence number of the message `sender_route` sent as
    /// `message_id`, once recorded.
    pub fn recorded(
        &self,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<i64>, MessageLogError> {
        Ok(self
            .database
            .connection()
            .query_row(
                "SELECT seq FROM messages WHERE sender_route = ?1 AND message_id = ?2",
                [sender_route, message_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn same_channel(
        &self,
        seq: i64,
        audience: &MessageAudience,
        space: SpaceId,
    ) -> Result<bool, MessageLogError> {
        same_channel(self.database.connection(), seq, audience, space)
    }

    /// How many matching recipients the fan-out of the message at `seq`
    /// left out.
    pub fn skipped(&self, seq: i64) -> Result<usize, MessageLogError> {
        let skipped: i64 = self.database.connection().query_row(
            "SELECT skipped FROM messages WHERE seq = ?1",
            [seq],
            |row| row.get(0),
        )?;
        usize::try_from(skipped).map_err(|_| MessageLogError::Invalid(SKIPPED_FIELD))
    }

    /// The work recording the message at `seq` queued for consumer groups.
    pub fn queued_work(&self, seq: i64) -> Result<Vec<QueuedWork>, MessageLogError> {
        groups::queued(self.database.connection(), seq)
    }

    /// Applies the sender's receipt for one recipient, unless that recipient
    /// has already reported what became of the message.
    pub fn record_receipt(
        &self,
        sender_route: &str,
        message_id: &str,
        recipient_session: &str,
        status: &str,
        reason: Option<&str>,
        now_ms: u64,
    ) -> Result<(), MessageLogError> {
        self.database.connection().execute(
            "UPDATE deliveries SET status = ?4, reason = ?5, updated_ms = ?6
             WHERE seq = (SELECT seq FROM messages WHERE sender_route = ?1 AND message_id = ?2)
               AND recipient_session = ?3 AND status IN ('pending', 'unknown')",
            params![
                sender_route,
                message_id,
                recipient_session,
                status,
                reason,
                sql_ms(now_ms)?
            ],
        )?;
        Ok(())
    }

    /// Records a recipient's own report of what became of a message. A
    /// message missing from the history records nothing.
    pub fn transition(
        &self,
        sender_route: &str,
        message_id: &str,
        recipient: &MessageRecipient,
        status: &str,
        reason: Option<&str>,
        now_ms: u64,
    ) -> Result<(), MessageLogError> {
        self.transition_on_node(
            sender_route,
            message_id,
            recipient,
            None,
            status,
            reason,
            now_ms,
        )
    }

    /// Catch-up may create a new delivery. Never infer the node or the space
    /// of an existing delivery from what reports its status today.
    #[allow(clippy::too_many_arguments)]
    pub fn transition_on_node(
        &self,
        sender_route: &str,
        message_id: &str,
        recipient: &MessageRecipient,
        node: Option<&str>,
        status: &str,
        reason: Option<&str>,
        now_ms: u64,
    ) -> Result<(), MessageLogError> {
        self.database.connection().execute(
            "INSERT INTO deliveries (seq, recipient_session, recipient_name, recipient_handle,
                status, reason, updated_ms, recipient_node, space_id)
             SELECT seq, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10 FROM messages
             WHERE sender_route = ?1 AND message_id = ?2
             ON CONFLICT (seq, recipient_session) DO UPDATE SET
                 recipient_name = COALESCE(excluded.recipient_name, recipient_name),
                 recipient_handle = COALESCE(excluded.recipient_handle, recipient_handle),
                 status = excluded.status,
                 reason = excluded.reason,
                 updated_ms = excluded.updated_ms",
            params![
                sender_route,
                message_id,
                recipient.session,
                recipient.name,
                recipient.handle,
                status,
                reason,
                sql_ms(now_ms)?,
                node,
                space_column(recipient.space),
            ],
        )?;
        Ok(())
    }

    /// Moves `session`'s cursor on the message's topic forward to it. Only
    /// thread roots move it, since catch-up offers roots only.
    pub fn mark_seen(
        &self,
        session: &str,
        sender_route: &str,
        message_id: &str,
    ) -> Result<(), MessageLogError> {
        self.database.connection().execute(
            "INSERT INTO cursors (session, topic, seq)
             SELECT ?1, topic, seq FROM messages
             WHERE sender_route = ?2 AND message_id = ?3 AND kind = 'topic'
               AND root_seq IS NULL
             ON CONFLICT (session, topic) DO UPDATE SET seq = MAX(seq, excluded.seq)",
            params![session, sender_route, message_id],
        )?;
        Ok(())
    }

    /// The newest thread root on each topic `matches` accepts that `session`
    /// did not send and has not seen, newest first.
    pub fn unseen(
        &self,
        session: &str,
        matches: impl Fn(&str) -> bool,
        limit: usize,
    ) -> Result<Vec<StoredMessage>, MessageLogError> {
        let mut statement = self.database.connection().prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM (
                 SELECT topic, MAX(seq) AS seq FROM messages
                 WHERE kind = 'topic' AND root_seq IS NULL AND sender_session != ?1
                 GROUP BY topic
             ) AS newest
             JOIN messages m ON m.seq = newest.seq {THREAD_JOINS}
             LEFT JOIN cursors c ON c.session = ?1 AND c.topic = newest.topic
             WHERE newest.seq > COALESCE(c.seq, 0)
             ORDER BY newest.seq DESC"
        ))?;
        let mut unseen = Vec::new();
        for message in statement.query_map([session], stored_message)? {
            let message = message?;
            if unseen.len() == limit {
                break;
            }
            if message.message.audience.topic().is_some_and(&matches) {
                unseen.push(message);
            }
        }
        Ok(unseen)
    }

    /// Every topic with a message, most recently active first.
    pub fn directory(&self) -> Result<Vec<TopicSummary>, MessageLogError> {
        let mut statement = self.database.connection().prepare(
            "SELECT topic, COUNT(*), MAX(seq), MAX(created_ms) FROM messages
             WHERE kind = 'topic' GROUP BY topic ORDER BY MAX(seq) DESC",
        )?;
        let topics = statement.query_map([], |row| {
            Ok(TopicSummary {
                topic: row.get(0)?,
                count: row_u64(row, 1)?,
                last_seq: row.get(2)?,
                last_ms: row_u64(row, 3)?,
            })
        })?;
        Ok(topics.collect::<Result<_, _>>()?)
    }

    /// Up to `limit` messages on `channel` before sequence `before`, newest first.
    pub fn history(
        &self,
        channel: &HistoryChannel,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<StoredMessage>, MessageLogError> {
        let before = before.unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).map_err(|_| MessageLogError::Invalid("limit"))?;
        let (filter, values) = match channel {
            HistoryChannel::Topics(topics) if topics.is_empty() => return Ok(Vec::new()),
            HistoryChannel::Topics(topics) => (
                TOPICS_FILTER,
                vec![Value::Text(json_list(topics, "topics")?)],
            ),
            HistoryChannel::Broadcast => (BROADCAST_FILTER, Vec::new()),
            HistoryChannel::BroadcastIn(space) => (
                "m.kind = 'broadcast' AND coalesce(m.space_id, ?3) = ?4",
                vec![
                    Value::Text(GENERAL.to_string()),
                    Value::Text(space.to_string()),
                ],
            ),
            HistoryChannel::Direct { session, peer } => (
                DIRECT_FILTER,
                vec![Value::Text(session.clone()), Value::Text(peer.clone())],
            ),
            HistoryChannel::Named(name) => {
                let (space, handle) = split_scoped(name);
                let space = name.contains(PATH_SEPARATOR).then(|| space.to_string());
                (
                    NAMED_FILTER,
                    vec![
                        handle.to_owned().into(),
                        space.into(),
                        GENERAL.to_string().into(),
                    ],
                )
            }
            HistoryChannel::Thread(root) => (THREAD_FILTER, vec![Value::Integer(*root)]),
            HistoryChannel::All => (ALL_FILTER, Vec::new()),
        };
        let mut statement = self.database.connection().prepare(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m {THREAD_JOINS}
             WHERE m.seq < ?1 AND {filter} ORDER BY m.seq DESC LIMIT ?2"
        ))?;
        let mut bound: Vec<&dyn ToSql> = vec![&before, &limit];
        bound.extend(values.iter().map(|value| value as &dyn ToSql));
        let messages = statement.query_map(bound.as_slice(), stored_message)?;
        Ok(messages.collect::<Result<_, _>>()?)
    }

    /// Every stored topic, the broadcasts sent in `viewer`, and `session`'s
    /// direct conversations, most recently active first. No party in another
    /// space is named.
    pub fn channels(
        &self,
        session: &str,
        viewer: SpaceId,
    ) -> Result<Vec<ChannelSummary>, MessageLogError> {
        let mut channels: Vec<ChannelSummary> = self
            .directory()?
            .into_iter()
            .map(|topic| ChannelSummary {
                channel: MessageChannel::Topic(topic.topic),
                name: None,
                handle: None,
                count: topic.count,
                last_seq: topic.last_seq,
                last_ms: topic.last_ms,
            })
            .collect();
        channels.extend(self.database.connection().query_row(
            "SELECT COUNT(*), MAX(seq), MAX(created_ms) FROM messages WHERE kind = 'broadcast' AND coalesce(space_id, ?2) = ?1",
            [viewer.to_string(), GENERAL.to_string()],
            |row| {
                let Some(last_seq) = row.get(1)? else {
                    return Ok(None);
                };
                Ok(Some(ChannelSummary {
                    channel: MessageChannel::Broadcast,
                    name: None,
                    handle: None,
                    count: row_u64(row, 0)?,
                    last_seq,
                    last_ms: row_u64(row, 2)?,
                }))
            },
        )?);
        channels.extend(self.conversations(session, viewer)?);
        channels.sort_by_key(|channel| Reverse(channel.last_seq));
        Ok(channels)
    }

    fn conversations(
        &self,
        session: &str,
        viewer: SpaceId,
    ) -> Result<Vec<ChannelSummary>, MessageLogError> {
        let mut statement = self.database.connection().prepare(
            "SELECT CASE WHEN m.sender_session = ?1 THEN d.recipient_session
                         ELSE m.sender_session END,
                    m.sender_session = ?1, m.seq, m.created_ms, m.sender_name,
                    m.sender_handle, d.recipient_name, d.recipient_handle,
                    CASE WHEN m.sender_session = ?1 THEN d.space_id ELSE m.space_id END
             FROM messages m JOIN deliveries d ON d.seq = m.seq
             WHERE m.kind = 'direct' AND (m.sender_session = ?1 OR d.recipient_session = ?1)
             ORDER BY m.seq DESC",
        )?;
        let mut rows = statement.query([session])?;
        let mut conversations: Vec<ChannelSummary> = Vec::new();
        let mut positions: HashMap<String, usize> = HashMap::new();
        while let Some(row) = rows.next()? {
            let peer: String = row.get(0)?;
            let space = space_from(row, 8)?.unwrap_or(GENERAL);
            let (name, handle) = if viewer != space {
                (None, None)
            } else if row.get(1)? {
                (row.get(6)?, row.get(7)?)
            } else {
                (Some(row.get(4)?), row.get(5)?)
            };
            match positions.get(&peer) {
                Some(&position) => {
                    let conversation = &mut conversations[position];
                    conversation.count += 1;
                    conversation.name = conversation.name.take().or(name);
                    conversation.handle = conversation.handle.take().or(handle);
                }
                None => {
                    positions.insert(peer.clone(), conversations.len());
                    conversations.push(ChannelSummary {
                        channel: MessageChannel::Direct(peer),
                        name,
                        handle,
                        count: 1,
                        last_seq: row.get(2)?,
                        last_ms: row_u64(row, 3)?,
                    });
                }
            }
        }
        Ok(conversations)
    }

    /// Every recipient outcome of the messages `seqs`, by message and then
    /// recipient.
    pub fn deliveries(&self, seqs: &[i64]) -> Result<Vec<DeliveryRecord>, MessageLogError> {
        if seqs.is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self.database.connection().prepare(&format!(
            "SELECT {DELIVERY_COLUMNS}
             FROM deliveries WHERE seq IN (SELECT value FROM json_each(?1))
             ORDER BY seq DESC, recipient_name, recipient_session"
        ))?;
        let deliveries = statement.query_map([json_list(seqs, "seqs")?], delivery_record)?;
        Ok(deliveries.collect::<Result<_, _>>()?)
    }

    pub fn version(&self) -> Result<HistoryVersion, MessageLogError> {
        Ok(HistoryVersion {
            revision: self.database.connection().query_row(
                "SELECT revision FROM message_history_revision WHERE id = 1",
                [],
                |row| row.get(0),
            )?,
        })
    }

    /// Deletes threads whose newest message is older than `retention.days`,
    /// except the thread of the newest root on each topic, then the oldest
    /// threads beyond `retention.max_messages`. A thread goes whole, and one
    /// with unfinished group work survives both until that work finishes;
    /// finished work goes with its message.
    pub fn prune(&self, retention: &Retention, now_ms: u64) -> Result<usize, MessageLogError> {
        let cutoff = sql_ms(now_ms.saturating_sub(retention.days.saturating_mul(MS_PER_DAY)))?;
        let unfinished = format!(
            "SELECT {THREAD_OF} FROM messages WHERE seq IN ({})",
            groups::UNFINISHED_SEQS
        );
        let aged = self.database.connection().execute(
            &format!(
                "DELETE FROM messages WHERE {THREAD_OF} IN (
                     SELECT {THREAD_OF} FROM messages GROUP BY 1 HAVING MAX(created_ms) < ?1
                     EXCEPT SELECT MAX(seq) FROM messages
                         WHERE kind = 'topic' AND root_seq IS NULL GROUP BY topic
                     EXCEPT {unfinished})"
            ),
            [cutoff],
        )?;
        let kept = i64::try_from(retention.max_messages).unwrap_or(i64::MAX);
        let excess = self.database.connection().execute(
            &format!(
                "DELETE FROM messages WHERE {THREAD_OF} IN (
                     SELECT {THREAD_OF} FROM messages GROUP BY 1 HAVING MAX(seq) <= (
                         SELECT seq FROM messages ORDER BY seq DESC LIMIT 1 OFFSET ?1)
                     EXCEPT {unfinished})"
            ),
            [kept],
        )?;
        Ok(aged + excess)
    }
}

fn same_channel(
    connection: &Connection,
    seq: i64,
    audience: &MessageAudience,
    space: SpaceId,
) -> Result<bool, MessageLogError> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE seq = ?1 AND kind = ?2 AND topic IS ?3
            AND (kind != 'broadcast' OR coalesce(space_id, ?4) = ?5))",
        params![
            seq,
            audience.kind(),
            audience.topic(),
            GENERAL.to_string(),
            space.to_string()
        ],
        |row| row.get(0),
    )?)
}

/// Records `message` from `principal` unless its sender recorded it before,
/// answering its sequence number, whether this call inserted it, and the
/// skipped count its first recording kept.
fn insert_message(
    connection: &Connection,
    message: &NewMessage,
    principal: Option<&str>,
    skipped: usize,
) -> Result<(i64, bool, usize), MessageLogError> {
    let sender = &message.sender;
    // Both admission and archive hold an immediate transaction. Resolve an
    // accepted identity before applying today's policy, including for replies.
    if let Some((seq, skipped)) = connection
        .query_row(
            "SELECT seq, skipped FROM messages WHERE sender_route = ?1 AND message_id = ?2",
            params![sender.route, message.message_id],
            |row| Ok((row.get(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?
    {
        let skipped =
            usize::try_from(skipped).map_err(|_| MessageLogError::Invalid(SKIPPED_FIELD))?;
        return Ok((seq, false, skipped));
    }
    if let Some(topic) = message.audience.topic()
        && catalog::archived(connection, topic)?
    {
        return Err(MessageLogError::TopicArchived);
    }
    connection.execute(
        "INSERT INTO messages (sender_route, message_id, kind, topic, sender_session,
            sender_name, sender_handle, sender_cwd, sender_mode, sender_permission, external,
            text, reply_to, created_ms, sender_automation, sender_node, sender_token,
            sender_node_label, sender_hold, root_seq, parent_seq, skipped, sender_principal,
            space_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
            ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
        params![
            sender.route,
            message.message_id,
            message.audience.kind(),
            message.audience.topic(),
            sender.session,
            sender.name,
            sender.handle,
            sender.cwd,
            sender.mode,
            sender.permission,
            sender.external,
            message.text,
            message.reply_to,
            sql_ms(message.created_ms)?,
            sender.hook,
            sender.node,
            sender.token,
            sender.node_label,
            sender.hold,
            message.thread.as_ref().map(|thread| thread.root.seq),
            message.thread.as_ref().map(|thread| thread.parent.seq),
            to_i64(skipped, SKIPPED_FIELD)?,
            principal,
            space_column(sender.space),
        ],
    )?;
    Ok((connection.last_insert_rowid(), true, skipped))
}

/// Refuses a reply unless its root is a thread root on its own topic and its
/// parent is that root or one of its replies, or once the thread is full.
/// Runs after the reply is inserted, so the count includes it.
fn check_thread(
    connection: &Connection,
    thread: &MessageThread,
    topic: Option<&str>,
) -> Result<(), MessageLogError> {
    let Some(topic) = topic else {
        return Err(MessageLogError::UnknownThread);
    };
    let (root, parent) = (&thread.root, &thread.parent);
    let known: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE seq = ?1 AND sender_route = ?2
                 AND message_id = ?3 AND kind = 'topic' AND topic = ?4 AND root_seq IS NULL)
             AND EXISTS (SELECT 1 FROM messages WHERE seq = ?5 AND sender_route = ?6
                 AND message_id = ?7 AND (seq = ?1 OR root_seq = ?1))",
        params![
            root.seq,
            root.sender_route,
            root.message_id,
            topic,
            parent.seq,
            parent.sender_route,
            parent.message_id
        ],
        |row| row.get(0),
    )?;
    if !known {
        return Err(MessageLogError::UnknownThread);
    }
    let replies = connection.query_row(
        "SELECT COUNT(*) FROM messages WHERE root_seq = ?1",
        [root.seq],
        |row| row_u64(row, 0),
    )?;
    if replies > MAX_THREAD_REPLIES {
        return Err(MessageLogError::ThreadFull);
    }
    Ok(())
}

/// Adds a pending delivery of message `seq` for each of `recipients` that lacks one.
fn insert_deliveries<'a>(
    connection: &Connection,
    seq: i64,
    recipients: impl IntoIterator<Item = (&'a MessageRecipient, Option<&'a str>)>,
    created: i64,
) -> Result<(), MessageLogError> {
    for (recipient, node) in recipients {
        connection.execute(
            "INSERT INTO deliveries (seq, recipient_session, recipient_name, recipient_handle,
                status, updated_ms, recipient_node, space_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (seq, recipient_session) DO NOTHING",
            params![
                seq,
                recipient.session,
                recipient.name,
                recipient.handle,
                PENDING,
                created,
                node,
                space_column(recipient.space),
            ],
        )?;
    }
    Ok(())
}

fn delivery_record(row: &Row<'_>) -> rusqlite::Result<DeliveryRecord> {
    Ok(DeliveryRecord {
        seq: row.get(0)?,
        recipient_session: row.get(1)?,
        recipient_name: row.get(2)?,
        recipient_handle: row.get(3)?,
        status: row.get(4)?,
        reason: row.get(5)?,
        updated_ms: row_u64(row, 6)?,
        space: space_from(row, 7)?,
    })
}

/// Appends the `topic` event of the message recorded as `seq`, with the
/// start of its text.
fn append_topic_event(
    connection: &Connection,
    seq: i64,
    topic: &str,
    message: &NewMessage,
) -> Result<(), MessageLogError> {
    let sender = &message.sender;
    let shown = message.text.floor_char_boundary(MAX_EVENT_TEXT_BYTES);
    let body = serde_json::json!({
        "message": seq,
        "message_id": message.message_id,
        "reply_to": message.reply_to,
        "thread": message.thread.as_ref().map(|thread| serde_json::json!({
            "root": {"message": thread.root.seq, "message_id": thread.root.message_id},
            "parent": {"message": thread.parent.seq, "message_id": thread.parent.message_id},
        })),
        "sender": {
            "name": sender.name,
            "handle": sender.handle,
            "node": sender.node,
            "node_label": sender.node_label,
            "external": sender.external,
            "token": sender.token,
        },
        "text": &message.text[..shown],
        "truncated": shown < message.text.len(),
    });
    mail_events::append(
        connection,
        &NewMailEvent {
            kind: EventKind::Topic,
            topic: Some(topic.to_owned()),
            agent: None,
            commission: None,
            chain_id: None,
            body: body.to_string(),
            created_ms: message.created_ms,
        },
    )?;
    Ok(())
}

fn audience(
    kind: String,
    topic: Option<String>,
    column: usize,
) -> rusqlite::Result<MessageAudience> {
    match (kind.as_str(), topic) {
        (DIRECT, None) => Ok(MessageAudience::Direct),
        (TOPIC, Some(topic)) => Ok(MessageAudience::Topic(topic)),
        (BROADCAST, None) => Ok(MessageAudience::Broadcast),
        _ => Err(rusqlite::Error::InvalidColumnType(column, kind, Type::Text)),
    }
}

fn stored_message(row: &Row<'_>) -> rusqlite::Result<StoredMessage> {
    let audience = audience(row.get(3)?, row.get(4)?, 3)?;
    let thread = match row.get::<_, Option<i64>>(20)? {
        None => None,
        Some(root) => Some(MessageThread {
            root: MessageRef {
                seq: root,
                sender_route: row.get(21)?,
                message_id: row.get(22)?,
            },
            parent: MessageRef {
                seq: row.get(23)?,
                sender_route: row.get(24)?,
                message_id: row.get(25)?,
            },
        }),
    };
    Ok(StoredMessage {
        seq: row.get(0)?,
        message: NewMessage {
            message_id: row.get(2)?,
            audience,
            sender: MessageSender {
                route: row.get(1)?,
                session: row.get(5)?,
                name: row.get(6)?,
                handle: row.get(7)?,
                cwd: row.get(8)?,
                mode: row.get(9)?,
                permission: row.get(10)?,
                external: row.get(11)?,
                hook: row.get(15)?,
                node: row.get(16)?,
                token: row.get(17)?,
                node_label: row.get(18)?,
                hold: row.get(19)?,
                space: space_from(row, 27)?,
            },
            text: row.get(12)?,
            reply_to: row.get(13)?,
            created_ms: row_u64(row, 14)?,
            thread,
        },
        replies: row_u64(row, 26)?,
    })
}

/// A space as a column keeps it, where no value means General.
fn space_column(space: Option<SpaceId>) -> Option<String> {
    space
        .filter(|space| *space != GENERAL)
        .map(|space| space.to_string())
}

fn space_from(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<SpaceId>> {
    row.get::<_, Option<String>>(column)?
        .map(|space| {
            space.parse().map_err(|error: IdParseError| {
                rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
            })
        })
        .transpose()
}

fn row_u64(row: &Row<'_>, column: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value)
        .map_err(|_| rusqlite::Error::InvalidColumnType(column, value.to_string(), Type::Integer))
}

/// Values bound as one JSON array, however many there are.
fn json_list(values: &[impl Serialize], field: &'static str) -> Result<String, MessageLogError> {
    serde_json::to_string(values).map_err(|_| MessageLogError::Invalid(field))
}

fn sql_ms(value: u64) -> Result<i64, MessageLogError> {
    i64::try_from(value).map_err(|_| MessageLogError::Invalid("timestamp"))
}

#[cfg(test)]
mod tests {
    use super::{
        ActivityFilter, GroupPolicy, HistoryChannel, MAX_THREAD_REPLIES,
        MAX_TOPIC_DESCRIPTION_BYTES, MessageAudience, MessageChannel, MessageLog, MessageLogError,
        MessageRecipient, MessageRef, MessageSender, MessageThread, NewMessage, OWNER_SESSION,
        Retention, TopicSummary,
    };
    use crate::StateDir;
    use crate::id::SpaceId;
    use crate::mail_events::MailEvents;
    use crate::sessions::{SESSIONS_DB_FILE, SessionError};
    use crate::spaces::{Access, GENERAL, ItemKind, SpaceError, scoped};
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    #[cfg(unix)]
    use std::fs::{self, Permissions};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    const NOW_MS: u64 = 10_000_000_000;
    #[cfg(unix)]
    const OWNER_FILE_MODE: u32 = 0o600;
    const DAY_MS: u64 = 86_400_000;
    const RETENTION_DAYS: u64 = 30;
    const MAX_MESSAGES: u64 = 50_000;
    const ROUTE: &str = "host:session:generation";
    const OTHER_ROUTE: &str = "other-host:other-session:generation";
    const SESSION: &str = "sender-session";
    const OTHER_SESSION: &str = "other-session";
    const READER: &str = "reader-session";
    const RECIPIENT: &str = "recipient-session";
    const RECIPIENT_NAME: &str = "ci-watcher";
    const SENDER_NAME: &str = "CI watcher";
    const RENAMED: &str = "Release watcher";
    const RENAMED_HANDLE: &str = "release-watcher";
    const TOPIC: &str = "ci.failures";
    const OTHER_TOPIC: &str = "deploy.done";
    const TEXT: &str = "The build failed";
    const HOOK: &str = "ci-triage";
    const NODE: &str = "node-laptop";
    const NODE_LABEL: &str = "laptop";
    const INGRESS_TOKEN: &str = "mtk_brisk-calm-otter";
    const QUEUED: &str = "queued";
    const DELIVERED: &str = "delivered";
    const UNKNOWN: &str = "unknown";
    const PENDING: &str = "pending";
    const HELD: &str = "held";
    const HOLD_REASON: &str = "Receiver policy requires local approval";
    const SESSION_ID: [u8; 16] = [1; 16];
    const LIMIT: usize = 10;
    /// Above SQLite's default limit of 32,766 bound parameters.
    const MANY_TOPICS: usize = 40_000;
    const GROUP: &str = "ci-workers";
    const DESCRIPTION: &str = "Release checks";
    const PRIVATE: SpaceId = SpaceId::from_bytes([7; 16]);
    const PRIVATE_NAME: &str = "Private";
    const OTHER_SPACE: SpaceId = SpaceId::from_bytes([8; 16]);
    const ACTOR: &str = "user";

    fn retention() -> Retention {
        Retention {
            days: RETENTION_DAYS,
            max_messages: MAX_MESSAGES,
        }
    }

    fn fixture() -> (TempDir, StateDir, MessageLog) {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let log = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        (root, state, log)
    }

    fn message(id: &str, audience: MessageAudience, route: &str, session: &str) -> NewMessage {
        NewMessage {
            message_id: id.into(),
            audience,
            sender: MessageSender {
                route: route.into(),
                session: session.into(),
                name: SENDER_NAME.into(),
                handle: Some(RECIPIENT_NAME.into()),
                cwd: Some("/project".into()),
                mode: "build".into(),
                permission: "ask".into(),
                external: false,
                hook: None,
                node: None,
                token: None,
                node_label: None,
                hold: false,
                space: None,
            },
            text: TEXT.into(),
            reply_to: None,
            created_ms: NOW_MS,
            thread: None,
        }
    }

    fn topic(name: &str) -> MessageAudience {
        MessageAudience::Topic(name.into())
    }

    fn record_direct(log: &mut MessageLog, id: &str, from: &str, to: &str) -> i64 {
        log.record(
            &message(id, MessageAudience::Direct, ROUTE, from),
            &[MessageRecipient {
                session: to.into(),
                name: None,
                handle: None,
                space: None,
            }],
        )
        .unwrap()
    }

    fn recipient() -> MessageRecipient {
        MessageRecipient {
            session: RECIPIENT.into(),
            name: None,
            handle: None,
            space: None,
        }
    }

    fn delivery(log: &MessageLog, seq: i64) -> (String, Option<String>, Option<String>) {
        log.database
            .connection()
            .query_row(
                "SELECT status, reason, recipient_name FROM deliveries
                 WHERE seq = ?1 AND recipient_session = ?2",
                params![seq, RECIPIENT],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    }

    fn ids(messages: &[super::StoredMessage]) -> Vec<&str> {
        messages
            .iter()
            .map(|message| message.message.message_id.as_str())
            .collect()
    }

    #[test]
    fn opening_creates_an_owner_only_history_that_reopens() {
        let (root, state, mut log) = fixture();
        let path = root.path().join(SESSIONS_DB_FILE);
        assert!(path.is_file());
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            OWNER_FILE_MODE
        );
        let seq = log
            .record(&message("a", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        drop(log);
        let reopened = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        let history = reopened
            .history(&HistoryChannel::Topics(vec![TOPIC.into()]), None, LIMIT)
            .unwrap();
        assert_eq!(history[0].seq, seq);
        assert_eq!(
            history[0].message,
            message("a", topic(TOPIC), ROUTE, SESSION)
        );
    }

    #[test_case(None; "session")]
    #[test_case(Some(HOOK); "hook")]
    fn history_keeps_the_hook_that_sent_a_message(hook: Option<&str>) {
        let (_root, _state, mut log) = fixture();
        let mut sent = message("a", topic(TOPIC), ROUTE, SESSION);
        sent.sender.hook = hook.map(str::to_owned);
        log.record(&sent, &[]).unwrap();
        let history = log.history(&HistoryChannel::All, None, LIMIT).unwrap();
        assert_eq!(history[0].message, sent);
    }

    #[test_case(false; "accepted")]
    #[test_case(true; "held")]
    fn history_keeps_the_provenance_the_hub_attested(hold: bool) {
        let (_root, _state, mut log) = fixture();
        let mut sent = message("a", topic(TOPIC), ROUTE, SESSION);
        sent.sender.external = true;
        sent.sender.node = Some(NODE.into());
        sent.sender.node_label = Some(NODE_LABEL.into());
        sent.sender.token = Some(INGRESS_TOKEN.into());
        sent.sender.hold = hold;
        log.record(&sent, &[]).unwrap();
        let history = log.history(&HistoryChannel::All, None, LIMIT).unwrap();
        assert_eq!(history[0].message, sent);
    }

    #[test_case(MessageAudience::Direct; "a_direct_message")]
    #[test_case(MessageAudience::Topic(TOPIC.into()); "a_topic_message")]
    #[test_case(MessageAudience::Broadcast; "a_broadcast")]
    fn history_keeps_the_spaces_a_message_was_sent_from_and_reached(audience: MessageAudience) {
        let (_root, _state, mut log) = fixture();
        let mut sent = message("sent", audience, ROUTE, SESSION);
        sent.sender.space = Some(PRIVATE);
        let reached = MessageRecipient {
            space: Some(PRIVATE),
            ..recipient()
        };
        let seq = log.record(&sent, &[reached]).unwrap();
        log.transition(ROUTE, "sent", &recipient(), DELIVERED, None, NOW_MS)
            .unwrap();

        let kept = log.history(&HistoryChannel::All, None, LIMIT).unwrap();
        assert_eq!(kept[0].message, sent);
        assert_eq!(log.deliveries(&[seq]).unwrap()[0].space, Some(PRIVATE));
    }

    #[test]
    fn unsafe_or_foreign_files_are_refused() {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let path = root.path().join(SESSIONS_DB_FILE);
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE other (value TEXT);")
            .unwrap();
        #[cfg(unix)]
        {
            fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(
                MessageLog::open(&state, &retention(), NOW_MS),
                Err(MessageLogError::Session(SessionError::Storage(_)))
            ));
            fs::set_permissions(&path, Permissions::from_mode(OWNER_FILE_MODE)).unwrap();
        }
        assert!(matches!(
            MessageLog::open(&state, &retention(), NOW_MS),
            Err(MessageLogError::Session(_))
        ));
    }

    #[test]
    fn ephemeral_history_uses_only_the_volatile_root() {
        let root = tempdir().unwrap();
        let state = StateDir::split(root.path().join("volatile"), root.path().join("persistent"));
        let mut log = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        log.record(&message("a", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        assert_eq!(
            MessageLog::file_path(&state),
            state.path().join(SESSIONS_DB_FILE)
        );
        assert!(!state.persistent_path().exists());
        drop(log);
        let reopened = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        assert_eq!(
            ids(&reopened.history(&HistoryChannel::All, None, LIMIT).unwrap()),
            ["a"]
        );
    }

    #[test]
    fn future_canonical_schema_is_rejected_before_retention() {
        let (_root, state, mut log) = fixture();
        let seq = log
            .record(&message("a", topic(TOPIC), ROUTE, SESSION), &[recipient()])
            .unwrap();
        log.database
            .connection()
            .pragma_update(None, "user_version", i32::MAX)
            .unwrap();
        let remove_all = Retention {
            days: 0,
            max_messages: 0,
        };
        assert!(matches!(
            MessageLog::open(&state, &remove_all, NOW_MS),
            Err(MessageLogError::Session(
                SessionError::UnsupportedSchemaVersion { .. }
            ))
        ));
        assert_eq!(
            ids(&log.history(&HistoryChannel::All, None, LIMIT).unwrap()),
            ["a"]
        );
        assert_eq!(log.deliveries(&[seq]).unwrap().len(), 1);
    }

    #[test]
    fn catalog_combines_observed_and_managed_topics_and_checks_revisions() {
        let (_root, state, mut log) = fixture();
        let mut other = MessageLog::open_existing(&state).unwrap();
        let root = record_root(&mut log, "root", SESSION);
        log.record(&reply("reply", OTHER_SESSION, &root, &root), &[])
            .unwrap();
        let observed = log.topics().unwrap().remove(0);
        assert_eq!(
            (observed.revision, observed.count, observed.latest_ms),
            (0, 2, Some(NOW_MS))
        );
        let before = log.version().unwrap();
        let empty = log
            .save_topic(OTHER_TOPIC, DESCRIPTION, false, 0, NOW_MS)
            .unwrap();
        assert_ne!(before, log.version().unwrap());
        assert_eq!((empty.count, empty.latest_ms), (0, None));
        let managed = other
            .save_topic(TOPIC, DESCRIPTION, true, 0, NOW_MS)
            .unwrap();
        assert_eq!((managed.revision, managed.count), (1, 2));
        assert_eq!(log.topics().unwrap(), [managed, empty]);
        for stale in [0, 2, u64::MAX] {
            assert!(matches!(
                log.save_topic(TOPIC, "", false, stale, NOW_MS),
                Err(MessageLogError::TopicConflict)
            ));
        }
        assert!(log.topic_archived(TOPIC).unwrap());
        assert!(matches!(
            log.save_topic("ci.*", "", false, 0, NOW_MS),
            Err(MessageLogError::Invalid(_))
        ));
        let long = "a".repeat(MAX_TOPIC_DESCRIPTION_BYTES + 1);
        assert!(matches!(
            log.save_topic(TOPIC, &long, false, 1, NOW_MS),
            Err(MessageLogError::Invalid(_))
        ));
    }

    #[test]
    fn a_topic_of_another_space_is_described_archived_and_restored() {
        let (_root, _state, mut log) = fixture();
        let space = log.database.spaces().made(PRIVATE_NAME);
        let topic = scoped(space, TOPIC);
        for (revision, archived) in [(0, true), (1, false)] {
            let saved = log
                .save_topic(&topic, DESCRIPTION, archived, revision, NOW_MS)
                .unwrap();
            assert_eq!(
                (saved.name.as_str(), saved.archived),
                (topic.as_str(), archived)
            );
        }
        assert!(matches!(
            log.save_topic(&scoped(space, "ci.*"), "", false, 0, NOW_MS),
            Err(MessageLogError::Invalid(_))
        ));
        assert!(matches!(
            log.save_topic(&scoped(PRIVATE, TOPIC), "", false, 0, NOW_MS),
            Err(MessageLogError::Space(SpaceError::NotFound(_)))
        ));
    }

    #[test]
    fn a_topic_cannot_take_the_name_of_one_shared_with_its_space() {
        let (_root, _state, mut log) = fixture();
        let spaces = log.database.spaces();
        let shared = scoped(spaces.made(PRIVATE_NAME), TOPIC);
        spaces
            .share(ItemKind::Topic, &shared, GENERAL, Some(Access::Use), ACTOR)
            .unwrap();
        assert!(matches!(
            log.save_topic(TOPIC, "", false, 0, NOW_MS),
            Err(MessageLogError::TopicConflict)
        ));
        log.save_topic(&shared, "", false, 0, NOW_MS).unwrap();
    }

    #[test]
    fn archive_rejects_new_posts_and_replies_but_not_accepted_retries_or_work() {
        let (_root, state, mut log) = fixture();
        let mut admin = MessageLog::open_existing(&state).unwrap();
        log.create_group(GROUP, &[TOPIC.into()], &GroupPolicy::default(), NOW_MS)
            .unwrap();
        let post = message("root", topic(TOPIC), ROUTE, SESSION);
        let first = log.record_publication(&post, &[recipient()], 1).unwrap();
        let root = reference(first.seq, &post.message_id);
        let accepted = reply("accepted", OTHER_SESSION, &root, &root);
        let seq = log.record(&accepted, &[]).unwrap();
        admin.save_topic(TOPIC, "", true, 0, NOW_MS).unwrap();
        let version = log.version().unwrap();
        let new_post = message("new", topic(TOPIC), ROUTE, SESSION);
        let new_reply = reply("new-reply", OTHER_SESSION, &root, &root);
        for attempt in [&new_post, &new_reply] {
            assert!(matches!(
                log.record_publication(attempt, &[recipient()], 0),
                Err(MessageLogError::TopicArchived)
            ));
            assert_eq!(log.recorded(ROUTE, &attempt.message_id).unwrap(), None);
        }
        let extra = MessageRecipient {
            session: OTHER_SESSION.into(),
            ..recipient()
        };
        assert_eq!(log.record_publication(&post, &[extra], 0).unwrap(), first);
        assert_eq!(log.deliveries(&[first.seq]).unwrap().len(), 1);
        assert_eq!(log.record(&accepted, &[]).unwrap(), seq);
        assert_eq!(log.version().unwrap(), version);
        assert_eq!(
            admin
                .save_topic(TOPIC, "", false, 1, NOW_MS)
                .unwrap()
                .revision,
            2
        );
        log.record(&new_post, &[]).unwrap();
        let reply_seq = log.record(&new_reply, &[]).unwrap();
        let trace = log.trace(reply_seq).unwrap().unwrap();
        assert_eq!(trace.message.parent_seq, Some(first.seq));
        assert_eq!(
            trace.thread.iter().map(|m| m.seq).collect::<Vec<_>>(),
            [first.seq, seq, reply_seq]
        );
        assert_eq!(trace.thread[0].replies, 2);
        assert!(trace.work.is_empty());
    }

    #[test]
    fn confirmed_groups_are_checked_before_capacity_and_only_on_first_admission() {
        let (_root, _state, mut log) = fixture();
        let post = message("owner", topic(TOPIC), ROUTE, OWNER_SESSION);
        let groups = [GROUP.to_owned(), "backups".to_owned()];
        for name in &groups {
            log.create_group(name, &[TOPIC.into()], &GroupPolicy::default(), NOW_MS)
                .unwrap();
        }
        let version = log.version().unwrap();
        assert!(matches!(
            log.record_confirmed_fan_out(&post, None, &[recipient()], 1, 0, None, &groups[..1]),
            Err(MessageLogError::TopicConflict)
        ));
        assert_eq!(log.version().unwrap(), version);
        let accepted = log
            .record_confirmed_fan_out(&post, None, &[], 2, 0, None, &groups)
            .unwrap();
        let retry = log
            .record_confirmed_fan_out(&post, None, &[recipient()], 0, 1, None, &[])
            .unwrap();
        assert_eq!(retry, accepted);
        let trace = log.trace(accepted.seq).unwrap().unwrap();
        assert!(trace.deliveries.is_empty());
        assert_eq!(trace.work.len(), 2);
        assert_eq!(trace.work[0].name, accepted.work[0].work);
        let filter = ActivityFilter {
            kind: Some("work".into()),
            status: Some(PENDING.into()),
            mailbox: true,
            ..Default::default()
        };
        assert_eq!(log.activity(&filter).unwrap().items, [trace.message]);
    }

    #[test]
    fn recipient_node_is_fixed_on_first_delivery_including_catch_up() {
        let (_root, _state, mut log) = fixture();
        let post = message("owner", topic(TOPIC), ROUTE, OWNER_SESSION);
        let recipient = recipient();
        let record = log
            .record_routed_fan_out(
                &post,
                None,
                [(&recipient, Some(NODE))],
                0,
                0,
                None,
                Some(&[]),
            )
            .unwrap();
        let old = record_direct(&mut log, "old", SESSION, RECIPIENT);
        let catch_up = record_root(&mut log, "later", SESSION);
        for id in ["owner", "old", "later"] {
            log.transition_on_node(
                ROUTE,
                id,
                &recipient,
                Some(OTHER_SESSION),
                DELIVERED,
                None,
                NOW_MS,
            )
            .unwrap();
        }
        let filter = |node: &str| ActivityFilter {
            node: Some(node.into()),
            ..Default::default()
        };
        let page = log.activity(&filter(NODE)).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].seq, record.seq);
        let trace = serde_json::to_value(log.trace(record.seq).unwrap().unwrap()).unwrap();
        assert_eq!(trace["deliveries"][0]["recipient_node"], NODE);
        assert_eq!(trace["deliveries"][0]["status"], DELIVERED);
        assert!(
            log.trace(old).unwrap().unwrap().deliveries[0]
                .recipient_node
                .is_none()
        );
        let page = log.activity(&filter(OTHER_SESSION)).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].seq, catch_up.seq);
    }

    #[test_case(MessageAudience::Direct, Some(PRIVATE), Some(OTHER_SPACE), &[PRIVATE, OTHER_SPACE]; "a_direct_message_between_two_spaces")]
    #[test_case(MessageAudience::Direct, None, Some(PRIVATE), &[GENERAL, PRIVATE]; "a_direct_message_from_general")]
    #[test_case(MessageAudience::Direct, Some(PRIVATE), None, &[GENERAL, PRIVATE]; "a_direct_message_to_general")]
    #[test_case(topic(TOPIC), Some(PRIVATE), Some(PRIVATE), &[GENERAL, PRIVATE]; "a_post_on_a_topic_of_general")]
    #[test_case(topic(&scoped(PRIVATE, TOPIC)), Some(OTHER_SPACE), Some(OTHER_SPACE), &[PRIVATE, OTHER_SPACE]; "a_post_on_a_topic_that_another_space_shares")]
    fn activity_of_its_spaces_shows(
        audience: MessageAudience,
        sender: Option<SpaceId>,
        reached: Option<SpaceId>,
        expected: &[SpaceId],
    ) {
        let (_root, _state, mut log) = fixture();
        let mut sent = message("sent", audience, ROUTE, SESSION);
        sent.sender.space = sender;
        let reached = MessageRecipient {
            space: reached,
            ..recipient()
        };
        log.record(&sent, &[reached]).unwrap();

        let shown: Vec<_> = [GENERAL, PRIVATE, OTHER_SPACE]
            .into_iter()
            .filter(|space| {
                let filter = ActivityFilter {
                    space: Some(*space),
                    ..Default::default()
                };
                !log.activity(&filter).unwrap().items.is_empty()
            })
            .collect();
        assert_eq!(shown, expected);
    }

    #[test]
    fn a_page_of_a_space_is_full_with_messages_of_others_in_between() {
        let (_root, _state, mut log) = fixture();
        let seqs = ["first", "second", "third"].map(|id| {
            let mut sent = message(id, MessageAudience::Broadcast, ROUTE, SESSION);
            sent.sender.space = Some(PRIVATE);
            let seq = log.record(&sent, &[]).unwrap();
            record_direct(&mut log, &format!("after-{id}"), SESSION, RECIPIENT);
            seq
        });
        let mut filter = ActivityFilter {
            space: Some(PRIVATE),
            limit: Some(2),
            ..Default::default()
        };
        let newest = log.activity(&filter).unwrap();
        filter.before = newest.next;
        let rest = log.activity(&filter).unwrap();

        let shown =
            [&newest, &rest].map(|page| page.items.iter().map(|m| m.seq).collect::<Vec<_>>());
        assert_eq!(shown, [vec![seqs[2], seqs[1]], vec![seqs[0]]]);
        assert_eq!([newest.next, rest.next], [Some(seqs[1]), None]);
    }

    #[test]
    fn activity_pages_filtered_history_by_sequence_and_only_trace_exposes_text() {
        let (_root, _state, mut log) = fixture();
        let mut post = message("same", topic(TOPIC), ROUTE, SESSION);
        post.sender.node = Some(NODE.into());
        post.sender.node_label = Some(NODE_LABEL.into());
        post.sender.token = Some(INGRESS_TOKEN.into());
        let first = log
            .record_fan_out(&post, None, &[recipient()], 0, 2, None)
            .unwrap();
        log.transition(ROUTE, "same", &recipient(), HELD, Some(HOLD_REASON), NOW_MS)
            .unwrap();
        post.sender.route = OTHER_ROUTE.into();
        let second = log.record(&post, &[recipient()]).unwrap();
        log.record(
            &message("other", MessageAudience::Broadcast, ROUTE, SESSION),
            &[],
        )
        .unwrap();
        let mut filter: ActivityFilter = serde_json::from_value(json!({
            "node": NODE, "since": NOW_MS, "session": RECIPIENT,
            "limit": 1, "topic": TOPIC, "kind": "topic"
        }))
        .unwrap();
        let page = log.activity(&filter).unwrap();
        assert_eq!(page.items[0].seq, second);
        assert_eq!(page.next, Some(second));
        filter.before = page.next;
        filter.status = Some(HELD.into());
        let page = log.activity(&filter).unwrap();
        assert_eq!(page.next, None);
        let trace = log.trace(first.seq).unwrap().unwrap();
        assert_eq!(trace.text, TEXT);
        assert_eq!(trace.message.node_label.as_deref(), Some(NODE_LABEL));
        assert_eq!(trace.deliveries[0].reason.as_deref(), Some(HOLD_REASON));
        assert_eq!(trace.message.statuses, [HELD, "skipped"]);
        assert_eq!(page.items, [trace.message]);
        let serialized = serde_json::to_string(&page).unwrap();
        for omitted in [TEXT, ROUTE, INGRESS_TOKEN, HOLD_REASON] {
            assert!(!serialized.contains(omitted));
        }
        filter.since = Some(NOW_MS + 1);
        assert!(log.activity(&filter).unwrap().items.is_empty());
    }

    #[test]
    fn mailbox_reads_one_inbound_direct_across_devices_and_expires_with_history() {
        let (_root, state, mut log) = fixture();
        let first = record_direct(&mut log, "one", SESSION, OWNER_SESSION);
        let sent = record_direct(&mut log, "sent", OWNER_SESSION, SESSION);
        let last = record_direct(&mut log, "two", SESSION, OWNER_SESSION);
        let unrelated = record_direct(&mut log, "other", SESSION, OTHER_SESSION);
        let owner = MessageRecipient {
            session: OWNER_SESSION.into(),
            ..recipient()
        };
        let public = log
            .record(&message("public", topic(TOPIC), ROUTE, SESSION), &[owner])
            .unwrap();
        let device = MessageLog::open_existing(&state).unwrap();
        let filter = ActivityFilter {
            mailbox: true,
            ..Default::default()
        };
        let before = log.version().unwrap();
        let page = device.activity(&filter).unwrap();
        assert_eq!(
            page.items
                .iter()
                .map(|m| (m.seq, m.unread))
                .collect::<Vec<_>>(),
            [(last, true), (sent, false), (first, true)]
        );
        assert!(device.trace(first).unwrap().unwrap().message.unread);
        assert_eq!(device.unread_count().unwrap(), 2);
        for seq in [sent, unrelated, public] {
            assert!(!device.mark_read(seq).unwrap());
        }
        assert_eq!(before, log.version().unwrap());
        assert!(device.mark_read(last).unwrap());
        assert_ne!(before, log.version().unwrap());
        assert!(!log.mark_read(last).unwrap());
        assert_eq!(record_direct(&mut log, "two", SESSION, OWNER_SESSION), last);
        drop(log);
        let reopened = MessageLog::open_existing(&state).unwrap();
        assert_eq!(reopened.unread_count().unwrap(), 1);
        assert!(reopened.trace(first).unwrap().unwrap().message.unread);
        assert!(!reopened.trace(last).unwrap().unwrap().message.unread);
        reopened
            .prune(
                &Retention {
                    max_messages: 0,
                    ..retention()
                },
                NOW_MS,
            )
            .unwrap();
        assert!(device.trace(first).unwrap().is_none());
        assert_eq!(device.unread_count().unwrap(), 0);
        let reads: i64 = device
            .database
            .connection()
            .query_row("SELECT COUNT(*) FROM owner_message_reads", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(reads, 0);
    }

    #[test]
    fn recording_again_keeps_the_first_message_and_adds_new_recipients() {
        let (_root, _state, mut log) = fixture();
        let first = message("a", topic(TOPIC), ROUTE, SESSION);
        let seq = log.record(&first, &[recipient()]).unwrap();
        let mut changed = first.clone();
        changed.text = "Changed".into();
        let other = MessageRecipient {
            session: OTHER_SESSION.into(),
            name: Some(RECIPIENT_NAME.into()),
            handle: None,
            space: None,
        };
        assert_eq!(log.record(&changed, &[recipient(), other]).unwrap(), seq);
        let history = log
            .history(&HistoryChannel::Topics(vec![TOPIC.into()]), None, LIMIT)
            .unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].message.text, TEXT);
        assert_eq!(delivery(&log, seq).0, PENDING);
        let recipients: i64 = log
            .database
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM deliveries WHERE seq = ?1",
                [seq],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(recipients, 2);
    }

    #[test_case(true; "receipt_first")]
    #[test_case(false; "report_first")]
    fn receipts_never_overwrite_a_recipient_report(receipt_first: bool) {
        let (_root, _state, mut log) = fixture();
        let seq = log
            .record(
                &message("a", MessageAudience::Direct, ROUTE, SESSION),
                &[recipient()],
            )
            .unwrap();
        let named = MessageRecipient {
            session: RECIPIENT.into(),
            name: Some(RECIPIENT_NAME.into()),
            handle: None,
            space: None,
        };
        let receipt = |log: &MessageLog| {
            log.record_receipt(ROUTE, "a", RECIPIENT, QUEUED, None, NOW_MS)
                .unwrap();
        };
        if receipt_first {
            receipt(&log);
            assert_eq!(delivery(&log, seq).0, QUEUED);
        }
        log.transition(ROUTE, "a", &named, DELIVERED, None, NOW_MS)
            .unwrap();
        receipt(&log);
        assert_eq!(
            delivery(&log, seq),
            (DELIVERED.into(), None, Some(RECIPIENT_NAME.into()))
        );
        log.transition(ROUTE, "a", &recipient(), HELD, Some(HOLD_REASON), NOW_MS)
            .unwrap();
        assert_eq!(
            delivery(&log, seq),
            (
                HELD.into(),
                Some(HOLD_REASON.into()),
                Some(RECIPIENT_NAME.into())
            )
        );
    }

    #[test]
    fn unknown_receipts_resolve_on_a_later_receipt() {
        let (_root, _state, mut log) = fixture();
        let seq = log
            .record(
                &message("a", MessageAudience::Direct, ROUTE, SESSION),
                &[recipient()],
            )
            .unwrap();
        log.record_receipt(ROUTE, "a", RECIPIENT, UNKNOWN, None, NOW_MS)
            .unwrap();
        log.record_receipt(ROUTE, "a", RECIPIENT, QUEUED, None, NOW_MS)
            .unwrap();
        assert_eq!(delivery(&log, seq).0, QUEUED);
    }

    #[test]
    fn reports_on_unrecorded_messages_record_nothing() {
        let (_root, _state, log) = fixture();
        log.transition(ROUTE, "missing", &recipient(), DELIVERED, None, NOW_MS)
            .unwrap();
        log.mark_seen(READER, ROUTE, "missing").unwrap();
        let rows: i64 = log
            .database
            .connection()
            .query_row(
                "SELECT (SELECT COUNT(*) FROM deliveries) + (SELECT COUNT(*) FROM cursors)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn unseen_messages_are_the_newest_per_matching_topic_from_others() {
        let (_root, _state, mut log) = fixture();
        for (id, audience, route, session) in [
            ("old", topic(TOPIC), ROUTE, SESSION),
            ("new", topic(TOPIC), OTHER_ROUTE, OTHER_SESSION),
            ("own", topic(TOPIC), ROUTE, READER),
            ("deploy", topic(OTHER_TOPIC), ROUTE, SESSION),
            ("broadcast", MessageAudience::Broadcast, ROUTE, SESSION),
        ] {
            log.record(&message(id, audience, route, session), &[])
                .unwrap();
        }
        let everything = |_: &str| true;
        assert_eq!(
            ids(&log.unseen(READER, everything, LIMIT).unwrap()),
            ["deploy", "new"]
        );
        assert_eq!(ids(&log.unseen(READER, everything, 1).unwrap()), ["deploy"]);
        assert_eq!(
            ids(&log.unseen(READER, |topic| topic == TOPIC, LIMIT).unwrap()),
            ["new"]
        );
        log.mark_seen(READER, OTHER_ROUTE, "new").unwrap();
        log.mark_seen(READER, ROUTE, "old").unwrap();
        assert_eq!(
            ids(&log.unseen(READER, everything, LIMIT).unwrap()),
            ["deploy"]
        );
        assert_eq!(
            ids(&log.unseen(SESSION, everything, LIMIT).unwrap()),
            ["own"]
        );
    }

    #[test]
    fn history_pages_newest_first_and_counts_topics() {
        let (_root, _state, mut log) = fixture();
        let mut seqs = Vec::new();
        for (id, audience) in [
            ("first", topic(TOPIC)),
            ("deploy", topic(OTHER_TOPIC)),
            ("second", topic(TOPIC)),
            ("broadcast", MessageAudience::Broadcast),
        ] {
            seqs.push(
                log.record(&message(id, audience, ROUTE, SESSION), &[])
                    .unwrap(),
            );
        }
        let ci = HistoryChannel::Topics(vec![TOPIC.into()]);
        assert_eq!(
            ids(&log.history(&ci, None, LIMIT).unwrap()),
            ["second", "first"]
        );
        assert_eq!(
            ids(&log.history(&ci, Some(seqs[2]), LIMIT).unwrap()),
            ["first"]
        );
        assert_eq!(ids(&log.history(&ci, None, 1).unwrap()), ["second"]);
        let both = HistoryChannel::Topics(vec![TOPIC.into(), OTHER_TOPIC.into()]);
        assert_eq!(
            ids(&log.history(&both, None, LIMIT).unwrap()),
            ["second", "deploy", "first"]
        );
        assert_eq!(
            ids(&log
                .history(&HistoryChannel::Broadcast, None, LIMIT)
                .unwrap()),
            ["broadcast"]
        );
        assert!(
            log.history(&HistoryChannel::Topics(Vec::new()), None, LIMIT)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            log.directory().unwrap(),
            [
                TopicSummary {
                    topic: TOPIC.into(),
                    count: 2,
                    last_seq: seqs[2],
                    last_ms: NOW_MS,
                },
                TopicSummary {
                    topic: OTHER_TOPIC.into(),
                    count: 1,
                    last_seq: seqs[1],
                    last_ms: NOW_MS,
                },
            ]
        );
    }

    #[test]
    fn history_reads_more_topics_than_sqlite_allows_parameters() {
        let (_root, _state, mut log) = fixture();
        log.record(&message("first", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        let topics = (0..MANY_TOPICS)
            .map(|index| format!("unused.topic-{index}"))
            .chain([TOPIC.to_owned()])
            .collect();
        assert_eq!(
            ids(&log
                .history(&HistoryChannel::Topics(topics), None, LIMIT)
                .unwrap()),
            ["first"]
        );
    }

    #[test]
    fn channels_list_topics_broadcasts_and_only_this_sessions_conversations() {
        let (_root, _state, mut log) = fixture();
        log.record(&message("topic", topic(TOPIC), ROUTE, OTHER_SESSION), &[])
            .unwrap();
        log.record(
            &message(
                "broadcast",
                MessageAudience::Broadcast,
                ROUTE,
                OTHER_SESSION,
            ),
            &[],
        )
        .unwrap();
        record_direct(&mut log, "sent", SESSION, RECIPIENT);
        record_direct(&mut log, "received", OTHER_SESSION, SESSION);
        record_direct(&mut log, "unrelated", OTHER_SESSION, RECIPIENT);
        assert_eq!(
            log.channels(SESSION, GENERAL)
                .unwrap()
                .into_iter()
                .map(|summary| (summary.channel, summary.count))
                .collect::<Vec<_>>(),
            [
                (MessageChannel::Direct(OTHER_SESSION.into()), 1),
                (MessageChannel::Direct(RECIPIENT.into()), 1),
                (MessageChannel::Broadcast, 1),
                (MessageChannel::Topic(TOPIC.into()), 1),
            ]
        );
    }

    #[test]
    fn conversations_name_the_other_party_from_its_newest_known_details() {
        let (_root, _state, mut log) = fixture();
        record_direct(&mut log, "received", RECIPIENT, SESSION);
        let sent = record_direct(&mut log, "sent", SESSION, RECIPIENT);
        let conversation = |log: &MessageLog| log.channels(SESSION, GENERAL).unwrap().remove(0);
        let before_report = conversation(&log);
        assert_eq!(before_report.count, 2);
        assert_eq!(before_report.last_seq, sent);
        assert_eq!(before_report.name.as_deref(), Some(SENDER_NAME));
        assert_eq!(before_report.handle.as_deref(), Some(RECIPIENT_NAME));
        log.transition(
            ROUTE,
            "sent",
            &MessageRecipient {
                session: RECIPIENT.into(),
                name: Some(RENAMED.into()),
                handle: Some(RENAMED_HANDLE.into()),
                space: None,
            },
            DELIVERED,
            None,
            NOW_MS,
        )
        .unwrap();
        let reported = conversation(&log);
        assert_eq!(reported.name.as_deref(), Some(RENAMED));
        assert_eq!(reported.handle.as_deref(), Some(RENAMED_HANDLE));
    }

    #[test_case(true; "that_wrote")]
    #[test_case(false; "that_was_written_to")]
    fn a_conversation_names_no_party_of_another_space(received: bool) {
        let (_root, _state, mut log) = fixture();
        let (from, to) = if received {
            (RECIPIENT, SESSION)
        } else {
            (SESSION, RECIPIENT)
        };
        let mut sent = message("sent", MessageAudience::Direct, ROUTE, from);
        sent.sender.space = received.then_some(PRIVATE);
        let reached = MessageRecipient {
            session: to.into(),
            name: Some(RENAMED.into()),
            handle: Some(RENAMED_HANDLE.into()),
            space: (!received).then_some(PRIVATE),
        };
        log.record(&sent, &[reached]).unwrap();
        for (viewer, named) in [(PRIVATE, true), (GENERAL, false)] {
            let conversation = log.channels(SESSION, viewer).unwrap().remove(0);
            assert_eq!(
                (conversation.name.is_some(), conversation.handle.is_some()),
                (named, named),
                "{viewer:?}"
            );
        }
    }

    #[test]
    fn recipient_handles_are_recorded_and_kept_until_a_report_names_another() {
        let (_root, _state, mut log) = fixture();
        let named = MessageRecipient {
            handle: Some(RECIPIENT_NAME.into()),
            ..recipient()
        };
        let seq = log
            .record(&message("a", topic(TOPIC), ROUTE, SESSION), &[named])
            .unwrap();
        let handle = |log: &MessageLog| log.deliveries(&[seq]).unwrap()[0].recipient_handle.clone();
        assert_eq!(handle(&log).as_deref(), Some(RECIPIENT_NAME));
        log.transition(ROUTE, "a", &recipient(), QUEUED, None, NOW_MS)
            .unwrap();
        assert_eq!(handle(&log).as_deref(), Some(RECIPIENT_NAME));
        let renamed = MessageRecipient {
            handle: Some(RENAMED_HANDLE.into()),
            ..recipient()
        };
        log.transition(ROUTE, "a", &renamed, DELIVERED, None, NOW_MS)
            .unwrap();
        assert_eq!(handle(&log).as_deref(), Some(RENAMED_HANDLE));
    }

    #[test_case(HistoryChannel::Named(RECIPIENT_NAME.into()), &["to_name", "by_name"]; "named")]
    #[test_case(HistoryChannel::All, &["to_name", "unrelated", "topic", "by_name"]; "all")]
    fn named_reads_find_a_names_direct_messages_and_all_reads_everything(
        channel: HistoryChannel,
        expected: &[&str],
    ) {
        let (_root, _state, mut log) = fixture();
        let unnamed = |id, audience| {
            let mut stored = message(id, audience, ROUTE, OTHER_SESSION);
            stored.sender.handle = None;
            stored
        };
        log.record(
            &message("by_name", MessageAudience::Direct, ROUTE, SESSION),
            &[recipient()],
        )
        .unwrap();
        log.record(&message("topic", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        log.record(
            &unnamed("unrelated", MessageAudience::Direct),
            &[recipient()],
        )
        .unwrap();
        let named = MessageRecipient {
            handle: Some(RECIPIENT_NAME.into()),
            ..recipient()
        };
        log.record(&unnamed("to_name", MessageAudience::Direct), &[named])
            .unwrap();
        assert_eq!(ids(&log.history(&channel, None, LIMIT).unwrap()), expected);
    }

    #[test]
    fn a_name_with_its_space_finds_only_the_messages_of_that_space() {
        let (_root, _state, mut log) = fixture();
        let space = SpaceId::generate();
        let to = |space| MessageRecipient {
            handle: Some(RECIPIENT_NAME.into()),
            space,
            ..recipient()
        };
        for (id, space) in [("general", None), ("private", Some(space))] {
            let mut sent = message(id, MessageAudience::Direct, ROUTE, SESSION);
            sent.sender.space = space;
            log.record(&sent, &[to(space)]).unwrap();
        }
        for (name, expected) in [
            (scoped(space, RECIPIENT_NAME), &["private"][..]),
            (format!("{GENERAL}/{RECIPIENT_NAME}"), &["general"]),
            (RECIPIENT_NAME.into(), &["private", "general"]),
        ] {
            let channel = HistoryChannel::Named(name);
            assert_eq!(ids(&log.history(&channel, None, LIMIT).unwrap()), expected);
        }
    }

    #[test]
    fn direct_history_reads_one_conversation_in_both_directions() {
        let (_root, _state, mut log) = fixture();
        record_direct(&mut log, "sent", SESSION, RECIPIENT);
        record_direct(&mut log, "elsewhere", SESSION, OTHER_SESSION);
        let received = record_direct(&mut log, "received", RECIPIENT, SESSION);
        record_direct(&mut log, "unrelated", RECIPIENT, OTHER_SESSION);
        let conversation = HistoryChannel::Direct {
            session: SESSION.into(),
            peer: RECIPIENT.into(),
        };
        assert_eq!(
            ids(&log.history(&conversation, None, LIMIT).unwrap()),
            ["received", "sent"]
        );
        assert_eq!(
            ids(&log.history(&conversation, Some(received), LIMIT).unwrap()),
            ["sent"]
        );
    }

    #[test]
    fn deliveries_list_each_recipient_of_the_requested_messages() {
        let (_root, _state, mut log) = fixture();
        let recipients = [OTHER_SESSION, RECIPIENT].map(|session| MessageRecipient {
            session: session.into(),
            name: None,
            handle: None,
            space: None,
        });
        let mut record = |id| {
            log.record(&message(id, topic(TOPIC), ROUTE, SESSION), &recipients)
                .unwrap()
        };
        let first = record("first");
        let second = record("second");
        record("unrequested");
        let deliveries = log.deliveries(&[first, second]).unwrap();
        assert_eq!(
            deliveries
                .iter()
                .map(|delivery| (delivery.seq, delivery.recipient_session.as_str()))
                .collect::<Vec<_>>(),
            [
                (second, OTHER_SESSION),
                (second, RECIPIENT),
                (first, OTHER_SESSION),
                (first, RECIPIENT),
            ]
        );
        assert!(deliveries.iter().all(|delivery| delivery.status == PENDING));
        assert!(log.deliveries(&[]).unwrap().is_empty());
    }

    #[test]
    fn the_version_changes_with_each_write_from_any_connection() {
        let (_root, state, mut log) = fixture();
        let mut other = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        let initial = log.version().unwrap();
        assert_eq!(log.version().unwrap(), initial);
        log.record(&message("own", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        let own = log.version().unwrap();
        assert_ne!(own, initial);
        assert_eq!(other.version().unwrap(), own);
        log.record(&message("own", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        assert_eq!(log.version().unwrap(), own);
        other
            .record(
                &message("other", topic(TOPIC), OTHER_ROUTE, OTHER_SESSION),
                &[recipient()],
            )
            .unwrap();
        let remote = log.version().unwrap();
        assert_ne!(remote, own);
        assert_eq!(other.version().unwrap(), remote);
        other
            .record_receipt(OTHER_ROUTE, "other", RECIPIENT, QUEUED, None, NOW_MS)
            .unwrap();
        let receipt = log.version().unwrap();
        assert_ne!(receipt, remote);
        other
            .transition(OTHER_ROUTE, "other", &recipient(), DELIVERED, None, NOW_MS)
            .unwrap();
        let delivered = log.version().unwrap();
        assert_ne!(delivered, receipt);
        other
            .transition(
                OTHER_ROUTE,
                "other",
                &recipient(),
                HELD,
                Some(HOLD_REASON),
                NOW_MS,
            )
            .unwrap();
        let held = log.version().unwrap();
        assert_ne!(held, delivered);
        log.mark_seen(READER, OTHER_ROUTE, "other").unwrap();
        let seen = log.version().unwrap();
        assert_ne!(seen, held);
        other
            .record(
                &message("later", topic(TOPIC), OTHER_ROUTE, OTHER_SESSION),
                &[],
            )
            .unwrap();
        let later = log.version().unwrap();
        assert_ne!(later, seen);
        other.mark_seen(READER, OTHER_ROUTE, "later").unwrap();
        let seen_later = log.version().unwrap();
        assert_ne!(seen_later, later);
        other
            .prune(
                &Retention {
                    days: 0,
                    max_messages: 0,
                },
                NOW_MS,
            )
            .unwrap();
        let pruned = log.version().unwrap();
        assert_ne!(pruned, seen_later);
        assert_eq!(other.version().unwrap(), pruned);
        assert_eq!(log.prune(&retention(), NOW_MS).unwrap(), 0);
        assert_eq!(log.version().unwrap(), pruned);
    }

    #[test]
    fn unrelated_canonical_writes_do_not_change_the_history_version() {
        let (_root, state, mut log) = fixture();
        let other = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        log.record(&message("a", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        let version = log.version().unwrap();
        for database in [&log.database, &other.database] {
            database.global_state_set(TOPIC, &TEXT).unwrap();
            assert_eq!(log.version().unwrap(), version);
            assert_eq!(other.version().unwrap(), version);
            database.connection().execute(
                "INSERT INTO sessions (id, format_version, title, cwd, model, created_at, updated_at,
                    token_usage, metadata) VALUES (?1, 1, ?2, ?2, ?2, 0, 0, '{}', '{}')",
                params![SESSION_ID.as_slice(), SENDER_NAME],
            ).unwrap();
            assert_eq!(log.version().unwrap(), version);
            assert_eq!(other.version().unwrap(), version);
            for sql in [
                "UPDATE sessions SET title = title || '.'",
                "DELETE FROM sessions",
                "INSERT INTO decisions (ts, feature, question_set_id, question_set_version,
                    endpoint_kind, model, state, questions, latency_ms, mode, effect, meta)
                 VALUES (0, 'permission', 'permission', 'v1', 'local', 'model', '{}', '{}', 0, 'shadow', 'none', '{}')",
                "UPDATE decisions SET effect = 'advised'",
                "DELETE FROM decisions",
            ] {
                database.connection().execute(sql, []).unwrap();
                assert_eq!(log.version().unwrap(), version);
                assert_eq!(other.version().unwrap(), version);
            }
        }
    }

    #[test_case("UPDATE messages SET text = text || '.'"; "message_update")]
    #[test_case("DELETE FROM messages"; "message_delete")]
    #[test_case("UPDATE deliveries SET reason = status"; "delivery_update")]
    #[test_case("DELETE FROM deliveries"; "delivery_delete")]
    #[test_case("UPDATE cursors SET seq = seq + 1"; "cursor_update")]
    #[test_case("DELETE FROM cursors"; "cursor_delete")]
    fn history_revision_changes_only_when_messaging_mutations_commit(sql: &str) {
        let (_root, state, mut log) = fixture();
        let other = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        log.record(&message("a", topic(TOPIC), ROUTE, SESSION), &[recipient()])
            .unwrap();
        log.mark_seen(READER, ROUTE, "a").unwrap();
        let before = log.version().unwrap();
        let transaction = log.database.connection_mut().transaction().unwrap();
        transaction.execute(sql, []).unwrap();
        assert_eq!(other.version().unwrap(), before);
        transaction.rollback().unwrap();
        assert_eq!(log.version().unwrap(), before);
        assert_eq!(other.version().unwrap(), before);
        log.database.connection().execute(sql, []).unwrap();
        let after = log.version().unwrap();
        assert_ne!(after, before);
        assert_eq!(other.version().unwrap(), after);
    }

    #[test]
    fn pruning_keeps_each_topics_newest_message_until_the_count_bound() {
        let (_root, _state, mut log) = fixture();
        let old = NOW_MS - (RETENTION_DAYS + 1) * DAY_MS;
        for (id, audience, created_ms) in [
            ("old-ci", topic(TOPIC), old),
            ("newest-ci", topic(TOPIC), old),
            ("old-direct", MessageAudience::Direct, old),
            ("recent", MessageAudience::Broadcast, NOW_MS),
        ] {
            let mut stored = message(id, audience, ROUTE, SESSION);
            stored.created_ms = created_ms;
            log.record(&stored, &[recipient()]).unwrap();
        }
        assert_eq!(log.prune(&retention(), NOW_MS).unwrap(), 2);
        let remaining = |log: &MessageLog| {
            let mut statement = log
                .database
                .connection()
                .prepare("SELECT message_id FROM messages ORDER BY seq")
                .unwrap();
            statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(remaining(&log), ["newest-ci", "recent"]);
        let bound = Retention {
            days: RETENTION_DAYS,
            max_messages: 1,
        };
        assert_eq!(log.prune(&bound, NOW_MS).unwrap(), 1);
        assert_eq!(remaining(&log), ["recent"]);
        let deliveries: i64 = log
            .database
            .connection()
            .query_row("SELECT COUNT(*) FROM deliveries", [], |row| row.get(0))
            .unwrap();
        assert_eq!(deliveries, 1);
    }

    fn reference(seq: i64, id: &str) -> MessageRef {
        MessageRef {
            seq,
            sender_route: ROUTE.into(),
            message_id: id.into(),
        }
    }

    fn reply(id: &str, session: &str, root: &MessageRef, parent: &MessageRef) -> NewMessage {
        NewMessage {
            thread: Some(MessageThread {
                root: root.clone(),
                parent: parent.clone(),
            }),
            ..message(id, topic(TOPIC), ROUTE, session)
        }
    }

    fn record_root(log: &mut MessageLog, id: &str, session: &str) -> MessageRef {
        let seq = log
            .record(&message(id, topic(TOPIC), ROUTE, session), &[])
            .unwrap();
        reference(seq, id)
    }

    fn remaining(log: &MessageLog) -> Vec<String> {
        let mut statement = log
            .database
            .connection()
            .prepare("SELECT message_id FROM messages ORDER BY seq")
            .unwrap();
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn a_reply_records_its_root_and_immediate_parent() {
        let (_root, _state, mut log) = fixture();
        let root = record_root(&mut log, "root", SESSION);
        let first = reference(
            log.record(&reply("first", OTHER_SESSION, &root, &root), &[])
                .unwrap(),
            "first",
        );
        let second = reply("second", SESSION, &root, &first);
        let seq = log.record(&second, &[]).unwrap();
        let newest = log
            .history(&HistoryChannel::All, None, 1)
            .unwrap()
            .remove(0);
        assert_eq!((newest.seq, newest.message), (seq, second));
        let position = log.thread_of(ROUTE, "second").unwrap().unwrap();
        assert_eq!(
            (position.seq, position.audience, position.root.seq),
            (seq, topic(TOPIC), root.seq)
        );
        assert_eq!(position.root.replies, 2);
        let own = log.thread_of(ROUTE, "root").unwrap().unwrap();
        assert_eq!((own.seq, own.root.seq), (root.seq, root.seq));
        assert_eq!(log.thread_of(ROUTE, "missing").unwrap(), None);
    }

    #[test]
    fn a_reply_topic_event_names_its_root_and_parent() {
        let (_root, state, mut log) = fixture();
        let root = record_root(&mut log, "root", SESSION);
        log.record(&reply("first", OTHER_SESSION, &root, &root), &[])
            .unwrap();
        let events = MailEvents::open(&state)
            .unwrap()
            .after(0, usize::MAX)
            .unwrap();
        let threads: Vec<Value> = events
            .iter()
            .map(|event| {
                serde_json::from_str::<Value>(&event.event.body).unwrap()["thread"].clone()
            })
            .collect();
        let named = json!({"message": root.seq, "message_id": "root"});
        assert_eq!(
            threads,
            [Value::Null, json!({"root": named, "parent": named})]
        );
    }

    #[test]
    fn a_topic_event_names_only_a_sender_of_the_readers_space() {
        let (_root, state, mut log) = fixture();
        let events = MailEvents::open(&state).unwrap();
        let named = |space| {
            let (_, shown) = events.after_in(space, 0, LIMIT).unwrap();
            let bodies = shown.iter().map(|logged| {
                assert_eq!(logged.event.topic.as_deref(), Some(TOPIC));
                serde_json::from_str::<Value>(&logged.event.body).unwrap()
            });
            bodies
                .map(|body| body.get("sender").is_some())
                .collect::<Vec<_>>()
        };
        log.record(&message("general", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        log.record(&message("lost", topic(TOPIC), OTHER_ROUTE, SESSION), &[])
            .unwrap();
        log.database
            .connection()
            .execute("DELETE FROM messages WHERE message_id = 'lost'", [])
            .unwrap();
        assert_eq!(named(GENERAL), [true, true]);

        let spaces = log.database.spaces();
        let private = spaces.made(PRIVATE_NAME);
        spaces
            .share(ItemKind::Topic, TOPIC, private, Some(Access::Use), ACTOR)
            .unwrap();
        let mut sent = message("private", topic(TOPIC), ROUTE, SESSION);
        sent.sender.space = Some(private);
        log.record(&sent, &[]).unwrap();
        assert_eq!(named(GENERAL), [true, false, false]);
        assert_eq!(named(private), [false, false, true]);
    }

    #[test]
    fn a_thread_read_returns_the_root_and_its_replies() {
        let (_root, _state, mut log) = fixture();
        let root = record_root(&mut log, "root", SESSION);
        let other = record_root(&mut log, "other", OTHER_SESSION);
        let first = reference(
            log.record(&reply("a", OTHER_SESSION, &root, &root), &[])
                .unwrap(),
            "a",
        );
        log.record(&reply("elsewhere", SESSION, &other, &other), &[])
            .unwrap();
        let last = log
            .record(&reply("b", SESSION, &root, &first), &[])
            .unwrap();
        let thread = HistoryChannel::Thread(root.seq);
        assert_eq!(
            ids(&log.history(&thread, None, LIMIT).unwrap()),
            ["b", "a", "root"]
        );
        assert_eq!(
            ids(&log.history(&thread, Some(last), LIMIT).unwrap()),
            ["a", "root"]
        );
        let page = log
            .history(&HistoryChannel::Topics(vec![TOPIC.into()]), None, LIMIT)
            .unwrap();
        assert_eq!(ids(&page), ["other", "root"]);
        assert_eq!(
            page.iter().map(|root| root.replies).collect::<Vec<_>>(),
            [1, 2]
        );
    }

    #[test]
    fn catch_up_offers_only_thread_roots() {
        let (_root, _state, mut log) = fixture();
        let root = record_root(&mut log, "root", OTHER_SESSION);
        log.record(&reply("reply", OTHER_SESSION, &root, &root), &[])
            .unwrap();
        let everything = |_: &str| true;
        assert_eq!(
            ids(&log.unseen(READER, everything, LIMIT).unwrap()),
            ["root"]
        );
        log.mark_seen(READER, ROUTE, "reply").unwrap();
        assert_eq!(
            ids(&log.unseen(READER, everything, LIMIT).unwrap()),
            ["root"]
        );
        log.mark_seen(READER, ROUTE, "root").unwrap();
        log.record(&reply("later", OTHER_SESSION, &root, &root), &[])
            .unwrap();
        assert!(log.unseen(READER, everything, LIMIT).unwrap().is_empty());
    }

    #[test]
    fn retention_prunes_a_thread_by_its_newest_message() {
        let (_root, _state, mut log) = fixture();
        let old = NOW_MS - (RETENTION_DAYS + 1) * DAY_MS;
        let mut record = |id: &str, root: Option<&MessageRef>, created_ms: u64| {
            let mut stored = match root {
                Some(root) => reply(id, OTHER_SESSION, root, root),
                None => message(id, topic(TOPIC), ROUTE, SESSION),
            };
            stored.created_ms = created_ms;
            reference(log.record(&stored, &[recipient()]).unwrap(), id)
        };
        let stale = record("stale-root", None, old);
        record("stale-reply", Some(&stale), old);
        let revived = record("revived-root", None, old);
        record("fresh-reply", Some(&revived), NOW_MS);
        let newest = record("newest-root", None, old);
        record("newest-reply", Some(&newest), old);
        assert_eq!(log.prune(&retention(), NOW_MS).unwrap(), 2);
        assert_eq!(
            remaining(&log),
            ["revived-root", "fresh-reply", "newest-root", "newest-reply"]
        );
        let bound = Retention {
            days: RETENTION_DAYS,
            max_messages: 1,
        };
        assert_eq!(log.prune(&bound, NOW_MS).unwrap(), 2);
        assert_eq!(remaining(&log), ["newest-root", "newest-reply"]);
    }

    #[test]
    fn a_reply_outside_a_topic_thread_is_refused() {
        let (_root, _state, mut log) = fixture();
        let root = record_root(&mut log, "root", SESSION);
        let direct = reference(
            log.record(
                &message("direct", MessageAudience::Direct, ROUTE, SESSION),
                &[recipient()],
            )
            .unwrap(),
            "direct",
        );
        let mut elsewhere = reply("elsewhere", SESSION, &root, &root);
        elsewhere.audience = topic(OTHER_TOPIC);
        for refused in [reply("orphan", SESSION, &direct, &direct), elsewhere] {
            assert!(matches!(
                log.record(&refused, &[]),
                Err(MessageLogError::UnknownThread)
            ));
        }
        assert_eq!(remaining(&log), ["root", "direct"]);
    }

    #[test]
    fn a_full_thread_refuses_another_reply() {
        let (_root, _state, mut log) = fixture();
        let root = record_root(&mut log, "root", SESSION);
        for index in 0..MAX_THREAD_REPLIES {
            log.record(&reply(&index.to_string(), SESSION, &root, &root), &[])
                .unwrap();
        }
        assert!(matches!(
            log.record(&reply("over", SESSION, &root, &root), &[]),
            Err(MessageLogError::ThreadFull)
        ));
        assert_eq!(
            log.thread_of(ROUTE, "root").unwrap().unwrap().root.replies,
            MAX_THREAD_REPLIES
        );
    }

    #[test]
    fn two_connections_share_one_history() {
        let (_root, state, mut first) = fixture();
        let mut second = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        first
            .record(&message("a", topic(TOPIC), ROUTE, SESSION), &[])
            .unwrap();
        second
            .record(&message("b", topic(TOPIC), OTHER_ROUTE, OTHER_SESSION), &[])
            .unwrap();
        let ci = HistoryChannel::Topics(vec![TOPIC.into()]);
        assert_eq!(ids(&first.history(&ci, None, LIMIT).unwrap()), ["b", "a"]);
        assert_eq!(ids(&second.history(&ci, None, LIMIT).unwrap()), ["b", "a"]);
    }
}
