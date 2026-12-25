//! Commissions: one agent's structured request of another, with its
//! approval, deadline, chain position and outcome. Each commission runs on
//! one work item in the internal commission group, so claiming, leases and
//! attempts are the groups' own. Every transition changes the commission and
//! its item in one transaction and appends a mail event in it, and every
//! transition but the lease holder's checks the revision the caller saw.

use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::groups::{
    self, COMMISSION_GROUP, Current, LEASE_MS, WorkOutcome, WorkState, Worker, apply_outcome,
    check_lease, lease_item, recover_expired, renew, work_name,
};
use super::{
    DELIVERY_COLUMNS, DeliveryRecord, MESSAGE_COLUMNS, MessageAudience, MessageLog,
    MessageLogError, MessageRecipient, NewMessage, StoredMessage, THREAD_JOINS, delivery_record,
    insert_deliveries, insert_message, json_list, sql_ms, stored_message,
};
use crate::agents::agent_id;
use crate::chains::{ChainStamp, chain_stamp};
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::{AgentId, CommissionId};
use crate::mail_events::{self, EventKind, NewMailEvent};
use crate::sessions::{SessionDatabase, SessionError, deserialize_json, from_i64, from_i64_usize};

/// Schema 58.
pub(crate) const TABLE: &str = r#"
CREATE TABLE commissions (
    commission_id   TEXT PRIMARY KEY,
    requester_id    TEXT NOT NULL,
    requester_route TEXT NOT NULL,
    assignee_id     TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    digest          BLOB NOT NULL CHECK (length(digest) = 32),
    state           TEXT NOT NULL CHECK (state IN ('requested', 'accepted', 'in_progress',
        'completed', 'failed', 'declined', 'cancelled')),
    approval        TEXT NOT NULL CHECK (approval IN ('none', 'pending', 'approved', 'rejected')),
    deadline_ms     INTEGER,
    chain_id        TEXT,
    hop             INTEGER CHECK (hop >= 0),
    result          TEXT,
    evidence        TEXT NOT NULL,
    reason          TEXT,
    progress        TEXT,
    revision        INTEGER NOT NULL CHECK (revision >= 1),
    mail_row        INTEGER,
    held_mail       TEXT,
    outcome_due     INTEGER NOT NULL DEFAULT 0 CHECK (outcome_due IN (0, 1)),
    work_id         INTEGER REFERENCES group_work(id) ON DELETE SET NULL,
    live_route      TEXT,
    live_session    TEXT,
    live_node       TEXT,
    live_generation TEXT,
    live_attempt    INTEGER CHECK (live_attempt >= 1),
    claimed_ms      INTEGER,
    finished_ms     INTEGER,
    dismissed_ms    INTEGER,
    created_ms      INTEGER NOT NULL,
    updated_ms      INTEGER NOT NULL,
    UNIQUE (requester_id, idempotency_key),
    CHECK ((chain_id IS NULL) = (hop IS NULL)),
    CHECK ((claimed_ms IS NULL) = (live_route IS NULL)
        AND (claimed_ms IS NULL) = (live_session IS NULL)
        AND (claimed_ms IS NULL) = (live_node IS NULL)
        AND (claimed_ms IS NULL) = (live_generation IS NULL)
        AND (claimed_ms IS NULL) = (live_attempt IS NULL)),
    CHECK (finished_ms IS NULL OR claimed_ms IS NOT NULL),
    CHECK (held_mail IS NULL OR approval = 'pending')
) STRICT, WITHOUT ROWID;
CREATE INDEX commissions_assignee ON commissions(assignee_id, state);
CREATE INDEX commissions_work ON commissions(work_id) WHERE work_id IS NOT NULL;
CREATE INDEX commissions_deadline ON commissions(deadline_ms) WHERE deadline_ms IS NOT NULL
    AND state IN ('requested', 'accepted', 'in_progress');
CREATE INDEX commissions_updated ON commissions(updated_ms);
CREATE INDEX commissions_outcome_due ON commissions(updated_ms) WHERE outcome_due = 1;
CREATE INDEX commissions_undismissed ON commissions(commission_id)
    WHERE state IN ('failed', 'declined') AND approval <> 'rejected' AND dismissed_ms IS NULL;
CREATE TABLE commission_notes (
    commission_id TEXT NOT NULL REFERENCES commissions(commission_id) ON DELETE CASCADE,
    seq           INTEGER NOT NULL CHECK (seq >= 1),
    kind          TEXT NOT NULL CHECK (kind IN ('progress', 'question', 'blocked', 'guidance')),
    author        TEXT,
    body          TEXT NOT NULL,
    message_id    TEXT NOT NULL,
    interrupt     INTEGER NOT NULL DEFAULT 0 CHECK (interrupt IN (0, 1)),
    created_ms    INTEGER NOT NULL,
    PRIMARY KEY (commission_id, seq),
    CHECK (author IS NOT NULL OR kind = 'guidance'),
    CHECK (interrupt = 0 OR kind = 'guidance')
) STRICT, WITHOUT ROWID;
"#;

/// Schema 65: what the hub answered each request, and the key, digest and answer of each
/// finished commission pruning dropped, so a repeat of its request still answers as the first.
pub(crate) const ANSWER_SCHEMA: &str = r#"
ALTER TABLE commissions ADD COLUMN answer TEXT;
CREATE TABLE commission_keys (
    requester_id    TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    digest          BLOB NOT NULL CHECK (length(digest) = 32),
    answer          TEXT,
    pruned_ms       INTEGER NOT NULL,
    PRIMARY KEY (requester_id, idempotency_key)
) STRICT, WITHOUT ROWID;
CREATE INDEX commission_keys_pruned ON commission_keys(pruned_ms);
"#;

pub const MAX_KEY_BYTES: usize = 128;
pub const MAX_ROUTE_BYTES: usize = 512;
pub const MAX_RESULT_BYTES: usize = 4 * 1024;
pub const MAX_EVIDENCE_REFS: usize = 16;
pub const MAX_EVIDENCE_REF_BYTES: usize = 1024;
pub const MAX_REASON_BYTES: usize = 1024;
pub const MAX_REPORT_BYTES: usize = 2 * 1024;
/// Reports one commission takes, in all and in any minute.
pub const MAX_REPORTS: usize = 32;
pub const MAX_REPORTS_PER_MINUTE: usize = 4;
/// The most recent notes a shown commission carries.
pub const MAX_SHOWN_NOTES: usize = 8;
pub const REPORTS_EXHAUSTED: &str =
    "Report capacity exhausted: complete the commission with a concise result";
pub const REPORTS_TOO_FAST: &str =
    "A commission takes at most 4 reports a minute: wait, or complete it with a concise result";
pub const MAX_GUIDANCE_BYTES: usize = 4 * 1024;
/// Guidance a requester sends one commission, in all and in any minute.
pub const MAX_GUIDANCE: usize = 32;
pub const MAX_GUIDANCE_PER_MINUTE: usize = 2;
/// Guidance the hub's owner sends one commission in any minute.
pub const MAX_OWNER_GUIDANCE_PER_MINUTE: usize = 6;
pub const GUIDANCE_EXHAUSTED: &str =
    "This commission took all the guidance it takes: cancel it and request a new one";
pub const GUIDANCE_TOO_FAST: &str =
    "Guidance on this commission comes too fast: wait a minute and send it again";
pub const LONG_GUIDANCE: &str = "guidance is too long";
/// Guidance from the requester its assignee has yet to read, at most.
pub const MAX_UNREAD_GUIDANCE: usize = 8;
pub const GUIDANCE_UNREAD: &str = "The assignee has not read 8 pieces of guidance on this \
     commission yet: wait until it reads them";
pub const INTERRUPT_UNREAD: &str = "An interrupt on this commission waits unread: send plain \
     guidance, or wait until the assignee reads it";
/// Commissions not yet finished, across every agent.
pub const MAX_OPEN_COMMISSIONS: usize = 1_000;
pub const MAX_OPEN_PER_ASSIGNEE: usize = 100;
/// Finished commissions kept, and for how long.
pub const MAX_FINISHED_COMMISSIONS: usize = 10_000;
pub const COMMISSION_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Keys of pruned commissions kept, the most recently pruned first.
pub const MAX_PRUNED_KEYS: usize = 50_000;
/// Commissions one [`Commissions::expire`] call fails, oldest deadline first.
pub const MAX_EXPIRED_PER_SWEEP: usize = 256;
/// The most commissions one [`Commissions::list`] page holds.
pub const MAX_COMMISSION_PAGE: usize = 200;
/// Why a commission past its deadline failed.
pub const DEADLINE_EXCEEDED: &str = "deadline_exceeded";
pub const REQUEST_EXPIRED: &str = "The request expired before its assignee took it";
pub const REQUEST_UNDELIVERED: &str = "The request could not be delivered to its assignee";

const AWAITING_ACCEPTANCE: &str = "Awaiting acceptance";
const ATTEMPT_CANCELLED: &str = "cancelled";
const OPEN_STATES: &str = "('requested', 'accepted', 'in_progress')";
/// A commission that failed, or that its assignee declined, waits in the
/// owner's inbox until dismissed. The owner's own rejection does not.
const UNDISMISSED_FAILURE: &str = "c.state IN ('failed', 'declined') AND c.approval <> 'rejected' \
     AND c.dismissed_ms IS NULL";
const COMMISSION_COLUMNS: &str = "c.commission_id, c.requester_id, c.requester_route, \
     c.assignee_id, c.idempotency_key, c.state, c.approval, c.deadline_ms, c.chain_id, c.hop, \
     c.result, c.evidence, c.reason, c.progress, c.revision, c.mail_row, w.name, c.created_ms, \
     c.updated_ms, c.live_route, c.live_session, c.live_node, c.live_generation, c.live_attempt, \
     c.claimed_ms, c.finished_ms";
/// How many columns [`COMMISSION_COLUMNS`] selects.
const COMMISSION_FIELDS: usize = 26;
const COMMISSION_FROM: &str = "FROM commissions c LEFT JOIN group_work w ON w.id = c.work_id";
const LISTED_FROM: &str = "FROM commissions c LEFT JOIN group_work w ON w.id = c.work_id \
     LEFT JOIN messages m ON m.seq = w.seq";
const STATE_FIELD: &str = "commissions.state";
const APPROVAL_FIELD: &str = "commissions.approval";
const EVIDENCE_FIELD: &str = "commissions.evidence";
const TIME_FIELD: &str = "commission time";
const COUNT_FIELD: &str = "commission count";
const ID_FIELD: &str = "commissions.commission_id";
const NOT_DIRECT: &str = "a commission request is a direct message";
const EMPTY_KEY: &str = "idempotency key is empty";
const LONG_KEY: &str = "idempotency key is too long";
const LONG_ROUTE: &str = "requester route is too long";
const LONG_RESULT: &str = "result is too long";
const TOO_MUCH_EVIDENCE: &str = "evidence holds at most 16 references";
const LONG_EVIDENCE: &str = "an evidence reference is too long";
const LONG_REASON: &str = "reason is too long";
const NO_HELD_MAIL: &str = "no request mail is held";
pub const LONG_REPORT: &str = "report is too long";
const KIND_FIELD: &str = "commission_notes.kind";
const REPORT_WINDOW_MS: u64 = 60_000;
const NOTE_COLUMNS: &str = "seq, kind, author, body, message_id, interrupt, created_ms";
/// Delivery statuses of mail the hub or the recipient still holds unread.
const UNREAD_STATUSES: &str = "('pending', 'queued', 'held', 'unknown')";
/// The requests that never reached their assignee, as the hub gave up on
/// their mail, each with ?2 or ?3 and why. One past its deadline ?1 fails
/// for that.
const LOST_REQUESTS: &str = "SELECT c.commission_id,
         CASE o.outcome WHEN 'expired' THEN ?2 ELSE ?3 END || coalesce(': ' || o.reason, '')
     FROM mail_outcomes o JOIN commissions c ON c.commission_id = CASE
         WHEN NOT json_valid(o.delivery) THEN NULL
         WHEN json_extract(o.delivery, '$.commission.guidance') IS NULL
         THEN json_extract(o.delivery, '$.commission.id') END
     WHERE o.outcome IN ('expired', 'dead_lettered') AND c.state = 'requested'
         AND (c.deadline_ms IS NULL OR c.deadline_ms > ?1)
     GROUP BY c.commission_id";
/// Delivery statuses of mail the recipient's conversation took in.
const READ_STATUSES: &str = "('delivered', 'consumed')";
const HOLDER_QUERY: &str = "SELECT c.commission_id, w.owner_route FROM commissions c
     JOIN group_work w ON w.id = c.work_id WHERE w.state = 'leased'";

// `requested` until the assignee accepts or declines it; `accepted` while its
// item waits to be claimed; `in_progress` while the assignee holds the lease.
text_enum! {
    CommissionState as "commission state" {
        Requested = "requested",
        Accepted = "accepted",
        InProgress = "in_progress",
        Completed = "completed",
        Failed = "failed",
        Declined = "declined",
        Cancelled = "cancelled",
    }
}

impl CommissionState {
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Declined | Self::Cancelled
        )
    }
}

// Whether the owner must approve the request before the assignee may accept
// it. Approval is never acceptance.
text_enum! {
    Approval as "commission approval" {
        None = "none",
        Pending = "pending",
        Approved = "approved",
        Rejected = "rejected",
    }
}

// What an assignee's report to the requester is: how the work goes, a
// question it needs answered, or what stops it.
text_enum! {
    ReportKind as "commission report kind" {
        Progress = "progress",
        Question = "question",
        Blocked = "blocked",
    }
}

// What a note on a commission is: one of the assignee's reports, or
// guidance its requester or the hub's owner sent the assignee.
text_enum! {
    NoteKind as "commission note kind" {
        Progress = "progress",
        Question = "question",
        Blocked = "blocked",
        Guidance = "guidance",
    }
}

impl From<ReportKind> for NoteKind {
    fn from(kind: ReportKind) -> Self {
        match kind {
            ReportKind::Progress => Self::Progress,
            ReportKind::Question => Self::Question,
            ReportKind::Blocked => Self::Blocked,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CommissionError {
    #[error(transparent)]
    Log(#[from] MessageLogError),
    #[error("invalid commission: {0}")]
    Invalid(&'static str),
    #[error("no commission {0}")]
    Unknown(CommissionId),
    #[error("commission revision {current} is current, not {expected}")]
    RevisionConflict { expected: u32, current: u32 },
    #[error("commission is {state}, so it cannot be {action}")]
    WrongState {
        state: CommissionState,
        action: &'static str,
    },
    #[error("only the assignee may do this")]
    NotAssignee,
    #[error("the owner has not approved this commission yet")]
    ApprovalPending,
    #[error("the idempotency key was used for another request")]
    IdempotencyMismatch,
    #[error("{maximum} commissions are open already")]
    TooManyOpen { maximum: usize },
    #[error("{REPORTS_EXHAUSTED}")]
    ReportsExhausted,
    #[error("{REPORTS_TOO_FAST}")]
    ReportsTooFast,
    #[error("only the requester may do this")]
    NotRequester,
    #[error("{GUIDANCE_EXHAUSTED}")]
    GuidanceExhausted,
    #[error("{GUIDANCE_TOO_FAST}")]
    GuidanceTooFast,
    #[error("{GUIDANCE_UNREAD}")]
    GuidanceUnread,
    #[error("{INTERRUPT_UNREAD}")]
    InterruptUnread,
    #[error("the request mail held for approval cannot be sent: {0}")]
    HeldMail(String),
}

impl From<rusqlite::Error> for CommissionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Log(error.into())
    }
}

impl From<SessionError> for CommissionError {
    fn from(error: SessionError) -> Self {
        Self::Log(error.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commission {
    pub id: CommissionId,
    pub requester: AgentId,
    /// The route the request came from, which outcomes are mailed back to.
    pub requester_route: String,
    pub assignee: AgentId,
    pub key: String,
    pub state: CommissionState,
    pub approval: Approval,
    pub deadline_ms: Option<u64>,
    pub chain: Option<ChainStamp>,
    pub result: Option<String>,
    pub evidence: Vec<String>,
    pub reason: Option<String>,
    /// The assignee's latest progress report.
    pub progress: Option<String>,
    pub revision: u32,
    /// The hub queue row of the request mail.
    pub mail_row: Option<i64>,
    /// The work item the commission runs on, until message retention drops it.
    pub work: Option<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
    /// Where its latest attempt ran, once one was claimed. Boxed, since most
    /// commissions shown have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<Box<CommissionLive>>,
}

/// Where an attempt at a commission runs, which an owner's live view opens:
/// the session that claimed it, on which node, and when. Never the lease
/// token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommissionLive {
    /// The route of the registration that claimed it.
    pub route: String,
    pub session: String,
    pub node: String,
    pub generation: String,
    pub attempt: u32,
    pub claimed_ms: u64,
    /// When the attempt ended: settled, lapsed or taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<u64>,
}

/// Where the worker claiming a commission runs, beside its route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub node: String,
    pub generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCommission {
    pub requester: AgentId,
    pub requester_route: String,
    pub assignee: AgentId,
    pub key: String,
    /// The assignee as the requester named it, which a repeat of the request names again.
    pub target: String,
    /// The request as history records it, a direct message to `recipient`, the assignee.
    pub request: NewMessage,
    pub recipient: MessageRecipient,
    pub deadline_ms: Option<u64>,
    /// The request mail, serialized, when the owner must approve the
    /// request before it goes out. The hub keeps it until then.
    pub held_mail: Option<String>,
    pub chain: Option<ChainStamp>,
    pub mail_row: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requested {
    Created(Box<Commission>),
    /// The requester sent the same request under the same key before.
    Replayed(Box<Replay>),
}

/// What a repeated request finds of the first: all of it while the first commission is kept,
/// and only `answer`, what the hub answered it once the hub stored that, after pruning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replay {
    Kept(Box<KeptRequest>),
    Pruned { answer: Option<String> },
}

/// A kept first request: its commission, its request mail and what became of that mail, and
/// `answer` once the hub stored it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptRequest {
    pub commission: Commission,
    pub request: Option<StoredMessage>,
    pub delivery: Option<DeliveryRecord>,
    pub answer: Option<String>,
}

/// Which commissions [`Commissions::list`] answers. Every filter left
/// `None` matches all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommissionQuery {
    pub state: Option<CommissionState>,
    pub approval: Option<Approval>,
    /// The agent that requested the commission or is assigned it.
    pub agent: Option<AgentId>,
    /// The agent that requested the commission.
    pub requester: Option<AgentId>,
    /// The `next` of the page before.
    pub before: Option<CommissionId>,
    /// Clamped to `1..=MAX_COMMISSION_PAGE`.
    pub limit: usize,
}

/// A listed commission with the text of its request, until message
/// retention drops it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedCommission {
    #[serde(flatten)]
    pub commission: Commission,
    pub text: Option<String>,
    /// Its latest reports, oldest first, when shown on its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<CommissionNote>,
}

/// A report the assignee sent the requester while it held the lease, or
/// guidance the assignee was sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommissionNote {
    pub seq: u32,
    pub kind: NoteKind,
    /// The agent that wrote it; none for the hub's owner.
    pub author: Option<AgentId>,
    pub body: String,
    /// The mail that carried it.
    pub message_id: String,
    /// Guidance that stops the step the assignee works on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupt: bool,
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReport {
    pub kind: ReportKind,
    pub author: AgentId,
    pub body: String,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGuidance {
    /// The requester, or none for the hub's owner.
    pub author: Option<AgentId>,
    pub body: String,
    /// The route the hub mails all guidance on the commission from, whose
    /// deliveries tell which the assignee has read.
    pub route: String,
    pub message_id: String,
    pub interrupt: bool,
}

/// Newest first. `next` continues after the last commission when more follow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommissionPage {
    pub commissions: Vec<ListedCommission>,
    pub next: Option<CommissionId>,
}

/// A commission the assignee claimed, and the token its lease needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    pub commission: Commission,
    pub token: String,
    pub lease_until_ms: u64,
}

/// The commissions of a [`MessageLog`]'s database, whose writer they share.
/// Synchronous operations; callers must keep database work off async executors.
pub struct Commissions<'a> {
    database: &'a mut SessionDatabase,
}

impl MessageLog {
    pub fn commissions(&mut self) -> Commissions<'_> {
        Commissions {
            database: &mut self.database,
        }
    }
}

impl Commissions<'_> {
    pub fn commission(&self, id: &CommissionId) -> Result<Option<Commission>, CommissionError> {
        Ok(commission_on(self.database.connection(), id)?)
    }

    /// Up to `limit` commissions `agent` requested or is assigned, most
    /// recently changed first.
    pub fn of_agent(
        &self,
        agent: &AgentId,
        limit: usize,
    ) -> Result<Vec<Commission>, CommissionError> {
        let mut statement = self.database.connection().prepare(&format!(
            "SELECT {COMMISSION_COLUMNS} {COMMISSION_FROM}
             WHERE c.requester_id = ?1 OR c.assignee_id = ?1
             ORDER BY c.updated_ms DESC, c.commission_id DESC LIMIT ?2"
        ))?;
        let rows = statement.query_map(
            params![agent.to_string(), i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| Ok(commission_row(row)),
        )?;
        let mut commissions = Vec::new();
        for row in rows {
            commissions.push(row??);
        }
        Ok(commissions)
    }

    /// `id` with the text of its request and its latest notes.
    pub fn listed(&self, id: &CommissionId) -> Result<Option<ListedCommission>, CommissionError> {
        let Some(mut listed) = self
            .database
            .connection()
            .query_row(
                &format!(
                    "SELECT {COMMISSION_COLUMNS}, m.text {LISTED_FROM} WHERE c.commission_id = ?1"
                ),
                [id.to_string()],
                |row| Ok(listed_row(row)),
            )
            .optional()?
            .transpose()?
        else {
            return Ok(None);
        };
        listed.notes = self.notes(id, MAX_SHOWN_NOTES)?;
        Ok(Some(listed))
    }

    /// The latest `limit` reports on `id`, oldest first.
    pub fn notes(
        &self,
        id: &CommissionId,
        limit: usize,
    ) -> Result<Vec<CommissionNote>, CommissionError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {NOTE_COLUMNS} FROM commission_notes WHERE commission_id = ?1
             ORDER BY seq DESC LIMIT ?2"
        ))?;
        let rows = statement.query_map(
            params![id.to_string(), i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| Ok(note_row(row)),
        )?;
        let mut notes = Vec::new();
        for row in rows {
            notes.push(row??);
        }
        notes.reverse();
        Ok(notes)
    }

    /// How much guidance on commission `id`, mailed from `route`, its
    /// assignee's conversation has not taken in.
    pub fn unread_guidance(&self, id: &CommissionId, route: &str) -> Result<u32, CommissionError> {
        Ok(self.database.connection().query_row(
            &format!(
                "SELECT count(*) FROM commission_notes n
                 WHERE n.commission_id = ?1 AND n.kind = ?3 AND NOT EXISTS (
                     SELECT 1 FROM messages m JOIN deliveries d ON d.seq = m.seq
                     WHERE m.sender_route = ?2 AND m.message_id = n.message_id
                         AND d.status IN {READ_STATUSES})"
            ),
            params![id.to_string(), route, NoteKind::Guidance.as_str()],
            |row| row.get(0),
        )?)
    }

    /// Up to `limit` finished commissions whose outcome the hub has yet to
    /// mail their requesters, longest finished first.
    pub fn due_outcomes(&self, limit: usize) -> Result<Vec<Commission>, CommissionError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {COMMISSION_COLUMNS} {COMMISSION_FROM}
             WHERE c.outcome_due = 1 ORDER BY c.updated_ms LIMIT ?1"
        ))?;
        let rows = statement.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok(commission_row(row))
        })?;
        let mut due = Vec::new();
        for row in rows {
            due.push(row??);
        }
        Ok(due)
    }

    /// Records that the requester of `id` was mailed its outcome.
    pub fn outcome_mailed(&self, id: &CommissionId) -> Result<(), CommissionError> {
        self.database.connection().execute(
            "UPDATE commissions SET outcome_due = 0 WHERE commission_id = ?1",
            [id.to_string()],
        )?;
        Ok(())
    }

    /// The commissions `query` matches, most recently requested first.
    pub fn list(&self, query: &CommissionQuery) -> Result<CommissionPage, CommissionError> {
        let limit = query.limit.clamp(1, MAX_COMMISSION_PAGE);
        let mut statement = self.database.connection().prepare(&format!(
            "SELECT {COMMISSION_COLUMNS}, m.text {LISTED_FROM}
             WHERE (?1 IS NULL OR c.state = ?1) AND (?2 IS NULL OR c.approval = ?2)
                 AND (?3 IS NULL OR c.requester_id = ?3 OR c.assignee_id = ?3)
                 AND (?4 IS NULL OR c.commission_id < ?4)
                 AND (?6 IS NULL OR c.requester_id = ?6)
             ORDER BY c.commission_id DESC LIMIT ?5"
        ))?;
        let rows = statement.query_map(
            params![
                query.state.map(CommissionState::as_str),
                query.approval.map(Approval::as_str),
                query.agent.map(|agent| agent.to_string()),
                query.before.map(|id| id.to_string()),
                i64::try_from(limit + 1).unwrap_or(i64::MAX),
                query.requester.map(|agent| agent.to_string()),
            ],
            |row| Ok(listed_row(row)),
        )?;
        let mut commissions = Vec::new();
        for row in rows {
            commissions.push(row??);
        }
        let next = (commissions.len() > limit).then(|| {
            commissions.truncate(limit);
            commissions[limit - 1].commission.id
        });
        Ok(CommissionPage { commissions, next })
    }

    /// How many commissions are in `state` under `approval`.
    pub fn count(
        &self,
        state: CommissionState,
        approval: Approval,
    ) -> Result<usize, CommissionError> {
        let count: i64 = self.database.connection().query_row(
            "SELECT count(*) FROM commissions WHERE state = ?1 AND approval = ?2",
            params![state.as_str(), approval.as_str()],
            |row| row.get(0),
        )?;
        Ok(from_i64_usize(count, COUNT_FIELD)?)
    }

    /// Up to `limit` commissions that failed or that their assignee
    /// declined, which the owner has not dismissed, newest first, and how
    /// many there are in all.
    pub fn undismissed_failures(
        &self,
        limit: usize,
    ) -> Result<(Vec<ListedCommission>, usize), CommissionError> {
        let connection = self.database.connection();
        let mut statement = connection.prepare(&format!(
            "SELECT {COMMISSION_COLUMNS}, m.text {LISTED_FROM} WHERE {UNDISMISSED_FAILURE}
             ORDER BY c.commission_id DESC LIMIT ?1"
        ))?;
        let rows = statement.query_map(
            [i64::try_from(limit.clamp(1, MAX_COMMISSION_PAGE)).unwrap_or(i64::MAX)],
            |row| Ok(listed_row(row)),
        )?;
        let mut failures = Vec::new();
        for row in rows {
            failures.push(row??);
        }
        let total: i64 = connection.query_row(
            &format!("SELECT count(*) FROM commissions c WHERE {UNDISMISSED_FAILURE}"),
            [],
            |row| row.get(0),
        )?;
        Ok((failures, from_i64_usize(total, COUNT_FIELD)?))
    }

    /// Takes the failed or declined commission `id` out of the owner's
    /// inbox, answering whether it waited there.
    pub fn dismiss(&self, id: &CommissionId, now_ms: u64) -> Result<bool, CommissionError> {
        Ok(self.database.connection().execute(
            &format!(
                "UPDATE commissions AS c SET dismissed_ms = ?2
                 WHERE c.commission_id = ?1 AND {UNDISMISSED_FAILURE}"
            ),
            params![id.to_string(), sql_ms(now_ms)?],
        )? > 0)
    }

    /// The earliest deadline of an unfinished commission.
    pub fn next_deadline(&self) -> Result<Option<u64>, CommissionError> {
        let earliest: Option<i64> = self.database.connection().query_row(
            &format!(
                "SELECT min(deadline_ms) FROM commissions
                 WHERE deadline_ms IS NOT NULL AND state IN {OPEN_STATES}"
            ),
            [],
            |row| row.get(0),
        )?;
        Ok(earliest.map(|ms| from_i64(ms, TIME_FIELD)).transpose()?)
    }

    /// The route whose lease on `id` is live, if one is.
    pub fn holder(&self, id: &CommissionId) -> Result<Option<String>, CommissionError> {
        Ok(self
            .database
            .connection()
            .query_row(
                &format!("{HOLDER_QUERY} AND c.commission_id = ?1"),
                [id.to_string()],
                |row| row.get::<_, Option<String>>(1),
            )
            .optional()?
            .flatten())
    }

    /// The commissions whose deadline passed by `now_ms` while a lease on
    /// them was live, with the routes holding them.
    pub fn overdue_holders(
        &self,
        now_ms: u64,
    ) -> Result<Vec<(CommissionId, String)>, CommissionError> {
        let mut statement = self.database.connection().prepare(&format!(
            "{HOLDER_QUERY} AND c.deadline_ms IS NOT NULL AND c.deadline_ms <= ?1
                 AND c.state IN {OPEN_STATES}"
        ))?;
        let rows = statement.query_map([sql_ms(now_ms)?], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut holders = Vec::new();
        for row in rows {
            if let (id, Some(route)) = row? {
                holders.push((parse_id(&id)?, route));
            }
        }
        Ok(holders)
    }

    /// The first commission `requester` requested under `key`, when that request had the
    /// [`request_digest`] `digest`; another request under the key refuses.
    pub fn replay(
        &self,
        requester: &AgentId,
        key: &str,
        digest: &[u8],
    ) -> Result<Option<Replay>, CommissionError> {
        replay_on(self.database.connection(), requester, key, digest)
    }

    /// Records a request with its paused work item and, unless the owner holds its mail, the
    /// pending delivery of that mail. The same key with the same request answers the first
    /// commission; another request refuses.
    pub fn request(
        &mut self,
        new: &NewCommission,
        now_ms: u64,
    ) -> Result<Requested, CommissionError> {
        validate_request(new)?;
        let digest = request_digest(&new.target, &new.request.text, new.deadline_ms);
        let now = sql_ms(now_ms)?;
        let transaction = self.immediate()?;
        if let Some(replay) = replay_on(&transaction, &new.requester, &new.key, &digest)? {
            return Ok(Requested::Replayed(Box::new(replay)));
        }
        check_open(&transaction, &new.assignee)?;
        let (seq, ..) = insert_message(&transaction, &new.request, None, 0)?;
        if new.held_mail.is_none() {
            let node = assignee_node(&transaction, &new.assignee)?;
            insert_deliveries(
                &transaction,
                seq,
                [(&new.recipient, node.as_deref())],
                sql_ms(new.request.created_ms)?,
            )?;
        }
        let group: i64 = transaction.query_row(
            "SELECT id FROM work_groups WHERE name = ?1 AND internal = 1",
            [COMMISSION_GROUP],
            |row| row.get(0),
        )?;
        let name = work_name(&transaction, group, seq)?;
        let work: i64 = transaction.query_row(
            "INSERT INTO group_work (group_id, seq, name, state, attempts, available_ms, reason,
                created_ms, updated_ms, chain_id, hop)
             VALUES (?1, ?2, ?3, 'paused', 0, ?4, ?5, ?4, ?4, ?6, ?7) RETURNING id",
            params![
                group,
                seq,
                name,
                now,
                AWAITING_ACCEPTANCE,
                new.chain.as_ref().map(|chain| chain.chain_id.as_str()),
                new.chain.as_ref().map(|chain| chain.hop),
            ],
            |row| row.get(0),
        )?;
        let id = CommissionId::generate();
        let approval = if new.held_mail.is_some() {
            Approval::Pending
        } else {
            Approval::None
        };
        transaction.execute(
            "INSERT INTO commissions (commission_id, requester_id, requester_route, assignee_id,
                idempotency_key, digest, state, approval, deadline_ms, chain_id, hop, evidence,
                revision, mail_row, work_id, created_ms, updated_ms, held_mail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'requested', ?7, ?8, ?9, ?10, '[]', 1, ?11, ?12,
                ?13, ?13, ?14)",
            params![
                id.to_string(),
                new.requester.to_string(),
                new.requester_route,
                new.assignee.to_string(),
                new.key,
                digest,
                approval.as_str(),
                new.deadline_ms.map(sql_ms).transpose()?,
                new.chain.as_ref().map(|chain| chain.chain_id.as_str()),
                new.chain.as_ref().map(|chain| chain.hop),
                new.mail_row,
                work,
                now,
                new.held_mail,
            ],
        )?;
        let commission = commission_on(&transaction, &id)?.ok_or(CommissionError::Unknown(id))?;
        record_event(&transaction, &commission)?;
        transaction.commit()?;
        Ok(Requested::Created(Box::new(commission)))
    }

    /// Keeps `answer`, what the hub answered the request of `id`, for repeats of the request,
    /// unless an answer is kept already, and returns the answer kept.
    pub fn answered(&mut self, id: &CommissionId, answer: &str) -> Result<String, CommissionError> {
        self.database
            .connection()
            .query_row(
                "UPDATE commissions SET answer = coalesce(answer, ?2) WHERE commission_id = ?1
                 RETURNING answer",
                params![id.to_string(), answer],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(CommissionError::Unknown(*id))
    }

    /// The owner's approval of a request that needs it, with what `release` read of the request
    /// mail it held. The recipient `release` names gets that mail's pending delivery in the same
    /// transaction, so an approved request is never left unmailed. A held mail that is missing,
    /// or that `release` cannot read, leaves the request awaiting approval.
    pub fn approve<T>(
        &mut self,
        id: &CommissionId,
        expected: u32,
        now_ms: u64,
        release: impl FnOnce(&str) -> Result<(MessageRecipient, T), String>,
    ) -> Result<(Commission, T), CommissionError> {
        let mut released = None;
        let commission = self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                pending_approval(commission, "approved")?;
                let (mail, seq): (Option<String>, i64) = transaction.query_row(
                "SELECT c.held_mail, w.seq FROM commissions c JOIN group_work w ON w.id = c.work_id
                 WHERE c.commission_id = ?1",
                [commission.id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
                let mail =
                    mail.ok_or_else(|| CommissionError::HeldMail(NO_HELD_MAIL.to_owned()))?;
                let (recipient, read) = release(&mail).map_err(CommissionError::HeldMail)?;
                let node = assignee_node(transaction, &commission.assignee)?;
                insert_deliveries(transaction, seq, [(&recipient, node.as_deref())], now)?;
                released = Some(read);
                commission.approval = Approval::Approved;
                Ok(())
            },
        )?;
        let read = released.ok_or_else(|| CommissionError::HeldMail(NO_HELD_MAIL.to_owned()))?;
        Ok((commission, read))
    }

    /// The owner's refusal of a request that needs approval, which declines it.
    pub fn reject(
        &mut self,
        id: &CommissionId,
        expected: u32,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(reason, MAX_REASON_BYTES, LONG_REASON)?;
        self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                pending_approval(commission, "rejected")?;
                cancel_item(transaction, commission, reason, now)?;
                commission.approval = Approval::Rejected;
                commission.state = CommissionState::Declined;
                commission.reason = Some(reason.to_owned());
                Ok(())
            },
        )
    }

    /// The assignee takes the request on, which queues its item for it.
    pub fn accept(
        &mut self,
        id: &CommissionId,
        assignee: &AgentId,
        expected: u32,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                assigned(commission, assignee)?;
                require(commission, &[CommissionState::Requested], "accepted")?;
                match commission.approval {
                    Approval::None | Approval::Approved => {}
                    Approval::Pending | Approval::Rejected => {
                        return Err(CommissionError::ApprovalPending);
                    }
                }
                if let Some(work) = &commission.work {
                    transaction.execute(
                        "UPDATE group_work SET state = 'pending', reason = NULL, available_ms = ?2,
                        updated_ms = ?2
                     WHERE name = ?1 AND state = 'paused'",
                        params![work, now],
                    )?;
                }
                commission.state = CommissionState::Accepted;
                Ok(())
            },
        )
    }

    pub fn decline(
        &mut self,
        id: &CommissionId,
        assignee: &AgentId,
        expected: u32,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(reason, MAX_REASON_BYTES, LONG_REASON)?;
        self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                assigned(commission, assignee)?;
                require(
                    commission,
                    &[CommissionState::Requested, CommissionState::Accepted],
                    "declined",
                )?;
                cancel_item(transaction, commission, reason, now)?;
                commission.state = CommissionState::Declined;
                commission.reason = Some(reason.to_owned());
                Ok(())
            },
        )
    }

    /// Leases the commission's item to its assignee. Leases that lapsed
    /// anywhere are settled first, so a lapsed claim can be claimed again.
    pub fn claim(
        &mut self,
        id: &CommissionId,
        assignee: &AgentId,
        (worker, placement): (&Worker, &Placement),
        expected: u32,
        now_ms: u64,
    ) -> Result<Claimed, CommissionError> {
        let mut token = None;
        let commission = self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                assigned(commission, assignee)?;
                require(commission, &[CommissionState::Accepted], "claimed")?;
                let current = item(transaction, commission)?;
                if current.state != WorkState::Pending {
                    return Err(CommissionError::WrongState {
                        state: commission.state,
                        action: "claimed",
                    });
                }
                token = Some(lease_item(transaction, current.id, worker, now_ms)?);
                let live = CommissionLive {
                    route: worker.route.clone(),
                    session: worker.session.clone(),
                    node: placement.node.clone(),
                    generation: placement.generation.clone(),
                    attempt: transaction.query_row(
                        "SELECT max(attempt) FROM work_attempts WHERE work_id = ?1",
                        [current.id],
                        |row| row.get(0),
                    )?,
                    claimed_ms: now_ms,
                    finished_ms: None,
                };
                transaction.execute(
                    "UPDATE commissions SET live_route = ?2, live_session = ?3, live_node = ?4,
                        live_generation = ?5, live_attempt = ?6, claimed_ms = ?7,
                        finished_ms = NULL
                     WHERE commission_id = ?1",
                    params![
                        commission.id.to_string(),
                        live.route,
                        live.session,
                        live.node,
                        live.generation,
                        live.attempt,
                        now,
                    ],
                )?;
                commission.live = Some(Box::new(live));
                commission.state = CommissionState::InProgress;
                commission.progress = None;
                Ok(())
            },
        )?;
        Ok(Claimed {
            commission,
            token: token.unwrap_or_default(),
            lease_until_ms: now_ms + LEASE_MS,
        })
    }

    /// Extends the assignee's lease, answering its new end.
    pub fn renew(
        &mut self,
        id: &CommissionId,
        token: &str,
        now_ms: u64,
    ) -> Result<u64, CommissionError> {
        let transaction = self.immediate()?;
        let commission = commission_on(&transaction, id)?.ok_or(CommissionError::Unknown(*id))?;
        require(&commission, &[CommissionState::InProgress], "renewed")?;
        let current = item(&transaction, &commission)?;
        let lease_until = renew(&transaction, &current, work(&commission)?, token, now_ms)?;
        transaction.commit()?;
        Ok(lease_until)
    }

    /// Records the assignee's report under its live lease, within
    /// [`MAX_REPORTS`] in all and [`MAX_REPORTS_PER_MINUTE`] in any minute.
    /// A progress report becomes the commission's progress.
    pub fn report(
        &mut self,
        id: &CommissionId,
        token: &str,
        report: &NewReport,
        now_ms: u64,
    ) -> Result<(Commission, CommissionNote), CommissionError> {
        bounded(&report.body, MAX_REPORT_BYTES, LONG_REPORT)?;
        let mut noted = None;
        let commission = self.transition(id, None, now_ms, |transaction, commission, now| {
            held(transaction, commission, token, now, "reported on")?;
            let tally = tally(transaction, commission, None, now_ms)?;
            if tally.reports >= MAX_REPORTS {
                return Err(CommissionError::ReportsExhausted);
            }
            if tally.recent_reports >= MAX_REPORTS_PER_MINUTE {
                return Err(CommissionError::ReportsTooFast);
            }
            let note = CommissionNote {
                seq: tally.last + 1,
                kind: report.kind.into(),
                author: Some(report.author),
                body: report.body.clone(),
                message_id: report.message_id.clone(),
                interrupt: false,
                created_ms: now_ms,
            };
            insert_note(transaction, commission, &note, now)?;
            if report.kind == ReportKind::Progress {
                commission.progress = Some(note.body.clone());
            }
            noted = Some(note);
            Ok(())
        })?;
        noted
            .map(|note| (commission, note))
            .ok_or(CommissionError::Unknown(*id))
    }

    /// Records guidance its requester or, with no author, the hub's owner
    /// sends the assignee of an accepted or in-progress commission, checked
    /// against `expected` when given. An interrupt stands only while the
    /// commission is in progress, and is noted as plain guidance otherwise.
    /// A requester sends at most [`MAX_GUIDANCE`] in all,
    /// [`MAX_GUIDANCE_PER_MINUTE`] in any minute and [`MAX_UNREAD_GUIDANCE`]
    /// the assignee has not read, the owner at most
    /// [`MAX_OWNER_GUIDANCE_PER_MINUTE`]. One interrupt from the requester
    /// waits unread at most; the owner's skip that count.
    pub fn guide(
        &mut self,
        id: &CommissionId,
        expected: Option<u32>,
        guidance: &NewGuidance,
        now_ms: u64,
    ) -> Result<(Commission, CommissionNote), CommissionError> {
        bounded(&guidance.body, MAX_GUIDANCE_BYTES, LONG_GUIDANCE)?;
        let mut noted = None;
        let commission =
            self.transition(id, expected, now_ms, |transaction, commission, now| {
                require(
                    commission,
                    &[CommissionState::Accepted, CommissionState::InProgress],
                    "guided",
                )?;
                if guidance
                    .author
                    .is_some_and(|author| author != commission.requester)
                {
                    return Err(CommissionError::NotRequester);
                }
                let tally = tally(transaction, commission, guidance.author.as_ref(), now_ms)?;
                let (most, per_minute) = match guidance.author {
                    Some(_) => (MAX_GUIDANCE, MAX_GUIDANCE_PER_MINUTE),
                    None => (usize::MAX, MAX_OWNER_GUIDANCE_PER_MINUTE),
                };
                if tally.guidance >= most {
                    return Err(CommissionError::GuidanceExhausted);
                }
                if tally.recent_guidance >= per_minute {
                    return Err(CommissionError::GuidanceTooFast);
                }
                let interrupt =
                    guidance.interrupt && commission.state == CommissionState::InProgress;
                let unread = unread(transaction, commission, guidance)?;
                if guidance.author.is_some() && unread.sent >= MAX_UNREAD_GUIDANCE {
                    return Err(CommissionError::GuidanceUnread);
                }
                if interrupt && guidance.author.is_some() && unread.interrupts > 0 {
                    return Err(CommissionError::InterruptUnread);
                }
                let note = CommissionNote {
                    seq: tally.last + 1,
                    kind: NoteKind::Guidance,
                    author: guidance.author,
                    body: guidance.body.clone(),
                    message_id: guidance.message_id.clone(),
                    interrupt,
                    created_ms: now_ms,
                };
                insert_note(transaction, commission, &note, now)?;
                noted = Some(note);
                Ok(())
            })?;
        noted
            .map(|note| (commission, note))
            .ok_or(CommissionError::Unknown(*id))
    }

    pub fn complete(
        &mut self,
        id: &CommissionId,
        token: &str,
        result: &str,
        evidence: &[String],
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(result, MAX_RESULT_BYTES, LONG_RESULT)?;
        if evidence.len() > MAX_EVIDENCE_REFS {
            return Err(CommissionError::Invalid(TOO_MUCH_EVIDENCE));
        }
        for reference in evidence {
            bounded(reference, MAX_EVIDENCE_REF_BYTES, LONG_EVIDENCE)?;
        }
        self.transition(id, None, now_ms, |transaction, commission, now| {
            let current = held(transaction, commission, token, now, "completed")?;
            apply_outcome(transaction, &current, &WorkOutcome::Completed(None), now)?;
            commission.state = CommissionState::Completed;
            commission.result = Some(result.to_owned());
            commission.evidence = evidence.to_vec();
            Ok(())
        })
    }

    pub fn fail(
        &mut self,
        id: &CommissionId,
        token: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(reason, MAX_REASON_BYTES, LONG_REASON)?;
        self.transition(id, None, now_ms, |transaction, commission, now| {
            let current = held(transaction, commission, token, now, "failed")?;
            apply_outcome(
                transaction,
                &current,
                &WorkOutcome::Failed(reason.to_owned()),
                now,
            )?;
            commission.state = CommissionState::Failed;
            commission.reason = Some(reason.to_owned());
            Ok(())
        })
    }

    /// Stops an unfinished commission at once: its lease token is void from
    /// this transaction on. Its requester is owed the outcome.
    pub fn cancel(
        &mut self,
        id: &CommissionId,
        expected: u32,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        self.end(id, expected, reason, now_ms, true)
    }

    /// [`Self::cancel`] for its requester, which needs no outcome mail.
    pub fn withdraw(
        &mut self,
        id: &CommissionId,
        expected: u32,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        self.end(id, expected, reason, now_ms, false)
    }

    fn end(
        &mut self,
        id: &CommissionId,
        expected: u32,
        reason: &str,
        now_ms: u64,
        mails_outcome: bool,
    ) -> Result<Commission, CommissionError> {
        bounded(reason, MAX_REASON_BYTES, LONG_REASON)?;
        self.transition_mailing(
            id,
            Some(expected),
            now_ms,
            mails_outcome,
            |transaction, commission, now| {
                if commission.state.is_finished() {
                    return Err(CommissionError::WrongState {
                        state: commission.state,
                        action: "cancelled",
                    });
                }
                cancel_item(transaction, commission, reason, now)?;
                commission.state = CommissionState::Cancelled;
                commission.reason = Some(reason.to_owned());
                Ok(())
            },
        )
    }

    /// Fails unfinished commissions whose deadline passed by `now_ms`, up
    /// to [`MAX_EXPIRED_PER_SWEEP`], and those whose request the hub gave up
    /// on, answering them.
    pub fn expire(&mut self, now_ms: u64) -> Result<Vec<Commission>, CommissionError> {
        let now = sql_ms(now_ms)?;
        let transaction = self.immediate()?;
        let overdue = {
            let mut statement = transaction.prepare(&format!(
                "SELECT commission_id FROM commissions
                 WHERE deadline_ms IS NOT NULL AND deadline_ms <= ?1 AND state IN {OPEN_STATES}
                 ORDER BY deadline_ms LIMIT ?2"
            ))?;
            let ids = statement.query_map(
                params![
                    now,
                    i64::try_from(MAX_EXPIRED_PER_SWEEP).unwrap_or(i64::MAX)
                ],
                |row| row.get::<_, String>(0),
            )?;
            ids.collect::<Result<Vec<_>, _>>()?
        };
        let lost = {
            let mut statement = transaction.prepare(LOST_REQUESTS)?;
            let requests = statement
                .query_map(params![now, REQUEST_EXPIRED, REQUEST_UNDELIVERED], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
            requests.collect::<Result<Vec<(String, String)>, _>>()?
        };
        let overdue = (overdue.into_iter()).map(|id| (id, DEADLINE_EXCEEDED.to_owned()));
        let mut expired = Vec::new();
        for (id, reason) in overdue.chain(lost) {
            let id = parse_id(&id)?;
            let mut commission =
                commission_on(&transaction, &id)?.ok_or(CommissionError::Unknown(id))?;
            fail_item(&transaction, &commission, &reason, now)?;
            commission.state = CommissionState::Failed;
            commission.reason = Some(reason);
            store(&transaction, &mut commission, now_ms, true)?;
            expired.push(commission);
        }
        transaction.commit()?;
        Ok(expired)
    }

    /// Drops finished commissions past retention or the cap, keeping the key, digest and
    /// answer of each for [`MAX_PRUNED_KEYS`] more pruned commissions.
    pub fn prune(&mut self, now_ms: u64) -> Result<usize, CommissionError> {
        let now = sql_ms(now_ms)?;
        let transaction = self.immediate()?;
        let finished = "state NOT IN ('requested', 'accepted', 'in_progress')";
        let mut removed = 0;
        for (dropped, bound) in [
            (
                format!("{finished} AND updated_ms < ?1"),
                sql_ms(now_ms.saturating_sub(COMMISSION_RETENTION_MS))?,
            ),
            (
                format!(
                    "{finished} AND updated_ms <= (
                         SELECT updated_ms FROM commissions WHERE {finished}
                         ORDER BY updated_ms DESC LIMIT 1 OFFSET ?1)"
                ),
                i64::try_from(MAX_FINISHED_COMMISSIONS).unwrap_or(i64::MAX),
            ),
        ] {
            transaction.execute(
                &format!(
                    "INSERT INTO commission_keys (requester_id, idempotency_key, digest, answer,
                         pruned_ms)
                     SELECT requester_id, idempotency_key, digest, answer, ?2 FROM commissions
                     WHERE {dropped}"
                ),
                params![bound, now],
            )?;
            removed += transaction
                .execute(&format!("DELETE FROM commissions WHERE {dropped}"), [bound])?;
        }
        transaction.execute(
            "DELETE FROM commission_keys WHERE pruned_ms < (
                 SELECT pruned_ms FROM commission_keys ORDER BY pruned_ms DESC LIMIT 1 OFFSET ?1)",
            [i64::try_from(MAX_PRUNED_KEYS).unwrap_or(i64::MAX)],
        )?;
        transaction.commit()?;
        Ok(removed)
    }

    /// Loads `id`, lets `change` move it and its item, then stores it under
    /// the next revision with its event, all in one transaction. With an
    /// `expected` revision, it checks that first and then settles lapsed
    /// leases; a sweep that moved the commission since the caller looked
    /// does not count as a conflict, since the caller saw it as it stood
    /// until then. Without one, the caller's lease token is the fence, and
    /// a lapsed lease is refused as it stands, swept or not.
    fn transition(
        &mut self,
        id: &CommissionId,
        expected: Option<u32>,
        now_ms: u64,
        change: impl FnOnce(&Transaction<'_>, &mut Commission, i64) -> Result<(), CommissionError>,
    ) -> Result<Commission, CommissionError> {
        self.transition_mailing(id, expected, now_ms, true, change)
    }

    /// [`Self::transition`], which owes the requester the outcome mail of a
    /// commission it finishes only when `mails_outcome`.
    fn transition_mailing(
        &mut self,
        id: &CommissionId,
        expected: Option<u32>,
        now_ms: u64,
        mails_outcome: bool,
        change: impl FnOnce(&Transaction<'_>, &mut Commission, i64) -> Result<(), CommissionError>,
    ) -> Result<Commission, CommissionError> {
        let now = sql_ms(now_ms)?;
        let transaction = self.immediate()?;
        let mut commission =
            commission_on(&transaction, id)?.ok_or(CommissionError::Unknown(*id))?;
        if let Some(expected) = expected {
            if expected != commission.revision {
                return Err(CommissionError::RevisionConflict {
                    expected,
                    current: commission.revision,
                });
            }
            recover_expired(&transaction, now)?;
            commission = commission_on(&transaction, id)?.ok_or(CommissionError::Unknown(*id))?;
        }
        let open = !commission.state.is_finished();
        change(&transaction, &mut commission, now)?;
        let due = mails_outcome && open && commission.state.is_finished();
        store(&transaction, &mut commission, now_ms, due)?;
        transaction.commit()?;
        Ok(commission)
    }

    fn immediate(&mut self) -> Result<Transaction<'_>, CommissionError> {
        Ok(self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

/// Moves commissions after their items once a sweep settled lapsed leases:
/// a claim whose lease lapsed waits to be claimed again, and one out of
/// attempts fails with its item's reason.
pub(super) fn follow_items(connection: &Connection, now: i64) -> Result<(), MessageLogError> {
    let mut followed = Vec::new();
    for update in [
        "UPDATE commissions SET state = 'accepted', revision = revision + 1, updated_ms = ?1,
             finished_ms = CASE WHEN claimed_ms IS NOT NULL THEN coalesce(finished_ms, ?1) END
         WHERE state = 'in_progress'
             AND work_id IN (SELECT id FROM group_work WHERE state = 'pending')
         RETURNING commission_id",
        "UPDATE commissions SET state = 'failed', revision = revision + 1, updated_ms = ?1,
             outcome_due = 1,
             finished_ms = CASE WHEN claimed_ms IS NOT NULL THEN coalesce(finished_ms, ?1) END,
             reason = (SELECT reason FROM group_work w WHERE w.id = commissions.work_id)
         WHERE state IN ('accepted', 'in_progress')
             AND work_id IN (SELECT id FROM group_work WHERE state = 'failed')
         RETURNING commission_id",
    ] {
        let mut statement = connection.prepare_cached(update)?;
        let ids = statement.query_map([now], |row| row.get::<_, String>(0))?;
        followed.extend(ids.collect::<Result<Vec<_>, _>>()?);
    }
    for id in followed {
        if let Some(commission) = commission_on(connection, &parse_id(&id)?)? {
            record_event(connection, &commission)?;
        }
    }
    Ok(())
}

fn validate_request(new: &NewCommission) -> Result<(), CommissionError> {
    if new.request.audience != MessageAudience::Direct {
        return Err(CommissionError::Invalid(NOT_DIRECT));
    }
    if new.key.is_empty() {
        return Err(CommissionError::Invalid(EMPTY_KEY));
    }
    bounded(&new.key, MAX_KEY_BYTES, LONG_KEY)?;
    bounded(&new.requester_route, MAX_ROUTE_BYTES, LONG_ROUTE)
}

fn bounded(value: &str, maximum: usize, refusal: &'static str) -> Result<(), CommissionError> {
    if value.len() > maximum {
        return Err(CommissionError::Invalid(refusal));
    }
    Ok(())
}

/// What makes two requests under one key the same request: the assignee as the requester named
/// it, the text and the deadline. Whether the owner approves the request first is the owner's
/// setting, which may change between the two.
pub fn request_digest(target: &str, text: &str, deadline_ms: Option<u64>) -> Vec<u8> {
    let mut hasher = Sha256::new();
    for field in [target.as_bytes(), text.as_bytes()] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field);
    }
    hasher.update(deadline_ms.map_or([0; 9], |deadline| {
        let mut bytes = [1; 9];
        bytes[1..].copy_from_slice(&deadline.to_be_bytes());
        bytes
    }));
    hasher.finalize().to_vec()
}

/// [`Commissions::replay`] on `connection`.
fn replay_on(
    connection: &Connection,
    requester: &AgentId,
    key: &str,
    digest: &[u8],
) -> Result<Option<Replay>, CommissionError> {
    let requester = requester.to_string();
    let keyed = params![requester, key];
    let earlier = connection
        .query_row(
            "SELECT commission_id, digest, answer FROM commissions
             WHERE requester_id = ?1 AND idempotency_key = ?2",
            keyed,
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((id, stored, answer)) = earlier else {
        let pruned = connection
            .query_row(
                "SELECT digest, answer FROM commission_keys
                 WHERE requester_id = ?1 AND idempotency_key = ?2",
                keyed,
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        return pruned
            .map(|(stored, answer)| {
                same_request(&stored, digest)?;
                Ok(Replay::Pruned { answer })
            })
            .transpose();
    };
    same_request(&stored, digest)?;
    let commission_id = parse_id(&id)?;
    let commission = commission_on(connection, &commission_id)?
        .ok_or(CommissionError::Unknown(commission_id))?;
    let request = connection
        .query_row(
            &format!(
                "SELECT {MESSAGE_COLUMNS} FROM commissions c
                 JOIN group_work w ON w.id = c.work_id JOIN messages m ON m.seq = w.seq
                 {THREAD_JOINS} WHERE c.commission_id = ?1"
            ),
            [&id],
            stored_message,
        )
        .optional()?;
    let delivery = match &request {
        Some(request) => connection
            .query_row(
                &format!("SELECT {DELIVERY_COLUMNS} FROM deliveries WHERE seq = ?1"),
                [request.seq],
                delivery_record,
            )
            .optional()?,
        None => None,
    };
    Ok(Some(Replay::Kept(Box::new(KeptRequest {
        commission,
        request,
        delivery,
        answer,
    }))))
}

fn same_request(stored: &[u8], digest: &[u8]) -> Result<(), CommissionError> {
    match stored == digest {
        true => Ok(()),
        false => Err(CommissionError::IdempotencyMismatch),
    }
}

fn assignee_node(connection: &Connection, assignee: &AgentId) -> rusqlite::Result<Option<String>> {
    connection
        .query_row(
            "SELECT node FROM agents WHERE agent_id = ?1",
            [assignee.to_string()],
            |row| row.get(0),
        )
        .optional()
}

fn check_open(connection: &Connection, assignee: &AgentId) -> Result<(), CommissionError> {
    let (total, assigned): (i64, i64) = connection.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM commissions WHERE state IN {OPEN_STATES}),
                    (SELECT count(*) FROM commissions WHERE state IN {OPEN_STATES}
                         AND assignee_id = ?1)"
        ),
        [assignee.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    for (count, maximum) in [
        (total, MAX_OPEN_COMMISSIONS),
        (assigned, MAX_OPEN_PER_ASSIGNEE),
    ] {
        if usize::try_from(count).unwrap_or(usize::MAX) >= maximum {
            return Err(CommissionError::TooManyOpen { maximum });
        }
    }
    Ok(())
}

fn assigned(commission: &Commission, caller: &AgentId) -> Result<(), CommissionError> {
    if commission.assignee != *caller {
        return Err(CommissionError::NotAssignee);
    }
    Ok(())
}

fn require(
    commission: &Commission,
    states: &[CommissionState],
    action: &'static str,
) -> Result<(), CommissionError> {
    if !states.contains(&commission.state) {
        return Err(CommissionError::WrongState {
            state: commission.state,
            action,
        });
    }
    Ok(())
}

fn pending_approval(commission: &Commission, action: &'static str) -> Result<(), CommissionError> {
    require(commission, &[CommissionState::Requested], action)?;
    if commission.approval != Approval::Pending {
        return Err(CommissionError::WrongState {
            state: commission.state,
            action,
        });
    }
    Ok(())
}

fn work(commission: &Commission) -> Result<&str, CommissionError> {
    commission
        .work
        .as_deref()
        .ok_or(CommissionError::WrongState {
            state: commission.state,
            action: "worked on",
        })
}

fn item(connection: &Connection, commission: &Commission) -> Result<Current, CommissionError> {
    Ok(groups::current(connection, work(commission)?)?)
}

/// The item of an in-progress commission whose lease `token` still holds.
fn held(
    connection: &Connection,
    commission: &Commission,
    token: &str,
    now: i64,
    action: &'static str,
) -> Result<Current, CommissionError> {
    require(commission, &[CommissionState::InProgress], action)?;
    let current = item(connection, commission)?;
    check_lease(&current, work(commission)?, token, now)?;
    Ok(current)
}

/// The notes on a commission so far, and in the last minute: its reports,
/// and the guidance `author` sent, the hub's owner's when none.
struct Tally {
    reports: usize,
    recent_reports: usize,
    guidance: usize,
    recent_guidance: usize,
    last: u32,
}

fn tally(
    connection: &Connection,
    commission: &Commission,
    author: Option<&AgentId>,
    now_ms: u64,
) -> Result<Tally, CommissionError> {
    let (reports, recent_reports, guidance, recent_guidance, last): (i64, i64, i64, i64, u32) =
        connection.query_row(
            "SELECT count(CASE WHEN kind != ?3 THEN 1 END),
                 count(CASE WHEN kind != ?3 AND created_ms > ?2 THEN 1 END),
                 count(CASE WHEN kind = ?3 AND author IS ?4 THEN 1 END),
                 count(CASE WHEN kind = ?3 AND author IS ?4 AND created_ms > ?2 THEN 1 END),
                 coalesce(max(seq), 0)
             FROM commission_notes WHERE commission_id = ?1",
            params![
                commission.id.to_string(),
                sql_ms(now_ms.saturating_sub(REPORT_WINDOW_MS))?,
                NoteKind::Guidance.as_str(),
                author.map(ToString::to_string),
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
    let count = |count: i64| usize::try_from(count).unwrap_or(usize::MAX);
    Ok(Tally {
        reports: count(reports),
        recent_reports: count(recent_reports),
        guidance: count(guidance),
        recent_guidance: count(recent_guidance),
        last,
    })
}

/// Guidance on a commission its assignee has not read yet: what the
/// author of `guidance` sent, and the interrupts among all of it.
struct Unread {
    sent: usize,
    interrupts: usize,
}

fn unread(
    connection: &Connection,
    commission: &Commission,
    guidance: &NewGuidance,
) -> Result<Unread, CommissionError> {
    let (sent, interrupts): (i64, i64) = connection.query_row(
        &format!(
            "SELECT count(CASE WHEN n.author IS ?4 THEN 1 END),
                 count(CASE WHEN n.interrupt = 1 THEN 1 END)
             FROM commission_notes n
             WHERE n.commission_id = ?1 AND n.kind = ?3 AND NOT EXISTS (
                 SELECT 1 FROM messages m JOIN deliveries d ON d.seq = m.seq
                 WHERE m.sender_route = ?2 AND m.message_id = n.message_id
                     AND d.status NOT IN {UNREAD_STATUSES})"
        ),
        params![
            commission.id.to_string(),
            guidance.route,
            NoteKind::Guidance.as_str(),
            guidance.author.map(|author| author.to_string()),
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let count = |count: i64| usize::try_from(count).unwrap_or(usize::MAX);
    Ok(Unread {
        sent: count(sent),
        interrupts: count(interrupts),
    })
}

fn insert_note(
    connection: &Connection,
    commission: &Commission,
    note: &CommissionNote,
    now: i64,
) -> Result<(), CommissionError> {
    connection.execute(
        &format!(
            "INSERT INTO commission_notes (commission_id, {NOTE_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
        ),
        params![
            commission.id.to_string(),
            note.seq,
            note.kind.as_str(),
            note.author.map(|author| author.to_string()),
            note.body,
            note.message_id,
            note.interrupt,
            now,
        ],
    )?;
    Ok(append_event(
        connection,
        commission,
        EventKind::CommissionNote,
        serde_json::to_string(note),
        note.created_ms,
    )?)
}

/// Cancels the commission's unfinished item, voiding its token at once.
fn cancel_item(
    connection: &Connection,
    commission: &Commission,
    reason: &str,
    now: i64,
) -> Result<(), CommissionError> {
    end_item(connection, commission, "cancelled", reason, now)
}

fn fail_item(
    connection: &Connection,
    commission: &Commission,
    reason: &str,
    now: i64,
) -> Result<(), CommissionError> {
    end_item(connection, commission, "failed", reason, now)
}

fn end_item(
    connection: &Connection,
    commission: &Commission,
    state: &str,
    reason: &str,
    now: i64,
) -> Result<(), CommissionError> {
    let Some(work) = &commission.work else {
        return Ok(());
    };
    let ended = connection.execute(
        "UPDATE group_work SET state = ?2, owner_route = NULL, token = NULL,
            lease_until_ms = NULL, reason = ?3, updated_ms = ?4
         WHERE name = ?1 AND state NOT IN ('completed', 'failed', 'cancelled')",
        params![work, state, reason, now],
    )?;
    if ended > 0 {
        connection.execute(
            "UPDATE work_attempts SET ended_ms = ?2, outcome = ?3, detail = ?4
             WHERE work_id = (SELECT id FROM group_work WHERE name = ?1) AND ended_ms IS NULL",
            params![work, now, ATTEMPT_CANCELLED, reason],
        )?;
    }
    Ok(())
}

/// Writes `commission` back under the next revision and appends its event.
/// Mail held for an approval goes once the commission no longer awaits one,
/// approved or finished. An outcome `due` waits in the same transaction for
/// the hub to mail it, so no crash between the two loses it. A claimed
/// attempt ends once the commission is no longer in progress.
fn store(
    connection: &Connection,
    commission: &mut Commission,
    now_ms: u64,
    due: bool,
) -> Result<(), CommissionError> {
    commission.revision += 1;
    commission.updated_ms = now_ms;
    if commission.state != CommissionState::InProgress
        && let Some(live) = &mut commission.live
    {
        live.finished_ms.get_or_insert(now_ms);
    }
    connection.execute(
        "UPDATE commissions SET state = ?2, approval = ?3, result = ?4, evidence = ?5,
            reason = ?6, progress = ?7, revision = ?8, updated_ms = ?9,
            held_mail = CASE WHEN ?2 = 'requested' AND ?3 = 'pending' THEN held_mail END,
            outcome_due = max(outcome_due, ?10),
            finished_ms = CASE WHEN claimed_ms IS NOT NULL AND ?2 != 'in_progress'
                THEN coalesce(finished_ms, ?9) END
         WHERE commission_id = ?1",
        params![
            commission.id.to_string(),
            commission.state.as_str(),
            commission.approval.as_str(),
            commission.result,
            json_list(&commission.evidence, EVIDENCE_FIELD)?,
            commission.reason,
            commission.progress,
            commission.revision,
            sql_ms(now_ms)?,
            due,
        ],
    )?;
    Ok(record_event(connection, commission)?)
}

fn record_event(connection: &Connection, commission: &Commission) -> Result<(), MessageLogError> {
    append_event(
        connection,
        commission,
        EventKind::Commission,
        serde_json::to_string(commission),
        commission.updated_ms,
    )
}

/// Appends the event of `kind` about `commission`, filed under its
/// assignee and chain, with `body`.
fn append_event(
    connection: &Connection,
    commission: &Commission,
    kind: EventKind,
    body: serde_json::Result<String>,
    created_ms: u64,
) -> Result<(), MessageLogError> {
    mail_events::append(
        connection,
        &NewMailEvent {
            kind,
            topic: None,
            agent: Some(commission.assignee),
            commission: Some(commission.id),
            chain_id: commission
                .chain
                .as_ref()
                .map(|chain| chain.chain_id.clone()),
            body: body.map_err(|_| MessageLogError::Invalid(kind.as_str()))?,
            created_ms,
        },
    )?;
    Ok(())
}

fn commission_on(
    connection: &Connection,
    id: &CommissionId,
) -> Result<Option<Commission>, SessionError> {
    connection
        .query_row(
            &format!("SELECT {COMMISSION_COLUMNS} {COMMISSION_FROM} WHERE c.commission_id = ?1"),
            [id.to_string()],
            |row| Ok(commission_row(row)),
        )
        .optional()?
        .transpose()
}

fn parse_id(id: &str) -> Result<CommissionId, SessionError> {
    id.parse()
        .map_err(|error| SessionError::CorruptDatabaseValue {
            field: ID_FIELD,
            reason: format!("{error}"),
        })
}

fn listed_row(row: &Row<'_>) -> Result<ListedCommission, SessionError> {
    Ok(ListedCommission {
        commission: commission_row(row)?,
        text: row.get(COMMISSION_FIELDS)?,
        notes: Vec::new(),
    })
}

fn note_row(row: &Row<'_>) -> Result<CommissionNote, SessionError> {
    Ok(CommissionNote {
        seq: row.get(0)?,
        kind: parse_column(row, 1, KIND_FIELD)?,
        author: row
            .get::<_, Option<String>>(2)?
            .map(|_| agent_id(row, 2))
            .transpose()?,
        body: row.get(3)?,
        message_id: row.get(4)?,
        interrupt: row.get(5)?,
        created_ms: from_i64(row.get(6)?, TIME_FIELD)?,
    })
}

fn commission_row(row: &Row<'_>) -> Result<Commission, SessionError> {
    let time = |column| from_i64(row.get(column)?, TIME_FIELD);
    Ok(Commission {
        id: parse_id(&row.get::<_, String>(0)?)?,
        requester: agent_id(row, 1)?,
        requester_route: row.get(2)?,
        assignee: agent_id(row, 3)?,
        key: row.get(4)?,
        state: parse_column(row, 5, STATE_FIELD)?,
        approval: parse_column(row, 6, APPROVAL_FIELD)?,
        deadline_ms: row
            .get::<_, Option<i64>>(7)?
            .map(|ms| from_i64(ms, TIME_FIELD))
            .transpose()?,
        chain: chain_stamp(row, 8)?,
        result: row.get(10)?,
        evidence: deserialize_json(&row.get::<_, String>(11)?, EVIDENCE_FIELD)?,
        reason: row.get(12)?,
        progress: row.get(13)?,
        revision: row.get(14)?,
        mail_row: row.get(15)?,
        work: row.get(16)?,
        created_ms: time(17)?,
        updated_ms: time(18)?,
        live: live_row(row)?.map(Box::new),
    })
}

fn live_row(row: &Row<'_>) -> Result<Option<CommissionLive>, SessionError> {
    let Some(route) = row.get::<_, Option<String>>(19)? else {
        return Ok(None);
    };
    let time = |column| from_i64(row.get(column)?, TIME_FIELD);
    Ok(Some(CommissionLive {
        route,
        session: row.get(20)?,
        node: row.get(21)?,
        generation: row.get(22)?,
        attempt: row.get(23)?,
        claimed_ms: time(24)?,
        finished_ms: row
            .get::<_, Option<i64>>(25)?
            .map(|ms| from_i64(ms, TIME_FIELD))
            .transpose()?,
    }))
}

#[cfg(test)]
mod tests {
    use std::slice;

    use serde_json::Value;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        Approval, COMMISSION_RETENTION_MS, CommissionError, CommissionLive, CommissionNote,
        CommissionQuery, CommissionState, Commissions, GUIDANCE_EXHAUSTED, GUIDANCE_TOO_FAST,
        GUIDANCE_UNREAD, INTERRUPT_UNREAD, KeptRequest, LONG_GUIDANCE, MAX_GUIDANCE,
        MAX_GUIDANCE_BYTES, MAX_GUIDANCE_PER_MINUTE, MAX_OWNER_GUIDANCE_PER_MINUTE, MAX_REPORTS,
        MAX_REPORTS_PER_MINUTE, MAX_SHOWN_NOTES, MAX_UNREAD_GUIDANCE, NO_HELD_MAIL, NewCommission,
        NewGuidance, NewReport, NoteKind, Placement, REPORT_WINDOW_MS, REQUEST_EXPIRED,
        REQUEST_UNDELIVERED, Replay, ReportKind, Requested, request_digest,
    };
    use crate::StateDir;
    use crate::agents::{AgentRegistry, NewAgent};
    use crate::id::{AgentId, CommissionId, SpaceId};
    use crate::mail::{AgentPin, MailQueue, NewMail};
    use crate::mail_events::{EventKind, MailEvents};
    use crate::messages::{
        Commission, LEASE_MS, MessageAudience, MessageLog, MessageLogError, MessageRecipient,
        MessageSender, NewMessage, PENDING, Retention, WorkRefusal, Worker,
    };
    use crate::spaces::limits::Limits;
    use crate::spaces::{self, ALL_SPACES, Access, GENERAL, ItemKind, NewSpace, scoped};

    const PRIVATE_NAME: &str = "Private";
    const USER: &str = "user";
    const NOW_MS: u64 = 1_800_000_000_000;
    const LAPSED_MS: u64 = NOW_MS + LEASE_MS + 1;
    const KEY: &str = "review-42";
    const OTHER_KEY: &str = "deploy-7";
    const ROUTE: &str = "hub:requester:1";
    const TEXT: &str = "Review the change";
    const OTHER_TEXT: &str = "Deploy the change";
    const RESULT: &str = "Approved with one nit";
    const REASON: &str = "Out of scope";
    const NOTE: &str = "Halfway";
    const NOTE_MAIL: &str = "0123456789abcdef0123456789abcdef";
    const QUESTION: &str = "Which branch?";
    const GUIDANCE: &str = "Use the release branch";
    const GUIDANCE_ROUTE: &str = "hub:commission:1";
    const ASSIGNEE_ADDRESS: &str = "@builder#agt_1";
    const QUEUED: &str = "queued";
    const HELD: &str = "held";
    const DELIVERED: &str = "delivered";
    const DROPPED: &str = "dropped";
    const WORKER: &str = "worker-session";
    const OTHER_WORKER: &str = "other-worker-session";
    const UNHELD_TOKEN: &str = "never-issued";
    const RETENTION_DAYS: u64 = 30;
    const MAX_MESSAGES: u64 = 1_000;
    const HELD_MAIL: &str = "{\"text\":\"Review the change\"}";
    const UNREADABLE: &str = "the held mail does not parse";
    const PAGE: usize = 2;
    const NODE: &str = "node-builder";
    const GENERATION: &str = "gen1";
    const LIVE_STORED: &str = "the stored locator must follow the claim";
    const LIVE_ANSWERED: &str = "the answer must carry the stored locator";
    const NO_TOKEN: &str = "a shown commission must never carry its lease token";
    const ANSWER: &str = "{\"receipt\":\"first\"}";
    const OTHER_ANSWER: &str = "{\"receipt\":\"second\"}";
    const KEPT: &str = "the first commission must still be kept";
    const ALIAS: &str = "peer_builder";
    const PROBLEM: &str = "The space is paused";
    /// Stands for the id of the commission in the mail below.
    const THE_COMMISSION: &str = "$id";
    const REQUEST_MAIL: &str = r#"{"commission":{"id":"$id"}}"#;
    const GUIDANCE_MAIL: &str = r#"{"commission":{"id":"$id","guidance":{"from":"owner"}}}"#;
    const OTHER_MAIL: &str = r#"{"text":"$id"}"#;
    const UNREADABLE_MAIL: &str = "$id";

    #[derive(Debug, Clone, Copy)]
    enum Stage {
        Requested,
        AwaitingApproval,
        Accepted,
        InProgress,
        Completed,
        Cancelled,
    }

    #[derive(Debug, Clone, Copy)]
    enum Action {
        Approve,
        Reject,
        Accept,
        Decline,
        Claim,
        Progress,
        Complete,
        Fail,
        Cancel,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Refusal {
        WrongState,
        ApprovalPending,
        RevisionConflict,
        NotAssignee,
    }

    struct Fixture {
        _temp: TempDir,
        state: StateDir,
        log: MessageLog,
        requester: AgentId,
        assignee: AgentId,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempdir().unwrap();
            let state = StateDir::from_path(temp.path().to_owned());
            let retention = Retention {
                days: RETENTION_DAYS,
                max_messages: MAX_MESSAGES,
            };
            let log = MessageLog::open(&state, &retention, NOW_MS).unwrap();
            Self {
                _temp: temp,
                state,
                log,
                requester: AgentId::generate(),
                assignee: AgentId::generate(),
            }
        }

        fn commissions(&mut self) -> Commissions<'_> {
            self.log.commissions()
        }

        fn new_commission(&self, text: &str, needs_approval: bool) -> NewCommission {
            self.new_keyed(KEY, text, needs_approval)
        }

        fn new_keyed(&self, key: &str, text: &str, needs_approval: bool) -> NewCommission {
            NewCommission {
                requester: self.requester,
                requester_route: ROUTE.into(),
                assignee: self.assignee,
                key: key.into(),
                target: ASSIGNEE_ADDRESS.into(),
                recipient: MessageRecipient {
                    session: ASSIGNEE_ADDRESS.into(),
                    name: None,
                    handle: None,
                    space: None,
                },
                request: NewMessage {
                    message_id: key.into(),
                    audience: MessageAudience::Direct,
                    sender: MessageSender {
                        route: ROUTE.into(),
                        session: ROUTE.into(),
                        name: ROUTE.into(),
                        handle: None,
                        cwd: None,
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
                    text: text.into(),
                    reply_to: None,
                    created_ms: NOW_MS,
                    thread: None,
                },
                deadline_ms: None,
                held_mail: needs_approval.then(|| HELD_MAIL.into()),
                chain: None,
                mail_row: None,
            }
        }

        fn request(&mut self, needs_approval: bool) -> Commission {
            let new = self.new_commission(TEXT, needs_approval);
            match self.commissions().request(&new, NOW_MS).unwrap() {
                Requested::Created(commission) => *commission,
                Requested::Replayed(_) => panic!("a fresh key replayed"),
            }
        }

        fn claim(&mut self, commission: &Commission, worker: &str, now_ms: u64) -> String {
            let assignee = self.assignee;
            self.commissions()
                .claim(
                    &commission.id,
                    &assignee,
                    (&worker_named(worker), &placement()),
                    commission.revision,
                    now_ms,
                )
                .unwrap()
                .token
        }

        /// A commission at `stage`, and the token its lease holds if any.
        fn reach(&mut self, stage: Stage) -> (Commission, String) {
            let commission = self.request(matches!(stage, Stage::AwaitingApproval));
            let (id, assignee) = (commission.id, self.assignee);
            let token = UNHELD_TOKEN.to_owned();
            if matches!(stage, Stage::Requested | Stage::AwaitingApproval) {
                return (commission, token);
            }
            if matches!(stage, Stage::Cancelled) {
                let cancelled = self
                    .commissions()
                    .cancel(&id, commission.revision, REASON, NOW_MS)
                    .unwrap();
                return (cancelled, token);
            }
            let accepted = self
                .commissions()
                .accept(&id, &assignee, commission.revision, NOW_MS)
                .unwrap();
            if matches!(stage, Stage::Accepted) {
                return (accepted, token);
            }
            let token = self.claim(&accepted, WORKER, NOW_MS);
            if matches!(stage, Stage::Completed) {
                let completed = self
                    .commissions()
                    .complete(&id, &token, RESULT, &[], NOW_MS)
                    .unwrap();
                return (completed, token);
            }
            (self.current(&id), token)
        }

        fn held_mail(&mut self, id: &CommissionId) -> Option<String> {
            self.commissions()
                .database
                .connection()
                .query_row(
                    "SELECT held_mail FROM commissions WHERE commission_id = ?1",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .unwrap()
        }

        fn current(&mut self, id: &CommissionId) -> Commission {
            self.commissions().commission(id).unwrap().unwrap()
        }

        /// Queues `delivery` about `id` for the assignee, where [`PROBLEM`]
        /// holds it until the hub gives up on it.
        fn lose_mail(&self, id: &CommissionId, delivery: &str, expired: bool) {
            let mut queue = MailQueue::open(&self.state).unwrap();
            queue
                .insert_pin(&AgentPin {
                    agent: self.assignee,
                    alias: ALIAS.into(),
                    node: NODE.into(),
                    origin_hub: NODE.into(),
                    generated: false,
                    created_ms: NOW_MS,
                    seen_ms: NOW_MS,
                })
                .unwrap();
            let row = queue
                .enqueue(&NewMail {
                    agent: self.assignee,
                    sender_route: ROUTE.into(),
                    message_id: KEY.into(),
                    delivery: delivery.replace(THE_COMMISSION, &id.to_string()),
                    created_ms: NOW_MS,
                    expires_ms: LAPSED_MS,
                    chain: None,
                })
                .unwrap();
            if expired {
                queue.note_problem(row, PROBLEM).unwrap();
                queue.expire(LAPSED_MS).unwrap();
            } else {
                queue.dead_letter(row, PROBLEM, LAPSED_MS).unwrap();
            }
        }

        fn act(
            &mut self,
            action: Action,
            commission: &Commission,
            token: &str,
            revision: u32,
            caller: AgentId,
        ) -> Result<Commission, CommissionError> {
            let recipient = self.new_commission(TEXT, true).recipient;
            let (id, mut store) = (commission.id, self.commissions());
            match action {
                Action::Approve => store
                    .approve(&id, revision, NOW_MS, |_| Ok((recipient, ())))
                    .map(|(approved, ())| approved),
                Action::Reject => store.reject(&id, revision, REASON, NOW_MS),
                Action::Accept => store.accept(&id, &caller, revision, NOW_MS),
                Action::Decline => store.decline(&id, &caller, revision, REASON, NOW_MS),
                Action::Claim => store
                    .claim(
                        &id,
                        &caller,
                        (&worker_named(WORKER), &placement()),
                        revision,
                        NOW_MS,
                    )
                    .map(|claimed| claimed.commission),
                Action::Progress => store
                    .report(&id, token, &report(ReportKind::Progress, caller), NOW_MS)
                    .map(|(commission, _)| commission),
                Action::Complete => store.complete(&id, token, RESULT, &[], NOW_MS),
                Action::Fail => store.fail(&id, token, REASON, NOW_MS),
                Action::Cancel => store.cancel(&id, revision, REASON, NOW_MS),
            }
        }
    }

    fn report(kind: ReportKind, author: AgentId) -> NewReport {
        NewReport {
            kind,
            author,
            body: NOTE.into(),
            message_id: NOTE_MAIL.into(),
        }
    }

    fn placement() -> Placement {
        Placement {
            node: NODE.into(),
            generation: GENERATION.into(),
        }
    }

    /// The locator a claim by [`WORKER`] at [`NOW_MS`] records.
    fn claimed_live(finished_ms: Option<u64>) -> CommissionLive {
        CommissionLive {
            route: worker_named(WORKER).route,
            session: WORKER.into(),
            node: NODE.into(),
            generation: GENERATION.into(),
            attempt: 1,
            claimed_ms: NOW_MS,
            finished_ms,
        }
    }

    #[test_case(Stage::Accepted, None ; "accepted_has_none")]
    #[test_case(Stage::InProgress, Some(claimed_live(None)) ; "claimed_records_it")]
    #[test_case(Stage::Completed, Some(claimed_live(Some(NOW_MS))) ; "finished_closes_it")]
    fn the_locator_follows_the_claim(stage: Stage, live: Option<CommissionLive>) {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(stage);
        let stored = fixture.current(&commission.id);
        assert_eq!(stored.live.as_deref(), live.as_ref(), "{LIVE_STORED}");
        assert_eq!(commission.live, stored.live, "{LIVE_ANSWERED}");
    }

    #[test]
    fn a_claim_after_a_lapsed_lease_opens_the_next_attempt() {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::InProgress);
        fixture.claim(&commission, OTHER_WORKER, LAPSED_MS);
        let live = fixture.current(&commission.id).live.unwrap();
        assert_eq!(
            (
                live.session.as_str(),
                live.attempt,
                live.claimed_ms,
                live.finished_ms
            ),
            (OTHER_WORKER, 2, LAPSED_MS, None)
        );
    }

    #[test]
    fn the_locator_never_carries_the_lease_token() {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        let shown = serde_json::to_string(&fixture.current(&commission.id)).unwrap();
        assert!(!shown.contains(&token), "{NO_TOKEN}");
    }

    fn worker_named(session: &str) -> Worker {
        Worker {
            session: session.into(),
            route: format!("route-{session}"),
            name: Some(session.into()),
            handle: None,
        }
    }

    fn refusal(error: CommissionError) -> Refusal {
        match error {
            CommissionError::WrongState { .. } => Refusal::WrongState,
            CommissionError::ApprovalPending => Refusal::ApprovalPending,
            CommissionError::RevisionConflict { .. } => Refusal::RevisionConflict,
            CommissionError::NotAssignee => Refusal::NotAssignee,
            error => panic!("unexpected commission error: {error}"),
        }
    }

    fn work_refusal(error: CommissionError) -> WorkRefusal {
        match error {
            CommissionError::Log(MessageLogError::Refused(refusal)) => refusal,
            error => panic!("expected a work refusal, got {error}"),
        }
    }

    #[test_case(Stage::Requested, Action::Accept, Ok(CommissionState::Accepted); "requested_accept")]
    #[test_case(Stage::Requested, Action::Decline, Ok(CommissionState::Declined); "requested_decline")]
    #[test_case(Stage::Requested, Action::Cancel, Ok(CommissionState::Cancelled); "requested_cancel")]
    #[test_case(Stage::Requested, Action::Claim, Err(Refusal::WrongState); "requested_claim")]
    #[test_case(Stage::Requested, Action::Approve, Err(Refusal::WrongState); "requested_approve_unneeded")]
    #[test_case(Stage::AwaitingApproval, Action::Accept, Err(Refusal::ApprovalPending); "awaiting_accept")]
    #[test_case(Stage::AwaitingApproval, Action::Approve, Ok(CommissionState::Requested); "awaiting_approve")]
    #[test_case(Stage::AwaitingApproval, Action::Reject, Ok(CommissionState::Declined); "awaiting_reject")]
    #[test_case(Stage::Accepted, Action::Claim, Ok(CommissionState::InProgress); "accepted_claim")]
    #[test_case(Stage::Accepted, Action::Decline, Ok(CommissionState::Declined); "accepted_decline")]
    #[test_case(Stage::Accepted, Action::Accept, Err(Refusal::WrongState); "accepted_accept")]
    #[test_case(Stage::Accepted, Action::Complete, Err(Refusal::WrongState); "accepted_complete")]
    #[test_case(Stage::InProgress, Action::Progress, Ok(CommissionState::InProgress); "in_progress_progress")]
    #[test_case(Stage::InProgress, Action::Complete, Ok(CommissionState::Completed); "in_progress_complete")]
    #[test_case(Stage::InProgress, Action::Fail, Ok(CommissionState::Failed); "in_progress_fail")]
    #[test_case(Stage::InProgress, Action::Cancel, Ok(CommissionState::Cancelled); "in_progress_cancel")]
    #[test_case(Stage::InProgress, Action::Decline, Err(Refusal::WrongState); "in_progress_decline")]
    #[test_case(Stage::InProgress, Action::Claim, Err(Refusal::WrongState); "in_progress_claim")]
    #[test_case(Stage::Completed, Action::Cancel, Err(Refusal::WrongState); "completed_cancel")]
    #[test_case(Stage::Completed, Action::Complete, Err(Refusal::WrongState); "completed_complete")]
    #[test_case(Stage::Cancelled, Action::Accept, Err(Refusal::WrongState); "cancelled_accept")]
    #[test_case(Stage::Cancelled, Action::Cancel, Err(Refusal::WrongState); "cancelled_cancel")]
    fn commission_transitions(
        stage: Stage,
        action: Action,
        expected: Result<CommissionState, Refusal>,
    ) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(stage);
        let assignee = fixture.assignee;

        let outcome = fixture.act(action, &commission, &token, commission.revision, assignee);

        let after = fixture.current(&commission.id);
        match expected {
            Ok(state) => {
                let moved = outcome.unwrap();
                assert_eq!(moved.state, state);
                assert_eq!(moved, after);
                assert_eq!(after.revision, commission.revision + 1);
            }
            Err(expected) => {
                assert_eq!(refusal(outcome.unwrap_err()), expected);
                assert_eq!(after, commission, "a refused transition changes nothing");
            }
        }
    }

    #[test_case(Action::Approve; "approve")]
    #[test_case(Action::Reject; "reject")]
    #[test_case(Action::Accept; "accept")]
    #[test_case(Action::Decline; "decline")]
    #[test_case(Action::Cancel; "cancel")]
    fn a_stale_revision_is_refused(action: Action) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::AwaitingApproval);
        let assignee = fixture.assignee;

        let outcome = fixture.act(
            action,
            &commission,
            &token,
            commission.revision - 1,
            assignee,
        );

        assert_eq!(refusal(outcome.unwrap_err()), Refusal::RevisionConflict);
        assert_eq!(fixture.current(&commission.id), commission);
    }

    #[test_case(Action::Accept; "accept")]
    #[test_case(Action::Decline; "decline")]
    #[test_case(Action::Claim; "claim")]
    fn only_the_assignee_takes_a_commission_on(action: Action) {
        let mut fixture = Fixture::new();
        let stage = match action {
            Action::Claim => Stage::Accepted,
            _ => Stage::Requested,
        };
        let (commission, token) = fixture.reach(stage);
        let requester = fixture.requester;

        let outcome = fixture.act(action, &commission, &token, commission.revision, requester);

        assert_eq!(refusal(outcome.unwrap_err()), Refusal::NotAssignee);
        assert_eq!(fixture.current(&commission.id), commission);
    }

    /// A repeat answers the first commission with its request mail, still pending delivery, and
    /// the first answer kept for it, whether or not the owner's approval setting changed in
    /// between.
    #[test_case(TEXT, false, true; "same_request")]
    #[test_case(TEXT, true, true; "same_request_once_approval_is_required")]
    #[test_case(OTHER_TEXT, false, false; "another_request")]
    fn a_repeated_key_replays_only_the_same_request(
        text: &str,
        needs_approval: bool,
        replayed: bool,
    ) {
        let mut fixture = Fixture::new();
        let first = fixture.request(false);
        for answer in [ANSWER, OTHER_ANSWER] {
            let kept = fixture.commissions().answered(&first.id, answer).unwrap();
            assert_eq!(kept, ANSWER);
        }
        let events = MailEvents::open(&fixture.state).unwrap();
        let logged = events.after(0, usize::MAX).unwrap().len();

        let new = fixture.new_commission(text, needs_approval);
        let requester = fixture.requester;
        let digest = request_digest(&new.target, text, new.deadline_ms);
        let looked_up = fixture.commissions().replay(&requester, KEY, &digest);
        let again = fixture.commissions().request(&new, NOW_MS);

        match (looked_up, again) {
            (Ok(Some(looked_up)), Ok(Requested::Replayed(replay))) => {
                assert!(replayed);
                assert_eq!(looked_up, *replay);
                let Replay::Kept(kept) = *replay else {
                    panic!("{KEPT}");
                };
                let KeptRequest {
                    commission,
                    request,
                    delivery,
                    answer,
                } = *kept;
                assert_eq!(commission, first);
                assert_eq!(answer.as_deref(), Some(ANSWER));
                assert_eq!(
                    request.map(|stored| stored.message),
                    Some(fixture.new_commission(TEXT, false).request)
                );
                let delivery = delivery.unwrap();
                assert_eq!(
                    (
                        delivery.recipient_session.as_str(),
                        delivery.status.as_str()
                    ),
                    (ASSIGNEE_ADDRESS, PENDING)
                );
            }
            (
                Err(CommissionError::IdempotencyMismatch),
                Err(CommissionError::IdempotencyMismatch),
            ) => assert!(!replayed),
            other => panic!("unexpected repeat outcome: {other:?}"),
        }
        assert_eq!(events.after(0, usize::MAX).unwrap().len(), logged);
    }

    #[test]
    fn every_change_appends_one_event_with_the_commission() {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::Accepted);

        let events = MailEvents::open(&fixture.state)
            .unwrap()
            .after(0, usize::MAX)
            .unwrap();

        let revisions: Vec<u32> = events
            .iter()
            .map(|event| {
                assert_eq!(event.event.kind, EventKind::Commission);
                assert_eq!(event.event.commission, Some(commission.id));
                serde_json::from_str::<Commission>(&event.event.body)
                    .unwrap()
                    .revision
            })
            .collect();
        assert_eq!(revisions, [1, 2]);
    }

    #[derive(Clone, Copy)]
    enum Requester {
        Session,
        Agent,
        SharedAgent,
    }

    #[test_case(true, Requester::Session, [true, true]; "a_session_of_this_space")]
    #[test_case(true, Requester::Agent, [true, true]; "an_agent_of_this_space")]
    #[test_case(false, Requester::Session, [false, false]; "a_session_of_another_space")]
    #[test_case(false, Requester::Agent, [false, false]; "an_agent_of_another_space")]
    #[test_case(false, Requester::SharedAgent, [true, false]; "a_shared_agent_of_another_space")]
    fn an_event_names_the_requester_where_it_is_known(
        neighbours: bool,
        requester: Requester,
        [named, located]: [bool; 2],
    ) {
        let mut fixture = Fixture::new();
        let mut registry = AgentRegistry::open(&fixture.state).unwrap();
        let private = NewSpace {
            name: PRIVATE_NAME.into(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let private = registry.spaces().create(private, USER).unwrap().id;
        let home = if neighbours { GENERAL } else { private };
        let mut register = |id: AgentId, space: SpaceId, persistent: bool| {
            let agent = NewAgent {
                id,
                node: NODE.into(),
                origin_hub: NODE.into(),
                generated: false,
                created_ms: NOW_MS,
            };
            registry.register(&agent).unwrap();
            let (id, db) = (id.to_string(), fixture.log.database.connection());
            db.execute(
                "INSERT INTO agent_aliases (alias, generation, agent_id, requires_agent_id, bound_ms)
                 VALUES (?1, 1, ?2, 0, 0)",
                [scoped(space, &id.to_lowercase()), id.clone()],
            )
            .unwrap();
            if persistent {
                db.execute(
                    "UPDATE agents SET persistent = 1 WHERE agent_id = ?1",
                    [&id],
                )
                .unwrap();
                spaces::place(db, ItemKind::Agent, &id, space, USER).unwrap();
            }
        };
        register(fixture.assignee, GENERAL, false);
        register(
            fixture.requester,
            home,
            !matches!(requester, Requester::Session),
        );
        if matches!(requester, Requester::SharedAgent) {
            registry
                .spaces()
                .share(
                    ItemKind::Agent,
                    &fixture.requester.to_string(),
                    GENERAL,
                    Some(Access::Use),
                    USER,
                )
                .unwrap();
        }
        let (commission, _) = fixture.reach(Stage::Accepted);
        let author = Some(fixture.requester);
        fixture
            .commissions()
            .guide(&commission.id, None, &guidance(author, false), NOW_MS)
            .unwrap();

        let events = MailEvents::open(&fixture.state).unwrap();
        let (_, shown) = events.after_in(GENERAL, 0, usize::MAX).unwrap();
        assert_eq!(shown.len(), events.after(0, usize::MAX).unwrap().len());
        for logged in shown {
            let body: Value = serde_json::from_str(&logged.event.body).unwrap();
            if logged.event.kind == EventKind::CommissionNote {
                assert_eq!(body.get("author").is_some(), named);
                continue;
            }
            assert_eq!(body.get("requester").is_some(), named);
            assert_eq!(body.get("requester_route").is_some(), located);
        }
        if !neighbours {
            assert_eq!(events.after_in(private, 0, usize::MAX).unwrap().1, []);
        }
    }

    #[test]
    fn a_lapsed_lease_is_refused_before_any_sweep() {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        let id = commission.id;
        let expired = WorkRefusal::LeaseExpired {
            work: commission.work.clone().unwrap(),
        };

        assert_eq!(
            work_refusal(
                fixture
                    .commissions()
                    .renew(&id, &token, LAPSED_MS)
                    .unwrap_err()
            ),
            expired
        );
        let assignee = fixture.assignee;
        assert_eq!(
            work_refusal(
                fixture
                    .commissions()
                    .report(
                        &id,
                        &token,
                        &report(ReportKind::Progress, assignee),
                        LAPSED_MS
                    )
                    .unwrap_err()
            ),
            expired
        );
        assert_eq!(
            work_refusal(
                fixture
                    .commissions()
                    .complete(&id, &token, RESULT, &[], LAPSED_MS)
                    .unwrap_err()
            ),
            expired
        );
        assert_eq!(fixture.current(&id), commission);
    }

    #[test]
    fn a_reclaimed_commission_refuses_the_old_token() {
        let mut fixture = Fixture::new();
        let (commission, old_token) = fixture.reach(Stage::InProgress);
        let id = commission.id;
        let new_token = fixture.claim(&commission, OTHER_WORKER, LAPSED_MS);
        let stale = |error| matches!(work_refusal(error), WorkRefusal::Stale { .. });

        assert!(stale(
            fixture
                .commissions()
                .renew(&id, &old_token, LAPSED_MS)
                .unwrap_err()
        ));
        assert!(stale(
            fixture
                .commissions()
                .complete(&id, &old_token, RESULT, &[], LAPSED_MS)
                .unwrap_err()
        ));
        let completed = fixture
            .commissions()
            .complete(&id, &new_token, RESULT, &[], LAPSED_MS)
            .unwrap();
        assert_eq!(completed.state, CommissionState::Completed);
        assert_eq!(completed.result.as_deref(), Some(RESULT));
    }

    #[test]
    fn a_cancelled_commission_voids_its_token() {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        fixture
            .commissions()
            .cancel(&commission.id, commission.revision, REASON, NOW_MS)
            .unwrap();

        let late = fixture
            .commissions()
            .complete(&commission.id, &token, RESULT, &[], NOW_MS)
            .unwrap_err();

        assert_eq!(refusal(late), Refusal::WrongState);
    }

    #[test]
    fn group_operations_never_reach_a_commission_item() {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::Accepted);
        let work = commission.work.clone().unwrap();
        let retention = Retention {
            days: RETENTION_DAYS,
            max_messages: MAX_MESSAGES,
        };
        let mut log = MessageLog::open(&fixture.state, &retention, NOW_MS).unwrap();

        let cancelled = log.cancel_work(&work, NOW_MS).unwrap_err();

        assert!(matches!(
            cancelled,
            MessageLogError::Refused(WorkRefusal::UnknownWork(name)) if name == work
        ));
        assert!(log.groups().unwrap().is_empty());
        assert_eq!(fixture.current(&commission.id), commission);
    }

    #[test]
    fn the_hub_finds_deadlines_holders_and_an_agents_commissions() {
        let mut fixture = Fixture::new();
        let new = NewCommission {
            deadline_ms: Some(LAPSED_MS),
            ..fixture.new_commission(TEXT, false)
        };
        let Requested::Created(requested) = fixture.commissions().request(&new, NOW_MS).unwrap()
        else {
            panic!("a fresh key replayed");
        };
        let id = requested.id;
        let assignee = fixture.assignee;
        let accepted = fixture
            .commissions()
            .accept(&id, &assignee, requested.revision, NOW_MS)
            .unwrap();
        assert_eq!(fixture.commissions().holder(&id).unwrap(), None);
        fixture.claim(&accepted, WORKER, NOW_MS);
        let route = worker_named(WORKER).route;

        let commissions = fixture.commissions();
        assert_eq!(commissions.next_deadline().unwrap(), Some(LAPSED_MS));
        assert_eq!(commissions.holder(&id).unwrap(), Some(route.clone()));
        assert!(commissions.overdue_holders(NOW_MS).unwrap().is_empty());
        assert_eq!(
            commissions.overdue_holders(LAPSED_MS).unwrap(),
            [(id, route)]
        );
        for agent in [fixture.requester, fixture.assignee] {
            let listed = fixture.commissions().of_agent(&agent, 1).unwrap();
            assert_eq!(
                listed.iter().map(|listed| listed.id).collect::<Vec<_>>(),
                [id]
            );
        }
        assert!(
            fixture
                .commissions()
                .of_agent(&AgentId::generate(), 1)
                .unwrap()
                .is_empty()
        );
        fixture.commissions().expire(LAPSED_MS).unwrap();
        assert_eq!(fixture.commissions().next_deadline().unwrap(), None);
    }

    #[test_case(Action::Approve, Some(HELD_MAIL); "approve_hands_it_back")]
    #[test_case(Action::Reject, None; "reject_drops_it")]
    #[test_case(Action::Cancel, None; "cancel_drops_it")]
    fn mail_held_for_an_approval_leaves_with_it(action: Action, handed: Option<&str>) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::AwaitingApproval);
        assert_eq!(
            fixture.held_mail(&commission.id).as_deref(),
            Some(HELD_MAIL)
        );
        let assignee = fixture.assignee;

        let released = match action {
            Action::Approve => {
                let recipient = fixture.new_commission(TEXT, true).recipient;
                let (_, released) = fixture
                    .commissions()
                    .approve(&commission.id, commission.revision, NOW_MS, |mail| {
                        Ok((recipient, mail.to_owned()))
                    })
                    .unwrap();
                Some(released)
            }
            _ => {
                fixture
                    .act(action, &commission, &token, commission.revision, assignee)
                    .unwrap();
                None
            }
        };

        assert_eq!(released.as_deref(), handed);
        assert_eq!(fixture.held_mail(&commission.id), None);
    }

    /// An approval whose held mail is missing or cannot be read commits nothing, so the request
    /// still awaits approval with whatever mail it held, and no delivery was recorded for it.
    #[test_case(false, NO_HELD_MAIL, None; "missing")]
    #[test_case(true, UNREADABLE, Some(HELD_MAIL); "undecodable")]
    fn an_unreadable_held_mail_leaves_the_request_awaiting_approval(
        held: bool,
        refusal: &str,
        kept_mail: Option<&str>,
    ) {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::AwaitingApproval);
        if !held {
            fixture
                .commissions()
                .database
                .connection()
                .execute(
                    "UPDATE commissions SET held_mail = NULL WHERE commission_id = ?1",
                    [commission.id.to_string()],
                )
                .unwrap();
        }

        let error = fixture
            .commissions()
            .approve::<()>(&commission.id, commission.revision, NOW_MS, |_| {
                Err(UNREADABLE.to_owned())
            })
            .unwrap_err();

        assert!(
            matches!(&error, CommissionError::HeldMail(reason) if reason == refusal),
            "{error:?}"
        );
        let current = fixture.current(&commission.id);
        assert_eq!(
            (current.revision, current.approval),
            (commission.revision, Approval::Pending)
        );
        assert_eq!(fixture.held_mail(&commission.id).as_deref(), kept_mail);
        let new = fixture.new_commission(TEXT, true);
        let digest = request_digest(&new.target, TEXT, new.deadline_ms);
        let requester = fixture.requester;
        let replay = fixture.commissions().replay(&requester, KEY, &digest);
        let Ok(Some(Replay::Kept(kept))) = replay else {
            panic!("{KEPT}: {replay:?}");
        };
        assert!(kept.delivery.is_none(), "{:?}", kept.delivery);
    }

    #[test]
    fn a_list_filters_and_pages_newest_first() {
        let mut fixture = Fixture::new();
        let keys = ["first", "second", "third"];
        let mut ids = Vec::new();
        for (index, key) in keys.into_iter().enumerate() {
            let new = fixture.new_keyed(key, TEXT, index == 1);
            let Requested::Created(created) = fixture.commissions().request(&new, NOW_MS).unwrap()
            else {
                panic!("a fresh key replayed");
            };
            ids.push(created.id);
        }
        let ids_of = |page: &super::CommissionPage| {
            page.commissions
                .iter()
                .map(|listed| listed.commission.id)
                .collect::<Vec<_>>()
        };

        let first = fixture
            .commissions()
            .list(&CommissionQuery {
                limit: PAGE,
                ..CommissionQuery::default()
            })
            .unwrap();
        let rest = fixture
            .commissions()
            .list(&CommissionQuery {
                limit: PAGE,
                before: first.next,
                ..CommissionQuery::default()
            })
            .unwrap();
        let awaiting = fixture
            .commissions()
            .list(&CommissionQuery {
                state: Some(CommissionState::Requested),
                approval: Some(Approval::Pending),
                limit: PAGE,
                ..CommissionQuery::default()
            })
            .unwrap();
        let strangers = fixture
            .commissions()
            .list(&CommissionQuery {
                agent: Some(AgentId::generate()),
                limit: PAGE,
                ..CommissionQuery::default()
            })
            .unwrap();
        let [requested, assigned] = [fixture.requester, fixture.assignee].map(|agent| {
            fixture
                .commissions()
                .list(&CommissionQuery {
                    requester: Some(agent),
                    limit: keys.len(),
                    ..CommissionQuery::default()
                })
                .unwrap()
        });

        assert_eq!(ids_of(&first), [ids[2], ids[1]]);
        assert_eq!(first.next, Some(ids[1]));
        assert_eq!((ids_of(&rest), rest.next), (vec![ids[0]], None));
        assert_eq!(ids_of(&awaiting), [ids[1]]);
        assert_eq!(awaiting.commissions[0].text.as_deref(), Some(TEXT));
        assert!(strangers.commissions.is_empty());
        assert_eq!(ids_of(&requested), [ids[2], ids[1], ids[0]]);
        assert!(assigned.commissions.is_empty());
    }

    #[test_case(ReportKind::Progress, Some(QUESTION); "progress_becomes_the_progress")]
    #[test_case(ReportKind::Question, None; "a_question_leaves_the_progress")]
    #[test_case(ReportKind::Blocked, None; "a_blocker_leaves_the_progress")]
    fn a_report_is_noted_and_shown_with_the_commission(kind: ReportKind, progress: Option<&str>) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        let new = NewReport {
            body: QUESTION.into(),
            ..report(kind, fixture.assignee)
        };

        let (reported, note) = fixture
            .commissions()
            .report(&commission.id, &token, &new, NOW_MS)
            .unwrap();

        assert_eq!(
            (note.seq, note.kind, note.body.as_str()),
            (1, kind.into(), QUESTION)
        );
        assert_eq!(reported.progress.as_deref(), progress);
        let shown = fixture
            .commissions()
            .listed(&commission.id)
            .unwrap()
            .unwrap();
        let events = MailEvents::open(&fixture.state)
            .unwrap()
            .after(0, usize::MAX)
            .unwrap();
        let noted: Vec<CommissionNote> = events
            .iter()
            .filter(|logged| logged.event.kind == EventKind::CommissionNote)
            .map(|logged| serde_json::from_str(&logged.event.body).unwrap())
            .collect();
        assert_eq!(noted, shown.notes);
        assert_eq!(shown.notes, [note]);
    }

    #[test_case(MAX_REPORTS_PER_MINUTE, 0, CommissionError::ReportsTooFast.to_string(); "too_fast")]
    #[test_case(MAX_REPORTS, REPORT_WINDOW_MS, CommissionError::ReportsExhausted.to_string(); "exhausted")]
    fn reports_past_their_caps_are_refused(reports: usize, apart_ms: u64, refusal: String) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        let new = report(ReportKind::Progress, fixture.assignee);
        let mut now_ms = NOW_MS;
        for _ in 0..reports {
            now_ms += apart_ms;
            fixture
                .commissions()
                .renew(&commission.id, &token, now_ms)
                .unwrap();
            fixture
                .commissions()
                .report(&commission.id, &token, &new, now_ms)
                .unwrap();
        }

        let refused = fixture
            .commissions()
            .report(&commission.id, &token, &new, now_ms + apart_ms)
            .unwrap_err();

        assert_eq!(refused.to_string(), refusal);
        let notes = fixture
            .commissions()
            .notes(&commission.id, MAX_REPORTS)
            .unwrap();
        assert_eq!(notes.len(), reports);
        let shown = fixture
            .commissions()
            .listed(&commission.id)
            .unwrap()
            .unwrap();
        assert_eq!(shown.notes.len(), reports.min(MAX_SHOWN_NOTES));
        assert_eq!(shown.notes.last(), notes.last());
    }

    #[test_case(Stage::InProgress, Action::Complete, true; "complete")]
    #[test_case(Stage::InProgress, Action::Fail, true; "fail")]
    #[test_case(Stage::Requested, Action::Decline, true; "decline")]
    #[test_case(Stage::AwaitingApproval, Action::Reject, true; "reject")]
    #[test_case(Stage::InProgress, Action::Cancel, true; "cancel")]
    #[test_case(Stage::InProgress, Action::Progress, false; "progress")]
    #[test_case(Stage::Requested, Action::Accept, false; "accept")]
    fn a_finishing_transition_owes_the_requester_its_outcome(
        stage: Stage,
        action: Action,
        due: bool,
    ) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(stage);
        let assignee = fixture.assignee;

        fixture
            .act(action, &commission, &token, commission.revision, assignee)
            .unwrap();

        let owed = fixture.commissions().due_outcomes(PAGE).unwrap();
        assert_eq!(
            owed.iter().map(|owed| owed.id).collect::<Vec<_>>(),
            due.then_some(commission.id).into_iter().collect::<Vec<_>>()
        );
        fixture
            .commissions()
            .outcome_mailed(&commission.id)
            .unwrap();
        assert!(fixture.commissions().due_outcomes(PAGE).unwrap().is_empty());
    }

    fn guidance(author: Option<AgentId>, interrupt: bool) -> NewGuidance {
        NewGuidance {
            author,
            body: GUIDANCE.into(),
            route: GUIDANCE_ROUTE.into(),
            message_id: NOTE_MAIL.into(),
            interrupt,
        }
    }

    impl Fixture {
        /// Records the mail that carried guidance `message_id` to the
        /// assignee, which reached `status`.
        fn mail_guidance(&mut self, message_id: &str, status: &str) {
            let mut message = self.new_keyed(message_id, GUIDANCE, false).request;
            message.sender.route = GUIDANCE_ROUTE.into();
            let recipient = MessageRecipient {
                session: ASSIGNEE_ADDRESS.into(),
                name: None,
                handle: None,
                space: None,
            };
            self.log
                .record(&message, slice::from_ref(&recipient))
                .unwrap();
            self.log
                .transition(GUIDANCE_ROUTE, message_id, &recipient, status, None, NOW_MS)
                .unwrap();
        }
    }

    #[test_case(Stage::Accepted, false; "accepted_downgrades_an_interrupt")]
    #[test_case(Stage::InProgress, true; "in_progress_keeps_an_interrupt")]
    fn guidance_is_noted_while_the_commission_is_accepted_or_in_progress(
        stage: Stage,
        interrupts: bool,
    ) {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(stage);
        let requester = fixture.requester;

        let (guided, note) = fixture
            .commissions()
            .guide(
                &commission.id,
                None,
                &guidance(Some(requester), true),
                NOW_MS,
            )
            .unwrap();

        assert_eq!(
            (note.kind, note.author, note.interrupt),
            (NoteKind::Guidance, Some(requester), interrupts)
        );
        assert_eq!(guided.revision, commission.revision + 1);
        let shown = fixture
            .commissions()
            .listed(&commission.id)
            .unwrap()
            .unwrap();
        assert_eq!(shown.notes, [note]);
    }

    #[test_case(Stage::Requested; "requested")]
    #[test_case(Stage::AwaitingApproval; "awaiting_approval")]
    #[test_case(Stage::Completed; "completed")]
    #[test_case(Stage::Cancelled; "cancelled")]
    fn guidance_outside_an_accepted_or_running_commission_is_refused(stage: Stage) {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(stage);
        let requester = fixture.requester;

        let refused = fixture
            .commissions()
            .guide(
                &commission.id,
                None,
                &guidance(Some(requester), false),
                NOW_MS,
            )
            .unwrap_err();

        assert!(
            matches!(refused, CommissionError::WrongState { .. }),
            "{refused:?}"
        );
    }

    #[test]
    fn guidance_from_another_agent_is_refused_and_the_owner_writes_without_one() {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::InProgress);
        let assignee = fixture.assignee;

        let refused = fixture
            .commissions()
            .guide(
                &commission.id,
                None,
                &guidance(Some(assignee), false),
                NOW_MS,
            )
            .unwrap_err();
        let stale = fixture
            .commissions()
            .guide(
                &commission.id,
                Some(commission.revision - 1),
                &guidance(None, false),
                NOW_MS,
            )
            .unwrap_err();
        let (_, owned) = fixture
            .commissions()
            .guide(
                &commission.id,
                Some(commission.revision),
                &guidance(None, false),
                NOW_MS,
            )
            .unwrap();

        assert!(
            matches!(refused, CommissionError::NotRequester),
            "{refused:?}"
        );
        assert!(
            matches!(stale, CommissionError::RevisionConflict { .. }),
            "{stale:?}"
        );
        assert_eq!(owned.author, None);
    }

    #[test_case(true, MAX_GUIDANCE_BYTES + 1, 1, 0, None, CommissionError::Invalid(LONG_GUIDANCE).to_string(); "too_long")]
    #[test_case(true, GUIDANCE.len(), MAX_GUIDANCE_PER_MINUTE + 1, 0, None, GUIDANCE_TOO_FAST.to_owned(); "requester_too_fast")]
    #[test_case(true, GUIDANCE.len(), MAX_UNREAD_GUIDANCE + 1, REPORT_WINDOW_MS, Some(QUEUED), GUIDANCE_UNREAD.to_owned(); "requester_unread")]
    #[test_case(true, GUIDANCE.len(), MAX_GUIDANCE + 1, REPORT_WINDOW_MS, Some(DELIVERED), GUIDANCE_EXHAUSTED.to_owned(); "requester_exhausted")]
    #[test_case(false, GUIDANCE.len(), MAX_OWNER_GUIDANCE_PER_MINUTE + 1, 0, None, GUIDANCE_TOO_FAST.to_owned(); "owner_too_fast")]
    fn guidance_past_its_caps_is_refused(
        from_requester: bool,
        bytes: usize,
        sent: usize,
        apart_ms: u64,
        reached: Option<&str>,
        refusal: String,
    ) {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::Accepted);
        let mut now_ms = NOW_MS;
        let mut last = Ok(());
        for index in 0..sent {
            let new = NewGuidance {
                body: "g".repeat(bytes),
                message_id: format!("{NOTE_MAIL}{index}"),
                ..guidance(from_requester.then_some(fixture.requester), false)
            };
            now_ms += apart_ms;
            last = fixture
                .commissions()
                .guide(&commission.id, None, &new, now_ms)
                .map(drop);
            if let Some(status) = reached {
                fixture.mail_guidance(&new.message_id, status);
            }
        }

        assert_eq!(last.unwrap_err().to_string(), refusal);
        let notes = fixture
            .commissions()
            .notes(&commission.id, MAX_GUIDANCE + 1)
            .unwrap();
        assert_eq!(notes.len(), sent - 1);
    }

    #[test_case(QUEUED, Some(INTERRUPT_UNREAD); "unread")]
    #[test_case(HELD, Some(INTERRUPT_UNREAD); "held")]
    #[test_case(DELIVERED, None; "read")]
    fn one_interrupt_waits_unread_at_most(reached: &str, refusal: Option<&str>) {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::InProgress);
        let requester = fixture.requester;
        fixture
            .commissions()
            .guide(
                &commission.id,
                None,
                &guidance(Some(requester), true),
                NOW_MS,
            )
            .unwrap();
        fixture.mail_guidance(NOTE_MAIL, reached);

        let again = NewGuidance {
            message_id: OTHER_KEY.into(),
            ..guidance(Some(requester), true)
        };
        let guided = fixture
            .commissions()
            .guide(&commission.id, None, &again, NOW_MS);

        assert_eq!(
            guided.err().map(|refused| refused.to_string()),
            refusal.map(str::to_owned)
        );
    }

    #[test]
    fn guidance_its_assignee_never_took_in_is_unread() {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::InProgress);
        let requester = fixture.requester;
        let reached = [Some(DELIVERED), Some(QUEUED), Some(DROPPED), None];
        for (index, status) in reached.iter().enumerate() {
            let new = NewGuidance {
                message_id: format!("{NOTE_MAIL}{index}"),
                ..guidance(Some(requester), false)
            };
            fixture
                .commissions()
                .guide(
                    &commission.id,
                    None,
                    &new,
                    NOW_MS + index as u64 * REPORT_WINDOW_MS,
                )
                .unwrap();
            if let Some(status) = status {
                fixture.mail_guidance(&new.message_id, status);
            }
        }

        let unread = fixture
            .commissions()
            .unread_guidance(&commission.id, GUIDANCE_ROUTE)
            .unwrap();

        assert_eq!(unread, 3);
    }

    #[test]
    fn guidance_leaves_the_assignees_reports_their_own_caps() {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        let requester = fixture.requester;
        for _ in 0..MAX_GUIDANCE_PER_MINUTE {
            fixture
                .commissions()
                .guide(
                    &commission.id,
                    None,
                    &guidance(Some(requester), false),
                    NOW_MS,
                )
                .unwrap();
        }
        let new = report(ReportKind::Question, fixture.assignee);
        for _ in 0..MAX_REPORTS_PER_MINUTE {
            fixture
                .commissions()
                .report(&commission.id, &token, &new, NOW_MS)
                .unwrap();
        }
    }

    #[test]
    fn a_withdrawn_commission_owes_no_outcome_and_an_expired_one_does() {
        let mut fixture = Fixture::new();
        let (withdrawn, _) = fixture.reach(Stage::InProgress);
        fixture
            .commissions()
            .withdraw(&withdrawn.id, withdrawn.revision, REASON, NOW_MS)
            .unwrap();
        let new = NewCommission {
            deadline_ms: Some(LAPSED_MS),
            ..fixture.new_keyed(OTHER_KEY, TEXT, false)
        };
        let Requested::Created(expiring) = fixture.commissions().request(&new, NOW_MS).unwrap()
        else {
            panic!("a fresh key replayed");
        };

        fixture.commissions().expire(LAPSED_MS).unwrap();

        let owed = fixture.commissions().due_outcomes(PAGE).unwrap();
        assert_eq!(
            owed.iter().map(|owed| owed.id).collect::<Vec<_>>(),
            [expiring.id]
        );
    }

    #[test_case(true, REQUEST_EXPIRED; "expired")]
    #[test_case(false, REQUEST_UNDELIVERED; "dead_lettered")]
    fn a_commission_whose_request_is_lost_fails_once_with_the_reason(expired: bool, lost: &str) {
        let mut fixture = Fixture::new();
        let requested = fixture.request(false);
        fixture.lose_mail(&requested.id, REQUEST_MAIL, expired);

        let failed = fixture.commissions().expire(LAPSED_MS).unwrap();

        assert_eq!(failed.len(), 1);
        assert_eq!(
            (failed[0].id, failed[0].state, failed[0].reason.clone()),
            (
                requested.id,
                CommissionState::Failed,
                Some(format!("{lost}: {PROBLEM}"))
            )
        );
        let owed = fixture.commissions().due_outcomes(PAGE).unwrap();
        assert_eq!(owed.len(), 1);
        assert!(fixture.commissions().expire(LAPSED_MS).unwrap().is_empty());
    }

    #[test_case(Stage::Requested, GUIDANCE_MAIL; "guidance")]
    #[test_case(Stage::Requested, OTHER_MAIL; "mail_about_no_commission")]
    #[test_case(Stage::Requested, UNREADABLE_MAIL; "unreadable_mail")]
    #[test_case(Stage::Accepted, REQUEST_MAIL; "the_request_of_an_accepted_commission")]
    fn other_lost_mail_fails_no_commission(stage: Stage, delivery: &str) {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(stage);
        fixture.lose_mail(&commission.id, delivery, true);

        assert!(fixture.commissions().expire(LAPSED_MS).unwrap().is_empty());
        assert_eq!(fixture.current(&commission.id).state, commission.state);
    }

    #[test_case(true, COMMISSION_RETENTION_MS, 0; "finished_within_retention_stays")]
    #[test_case(true, COMMISSION_RETENTION_MS + 1, 1; "finished_past_retention_goes")]
    #[test_case(false, COMMISSION_RETENTION_MS + 1, 0; "open_past_retention_stays")]
    fn pruning_drops_finished_commissions_past_retention_with_their_notes(
        finish: bool,
        age_ms: u64,
        pruned: usize,
    ) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        let new = report(ReportKind::Progress, fixture.assignee);
        fixture
            .commissions()
            .report(&commission.id, &token, &new, NOW_MS)
            .unwrap();
        if finish {
            fixture
                .commissions()
                .complete(&commission.id, &token, RESULT, &[], NOW_MS)
                .unwrap();
        }

        assert_eq!(
            fixture.commissions().prune(NOW_MS + age_ms).unwrap(),
            pruned
        );

        let notes: i64 = fixture
            .commissions()
            .database
            .connection()
            .query_row("SELECT count(*) FROM commission_notes", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(notes, if pruned == 0 { 1 } else { 0 });
        assert_eq!(
            fixture
                .commissions()
                .commission(&commission.id)
                .unwrap()
                .is_some(),
            pruned == 0
        );
    }

    /// Pruning keeps a finished commission's key: the same request answers what the hub first
    /// answered, and another request under the key still refuses, so neither makes a commission.
    #[test_case(TEXT, true; "same_request")]
    #[test_case(OTHER_TEXT, false; "another_request")]
    fn a_pruned_commission_keeps_its_key(text: &str, replayed: bool) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        let mut commissions = fixture.commissions();
        commissions.answered(&commission.id, ANSWER).unwrap();
        commissions
            .complete(&commission.id, &token, RESULT, &[], NOW_MS)
            .unwrap();
        let pruned_ms = NOW_MS + COMMISSION_RETENTION_MS + 1;
        assert_eq!(commissions.prune(pruned_ms).unwrap(), 1);

        let new = fixture.new_commission(text, false);
        let again = fixture.commissions().request(&new, pruned_ms);

        match again {
            Ok(Requested::Replayed(replay)) => {
                assert!(replayed);
                assert_eq!(
                    *replay,
                    Replay::Pruned {
                        answer: Some(ANSWER.into())
                    }
                );
            }
            Err(CommissionError::IdempotencyMismatch) => assert!(!replayed),
            other => panic!("unexpected repeat outcome: {other:?}"),
        }
    }

    /// The request mail of a held request has no delivery until the owner's approval releases
    /// it in the same transaction, so a rejected request leaves none pending.
    #[test_case(Action::Approve, Some(PENDING); "released")]
    #[test_case(Action::Reject, None; "rejected")]
    fn a_held_request_has_no_delivery_until_released(action: Action, status: Option<&str>) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::AwaitingApproval);
        let assignee = fixture.assignee;
        fixture
            .act(action, &commission, &token, commission.revision, assignee)
            .unwrap();

        let new = fixture.new_commission(TEXT, true);
        let digest = request_digest(&new.target, TEXT, new.deadline_ms);
        let requester = fixture.requester;
        let replay = fixture.commissions().replay(&requester, KEY, &digest);
        let Ok(Some(Replay::Kept(kept))) = replay else {
            panic!("{KEPT}: {replay:?}");
        };
        assert_eq!(
            kept.delivery.map(|delivery| delivery.status),
            status.map(str::to_owned)
        );
    }

    #[test_case(Stage::Requested, Action::Decline, true; "declined_by_the_assignee")]
    #[test_case(Stage::InProgress, Action::Fail, true; "failed")]
    #[test_case(Stage::AwaitingApproval, Action::Reject, false; "rejected_by_the_owner")]
    #[test_case(Stage::InProgress, Action::Complete, false; "completed")]
    fn a_failure_waits_for_the_owner_until_dismissed(stage: Stage, action: Action, waits: bool) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(stage);
        let assignee = fixture.assignee;
        fixture
            .act(action, &commission, &token, commission.revision, assignee)
            .unwrap();

        let (failures, total) = fixture.commissions().undismissed_failures(PAGE).unwrap();
        let listed: Vec<_> = failures.iter().map(|listed| listed.commission.id).collect();
        assert_eq!(listed, if waits { vec![commission.id] } else { vec![] });
        assert_eq!(total, listed.len());

        assert_eq!(
            fixture
                .commissions()
                .dismiss(&commission.id, NOW_MS)
                .unwrap(),
            waits
        );
        assert_eq!(
            fixture.commissions().undismissed_failures(PAGE).unwrap().1,
            0
        );
    }
}
