//! Durable hooks: the binding a session keeps for every hook it
//! armed, the script versions its firings ran, and a trace of each firing with
//! the actions it took. Bindings, sources and firings belong to a session and
//! go with it through the schema's cascade; actions belong to a firing the
//! same way.
//!
//! State commits only at the revision its writer loaded, so a firing that
//! raced a human edit learns it lost instead of writing old state back, and a
//! firing commits in the same transaction as its final status. The trace is
//! bounded: an oversized body keeps a valid JSON preview flagged as cut, and
//! each hook keeps its newest finished firings while pending ones stay.

use std::borrow::Cow;
use std::fmt;
use std::io;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::StorageError;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::SessionId;
use crate::script_runs::{ScriptRunStatus, ScriptSurface};
use crate::sessions::{SessionDatabase, SessionError, from_i64, id_from_row, to_i64};

/// What one firing stores in full across its event, action bodies and state
/// patch. Past it, each further body keeps a [`PREVIEW_BYTES`] preview.
pub const MAX_FIRING_BYTES: usize = 256 * 1024;
pub const MAX_EVENT_BYTES: usize = 64 * 1024;
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_RESULT_BYTES: usize = 64 * 1024;
pub const PREVIEW_BYTES: usize = 4 * 1024;
pub const MAX_STATE_BYTES: usize = 64 * 1024;
pub const MAX_ARGS_BYTES: usize = 16 * 1024;
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// What an arming was authorized as: the spec and args it showed, with how it was settled.
pub const MAX_AUTHORIZATION_BYTES: usize = 128 * 1024;
/// The whole request of a delivery waiting in the outbox, kept apart from its bounded trace.
pub const MAX_PENDING_BYTES: usize = 256 * 1024;
const MAX_MARKS_BYTES: usize = 64 * 1024;
const MAX_TEXT_BYTES: usize = 4 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 256;
/// Finished firings each hook keeps per session. Pending ones stay.
pub const MAX_FINISHED_FIRINGS: usize = 100;
/// The most firings one listing answers with.
pub const MAX_FIRINGS_PER_LOAD: usize = 256;
const MAX_BINDINGS_PER_LOAD: i64 = 256;
const MAX_PENDING_PER_LOAD: i64 = 1024;
const MAX_OUTBOX_PER_LOAD: i64 = 256;
/// The most sessions the swarm view lists.
pub const MAX_HISTORY_SESSIONS: usize = 50;
const HISTORY_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const HOOK_FIRING_NOT_WAITING: &str = "hook firing is not waiting";
pub const HOOK_FIRING_FINISHED: &str = "hook firing already finished";
pub const HOOK_FIRING_END_PENDING: &str = "a hook firing must end in a final status";
pub const HOOK_COMMIT_INCOMPLETE: &str = "only a firing that completes commits state";
pub const HOOK_ACTION_FINISHED: &str = "hook action already finished";
pub const HOOK_ACTION_END_INVALID: &str =
    "a hook action must end in a final status other than delivered";
/// Why waiting `armed`, `idle`, `needs_input` and `schedule` events are
/// dropped at startup.
pub const SUPERSEDED_ON_RESUME: &str = "resume fires armed and schedules catch up";
/// Why waiting firings end when their session moves to another directory.
pub const INTERRUPTED_BY_RELOCATION: &str = "the session moved to another directory";
/// How the script run of a firing that was running when its session stopped ends.
pub const INTERRUPTED_FIRING_RUN: &str = "the session stopped while the firing ran";
const EMPTY_OBJECT: &str = "{}";
const DONE_APPLIED_RESULT: &str = r#"{"disarmed":true}"#;
const NOW_MS: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";
const PENDING_STATUSES: &str = "('queued', 'deferred', 'running')";
const WAITING_STATUSES: &str = "('queued', 'deferred')";
/// The endings that keep a consumed message from the model for good.
const KEEPING_STATUSES: &str = "('completed', 'skipped')";
const SUPERSEDED_TRIGGERS: &str = "('armed', 'idle', 'needs_input', 'schedule')";
/// A `hook_sources` row of `?1` that no binding of the session registers.
const UNBOUND_SOURCE: &str =
    "digest NOT IN (SELECT digest FROM hook_bindings WHERE session_id = ?1)";
/// The field of a saved history item naming the hook delivery it came from.
const HOOK_DELIVERY_FIELD: &str = "automation_event";

/// The bindings of every hook a session registered, the specs its firings ran by digest, the
/// firings, and the actions each took. Small columns come before the bodies so reading a row's
/// status or `bytes` never walks its overflow pages. Byte bounds live in this module rather than
/// in CHECKs, so raising one needs no table rebuild.
pub(crate) const TABLES: &str = r#"
CREATE TABLE hook_bindings (
    session_id       BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    hook             TEXT NOT NULL,
    digest           TEXT NOT NULL,
    origin           TEXT NOT NULL CHECK(origin IN ('manual', 'sdk')),
    armed            INTEGER NOT NULL CHECK(armed IN (0, 1)),
    registration     TEXT NOT NULL,
    state_revision   INTEGER NOT NULL DEFAULT 0 CHECK(state_revision >= 0),
    state_written_ms INTEGER,
    created_ms       INTEGER NOT NULL,
    updated_ms       INTEGER NOT NULL,
    bytes            INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(hook AS BLOB)) + length(CAST(digest AS BLOB))
        + length(CAST(registration AS BLOB)) + length(CAST(authorization AS BLOB))
        + length(CAST(args AS BLOB)) + length(CAST(state AS BLOB)) + length(CAST(limiter AS BLOB))
        + length(CAST(schedule AS BLOB)) + length(CAST(work_cursor AS BLOB))
    ) STORED,
    args             TEXT NOT NULL CHECK(json_valid(args)),
    authorization    TEXT NOT NULL CHECK(json_valid(authorization)),
    state            TEXT NOT NULL CHECK(json_valid(state)),
    limiter          TEXT NOT NULL CHECK(json_valid(limiter)),
    schedule         TEXT NOT NULL CHECK(json_valid(schedule)),
    work_cursor      TEXT NOT NULL CHECK(json_valid(work_cursor)),
    PRIMARY KEY(session_id, hook)
) STRICT;

CREATE TABLE hook_sources (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    digest     TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    bytes      INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(digest AS BLOB)) + length(CAST(source AS BLOB))
    ) STORED,
    source     TEXT NOT NULL,
    PRIMARY KEY(session_id, digest)
) STRICT;

CREATE TABLE hook_firings (
    fire_id           TEXT PRIMARY KEY,
    session_id        BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    hook              TEXT NOT NULL,
    digest            TEXT NOT NULL,
    registration      TEXT NOT NULL,
    trigger_kind      TEXT NOT NULL CHECK(trigger_kind IN ('armed', 'idle', 'needs_input', 'goal_finished', 'message_received', 'work_finished', 'schedule', 'commission_finished')),
    trigger_index     INTEGER NOT NULL CHECK(trigger_index >= 0),
    event_key         TEXT,
    consumed          INTEGER NOT NULL CHECK(consumed IN (0, 1)),
    status            TEXT NOT NULL CHECK(status IN ('queued', 'deferred', 'running', 'completed', 'skipped', 'released', 'failed', 'rate_limited', 'cancelled', 'paused', 'dropped', 'interrupted')),
    reason            TEXT,
    error_kind        TEXT,
    error_message     TEXT,
    error_line        INTEGER,
    error_column      INTEGER,
    repeats           INTEGER NOT NULL DEFAULT 1 CHECK(repeats >= 1),
    attempts          INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    operations        INTEGER NOT NULL DEFAULT 0 CHECK(operations >= 0),
    state_outcome     TEXT CHECK(state_outcome IN ('committed', 'conflict')),
    event_cut         INTEGER NOT NULL CHECK(event_cut IN (0, 1)),
    patch_cut         INTEGER NOT NULL DEFAULT 0 CHECK(patch_cut IN (0, 1)),
    queued_ms         INTEGER NOT NULL,
    deferred_until_ms INTEGER,
    started_ms        INTEGER,
    finished_ms       INTEGER,
    bytes             INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(fire_id AS BLOB)) + length(CAST(hook AS BLOB)) + length(CAST(digest AS BLOB))
        + coalesce(length(CAST(event_key AS BLOB)), 0) + coalesce(length(CAST(reason AS BLOB)), 0)
        + coalesce(length(CAST(error_kind AS BLOB)), 0) + coalesce(length(CAST(error_message AS BLOB)), 0)
        + length(CAST(event AS BLOB)) + coalesce(length(CAST(state_patch AS BLOB)), 0)
    ) STORED,
    event             TEXT NOT NULL CHECK(json_valid(event)),
    state_patch       TEXT CHECK(state_patch IS NULL OR json_valid(state_patch)),
    delivery          TEXT CHECK(delivery IS NULL OR json_valid(delivery))
) STRICT;

CREATE INDEX hook_firings_by_hook ON hook_firings(session_id, hook, queued_ms);
CREATE INDEX hook_firings_pending ON hook_firings(session_id, queued_ms)
    WHERE status IN ('queued', 'deferred', 'running');

CREATE TABLE hook_actions (
    fire_id       TEXT NOT NULL REFERENCES hook_firings(fire_id) ON DELETE CASCADE,
    seq           INTEGER NOT NULL CHECK(seq >= 0),
    kind          TEXT NOT NULL CHECK(kind IN ('message', 'set_goal', 'notify', 'reply', 'pause', 'log', 'done')),
    source_line   INTEGER,
    source_column INTEGER,
    request_hash  TEXT NOT NULL,
    request_cut   INTEGER NOT NULL CHECK(request_cut IN (0, 1)),
    status        TEXT NOT NULL CHECK(status IN ('running', 'done', 'failed', 'refused', 'queued', 'delivered', 'deduplicated', 'dropped', 'expired', 'interrupted')),
    result_cut    INTEGER NOT NULL DEFAULT 0 CHECK(result_cut IN (0, 1)),
    error         TEXT,
    target        TEXT,
    delivery      TEXT CHECK(delivery IN ('next', 'guide')),
    expires_ms    INTEGER,
    turn_outcome  TEXT,
    turn_cost     REAL,
    started_ms    INTEGER NOT NULL,
    finished_ms   INTEGER,
    delivered_ms  INTEGER,
    bytes         INTEGER NOT NULL GENERATED ALWAYS AS (
        length(CAST(fire_id AS BLOB)) + length(CAST(request_hash AS BLOB))
        + coalesce(length(CAST(error AS BLOB)), 0) + coalesce(length(CAST(target AS BLOB)), 0)
        + coalesce(length(CAST(turn_outcome AS BLOB)), 0)
        + length(CAST(request AS BLOB)) + coalesce(length(CAST(result AS BLOB)), 0)
        + coalesce(length(CAST(pending AS BLOB)), 0)
    ) STORED,
    request       TEXT NOT NULL CHECK(json_valid(request)),
    result        TEXT CHECK(result IS NULL OR json_valid(result)),
    pending       TEXT CHECK(pending IS NULL OR json_valid(pending)),
    PRIMARY KEY(fire_id, seq)
) STRICT;

CREATE INDEX hook_actions_queued ON hook_actions(fire_id, seq) WHERE status = 'queued';
"#;

/// Schema 70: automations became hooks. Nothing armed is carried over: the automation tables go,
/// children first, with the script runs their firings left, the script runs table takes the
/// `hook` surface, and the hook tables take their place.
pub(crate) const AUTOMATIONS_TO_HOOKS: &str = concat!(
    "
DELETE FROM script_reports WHERE run_id IN (SELECT run_id FROM script_runs WHERE surface = 'automation');
DELETE FROM script_calls WHERE run_id IN (SELECT run_id FROM script_runs WHERE surface = 'automation');
DELETE FROM script_runs WHERE surface = 'automation';
DROP TABLE automation_actions;
DROP TABLE automation_firings;
DROP TABLE automation_sources;
DROP TABLE automation_bindings;
",
    crate::script_runs::rebuild_surfaces!(current, "v69")
);

/// Per-session hook row bytes, as a scalar over the `sessions` alias.
pub(crate) const SESSION_HOOK_BYTES: &str = "coalesce((SELECT sum(bytes) \
        FROM hook_bindings WHERE session_id = sessions.id), 0) \
     + coalesce((SELECT sum(bytes) FROM hook_sources WHERE session_id = sessions.id), 0) \
     + coalesce((SELECT sum(bytes) FROM hook_firings WHERE session_id = sessions.id), 0) \
     + coalesce((SELECT sum(actions.bytes) FROM hook_actions AS actions \
        JOIN hook_firings AS firings ON firings.fire_id = actions.fire_id \
        WHERE firings.session_id = sessions.id), 0)";
const BINDING_COLUMNS: &str = "session_id, hook, digest, origin, armed, args, registration, \
     authorization, state, state_revision, state_written_ms, limiter, schedule, work_cursor, \
     created_ms, updated_ms, bytes";
const FIRING_SUMMARY_COLUMNS: &str = "f.fire_id, f.session_id, f.hook, f.digest, \
     f.trigger_kind, f.trigger_index, f.event_key, f.consumed, f.status, f.reason, f.error_kind, \
     f.error_message, f.error_line, f.error_column, f.repeats, f.attempts, f.operations, \
     f.state_outcome, f.event_cut, f.patch_cut, f.queued_ms, f.deferred_until_ms, f.started_ms, \
     f.finished_ms, f.bytes, \
     (SELECT count(*) FROM hook_actions AS a WHERE a.fire_id = f.fire_id), \
     (SELECT kind FROM hook_actions AS a WHERE a.fire_id = f.fire_id ORDER BY seq LIMIT 1)";
const FIRING_SUMMARY_WIDTH: usize = 27;
const ACTION_SUMMARY_COLUMNS: &str = "a.fire_id, a.seq, a.kind, a.source_line, a.source_column, \
     a.request_hash, a.request_cut, a.status, a.result_cut, a.error, a.target, a.delivery, \
     a.expires_ms, a.turn_outcome, a.turn_cost, a.started_ms, a.finished_ms, a.delivered_ms, \
     a.bytes";
const ACTION_SUMMARY_WIDTH: usize = 19;

text_enum! {
    HookOrigin as "hook origin" {
        Manual = "manual",
        Sdk = "sdk",
    }
}

text_enum! {
    HookTrigger as "hook trigger" {
        Armed = "armed",
        Idle = "idle",
        NeedsInput = "needs_input",
        GoalFinished = "goal_finished",
        MessageReceived = "message_received",
        WorkFinished = "work_finished",
        Schedule = "schedule",
        CommissionFinished = "commission_finished",
    }
}

text_enum! {
    HookFiringStatus as "hook firing status" {
        Queued = "queued",
        Deferred = "deferred",
        Running = "running",
        Completed = "completed",
        Skipped = "skipped",
        Released = "released",
        Failed = "failed",
        RateLimited = "rate_limited",
        Cancelled = "cancelled",
        Paused = "paused",
        Dropped = "dropped",
        Interrupted = "interrupted",
    }
}

text_enum! {
    HookStateOutcome as "hook state outcome" {
        Committed = "committed",
        Conflict = "conflict",
    }
}

text_enum! {
    HookActionKind as "hook action kind" {
        Message = "message",
        SetGoal = "set_goal",
        Notify = "notify",
        Reply = "reply",
        Pause = "pause",
        Done = "done",
        Log = "log",
    }
}

text_enum! {
    HookActionStatus as "hook action status" {
        Running = "running",
        Done = "done",
        Failed = "failed",
        Refused = "refused",
        Queued = "queued",
        Delivered = "delivered",
        Deduplicated = "deduplicated",
        Dropped = "dropped",
        Expired = "expired",
        Interrupted = "interrupted",
    }
}

text_enum! {
    HookDelivery as "hook delivery" {
        Next = "next",
        Guide = "guide",
    }
}

impl HookFiringStatus {
    /// Waiting or running: a firing the trace never prunes.
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Queued | Self::Deferred | Self::Running)
    }

    /// The endings that commit state: running to the end, `skip` or `release`.
    const fn completes(self) -> bool {
        matches!(self, Self::Completed | Self::Skipped | Self::Released)
    }
}

impl HookActionStatus {
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Running | Self::Queued)
    }
}

/// One `hook_bindings` row. JSON columns stay opaque strings the caller
/// has already validated; the revision, timestamps and `bytes` are assigned by
/// storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookBindingRow {
    pub session_id: SessionId,
    pub hook: String,
    /// The digest of the spec the binding runs, stored in `hook_sources`.
    pub digest: String,
    pub origin: HookOrigin,
    pub armed: bool,
    pub args: String,
    /// The version of the registration: its spec digest and args together. Firings of an
    /// older version neither commit state nor disarm the binding.
    pub registration: String,
    /// JSON: what arming was authorized as, which firings and deliveries check again.
    pub authorization: String,
    pub state: String,
    pub state_revision: u64,
    pub state_written_ms: Option<u64>,
    /// Acting times, failure streak and backoff, as the runtime keeps them.
    pub limiter: String,
    pub schedule: String,
    pub work_cursor: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub bytes: u64,
}

/// How a session arms a hook. Arming again replaces these and keeps
/// the binding's state and marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookArming {
    pub session_id: SessionId,
    pub hook: String,
    pub digest: String,
    pub origin: HookOrigin,
    pub armed: bool,
    pub args: String,
    pub registration: String,
    pub authorization: String,
}

/// Binding marks that survive a restart. `None` leaves a mark alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookMarks {
    pub limiter: Option<String>,
    pub schedule: Option<String>,
    pub work_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateWrite {
    Committed {
        revision: u64,
    },
    /// The state moved past the revision the writer loaded, so nothing was
    /// written.
    Conflict {
        revision: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewHookFiring {
    pub fire_id: String,
    pub session_id: SessionId,
    pub hook: String,
    pub digest: String,
    /// The binding's registration when the event was recorded.
    pub registration: String,
    pub trigger: HookTrigger,
    /// The entry of `meta.triggers` the event matched.
    pub trigger_index: u32,
    pub event: String,
    /// The delivery a message event carries, which a later copy of the same
    /// message is recognized by.
    pub event_key: Option<String>,
    /// The firing owns the message it handles.
    pub consumed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiringError {
    pub kind: String,
    pub message: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// A firing as listings show it: everything but its event and state patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFiringSummary {
    pub fire_id: String,
    pub session_id: SessionId,
    pub hook: String,
    pub digest: String,
    pub trigger: HookTrigger,
    pub trigger_index: u32,
    pub event_key: Option<String>,
    pub consumed: bool,
    pub status: HookFiringStatus,
    pub reason: Option<String>,
    pub error: Option<FiringError>,
    /// How many firings the row stands for, counting the quiet skips it
    /// absorbed.
    pub repeats: u64,
    /// How often a limit deferred the firing.
    pub attempts: u64,
    /// QuickJS interrupt polls, kept in the `operations` column.
    pub polls: u64,
    pub state_outcome: Option<HookStateOutcome>,
    pub event_cut: bool,
    pub patch_cut: bool,
    pub queued_ms: u64,
    pub deferred_until_ms: Option<u64>,
    pub started_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    pub bytes: u64,
    pub action_count: u64,
    pub first_action: Option<HookActionKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFiringRow {
    pub summary: HookFiringSummary,
    pub event: String,
    /// The RFC 7396 patch the firing made to its state.
    pub state_patch: Option<String>,
    /// The consumed message the firing holds, as messaging releases it.
    pub delivery: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HookFiringDetail {
    pub firing: HookFiringRow,
    pub actions: Vec<HookActionSummary>,
}

/// How a firing ended. A commit is refused unless the firing completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFiringEnd {
    pub status: HookFiringStatus,
    pub reason: Option<String>,
    pub error: Option<FiringError>,
    pub polls: u64,
    pub state_patch: Option<String>,
    pub commit: Option<StateCommit>,
    /// The `done` action from this attempt, never an earlier deferred attempt.
    pub done_action: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateCommit {
    pub expected_revision: u64,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiringFinished {
    pub state: Option<StateWrite>,
    /// The earlier quiet skip this firing absorbed. Its row is gone, and this
    /// one counts its repeats.
    pub absorbed: Option<String>,
    /// The delivery of the consumed message an ending that does not keep it
    /// hands back. The row holds it until the release succeeds.
    pub release: Option<String>,
    pub disarmed: Option<String>,
    pub done_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewHookAction {
    pub fire_id: String,
    pub seq: u64,
    pub kind: HookActionKind,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub request_hash: String,
    /// The redacted request.
    pub request: String,
    pub status: HookActionStatus,
    pub delivery: Option<HookDelivery>,
    pub expires_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookActionEnd {
    pub status: HookActionStatus,
    pub result: Option<String>,
    pub error: Option<String>,
    /// The run id, the message id, the item it was deduplicated into, or the origin an `http`
    /// request went to.
    pub target: Option<String>,
}

/// An action as a trace lists it: everything but its request and result,
/// which load on demand.
#[derive(Debug, Clone, PartialEq)]
pub struct HookActionSummary {
    pub fire_id: String,
    pub seq: u64,
    pub kind: HookActionKind,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub request_hash: String,
    pub request_cut: bool,
    pub status: HookActionStatus,
    pub result_cut: bool,
    pub error: Option<String>,
    pub target: Option<String>,
    pub delivery: Option<HookDelivery>,
    pub expires_ms: Option<u64>,
    /// What the turn a delivery started led to, written when it settled.
    pub turn_outcome: Option<String>,
    pub turn_cost: Option<f64>,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub delivered_ms: Option<u64>,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HookActionRow {
    pub summary: HookActionSummary,
    /// The redacted request.
    pub request: String,
    pub result: Option<String>,
}

/// A delivery waiting in a session's outbox.
#[derive(Debug, Clone, PartialEq)]
pub struct HookOutboxRow {
    pub hook: String,
    pub action: HookActionRow,
    /// The whole request, where the trace's `request` may be cut.
    pub pending: Option<String>,
    pub finished: bool,
    pub done_reason: Option<String>,
    /// Whether the binding still holds the registration the firing ran. A replaced hook's
    /// deliveries never go out.
    pub current: bool,
}

/// Another session the swarm view lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSessionRow {
    pub session_id: SessionId,
    pub title: String,
    /// The messaging name the session reclaims, known while it is offline.
    pub handle: Option<String>,
    pub last_activity_ms: u64,
}

/// What session start changed before anything was armed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookStartup {
    pub interrupted: usize,
    pub dropped: usize,
    /// Consumed messages that finished firings still hand back to normal
    /// delivery, oldest first.
    pub releases: Vec<HookRelease>,
}

/// A consumed message a finished firing hands back, kept until the release
/// succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRelease {
    pub fire_id: String,
    pub delivery: String,
}

/// What a hook already recorded of a message event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEventSeen {
    Unseen,
    /// A firing holds the message: it waits or runs on it, kept it by
    /// completing or skipping, or still has to release it.
    Holding,
    /// The firings saw the message without holding it, or released it.
    Handed,
}

pub(crate) struct HookTotals {
    pub(crate) firing_count: u64,
    pub(crate) action_count: u64,
    pub(crate) bytes: u64,
}

pub(crate) struct HookTrim {
    pub(crate) firing_rows: u64,
    pub(crate) action_rows: u64,
    pub(crate) source_rows: u64,
    pub(crate) bytes: u64,
}

/// The firing a finish applies to, as storage holds it.
struct Finishing {
    session_id: SessionId,
    hook: String,
    registration: String,
    status: HookFiringStatus,
    consumed: bool,
    stored: u64,
    actions: u64,
    delivery: Option<String>,
}

impl SessionDatabase {
    /// Arms, re-arms or disarms a hook for a session. A binding that
    /// already exists keeps its state and marks.
    pub fn upsert_hook_binding(&self, arming: &HookArming) -> Result<(), SessionError> {
        bounded_identifier("hook name", &arming.hook)?;
        bounded_identifier("hook digest", &arming.digest)?;
        bounded_identifier("hook registration", &arming.registration)?;
        bounded_json("hook args", &arming.args, MAX_ARGS_BYTES)?;
        bounded_json(
            "hook authorization",
            &arming.authorization,
            MAX_AUTHORIZATION_BYTES,
        )?;
        self.connection().execute(
            &format!(
                "INSERT INTO hook_bindings (session_id, hook, digest, origin, armed, \
                     args, registration, authorization, state, limiter, schedule, work_cursor, \
                     created_ms, updated_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?9, ?9, {NOW_MS}, {NOW_MS}) \
                 ON CONFLICT(session_id, hook) DO UPDATE SET digest = excluded.digest, \
                     origin = excluded.origin, armed = excluded.armed, args = excluded.args, \
                     registration = excluded.registration, \
                     authorization = excluded.authorization, updated_ms = excluded.updated_ms"
            ),
            params![
                arming.session_id.as_bytes().as_slice(),
                arming.hook,
                arming.digest,
                arming.origin.as_str(),
                arming.armed,
                arming.args,
                arming.registration,
                arming.authorization,
                EMPTY_OBJECT,
            ],
        )?;
        Ok(())
    }

    pub fn load_hook_binding(
        &self,
        session_id: SessionId,
        hook: &str,
    ) -> Result<Option<HookBindingRow>, SessionError> {
        self.connection()
            .query_row(
                &format!(
                    "SELECT {BINDING_COLUMNS} FROM hook_bindings \
                     WHERE session_id = ?1 AND hook = ?2"
                ),
                params![session_id.as_bytes().as_slice(), hook],
                |row| Ok(read_binding(row)),
            )
            .optional()?
            .transpose()
    }

    /// Every binding of a session by name. A plain read, so the swarm view
    /// uses it for other sessions too.
    pub fn load_hook_bindings(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<HookBindingRow>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT {BINDING_COLUMNS} FROM hook_bindings WHERE session_id = ?1 \
             ORDER BY hook LIMIT ?2"
        ))?;
        let mut rows = statement.query(params![
            session_id.as_bytes().as_slice(),
            MAX_BINDINGS_PER_LOAD
        ])?;
        let mut bindings = Vec::new();
        while let Some(row) = rows.next()? {
            bindings.push(read_binding(row)?);
        }
        Ok(bindings)
    }

    pub fn disarm_hook(&self, session_id: SessionId, hook: &str) -> Result<(), SessionError> {
        let changed = self.connection().execute(
            &format!(
                "UPDATE hook_bindings SET armed = 0, updated_ms = {NOW_MS} \
                 WHERE session_id = ?1 AND hook = ?2"
            ),
            params![session_id.as_bytes().as_slice(), hook],
        )?;
        binding_changed(changed, session_id, hook)
    }

    /// Saves the schedule, limiter and `work_finished` marks, so a restart
    /// neither re-fires a schedule, resets a limit window, nor repeats a work
    /// outcome.
    pub fn save_hook_marks(
        &self,
        session_id: SessionId,
        hook: &str,
        marks: &HookMarks,
    ) -> Result<(), SessionError> {
        bounded_optional_json(
            "hook limiter marks",
            marks.limiter.as_deref(),
            MAX_MARKS_BYTES,
        )?;
        bounded_optional_json(
            "hook schedule marks",
            marks.schedule.as_deref(),
            MAX_MARKS_BYTES,
        )?;
        bounded_optional_json(
            "hook work cursor",
            marks.work_cursor.as_deref(),
            MAX_MARKS_BYTES,
        )?;
        let changed = self.connection().execute(
            &format!(
                "UPDATE hook_bindings SET limiter = coalesce(?3, limiter), \
                     schedule = coalesce(?4, schedule), \
                     work_cursor = coalesce(?5, work_cursor), updated_ms = {NOW_MS} \
                 WHERE session_id = ?1 AND hook = ?2"
            ),
            params![
                session_id.as_bytes().as_slice(),
                hook,
                marks.limiter,
                marks.schedule,
                marks.work_cursor,
            ],
        )?;
        binding_changed(changed, session_id, hook)
    }

    /// Keeps the text of a script version a firing ran, so its trace shows
    /// the right lines after an edit. Returns whether the version was new.
    pub fn insert_hook_source(
        &self,
        session_id: SessionId,
        digest: &str,
        source: &str,
    ) -> Result<bool, SessionError> {
        bounded_identifier("hook source digest", digest)?;
        SessionDatabase::validate_len("hook source", source.len(), MAX_SOURCE_BYTES)?;
        let inserted = self.connection().execute(
            &format!(
                "INSERT OR IGNORE INTO hook_sources (session_id, digest, source, created_ms) \
                 VALUES (?1, ?2, ?3, {NOW_MS})"
            ),
            params![session_id.as_bytes().as_slice(), digest, source],
        )?;
        Ok(inserted == 1)
    }

    pub fn load_hook_source(
        &self,
        session_id: SessionId,
        digest: &str,
    ) -> Result<Option<String>, SessionError> {
        Ok(self
            .connection()
            .query_row(
                "SELECT source FROM hook_sources WHERE session_id = ?1 AND digest = ?2",
                params![session_id.as_bytes().as_slice(), digest],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records an event waiting for its hook, cut to
    /// [`MAX_EVENT_BYTES`] when larger, and prunes the hook's finished
    /// firings past [`MAX_FINISHED_FIRINGS`].
    pub fn insert_hook_firing(&self, firing: &NewHookFiring) -> Result<(), SessionError> {
        self.insert_firing(firing, None)
    }

    /// [`Self::insert_hook_firing`] for a firing that consumed a
    /// message: it holds the message's `delivery`, whole, until it completes
    /// or skips, or until a release of it succeeds.
    pub fn insert_consuming_hook_firing(
        &self,
        firing: &NewHookFiring,
        delivery: &str,
    ) -> Result<(), SessionError> {
        SessionDatabase::validate_payload_json("hook delivery", delivery)?;
        self.insert_firing(firing, Some(delivery))
    }

    fn insert_firing(
        &self,
        firing: &NewHookFiring,
        delivery: Option<&str>,
    ) -> Result<(), SessionError> {
        bounded_identifier("hook fire id", &firing.fire_id)?;
        bounded_identifier("hook name", &firing.hook)?;
        bounded_identifier("hook digest", &firing.digest)?;
        bounded_identifier("hook registration", &firing.registration)?;
        bounded_optional_identifier("hook event key", firing.event_key.as_deref())?;
        let (event, event_cut) = stored_body("hook event", &firing.event, MAX_EVENT_BYTES)?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        transaction.execute(
            &format!(
                "INSERT INTO hook_firings (fire_id, session_id, hook, digest, \
                     trigger_kind, trigger_index, event_key, consumed, status, event_cut, \
                     queued_ms, event, delivery, registration) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, {NOW_MS}, ?11, ?12, ?13)"
            ),
            params![
                firing.fire_id,
                firing.session_id.as_bytes().as_slice(),
                firing.hook,
                firing.digest,
                firing.trigger.as_str(),
                firing.trigger_index,
                firing.event_key,
                firing.consumed,
                HookFiringStatus::Queued.as_str(),
                event_cut,
                event.as_ref(),
                delivery,
                firing.registration,
            ],
        )?;
        let pruned = prune_finished(&transaction, firing.session_id, &firing.hook)?;
        transaction.commit()?;
        if pruned > 0 {
            tracing::debug!(
                session = %firing.session_id,
                hook = firing.hook,
                pruned,
                "pruned finished hook firings"
            );
        }
        Ok(())
    }

    /// Puts a firing back to wait until `until_ms`, as a limit does to a
    /// one-shot event, and counts the attempt. Returns the attempts so far.
    pub fn defer_hook_firing(&self, fire_id: &str, until_ms: u64) -> Result<u64, SessionError> {
        let attempts: Option<i64> = self
            .connection()
            .query_row(
                &format!(
                    "UPDATE hook_firings SET status = ?3, deferred_until_ms = ?2, \
                         attempts = attempts + 1 \
                     WHERE fire_id = ?1 AND status IN {PENDING_STATUSES} RETURNING attempts"
                ),
                params![
                    fire_id,
                    to_i64(until_ms, "hook_firings.deferred_until_ms")?,
                    HookFiringStatus::Deferred.as_str()
                ],
                |row| row.get(0),
            )
            .optional()?;
        match attempts {
            Some(attempts) => from_i64(attempts, "hook_firings.attempts"),
            None => Err(firing_refusal(
                self.connection(),
                fire_id,
                HOOK_FIRING_FINISHED,
            )?),
        }
    }

    pub fn start_hook_firing(&self, fire_id: &str) -> Result<(), SessionError> {
        let changed = self.connection().execute(
            &format!(
                "UPDATE hook_firings SET status = ?2, started_ms = {NOW_MS}, \
                     deferred_until_ms = NULL \
                 WHERE fire_id = ?1 AND status IN {WAITING_STATUSES}"
            ),
            params![fire_id, HookFiringStatus::Running.as_str()],
        )?;
        if changed == 1 {
            return Ok(());
        }
        Err(firing_refusal(
            self.connection(),
            fire_id,
            HOOK_FIRING_NOT_WAITING,
        )?)
    }

    /// Gives up the message a pending firing consumed, because the session
    /// queued it for its model again: the firing neither holds nor releases
    /// it, and `event` says it was not consumed.
    pub fn downgrade_hook_firing(&self, fire_id: &str, event: &str) -> Result<(), SessionError> {
        let (event, event_cut) = stored_body("hook event", event, MAX_EVENT_BYTES)?;
        let changed = self.connection().execute(
            &format!(
                "UPDATE hook_firings SET consumed = 0, delivery = NULL, event = ?2, \
                     event_cut = ?3 \
                 WHERE fire_id = ?1 AND status IN {PENDING_STATUSES}"
            ),
            params![fire_id, event.as_ref(), event_cut],
        )?;
        if changed == 1 {
            return Ok(());
        }
        Err(firing_refusal(
            self.connection(),
            fire_id,
            HOOK_FIRING_FINISHED,
        )?)
    }

    /// Forgets the delivery a firing held once its release succeeded, or once
    /// it turned out unreadable.
    pub fn clear_hook_delivery(&self, fire_id: &str) -> Result<(), SessionError> {
        self.connection().execute(
            "UPDATE hook_firings SET delivery = NULL WHERE fire_id = ?1",
            params![fire_id],
        )?;
        Ok(())
    }

    /// Records a firing's final status. A commit applies in the same
    /// transaction at the revision the firing loaded; a conflict leaves the
    /// state alone and says so in the trace. Actions still running become
    /// `interrupted`. A completed or skipped firing keeps its consumed message
    /// for good, so it forgets the delivery; any other ending answers with it
    /// and holds it until the release succeeds. A quiet ending, without
    /// actions, state change or a consumed message, absorbs the hook's
    /// newest row when that row is the same quiet skip.
    pub fn finish_hook_firing(
        &self,
        fire_id: &str,
        end: &HookFiringEnd,
    ) -> Result<FiringFinished, SessionError> {
        if end.status.is_pending() {
            return Err(refused(
                io::ErrorKind::InvalidInput,
                HOOK_FIRING_END_PENDING,
            ));
        }
        if end.commit.is_some() && !end.status.completes() {
            return Err(refused(io::ErrorKind::InvalidInput, HOOK_COMMIT_INCOMPLETE));
        }
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let firing = load_finishing(&transaction, fire_id)?;
        if !firing.status.is_pending() {
            return Err(refused(io::ErrorKind::InvalidInput, HOOK_FIRING_FINISHED));
        }
        let state = end
            .commit
            .as_ref()
            .map(|commit| {
                write_state(
                    &transaction,
                    firing.session_id,
                    &firing.hook,
                    commit.expected_revision,
                    &commit.state,
                    &firing.registration,
                )
            })
            .transpose()?;
        let patch = end
            .state_patch
            .as_deref()
            .map(|patch| {
                stored_body(
                    "hook state patch",
                    patch,
                    body_cap(patch.len(), MAX_STATE_BYTES, firing.stored),
                )
            })
            .transpose()?;
        let outcome = state.map(|state| match state {
            StateWrite::Committed { .. } => HookStateOutcome::Committed,
            StateWrite::Conflict { .. } => HookStateOutcome::Conflict,
        });
        let error = end.error.as_ref();
        transaction.execute(
            &format!(
                "UPDATE hook_actions SET status = ?2, finished_ms = {NOW_MS} \
                 WHERE fire_id = ?1 AND status = ?3"
            ),
            params![
                fire_id,
                HookActionStatus::Interrupted.as_str(),
                HookActionStatus::Running.as_str()
            ],
        )?;
        transaction.execute(
            &format!(
                "UPDATE hook_firings SET status = ?2, reason = ?3, error_kind = ?4, \
                     error_message = ?5, error_line = ?6, error_column = ?7, operations = ?8, \
                     state_patch = ?9, patch_cut = ?10, state_outcome = ?11, \
                     finished_ms = {NOW_MS}, \
                     delivery = CASE WHEN ?2 IN {KEEPING_STATUSES} THEN NULL ELSE delivery END \
                 WHERE fire_id = ?1"
            ),
            params![
                fire_id,
                end.status.as_str(),
                end.reason
                    .as_deref()
                    .map(|reason| clipped(reason, MAX_TEXT_BYTES)),
                error.map(|error| clipped(&error.kind, MAX_IDENTIFIER_BYTES)),
                error.map(|error| clipped(&error.message, MAX_TEXT_BYTES)),
                error.and_then(|error| error.line),
                error.and_then(|error| error.column),
                to_i64(end.polls, "hook_firings.operations")?,
                patch.as_ref().map(|(patch, _)| patch.as_ref()),
                patch.as_ref().is_some_and(|(_, cut)| *cut),
                outcome.map(HookStateOutcome::as_str),
            ],
        )?;
        let keeps = matches!(
            end.status,
            HookFiringStatus::Completed | HookFiringStatus::Skipped
        );
        let quiet = keeps
            && !firing.consumed
            && firing.actions == 0
            && end.error.is_none()
            && end.state_patch.is_none()
            && end.commit.is_none();
        let absorbed = if quiet {
            absorb_previous(&transaction, fire_id)?
        } else {
            None
        };
        let disarmed = if let Some(seq) = end.done_action.filter(|_| end.status.completes()) {
            let changed = transaction.execute(
                &format!(
                    "UPDATE hook_bindings SET armed = 0, updated_ms = {NOW_MS} \
                 WHERE session_id = ?1 AND hook = ?2 AND armed = 1 AND registration = ?7 \
                     AND EXISTS (SELECT 1 FROM hook_actions \
                     WHERE fire_id = ?3 AND seq = ?4 AND kind = ?5 AND status = ?6)"
                ),
                params![
                    firing.session_id.as_bytes().as_slice(),
                    firing.hook,
                    fire_id,
                    to_i64(seq, "hook_actions.seq")?,
                    HookActionKind::Done.as_str(),
                    HookActionStatus::Done.as_str(),
                    firing.registration,
                ],
            )?;
            if changed > 0 {
                transaction.execute(
                    "UPDATE hook_actions SET result = ?3, result_cut = 0 \
                     WHERE fire_id = ?1 AND seq = ?2",
                    params![
                        fire_id,
                        to_i64(seq, "hook_actions.seq")?,
                        DONE_APPLIED_RESULT
                    ],
                )?;
                Some(firing.hook)
            } else {
                None
            }
        } else {
            None
        };
        let done_reason = if disarmed.is_some() {
            Some(transaction.query_row(
                "SELECT CASE WHEN json_valid(request) THEN json_extract(request, '$.reason') END FROM hook_actions \
                 WHERE fire_id = ?1 AND seq = ?2",
                params![fire_id, end.done_action.map(|seq| to_i64(seq, "hook_actions.seq")).transpose()?],
                |row| row.get::<_, Option<String>>(0),
            )?.unwrap_or_default())
        } else {
            None
        };
        transaction.commit()?;
        Ok(FiringFinished {
            state,
            absorbed,
            release: firing.delivery.filter(|_| !keeps),
            disarmed,
            done_reason,
        })
    }

    /// Journals an action as it starts, or as it is queued for delivery. The
    /// request is cut to [`MAX_REQUEST_BYTES`], and to a preview once the
    /// firing stores [`MAX_FIRING_BYTES`]. A queued delivery also keeps its
    /// whole request, at most [`MAX_PENDING_BYTES`], until it leaves the queue.
    pub fn start_hook_action(&self, action: &NewHookAction) -> Result<(), SessionError> {
        bounded_identifier("hook fire id", &action.fire_id)?;
        bounded_identifier("hook request hash", &action.request_hash)?;
        let queued = action.status == HookActionStatus::Queued;
        if queued {
            bounded_json("hook delivery", &action.request, MAX_PENDING_BYTES)?;
        }
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let stored = firing_bytes(&transaction, &action.fire_id)?;
        let (request, request_cut) = stored_body(
            "hook action request",
            &action.request,
            body_cap(action.request.len(), MAX_REQUEST_BYTES, stored),
        )?;
        transaction.execute(
            &format!(
                "INSERT INTO hook_actions (fire_id, seq, kind, source_line, source_column, \
                     request_hash, request, request_cut, status, delivery, expires_ms, \
                     started_ms, finished_ms, pending) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, {NOW_MS}, \
                     CASE WHEN ?12 THEN NULL ELSE {NOW_MS} END, ?13)"
            ),
            params![
                action.fire_id,
                to_i64(action.seq, "hook_actions.seq")?,
                action.kind.as_str(),
                action.line,
                action.column,
                action.request_hash,
                request.as_ref(),
                request_cut,
                action.status.as_str(),
                action.delivery.map(HookDelivery::as_str),
                action
                    .expires_ms
                    .map(|expires| to_i64(expires, "hook_actions.expires_ms"))
                    .transpose()?,
                action.status.is_pending(),
                queued.then_some(action.request.as_str()),
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Records how a running or queued action ended. The result is cut to
    /// [`MAX_RESULT_BYTES`], and to a preview once the firing stores
    /// [`MAX_FIRING_BYTES`]. A delivery leaves the queue in [`accept_hook_delivery`].
    pub fn finish_hook_action(
        &self,
        fire_id: &str,
        seq: u64,
        end: &HookActionEnd,
    ) -> Result<(), SessionError> {
        if end.status.is_pending() || end.status == HookActionStatus::Delivered {
            return Err(refused(
                io::ErrorKind::InvalidInput,
                HOOK_ACTION_END_INVALID,
            ));
        }
        bounded_optional_identifier("hook action target", end.target.as_deref())?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let stored = firing_bytes(&transaction, fire_id)?;
        let result = end
            .result
            .as_deref()
            .map(|result| {
                stored_body(
                    "hook action result",
                    result,
                    body_cap(result.len(), MAX_RESULT_BYTES, stored),
                )
            })
            .transpose()?;
        let seq = to_i64(seq, "hook_actions.seq")?;
        let changed = transaction.execute(
            &format!(
                "UPDATE hook_actions SET status = ?3, result = ?4, result_cut = ?5, \
                     error = ?6, target = ?7, finished_ms = {NOW_MS}, pending = NULL \
                 WHERE fire_id = ?1 AND seq = ?2 AND status IN (?8, ?9)"
            ),
            params![
                fire_id,
                seq,
                end.status.as_str(),
                result.as_ref().map(|(result, _)| result.as_ref()),
                result.as_ref().is_some_and(|(_, cut)| *cut),
                end.error
                    .as_deref()
                    .map(|error| clipped(error, MAX_TEXT_BYTES)),
                end.target,
                HookActionStatus::Running.as_str(),
                HookActionStatus::Queued.as_str(),
            ],
        )?;
        if changed == 0 {
            return Err(action_refusal(&transaction, fire_id, seq)?);
        }
        transaction.commit()?;
        Ok(())
    }

    /// Whether a delivery still waits in the queue, which a claim checks before it hands the
    /// item over. It stays `queued` until the session saves the message it became, in
    /// [`accept_hook_delivery`]'s transaction, so a crash before that delivers it again.
    pub fn hook_delivery_queued(&self, fire_id: &str, seq: u64) -> Result<bool, SessionError> {
        Ok(self.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM hook_actions \
             WHERE fire_id = ?1 AND seq = ?2 AND status = ?3)",
            params![
                fire_id,
                to_i64(seq, "hook_actions.seq")?,
                HookActionStatus::Queued.as_str(),
            ],
            |row| row.get(0),
        )?)
    }

    /// Writes what a settled busy period led to onto every delivery it made,
    /// given as `(fire_id, seq)` pairs. Returns how many deliveries took it.
    pub fn record_hook_turn(
        &self,
        deliveries: &[(String, u64)],
        outcome: &str,
        cost: Option<f64>,
    ) -> Result<usize, SessionError> {
        let outcome = clipped(outcome, MAX_TEXT_BYTES);
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        let mut recorded = 0;
        for (fire_id, seq) in deliveries {
            recorded += transaction.execute(
                "UPDATE hook_actions SET turn_outcome = ?3, turn_cost = ?4 \
                 WHERE fire_id = ?1 AND seq = ?2 AND status = ?5",
                params![
                    fire_id,
                    to_i64(*seq, "hook_actions.seq")?,
                    outcome,
                    cost,
                    HookActionStatus::Delivered.as_str(),
                ],
            )?;
        }
        transaction.commit()?;
        Ok(recorded)
    }

    /// The deliveries waiting in a session's outbox, oldest first.
    pub fn load_hook_outbox(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<HookOutboxRow>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT f.hook, {ACTION_SUMMARY_COLUMNS}, a.request, a.result, \
                 f.finished_ms IS NOT NULL, a.pending, \
                 (SELECT CASE WHEN json_valid(d.request) THEN coalesce(json_extract(d.request, '$.reason'), '') ELSE '' END FROM hook_actions AS d \
                  WHERE d.fire_id = f.fire_id AND d.kind = 'done' \
                    AND json_valid(d.result) AND json_extract(d.result, '$.disarmed') = 1 \
                  ORDER BY d.seq LIMIT 1), \
                 EXISTS(SELECT 1 FROM hook_bindings AS b WHERE b.session_id = f.session_id \
                     AND b.hook = f.hook AND b.registration = f.registration) \
             FROM hook_actions AS a \
             JOIN hook_firings AS f ON f.fire_id = a.fire_id \
             WHERE a.status = ?2 AND f.session_id = ?1 \
             ORDER BY a.started_ms, a.rowid LIMIT ?3"
        ))?;
        let mut rows = statement.query(params![
            session_id.as_bytes().as_slice(),
            HookActionStatus::Queued.as_str(),
            MAX_OUTBOX_PER_LOAD,
        ])?;
        let mut outbox = Vec::new();
        while let Some(row) = rows.next()? {
            outbox.push(HookOutboxRow {
                hook: row.get(0)?,
                action: read_action(row, 1)?,
                finished: row.get(ACTION_SUMMARY_WIDTH + 3)?,
                pending: row.get(ACTION_SUMMARY_WIDTH + 4)?,
                done_reason: row.get(ACTION_SUMMARY_WIDTH + 5)?,
                current: row.get(ACTION_SUMMARY_WIDTH + 6)?,
            });
        }
        Ok(outbox)
    }

    /// The newest firings of a session, of one hook or of all, at most
    /// `limit` and never more than [`MAX_FIRINGS_PER_LOAD`]. A plain read
    /// without bodies, so the swarm view polls it for other sessions.
    pub fn load_hook_firings(
        &self,
        session_id: SessionId,
        hook: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HookFiringSummary>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT {FIRING_SUMMARY_COLUMNS} FROM hook_firings AS f \
             WHERE f.session_id = ?1 AND (?2 IS NULL OR f.hook = ?2) \
             ORDER BY f.queued_ms DESC, f.rowid DESC LIMIT ?3"
        ))?;
        let mut rows = statement.query(params![
            session_id.as_bytes().as_slice(),
            hook,
            to_i64(limit.min(MAX_FIRINGS_PER_LOAD), "hook firing limit")?,
        ])?;
        let mut firings = Vec::new();
        while let Some(row) = rows.next()? {
            firings.push(read_summary(row)?);
        }
        Ok(firings)
    }

    /// One firing with its event, state patch and every action in call order.
    /// Action bodies load on their own through [`Self::load_hook_action`].
    pub fn load_hook_firing(
        &self,
        fire_id: &str,
    ) -> Result<Option<HookFiringDetail>, SessionError> {
        let transaction = self.connection().unchecked_transaction()?;
        let firing = transaction
            .query_row(
                &format!(
                    "SELECT {FIRING_SUMMARY_COLUMNS}, f.event, f.state_patch, f.delivery \
                     FROM hook_firings AS f WHERE f.fire_id = ?1"
                ),
                params![fire_id],
                |row| Ok(read_firing(row)),
            )
            .optional()?
            .transpose()?;
        let Some(firing) = firing else {
            return Ok(None);
        };
        let mut statement = transaction.prepare(&format!(
            "SELECT {ACTION_SUMMARY_COLUMNS} FROM hook_actions AS a \
             WHERE a.fire_id = ?1 ORDER BY a.seq"
        ))?;
        let mut rows = statement.query(params![fire_id])?;
        let mut actions = Vec::new();
        while let Some(row) = rows.next()? {
            actions.push(read_action_summary(row, 0)?);
        }
        drop(rows);
        drop(statement);
        transaction.commit()?;
        Ok(Some(HookFiringDetail { firing, actions }))
    }

    /// One action with its request and result, for display.
    pub fn load_hook_action(
        &self,
        fire_id: &str,
        seq: u64,
    ) -> Result<Option<HookActionRow>, SessionError> {
        self.connection()
            .query_row(
                &format!(
                    "SELECT {ACTION_SUMMARY_COLUMNS}, a.request, a.result \
                     FROM hook_actions AS a WHERE a.fire_id = ?1 AND a.seq = ?2"
                ),
                params![fire_id, to_i64(seq, "hook_actions.seq")?],
                |row| Ok(read_action(row, 0)),
            )
            .optional()?
            .transpose()
    }

    /// A session's pending firings with their events, in the order they were
    /// queued. After [`Self::interrupt_hook_firings`] these are the
    /// waiting events a resumed session queues again.
    pub fn load_pending_hook_firings(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<HookFiringRow>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT {FIRING_SUMMARY_COLUMNS}, f.event, f.state_patch, f.delivery \
             FROM hook_firings AS f \
             WHERE f.session_id = ?1 AND f.status IN {PENDING_STATUSES} \
             ORDER BY f.queued_ms, f.rowid LIMIT ?2"
        ))?;
        let mut rows = statement.query(params![
            session_id.as_bytes().as_slice(),
            MAX_PENDING_PER_LOAD
        ])?;
        let mut firings = Vec::new();
        while let Some(row) = rows.next()? {
            firings.push(read_firing(row)?);
        }
        Ok(firings)
    }

    /// Whether the hook already has a firing for this delivery, so a
    /// message seen again is not handled twice, and whether its newest such
    /// firing holds the message.
    pub fn hook_event_seen(
        &self,
        session_id: SessionId,
        hook: &str,
        event_key: &str,
    ) -> Result<HookEventSeen, SessionError> {
        let holding: Option<bool> = self
            .connection()
            .query_row(
                &format!(
                    "SELECT consumed = 1 AND (delivery IS NOT NULL \
                         OR status IN {KEEPING_STATUSES}) \
                     FROM hook_firings \
                     WHERE session_id = ?1 AND hook = ?2 AND event_key = ?3 \
                     ORDER BY queued_ms DESC, rowid DESC LIMIT 1"
                ),
                params![session_id.as_bytes().as_slice(), hook, event_key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(match holding {
            None => HookEventSeen::Unseen,
            Some(true) => HookEventSeen::Holding,
            Some(false) => HookEventSeen::Handed,
        })
    }

    /// Applies the startup rules before a session arms anything: running
    /// firings and their running actions become `interrupted`, their script
    /// runs end as failed rather than resume, and waiting
    /// `armed`, `idle`, `needs_input` and `schedule` events are dropped,
    /// because resume fires `armed` and schedules catch up. Returns the
    /// consumed messages finished firings still have to release, those just
    /// interrupted included.
    pub fn interrupt_hook_firings(
        &self,
        session_id: SessionId,
    ) -> Result<HookStartup, SessionError> {
        let session = session_id.as_bytes();
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        transaction.execute(
            &format!(
                "UPDATE hook_actions SET status = ?2, finished_ms = {NOW_MS} \
                 WHERE status = ?3 AND fire_id IN (SELECT fire_id FROM hook_firings \
                     WHERE session_id = ?1 AND status = ?3)"
            ),
            params![
                session.as_slice(),
                HookActionStatus::Interrupted.as_str(),
                HookFiringStatus::Running.as_str(),
            ],
        )?;
        let interrupted = transaction.execute(
            &format!(
                "UPDATE hook_firings SET status = ?2, finished_ms = {NOW_MS} \
                 WHERE session_id = ?1 AND status = ?3"
            ),
            params![
                session.as_slice(),
                HookFiringStatus::Interrupted.as_str(),
                HookFiringStatus::Running.as_str(),
            ],
        )?;
        transaction.execute(
            "UPDATE script_runs SET status = ?2, detail = ?3, updated_at = unixepoch() \
             WHERE session_id = ?1 AND surface = ?4 AND status = ?5",
            params![
                session.as_slice(),
                ScriptRunStatus::Failed.as_str(),
                INTERRUPTED_FIRING_RUN,
                ScriptSurface::Hook.as_str(),
                ScriptRunStatus::Running.as_str(),
            ],
        )?;
        let dropped = transaction.execute(
            &format!(
                "UPDATE hook_firings SET status = ?2, reason = ?3, finished_ms = {NOW_MS} \
                 WHERE session_id = ?1 AND status IN {WAITING_STATUSES} \
                     AND trigger_kind IN {SUPERSEDED_TRIGGERS}"
            ),
            params![
                session.as_slice(),
                HookFiringStatus::Dropped.as_str(),
                SUPERSEDED_ON_RESUME,
            ],
        )?;
        let releases = {
            let mut statement = transaction.prepare(&format!(
                "SELECT fire_id, delivery FROM hook_firings \
                 WHERE session_id = ?1 AND delivery IS NOT NULL \
                     AND status NOT IN {PENDING_STATUSES} \
                 ORDER BY queued_ms, rowid"
            ))?;
            let mut rows = statement.query(params![session.as_slice()])?;
            let mut releases = Vec::new();
            while let Some(row) = rows.next()? {
                releases.push(HookRelease {
                    fire_id: row.get(0)?,
                    delivery: row.get(1)?,
                });
            }
            releases
        };
        transaction.commit()?;
        Ok(HookStartup {
            interrupted,
            dropped,
            releases,
        })
    }

    /// Other sessions with an armed hook or a firing in the last seven
    /// days, newest activity first, at most `limit` and never more than
    /// [`MAX_HISTORY_SESSIONS`]. A plain query on this connection: the swarm
    /// view never probes another session's lease.
    pub fn load_hook_history(
        &self,
        exclude: SessionId,
        limit: usize,
    ) -> Result<Vec<HookSessionRow>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT s.id, s.title, json_extract(s.metadata, '$.peer_controls.handle'), \
                 max(coalesce((SELECT max(queued_ms) FROM hook_firings \
                         WHERE session_id = s.id), 0), \
                     coalesce((SELECT max(updated_ms) FROM hook_bindings \
                         WHERE session_id = s.id), 0)) AS activity \
             FROM sessions AS s \
             WHERE s.id != ?1 AND s.id IN ( \
                 SELECT session_id FROM hook_bindings WHERE armed = 1 \
                 UNION SELECT session_id FROM hook_firings \
                     WHERE queued_ms >= {NOW_MS} - ?2) \
             ORDER BY activity DESC, s.id DESC LIMIT ?3"
        ))?;
        let mut rows = statement.query(params![
            exclude.as_bytes().as_slice(),
            HISTORY_WINDOW_MS,
            to_i64(limit.min(MAX_HISTORY_SESSIONS), "hook history limit")?,
        ])?;
        let mut sessions = Vec::new();
        while let Some(row) = rows.next()? {
            sessions.push(HookSessionRow {
                session_id: id_from_row(row, 0)?,
                title: row.get(1)?,
                handle: row.get(2)?,
                last_activity_ms: from_i64(row.get(3)?, "hook activity")?,
            });
        }
        Ok(sessions)
    }

    /// Bytes every hook row of a session accounts for.
    pub fn hook_bytes(&self, session_id: SessionId) -> Result<u64, SessionError> {
        let bytes: i64 = self.connection().query_row(
            &format!("SELECT {SESSION_HOOK_BYTES} FROM (SELECT ?1 AS id) AS sessions"),
            params![session_id.as_bytes().as_slice()],
            |row| row.get(0),
        )?;
        from_i64(bytes, "hook bytes")
    }
}

pub(crate) fn hook_totals(connection: &Connection) -> Result<HookTotals, SessionError> {
    let (firing_count, action_count, bytes) = connection.query_row(
        "SELECT (SELECT count(*) FROM hook_firings), \
                (SELECT count(*) FROM hook_actions), \
                (SELECT coalesce(sum(bytes), 0) FROM hook_bindings) \
                + (SELECT coalesce(sum(bytes), 0) FROM hook_sources) \
                + (SELECT coalesce(sum(bytes), 0) FROM hook_firings) \
                + (SELECT coalesce(sum(bytes), 0) FROM hook_actions)",
        [],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        },
    )?;
    Ok(HookTotals {
        firing_count: from_i64(firing_count, "hook firing count")?,
        action_count: from_i64(action_count, "hook action count")?,
        bytes: from_i64(bytes, "hook bytes")?,
    })
}

/// What a trim does to a session's hooks: every firing and action goes, pending ones
/// included, and every source no binding arms. Bindings, their state and their specs stay.
pub(crate) fn trim_hooks(
    connection: &Connection,
    session_id: SessionId,
) -> Result<HookTrim, SessionError> {
    let session = session_id.as_bytes();
    let (firing_rows, action_rows, source_rows, bytes) = connection.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM hook_firings WHERE session_id = ?1), \
                (SELECT count(*) FROM hook_actions WHERE fire_id IN \
                    (SELECT fire_id FROM hook_firings WHERE session_id = ?1)), \
                (SELECT count(*) FROM hook_sources WHERE session_id = ?1 AND {UNBOUND_SOURCE}), \
                (SELECT coalesce(sum(bytes), 0) FROM hook_firings WHERE session_id = ?1) \
                + (SELECT coalesce(sum(bytes), 0) FROM hook_actions WHERE fire_id IN \
                    (SELECT fire_id FROM hook_firings WHERE session_id = ?1)) \
                + (SELECT coalesce(sum(bytes), 0) FROM hook_sources \
                    WHERE session_id = ?1 AND {UNBOUND_SOURCE})"
        ),
        params![session.as_slice()],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        },
    )?;
    connection.execute(
        "DELETE FROM hook_firings WHERE session_id = ?1",
        params![session.as_slice()],
    )?;
    connection.execute(
        &format!("DELETE FROM hook_sources WHERE session_id = ?1 AND {UNBOUND_SOURCE}"),
        params![session.as_slice()],
    )?;
    Ok(HookTrim {
        firing_rows: from_i64(firing_rows, "trimmed hook firing rows")?,
        action_rows: from_i64(action_rows, "trimmed hook action rows")?,
        source_rows: from_i64(source_rows, "trimmed hook source rows")?,
        bytes: from_i64(bytes, "trimmed hook bytes")?,
    })
}

/// The hook delivery a saved history item carries, as `(fire_id, seq)`.
pub(crate) fn hook_delivery_of(message: &Value) -> Option<(String, u64)> {
    let origin = message.get(HOOK_DELIVERY_FIELD)?;
    Some((
        origin.get("fire_id")?.as_str()?.to_owned(),
        origin.get("seq")?.as_u64()?,
    ))
}

/// Marks a delivery delivered in the transaction that saves the message it became, so it is
/// delivered once across a crash: before the save it is still queued and goes out again, and
/// after it the session holds it.
pub(crate) fn accept_hook_delivery(
    transaction: &Transaction<'_>,
    session_id: SessionId,
    (fire_id, seq): &(String, u64),
) -> Result<(), SessionError> {
    transaction.execute(
        &format!(
            "UPDATE hook_actions SET status = ?3, delivered_ms = {NOW_MS}, \
                 finished_ms = {NOW_MS}, pending = NULL \
             WHERE fire_id = ?1 AND seq = ?2 AND status = ?4 AND fire_id IN \
                 (SELECT fire_id FROM hook_firings WHERE session_id = ?5)"
        ),
        params![
            fire_id,
            to_i64(*seq, "hook_actions.seq")?,
            HookActionStatus::Delivered.as_str(),
            HookActionStatus::Queued.as_str(),
            session_id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

/// Whether a firing of the session is running, which refuses a relocation.
pub(crate) fn hook_running(
    connection: &Connection,
    session_id: SessionId,
) -> Result<bool, SessionError> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM hook_firings WHERE session_id = ?1 AND status = ?2)",
        params![
            session_id.as_bytes().as_slice(),
            HookFiringStatus::Running.as_str()
        ],
        |row| row.get(0),
    )?)
}

/// What moving a session to another directory does to its hooks: waiting
/// firings are interrupted, because their events came from the old root.
/// Bindings stay armed, since a hook's spec lives in the session.
pub(crate) fn relocate_hooks(
    connection: &Connection,
    session_id: SessionId,
) -> Result<(), SessionError> {
    connection.execute(
        &format!(
            "UPDATE hook_firings SET status = ?2, reason = ?3, finished_ms = {NOW_MS} \
             WHERE session_id = ?1 AND status IN {WAITING_STATUSES}"
        ),
        params![
            session_id.as_bytes().as_slice(),
            HookFiringStatus::Interrupted.as_str(),
            INTERRUPTED_BY_RELOCATION,
        ],
    )?;
    Ok(())
}

/// Replaces a binding's state when it is still at `expected_revision` and still arms
/// `registration`, the version the writing firing ran.
fn write_state(
    connection: &Connection,
    session_id: SessionId,
    hook: &str,
    expected_revision: u64,
    state: &str,
    registration: &str,
) -> Result<StateWrite, SessionError> {
    bounded_json("hook state", state, MAX_STATE_BYTES)?;
    let session = session_id.as_bytes();
    let changed = connection.execute(
        &format!(
            "UPDATE hook_bindings SET state = ?4, state_revision = state_revision + 1, \
                 state_written_ms = {NOW_MS}, updated_ms = {NOW_MS} \
             WHERE session_id = ?1 AND hook = ?2 AND state_revision = ?3 \
                 AND registration = ?5"
        ),
        params![
            session.as_slice(),
            hook,
            to_i64(expected_revision, "hook_bindings.state_revision")?,
            state,
            registration,
        ],
    )?;
    if changed == 1 {
        return Ok(StateWrite::Committed {
            revision: expected_revision + 1,
        });
    }
    let revision: Option<i64> = connection
        .query_row(
            "SELECT state_revision FROM hook_bindings \
             WHERE session_id = ?1 AND hook = ?2",
            params![session.as_slice(), hook],
            |row| row.get(0),
        )
        .optional()?;
    let revision = revision.ok_or_else(|| missing_binding(session_id, hook))?;
    let revision = from_i64(revision, "hook_bindings.state_revision")?;
    tracing::info!(
        session = %session_id,
        hook,
        registration,
        expected_revision,
        revision,
        "hook state write lost to a newer revision or registration"
    );
    Ok(StateWrite::Conflict { revision })
}

/// Deletes the hook's finished firings past the newest
/// [`MAX_FINISHED_FIRINGS`]. Pending firings, and finished ones that still
/// have a consumed message to release, never count and never go.
fn prune_finished(
    connection: &Connection,
    session_id: SessionId,
    hook: &str,
) -> Result<usize, SessionError> {
    Ok(connection.execute(
        &format!(
            "DELETE FROM hook_firings WHERE fire_id IN ( \
                 SELECT fire_id FROM hook_firings \
                 WHERE session_id = ?1 AND hook = ?2 AND status NOT IN {PENDING_STATUSES} \
                     AND delivery IS NULL \
                 ORDER BY queued_ms DESC, rowid DESC LIMIT -1 OFFSET ?3)"
        ),
        params![
            session_id.as_bytes().as_slice(),
            hook,
            to_i64(MAX_FINISHED_FIRINGS, "hook firing retention")?,
        ],
    )?)
}

/// Folds the hook's newest earlier row into the firing that just
/// finished when both are the same quiet skip: same status, trigger and
/// reason, with no actions, error, state change or consumed message.
fn absorb_previous(connection: &Connection, fire_id: &str) -> Result<Option<String>, SessionError> {
    let previous = connection
        .query_row(
            &format!(
                "SELECT previous.fire_id, previous.repeats, \
                     previous.status = current.status \
                     AND previous.trigger_kind = current.trigger_kind \
                     AND previous.trigger_index = current.trigger_index \
                     AND previous.reason IS current.reason AND previous.consumed = 0 \
                     AND previous.error_kind IS NULL AND previous.state_outcome IS NULL \
                     AND previous.state_patch IS NULL \
                     AND NOT EXISTS (SELECT 1 FROM hook_actions AS a \
                         WHERE a.fire_id = previous.fire_id) \
                 FROM hook_firings AS current \
                 JOIN hook_firings AS previous \
                     ON previous.session_id = current.session_id \
                     AND previous.hook = current.hook \
                 WHERE current.fire_id = ?1 AND previous.fire_id != ?1 \
                     AND previous.status NOT IN {PENDING_STATUSES} \
                 ORDER BY previous.queued_ms DESC, previous.rowid DESC LIMIT 1"
            ),
            params![fire_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((previous, repeats, true)) = previous else {
        return Ok(None);
    };
    connection.execute(
        "UPDATE hook_firings SET repeats = repeats + ?2 WHERE fire_id = ?1",
        params![fire_id, repeats],
    )?;
    connection.execute(
        "DELETE FROM hook_firings WHERE fire_id = ?1",
        params![previous],
    )?;
    Ok(Some(previous))
}

fn load_finishing(connection: &Connection, fire_id: &str) -> Result<Finishing, SessionError> {
    let mut statement = connection.prepare(
        "SELECT session_id, hook, registration, status, consumed, bytes \
             + coalesce((SELECT sum(bytes) FROM hook_actions WHERE fire_id = ?1), 0), \
             (SELECT count(*) FROM hook_actions WHERE fire_id = ?1), delivery \
         FROM hook_firings WHERE fire_id = ?1",
    )?;
    let mut rows = statement.query(params![fire_id])?;
    let row = rows.next()?.ok_or_else(|| missing_firing(fire_id))?;
    Ok(Finishing {
        session_id: id_from_row(row, 0)?,
        hook: row.get(1)?,
        registration: row.get(2)?,
        status: parse_column(row, 3, "hook_firings.status")?,
        consumed: row.get(4)?,
        stored: from_i64(row.get(5)?, "hook firing bytes")?,
        actions: from_i64(row.get(6)?, "hook action count")?,
        delivery: row.get(7)?,
    })
}

/// What a firing stores so far, its actions included.
fn firing_bytes(connection: &Connection, fire_id: &str) -> Result<u64, SessionError> {
    let bytes: Option<i64> = connection
        .query_row(
            "SELECT bytes + coalesce((SELECT sum(bytes) FROM hook_actions \
                 WHERE fire_id = ?1), 0) \
             FROM hook_firings WHERE fire_id = ?1",
            params![fire_id],
            |row| row.get(0),
        )
        .optional()?;
    from_i64(
        bytes.ok_or_else(|| missing_firing(fire_id))?,
        "hook firing bytes",
    )
}

/// The cap a body gets in a firing that already stores `stored` bytes: its own
/// maximum while that still fits [`MAX_FIRING_BYTES`], else a preview.
fn body_cap(len: usize, maximum: usize, stored: u64) -> usize {
    let stored = usize::try_from(stored).unwrap_or(usize::MAX);
    if stored.saturating_add(len.min(maximum)) <= MAX_FIRING_BYTES {
        maximum
    } else {
        PREVIEW_BYTES
    }
}

/// A body as stored: whole when it fits `maximum`, else a JSON string holding
/// as much of its text as fits, flagged as cut.
fn stored_body<'a>(
    kind: &'static str,
    body: &'a str,
    maximum: usize,
) -> Result<(Cow<'a, str>, bool), SessionError> {
    if body.len() <= maximum {
        SessionDatabase::validate_payload_json(kind, body)?;
        return Ok((Cow::Borrowed(body), false));
    }
    let mut end = maximum;
    loop {
        let prefix = clipped(body, end);
        let preview = Value::String(prefix.to_owned()).to_string();
        if preview.len() <= maximum {
            return Ok((Cow::Owned(preview), true));
        }
        end = prefix.len() - (preview.len() - maximum).min(prefix.len());
    }
}

/// The longest prefix of `text` within `maximum` bytes that ends on a
/// character boundary.
fn clipped(text: &str, maximum: usize) -> &str {
    let mut end = text.len().min(maximum);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn bounded_identifier(kind: &'static str, value: &str) -> Result<(), SessionError> {
    SessionDatabase::validate_len(kind, value.len(), MAX_IDENTIFIER_BYTES)
}

fn bounded_optional_identifier(
    kind: &'static str,
    value: Option<&str>,
) -> Result<(), SessionError> {
    value.map_or(Ok(()), |value| bounded_identifier(kind, value))
}

fn bounded_json(kind: &'static str, value: &str, maximum: usize) -> Result<(), SessionError> {
    SessionDatabase::validate_len(kind, value.len(), maximum)?;
    SessionDatabase::validate_payload_json(kind, value)
}

fn bounded_optional_json(
    kind: &'static str,
    value: Option<&str>,
    maximum: usize,
) -> Result<(), SessionError> {
    value.map_or(Ok(()), |value| bounded_json(kind, value, maximum))
}

fn binding_changed(changed: usize, session_id: SessionId, hook: &str) -> Result<(), SessionError> {
    if changed == 0 {
        return Err(missing_binding(session_id, hook));
    }
    Ok(())
}

fn missing_binding(session_id: SessionId, hook: &str) -> SessionError {
    StorageError::NotFound(format!("hook {hook} in session {session_id}")).into()
}

fn missing_firing(fire_id: &str) -> SessionError {
    StorageError::NotFound(format!("hook firing {fire_id}")).into()
}

/// Why a conditional update of a firing changed nothing: it is missing, or
/// it is past the status the update needs.
fn firing_refusal(
    connection: &Connection,
    fire_id: &str,
    message: &'static str,
) -> Result<SessionError, SessionError> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM hook_firings WHERE fire_id = ?1)",
        params![fire_id],
        |row| row.get(0),
    )?;
    Ok(if exists {
        refused(io::ErrorKind::InvalidInput, message)
    } else {
        missing_firing(fire_id)
    })
}

fn action_refusal(
    connection: &Connection,
    fire_id: &str,
    seq: i64,
) -> Result<SessionError, SessionError> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM hook_actions WHERE fire_id = ?1 AND seq = ?2)",
        params![fire_id, seq],
        |row| row.get(0),
    )?;
    Ok(if exists {
        refused(io::ErrorKind::InvalidInput, HOOK_ACTION_FINISHED)
    } else {
        StorageError::NotFound(format!("hook action {fire_id}#{seq}")).into()
    })
}

fn refused(kind: io::ErrorKind, message: &'static str) -> SessionError {
    StorageError::Io(io::Error::new(kind, message)).into()
}

fn read_binding(row: &Row<'_>) -> Result<HookBindingRow, SessionError> {
    Ok(HookBindingRow {
        session_id: id_from_row(row, 0)?,
        hook: row.get(1)?,
        digest: row.get(2)?,
        origin: parse_column(row, 3, "hook_bindings.origin")?,
        armed: row.get(4)?,
        args: row.get(5)?,
        registration: row.get(6)?,
        authorization: row.get(7)?,
        state: row.get(8)?,
        state_revision: from_i64(row.get(9)?, "hook_bindings.state_revision")?,
        state_written_ms: optional_u64(row, 10, "hook_bindings.state_written_ms")?,
        limiter: row.get(11)?,
        schedule: row.get(12)?,
        work_cursor: row.get(13)?,
        created_ms: from_i64(row.get(14)?, "hook_bindings.created_ms")?,
        updated_ms: from_i64(row.get(15)?, "hook_bindings.updated_ms")?,
        bytes: from_i64(row.get(16)?, "hook_bindings.bytes")?,
    })
}

fn read_summary(row: &Row<'_>) -> Result<HookFiringSummary, SessionError> {
    let error_kind: Option<String> = row.get(10)?;
    Ok(HookFiringSummary {
        fire_id: row.get(0)?,
        session_id: id_from_row(row, 1)?,
        hook: row.get(2)?,
        digest: row.get(3)?,
        trigger: parse_column(row, 4, "hook_firings.trigger_kind")?,
        trigger_index: row.get(5)?,
        event_key: row.get(6)?,
        consumed: row.get(7)?,
        status: parse_column(row, 8, "hook_firings.status")?,
        reason: row.get(9)?,
        error: error_kind
            .map(|kind| -> Result<FiringError, SessionError> {
                Ok(FiringError {
                    kind,
                    message: row.get::<_, Option<String>>(11)?.unwrap_or_default(),
                    line: row.get(12)?,
                    column: row.get(13)?,
                })
            })
            .transpose()?,
        repeats: from_i64(row.get(14)?, "hook_firings.repeats")?,
        attempts: from_i64(row.get(15)?, "hook_firings.attempts")?,
        polls: from_i64(row.get(16)?, "hook_firings.operations")?,
        state_outcome: parse_optional(row, 17, "hook_firings.state_outcome")?,
        event_cut: row.get(18)?,
        patch_cut: row.get(19)?,
        queued_ms: from_i64(row.get(20)?, "hook_firings.queued_ms")?,
        deferred_until_ms: optional_u64(row, 21, "hook_firings.deferred_until_ms")?,
        started_ms: optional_u64(row, 22, "hook_firings.started_ms")?,
        finished_ms: optional_u64(row, 23, "hook_firings.finished_ms")?,
        bytes: from_i64(row.get(24)?, "hook_firings.bytes")?,
        action_count: from_i64(row.get(25)?, "hook action count")?,
        first_action: parse_optional(row, 26, "hook_actions.kind")?,
    })
}

/// Reads [`FIRING_SUMMARY_COLUMNS`] followed by the event, the state patch and
/// the delivery.
fn read_firing(row: &Row<'_>) -> Result<HookFiringRow, SessionError> {
    Ok(HookFiringRow {
        summary: read_summary(row)?,
        event: row.get(FIRING_SUMMARY_WIDTH)?,
        state_patch: row.get(FIRING_SUMMARY_WIDTH + 1)?,
        delivery: row.get(FIRING_SUMMARY_WIDTH + 2)?,
    })
}

/// Reads [`ACTION_SUMMARY_COLUMNS`] starting at column `first`.
fn read_action_summary(row: &Row<'_>, first: usize) -> Result<HookActionSummary, SessionError> {
    Ok(HookActionSummary {
        fire_id: row.get(first)?,
        seq: from_i64(row.get(first + 1)?, "hook_actions.seq")?,
        kind: parse_column(row, first + 2, "hook_actions.kind")?,
        line: row.get(first + 3)?,
        column: row.get(first + 4)?,
        request_hash: row.get(first + 5)?,
        request_cut: row.get(first + 6)?,
        status: parse_column(row, first + 7, "hook_actions.status")?,
        result_cut: row.get(first + 8)?,
        error: row.get(first + 9)?,
        target: row.get(first + 10)?,
        delivery: parse_optional(row, first + 11, "hook_actions.delivery")?,
        expires_ms: optional_u64(row, first + 12, "hook_actions.expires_ms")?,
        turn_outcome: row.get(first + 13)?,
        turn_cost: row.get(first + 14)?,
        started_ms: from_i64(row.get(first + 15)?, "hook_actions.started_ms")?,
        finished_ms: optional_u64(row, first + 16, "hook_actions.finished_ms")?,
        delivered_ms: optional_u64(row, first + 17, "hook_actions.delivered_ms")?,
        bytes: from_i64(row.get(first + 18)?, "hook_actions.bytes")?,
    })
}

/// Reads [`ACTION_SUMMARY_COLUMNS`] from column `first`, followed by the
/// request and result.
fn read_action(row: &Row<'_>, first: usize) -> Result<HookActionRow, SessionError> {
    Ok(HookActionRow {
        summary: read_action_summary(row, first)?,
        request: row.get(first + ACTION_SUMMARY_WIDTH)?,
        result: row.get(first + ACTION_SUMMARY_WIDTH + 1)?,
    })
}

fn parse_optional<T>(
    row: &Row<'_>,
    index: usize,
    field: &'static str,
) -> Result<Option<T>, SessionError>
where
    T: FromStr<Err = UnknownVariant>,
{
    row.get::<_, Option<String>>(index)?
        .map(|value| {
            value
                .parse()
                .map_err(|error: UnknownVariant| SessionError::CorruptDatabaseValue {
                    field,
                    reason: error.to_string(),
                })
        })
        .transpose()
}

fn optional_u64(
    row: &Row<'_>,
    index: usize,
    field: &'static str,
) -> Result<Option<u64>, SessionError> {
    row.get::<_, Option<i64>>(index)?
        .map(|value| from_i64(value, field))
        .transpose()
}

#[cfg(test)]
mod tests {
    use std::array;
    use std::collections::HashSet;
    use std::fmt::Debug;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::script_runs::ScriptRunStart;
    use crate::sessions::{Session, SessionLease, StoredPeerControls, TitleSource};

    const CWD: &str = "/project";
    const MODEL: &str = "test/model";
    const HOOK: &str = "ci-watch";
    const OTHER_HOOK: &str = "keep-going";
    const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER_DIGEST: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    const SOURCE: &str = "let meta = #{ triggers: [#{ on: \"idle\" }] };";
    const ARGS: &str = r#"{"branch":"main"}"#;
    const OTHER_ARGS: &str = r#"{"branch":"next"}"#;
    const REGISTRATION: &str = "registration-1";
    const OTHER_REGISTRATION: &str = "registration-2";
    const AUTHORIZATION: &str = r#"{"approved":true}"#;
    const EVENT: &str = r#"{"kind":"idle","outcome":"done"}"#;
    const STATE: &str = r#"{"seen":1}"#;
    const OTHER_STATE: &str = r#"{"seen":2}"#;
    const PATCH: &str = r#"{"seen":1}"#;
    const LIMITER: &str = r#"{"acted":[1]}"#;
    const REQUEST: &str = r#"{"text":"look at CI"}"#;
    const REQUEST_HASH: &str = "request-hash";
    const SOURCE_LINE: u32 = 3;
    const SOURCE_COLUMN: u32 = 5;
    const FIRE_ID: &str = "fire-1";
    const OTHER_FIRE_ID: &str = "fire-2";
    const PENDING_FIRE_ID: &str = "fire-pending";
    const LAST_FIRE_ID: &str = "fire-last";
    const MISSING_FIRE_ID: &str = "fire-missing";
    const RETAINED_FIRE_ID: &str = "fire-retained";
    const QUIET_FIRE_IDS: [&str; 3] = ["quiet-1", "quiet-2", "quiet-3"];
    const SKIP_REASON: &str = "nothing new";
    const OTHER_REASON: &str = "still running";
    const EVENT_KEY: &str = "delivery-1";
    const DELIVERY: &str = r#"{"delivery":{"message_id":"message-1"}}"#;
    const DOWNGRADED_EVENT: &str = r#"{"kind":"message_received","consumed":false}"#;
    const KEPT_FOR_GOOD: &str = "a completed or skipped firing must forget the delivery it kept";
    const HELD_UNTIL_RELEASED: &str = "a releasing firing must hold the delivery until released";
    const RELEASED_AT_START: &str = "startup must return every delivery still to release";
    const DOWNGRADE_GIVES_UP: &str = "a downgraded firing must neither hold nor own the message";
    const FINISH_HANDS_BACK: &str = "only an ending that does not keep the message hands it back";
    const RELEASE_OUTLIVES_RETENTION: &str =
        "a finished firing must outlive retention until its message is released";
    const TURN_OUTCOME: &str = "done";
    const TURN_COST: f64 = 0.25;
    const HANDLE: &str = "librarian";
    const LATER_TEXT: &str = "later";
    const FORKED_TEXT: &str = "forked";
    const ARMED_TITLE: &str = "armed session";
    const FIRED_TITLE: &str = "fired session";
    const DEFER_UNTIL_MS: u64 = 4_102_444_800_000;
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    const RECENT_AGES_MS: [i64; 4] = [DAY_MS, 2 * DAY_MS, 3 * DAY_MS, 4 * DAY_MS];
    const INSIDE_WINDOW_MS: i64 = 6 * DAY_MS;
    const OUTSIDE_WINDOW_MS: i64 = 8 * DAY_MS;
    const BUDGET_BODY_BYTES: usize = 60 * 1024;
    const BUDGET_ACTIONS: u64 = 5;
    const ARMING_KEEPS_STATE: &str = "arming again must keep state and marks";
    const STALE_LOSES: &str =
        "a firing that loaded an older revision or ran a replaced hook must not write state";
    const REPLACED_STAYS_ARMED: &str =
        "a replaced hook's firing must neither disarm the new one nor deliver";
    const ONLY_COMPLETION_COMMITS: &str = "only a completing firing may commit state";
    const RUNNING_ACTIONS_INTERRUPTED: &str = "a finished firing must not leave actions running";
    const OUTBOX_SURVIVES: &str = "a queued delivery must outlive the firing that queued it";
    const DELIVERED_ONCE: &str =
        "a delivery must leave the outbox for good exactly when its message is saved";
    const PENDING_KEPT_WHOLE: &str =
        "a queued delivery must keep its whole request until it leaves";
    const RESUME_RESTORES: &str = "resume must keep waiting one-shot events in their order";
    const RESUME_DROPS: &str = "resume must drop waiting events it fires again";
    const RETENTION_KEEPS_NEWEST: &str = "each hook keeps only its newest finished firings";
    const PENDING_NEVER_PRUNED: &str = "a pending firing must never be pruned";
    const CUT_IS_FLAGGED: &str =
        "an oversized body must keep a flagged JSON preview within its cap";
    const BUDGET_PREVIEWS: &str = "past the firing budget a body must keep only a preview";
    const QUIET_MERGES: &str = "a quiet skip merges only into an identical quiet row";
    const TRIM_DROPS_TRACE: &str = "trim must drop every firing, action and unbound source";
    const TRIM_KEEPS_BINDINGS: &str = "trim must keep bindings, their state and their specs";
    const BYTES_ARE_ACCOUNTED: &str = "every stored hook byte must be counted";
    const CASCADE: &str = "hook rows must go with their session";
    const REWRITE_KEEPS_ROWS: &str = "saving a session must keep its hook rows";
    const FORK_STARTS_EMPTY: &str = "a forked session must not inherit hook rows";
    const HISTORY_LISTS_OTHERS: &str =
        "history must list other sessions with an armed or a recent hook";
    const HISTORY_WINDOW: &str =
        "history must list a session only while it is armed or fired in the last seven days";
    const NEWEST_FIRST: &str =
        "history must list the newest activity first, from bindings and firings alike";
    const HISTORY_CAPPED: &str = "history must keep only the newest sessions up to its cap";
    const NAMED_ONLINE_OR_NOT: &str =
        "history must name a session by title and handle whether or not it holds a lease";
    const EPHEMERAL_APART: &str =
        "an ephemeral store and the persistent one must never list each other's sessions";
    const NOT_REFUSED: &str = "expected an invalid input refusal";
    const NOT_MISSING: &str = "expected a not found error";
    const DONE_REQUEST: &str = r#"{"kind":"done","reason":"sent"}"#;
    const DONE_REASON: &str = "sent";
    const FUTURE_DONE_RESULT: &str = r#"{"disarmed":true,"future_field":"ignored"}"#;
    const UNKNOWN_DONE_RESULT: &str = r#"{"future_field":"ignored"}"#;
    const FAIL_DISARM: &str = "CREATE TEMP TRIGGER fail_disarm BEFORE UPDATE OF armed ON hook_bindings \
        BEGIN SELECT RAISE(ABORT, 'disarm failed'); END";
    const ALLOW_DISARM: &str = "DROP TRIGGER fail_disarm";

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    struct TestMessage(String);

    impl TitleSource for TestMessage {
        fn first_user_text(&self) -> Option<&str> {
            Some(&self.0)
        }
    }

    type TestSession = Session<TestMessage, Value, Value>;

    fn open() -> (TempDir, StateDir, SessionDatabase, SessionId) {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        (temp, state_dir, database, session.id)
    }

    fn arming(session_id: SessionId, hook: &str) -> HookArming {
        HookArming {
            session_id,
            hook: hook.into(),
            digest: DIGEST.into(),
            origin: HookOrigin::Manual,
            armed: true,
            args: ARGS.into(),
            registration: REGISTRATION.into(),
            authorization: AUTHORIZATION.into(),
        }
    }

    fn firing(session_id: SessionId, fire_id: &str, trigger: HookTrigger) -> NewHookFiring {
        NewHookFiring {
            fire_id: fire_id.into(),
            session_id,
            hook: HOOK.into(),
            digest: DIGEST.into(),
            registration: REGISTRATION.into(),
            trigger,
            trigger_index: 0,
            event: EVENT.into(),
            event_key: None,
            consumed: false,
        }
    }

    /// A message event that consumed its message.
    fn consuming(session_id: SessionId) -> NewHookFiring {
        NewHookFiring {
            event_key: Some(EVENT_KEY.into()),
            consumed: true,
            ..firing(session_id, FIRE_ID, HookTrigger::MessageReceived)
        }
    }

    fn delivery(database: &SessionDatabase, fire_id: &str) -> Option<String> {
        database
            .load_hook_firing(fire_id)
            .unwrap()
            .unwrap()
            .firing
            .delivery
    }

    fn action(fire_id: &str, seq: u64, status: HookActionStatus) -> NewHookAction {
        NewHookAction {
            fire_id: fire_id.into(),
            seq,
            kind: HookActionKind::Message,
            line: Some(SOURCE_LINE),
            column: Some(SOURCE_COLUMN),
            request_hash: REQUEST_HASH.into(),
            request: REQUEST.into(),
            status,
            delivery: Some(HookDelivery::Next),
            expires_ms: None,
        }
    }

    fn notify(fire_id: &str, seq: u64) -> NewHookAction {
        NewHookAction {
            kind: HookActionKind::Notify,
            delivery: None,
            ..action(fire_id, seq, HookActionStatus::Running)
        }
    }

    fn done(result: Option<String>) -> HookActionEnd {
        HookActionEnd {
            status: HookActionStatus::Done,
            result,
            error: None,
            target: None,
        }
    }

    #[test_case(HookFiringStatus::Completed, true, true; "completed")]
    #[test_case(HookFiringStatus::Skipped, true, true; "skipped")]
    #[test_case(HookFiringStatus::Released, true, true; "released")]
    #[test_case(HookFiringStatus::Failed, true, false; "failed")]
    #[test_case(HookFiringStatus::Cancelled, true, false; "cancelled")]
    #[test_case(HookFiringStatus::Interrupted, true, false; "interrupted")]
    #[test_case(HookFiringStatus::Completed, false, false; "already_disarmed")]
    fn done_disarms_only_a_completed_firing(status: HookFiringStatus, armed: bool, disarmed: bool) {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        database
            .upsert_hook_binding(&arming(session_id, OTHER_HOOK))
            .unwrap();
        if !armed {
            database.disarm_hook(session_id, HOOK).unwrap();
        }
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        let action = NewHookAction {
            kind: HookActionKind::Done,
            request: DONE_REQUEST.into(),
            ..notify(FIRE_ID, 0)
        };
        database.start_hook_action(&action).unwrap();
        database
            .finish_hook_action(FIRE_ID, 0, &done(None))
            .unwrap();
        let finished = database
            .finish_hook_firing(
                FIRE_ID,
                &HookFiringEnd {
                    done_action: Some(0),
                    ..end(status)
                },
            )
            .unwrap();
        assert_eq!(finished.disarmed.as_deref(), disarmed.then_some(HOOK));
        assert_eq!(
            finished.done_reason.as_deref(),
            disarmed.then_some(DONE_REASON)
        );
        assert_eq!(
            database
                .load_hook_binding(session_id, HOOK)
                .unwrap()
                .unwrap()
                .armed,
            armed && !disarmed
        );
        assert!(
            database
                .load_hook_binding(session_id, OTHER_HOOK)
                .unwrap()
                .unwrap()
                .armed
        );
        let stored = database.load_hook_action(FIRE_ID, 0).unwrap().unwrap();
        assert_eq!(stored.summary.kind, HookActionKind::Done);
        assert_eq!(stored.request, DONE_REQUEST);
        assert_eq!(
            stored.result.as_deref(),
            disarmed.then_some(DONE_APPLIED_RESULT)
        );
    }

    #[test_case(None, false; "older_missing_result")]
    #[test_case(Some(UNKNOWN_DONE_RESULT), false; "missing_applied_field")]
    #[test_case(Some(FUTURE_DONE_RESULT), true; "unknown_fields_are_ignored")]
    fn done_delivery_result_round_trips_without_a_format_change(
        result: Option<&str>,
        tagged: bool,
    ) {
        let (_temp, state_dir, database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .start_hook_action(&action(FIRE_ID, 0, HookActionStatus::Queued))
            .unwrap();
        database
            .start_hook_action(&NewHookAction {
                kind: HookActionKind::Done,
                request: DONE_REQUEST.into(),
                ..notify(FIRE_ID, 1)
            })
            .unwrap();
        database
            .finish_hook_action(FIRE_ID, 1, &done(None))
            .unwrap();
        let finished = database
            .finish_hook_firing(
                FIRE_ID,
                &HookFiringEnd {
                    done_action: Some(1),
                    ..end(HookFiringStatus::Completed)
                },
            )
            .unwrap();
        assert_eq!(finished.done_reason.as_deref(), Some(DONE_REASON));
        database
            .connection()
            .execute(
                "UPDATE hook_actions SET result = ?2 WHERE fire_id = ?1 AND seq = 1",
                params![FIRE_ID, result],
            )
            .unwrap();
        drop(database);
        let database = SessionDatabase::open(&state_dir).unwrap();
        let action = database.load_hook_action(FIRE_ID, 1).unwrap().unwrap();
        assert_eq!(action.result.as_deref(), result);
        if let Some(result) = action.result {
            assert!(serde_json::from_str::<Value>(&result).unwrap().is_object());
        }
        let deliveries = database.load_hook_outbox(session_id).unwrap();
        assert_eq!(deliveries.len(), 1);
        assert!(deliveries[0].finished);
        assert_eq!(
            deliveries[0].done_reason.as_deref(),
            tagged.then_some(DONE_REASON)
        );
    }

    #[test_case(() ; "atomic_commit")]
    fn a_failed_done_disarm_rolls_back_the_firing_and_state(_: ()) {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .start_hook_action(&NewHookAction {
                kind: HookActionKind::Done,
                request: DONE_REQUEST.into(),
                ..notify(FIRE_ID, 0)
            })
            .unwrap();
        database
            .finish_hook_action(FIRE_ID, 0, &done(None))
            .unwrap();
        let end = HookFiringEnd {
            done_action: Some(0),
            ..committing(0, STATE)
        };
        database.connection().execute_batch(FAIL_DISARM).unwrap();
        assert!(database.finish_hook_firing(FIRE_ID, &end).is_err());
        assert_eq!(
            summary(&database, FIRE_ID).status,
            HookFiringStatus::Running
        );
        let binding = database
            .load_hook_binding(session_id, HOOK)
            .unwrap()
            .unwrap();
        assert!(binding.armed);
        assert_eq!(binding.state, EMPTY_OBJECT);
        database.connection().execute_batch(ALLOW_DISARM).unwrap();
        database.finish_hook_firing(FIRE_ID, &end).unwrap();
        let binding = database
            .load_hook_binding(session_id, HOOK)
            .unwrap()
            .unwrap();
        assert!(!binding.armed);
        assert_eq!(binding.state, STATE);
        assert_eq!(
            summary(&database, FIRE_ID).status,
            HookFiringStatus::Completed
        );
    }

    fn end(status: HookFiringStatus) -> HookFiringEnd {
        HookFiringEnd {
            status,
            reason: None,
            error: None,
            polls: 0,
            state_patch: None,
            commit: None,
            done_action: None,
        }
    }

    fn skip(reason: &str) -> HookFiringEnd {
        HookFiringEnd {
            reason: Some(reason.into()),
            ..end(HookFiringStatus::Skipped)
        }
    }

    fn committing(expected_revision: u64, state: &str) -> HookFiringEnd {
        HookFiringEnd {
            state_patch: Some(PATCH.into()),
            commit: Some(StateCommit {
                expected_revision,
                state: state.into(),
            }),
            ..end(HookFiringStatus::Completed)
        }
    }

    fn running(database: &SessionDatabase, firing: &NewHookFiring) {
        database.insert_hook_firing(firing).unwrap();
        database.start_hook_firing(&firing.fire_id).unwrap();
    }

    fn summary(database: &SessionDatabase, fire_id: &str) -> HookFiringSummary {
        database
            .load_hook_firing(fire_id)
            .unwrap()
            .unwrap()
            .firing
            .summary
    }

    fn binding(database: &SessionDatabase, session_id: SessionId) -> HookBindingRow {
        database
            .load_hook_binding(session_id, HOOK)
            .unwrap()
            .unwrap()
    }

    fn firings(database: &SessionDatabase, session_id: SessionId) -> Vec<HookFiringSummary> {
        database
            .load_hook_firings(session_id, Some(HOOK), MAX_FIRINGS_PER_LOAD)
            .unwrap()
    }

    fn other_session(database: &mut SessionDatabase) -> SessionId {
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        session.id
    }

    /// Arms `HOOK` as if its binding last changed `age_ms` ago, and
    /// returns that time.
    fn arm_ago(database: &SessionDatabase, session_id: SessionId, age_ms: i64) -> u64 {
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        database
            .connection()
            .execute(
                &format!(
                    "UPDATE hook_bindings SET updated_ms = {NOW_MS} - ?2 \
                     WHERE session_id = ?1"
                ),
                params![session_id.as_bytes().as_slice(), age_ms],
            )
            .unwrap();
        binding(database, session_id).updated_ms
    }

    /// Queues a firing as if it were queued `age_ms` ago, and returns that time.
    fn fire_ago(database: &SessionDatabase, session_id: SessionId, age_ms: i64) -> u64 {
        let fire_id = session_id.to_string();
        database
            .insert_hook_firing(&firing(session_id, &fire_id, HookTrigger::Idle))
            .unwrap();
        database
            .connection()
            .execute(
                &format!("UPDATE hook_firings SET queued_ms = {NOW_MS} - ?2 WHERE fire_id = ?1"),
                params![fire_id, age_ms],
            )
            .unwrap();
        summary(database, &fire_id).queued_ms
    }

    fn activity(history: &[HookSessionRow]) -> Vec<(SessionId, u64)> {
        history
            .iter()
            .map(|row| (row.session_id, row.last_activity_ms))
            .collect()
    }

    fn refusal<T: Debug>(result: Result<T, SessionError>) -> String {
        match result {
            Err(SessionError::Storage(StorageError::Io(error)))
                if error.kind() == io::ErrorKind::InvalidInput =>
            {
                error.to_string()
            }
            other => panic!("{NOT_REFUSED}: {other:?}"),
        }
    }

    fn is_missing<T>(result: Result<T, SessionError>) -> bool {
        matches!(
            result,
            Err(SessionError::Storage(StorageError::NotFound(_)))
        )
    }

    #[test]
    fn arming_again_keeps_state_and_marks() {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .finish_hook_firing(FIRE_ID, &committing(0, STATE))
            .unwrap();
        database
            .save_hook_marks(
                session_id,
                HOOK,
                &HookMarks {
                    limiter: Some(LIMITER.into()),
                    ..HookMarks::default()
                },
            )
            .unwrap();

        database
            .upsert_hook_binding(&HookArming {
                digest: OTHER_DIGEST.into(),
                origin: HookOrigin::Sdk,
                args: OTHER_ARGS.into(),
                registration: OTHER_REGISTRATION.into(),
                ..arming(session_id, HOOK)
            })
            .unwrap();
        database.disarm_hook(session_id, HOOK).unwrap();

        let rearmed = binding(&database, session_id);
        assert_eq!(
            (
                rearmed.digest.as_str(),
                rearmed.origin,
                rearmed.armed,
                rearmed.args.as_str(),
                rearmed.registration.as_str()
            ),
            (
                OTHER_DIGEST,
                HookOrigin::Sdk,
                false,
                OTHER_ARGS,
                OTHER_REGISTRATION
            )
        );
        assert_eq!(
            (rearmed.state.as_str(), rearmed.state_revision),
            (STATE, 1),
            "{ARMING_KEEPS_STATE}"
        );
        assert_eq!(rearmed.limiter, LIMITER, "{ARMING_KEEPS_STATE}");
        assert_eq!(rearmed.schedule, EMPTY_OBJECT);
        assert!(
            is_missing(database.disarm_hook(session_id, OTHER_HOOK)),
            "{NOT_MISSING}"
        );
    }

    #[test_case(false; "stale_revision")]
    #[test_case(true; "replaced_registration")]
    fn a_firing_that_raced_a_change_commits_nothing(replaced: bool) {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        running(
            &database,
            &firing(session_id, OTHER_FIRE_ID, HookTrigger::Idle),
        );
        let first = database
            .finish_hook_firing(FIRE_ID, &committing(0, STATE))
            .unwrap();
        let expected_revision = if replaced {
            database
                .upsert_hook_binding(&HookArming {
                    registration: OTHER_REGISTRATION.into(),
                    ..arming(session_id, HOOK)
                })
                .unwrap();
            1
        } else {
            0
        };

        let racing = database
            .finish_hook_firing(OTHER_FIRE_ID, &committing(expected_revision, OTHER_STATE))
            .unwrap();

        assert_eq!(first.state, Some(StateWrite::Committed { revision: 1 }));
        assert_eq!(
            racing.state,
            Some(StateWrite::Conflict { revision: 1 }),
            "{STALE_LOSES}"
        );
        let after = binding(&database, session_id);
        assert_eq!(
            (after.state.as_str(), after.state_revision),
            (STATE, 1),
            "{STALE_LOSES}"
        );
        let lost = summary(&database, OTHER_FIRE_ID);
        assert_eq!(
            (lost.status, lost.state_outcome),
            (
                HookFiringStatus::Completed,
                Some(HookStateOutcome::Conflict)
            ),
            "{STALE_LOSES}"
        );
    }

    #[test]
    fn a_replaced_firing_neither_disarms_nor_delivers() {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .start_hook_action(&action(FIRE_ID, 0, HookActionStatus::Queued))
            .unwrap();
        database
            .start_hook_action(&NewHookAction {
                kind: HookActionKind::Done,
                request: DONE_REQUEST.into(),
                ..notify(FIRE_ID, 1)
            })
            .unwrap();
        database
            .finish_hook_action(FIRE_ID, 1, &done(None))
            .unwrap();
        assert!(database.load_hook_outbox(session_id).unwrap()[0].current);
        database
            .upsert_hook_binding(&HookArming {
                registration: OTHER_REGISTRATION.into(),
                ..arming(session_id, HOOK)
            })
            .unwrap();

        let finished = database
            .finish_hook_firing(
                FIRE_ID,
                &HookFiringEnd {
                    done_action: Some(1),
                    ..end(HookFiringStatus::Completed)
                },
            )
            .unwrap();

        assert_eq!(finished.disarmed, None, "{REPLACED_STAYS_ARMED}");
        assert!(
            binding(&database, session_id).armed,
            "{REPLACED_STAYS_ARMED}"
        );
        let outbox = database.load_hook_outbox(session_id).unwrap();
        assert_eq!(outbox.len(), 1);
        assert!(!outbox[0].current, "{REPLACED_STAYS_ARMED}");
    }

    #[test_case(HookFiringStatus::Completed, true; "completed")]
    #[test_case(HookFiringStatus::Skipped, true; "skipped")]
    #[test_case(HookFiringStatus::Released, true; "released")]
    #[test_case(HookFiringStatus::Failed, false; "failed")]
    #[test_case(HookFiringStatus::Cancelled, false; "cancelled")]
    #[test_case(HookFiringStatus::RateLimited, false; "rate_limited")]
    #[test_case(HookFiringStatus::Paused, false; "paused")]
    fn only_a_completing_firing_commits(status: HookFiringStatus, commits: bool) {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));

        let finished = database.finish_hook_firing(
            FIRE_ID,
            &HookFiringEnd {
                status,
                ..committing(0, STATE)
            },
        );

        let stored = binding(&database, session_id);
        if commits {
            assert_eq!(
                finished.unwrap().state,
                Some(StateWrite::Committed { revision: 1 })
            );
            assert_eq!(stored.state, STATE);
            assert_eq!(summary(&database, FIRE_ID).status, status);
        } else {
            assert_eq!(
                refusal(finished),
                HOOK_COMMIT_INCOMPLETE,
                "{ONLY_COMPLETION_COMMITS}"
            );
            assert_eq!(
                (stored.state.as_str(), stored.state_revision),
                (EMPTY_OBJECT, 0),
                "{ONLY_COMPLETION_COMMITS}"
            );
            assert_eq!(
                summary(&database, FIRE_ID).status,
                HookFiringStatus::Running
            );
        }
    }

    #[test]
    fn a_firing_only_moves_forward() {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .insert_hook_firing(&firing(session_id, FIRE_ID, HookTrigger::MessageReceived))
            .unwrap();

        let attempts = database.defer_hook_firing(FIRE_ID, DEFER_UNTIL_MS).unwrap();
        let deferred = summary(&database, FIRE_ID);
        database.start_hook_firing(FIRE_ID).unwrap();
        let restarted = refusal(database.start_hook_firing(FIRE_ID));
        let unfinished =
            refusal(database.finish_hook_firing(FIRE_ID, &end(HookFiringStatus::Queued)));
        database
            .finish_hook_firing(FIRE_ID, &end(HookFiringStatus::Failed))
            .unwrap();

        assert_eq!(attempts, 1);
        assert_eq!(
            (deferred.status, deferred.deferred_until_ms),
            (HookFiringStatus::Deferred, Some(DEFER_UNTIL_MS))
        );
        assert_eq!(restarted, HOOK_FIRING_NOT_WAITING);
        assert_eq!(unfinished, HOOK_FIRING_END_PENDING);
        assert_eq!(
            refusal(database.finish_hook_firing(FIRE_ID, &end(HookFiringStatus::Failed))),
            HOOK_FIRING_FINISHED
        );
        assert_eq!(
            refusal(database.defer_hook_firing(FIRE_ID, DEFER_UNTIL_MS)),
            HOOK_FIRING_FINISHED
        );
        assert!(
            is_missing(database.start_hook_firing(MISSING_FIRE_ID)),
            "{NOT_MISSING}"
        );
    }

    #[test]
    fn finishing_interrupts_running_actions_and_keeps_queued_deliveries() {
        let (_temp, _state_dir, database, session_id) = open();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .start_hook_action(&action(FIRE_ID, 0, HookActionStatus::Queued))
            .unwrap();
        database.start_hook_action(&notify(FIRE_ID, 1)).unwrap();

        database
            .finish_hook_firing(FIRE_ID, &end(HookFiringStatus::Failed))
            .unwrap();

        let detail = database.load_hook_firing(FIRE_ID).unwrap().unwrap();
        assert_eq!(
            detail
                .actions
                .iter()
                .map(|action| action.status)
                .collect::<Vec<_>>(),
            [HookActionStatus::Queued, HookActionStatus::Interrupted],
            "{RUNNING_ACTIONS_INTERRUPTED}"
        );
        assert_eq!(
            (
                detail.firing.summary.action_count,
                detail.firing.summary.first_action
            ),
            (2, Some(HookActionKind::Message))
        );
        let outbox = database.load_hook_outbox(session_id).unwrap();
        assert_eq!(
            outbox
                .iter()
                .map(|item| (item.hook.as_str(), item.action.request.as_str()))
                .collect::<Vec<_>>(),
            [(HOOK, REQUEST)],
            "{OUTBOX_SURVIVES}"
        );
    }

    #[test_case(false; "crash_before_the_save")]
    #[test_case(true; "saved")]
    fn a_delivery_leaves_the_outbox_only_with_the_message_it_became(saved: bool) {
        let (_temp, state_dir, mut database, session_id) = open();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .start_hook_action(&action(FIRE_ID, 0, HookActionStatus::Queued))
            .unwrap();
        database
            .finish_hook_firing(FIRE_ID, &end(HookFiringStatus::Completed))
            .unwrap();
        let mut session = database.load::<Value, Value, Value>(session_id).unwrap();
        session.push_message(json!({
            "role": "user",
            HOOK_DELIVERY_FIELD: {"fire_id": FIRE_ID, "seq": 0},
        }));
        if saved {
            database.save(&session, None).unwrap();
        }
        drop(database);

        let database = SessionDatabase::open(&state_dir).unwrap();
        assert_eq!(
            database.hook_delivery_queued(FIRE_ID, 0).unwrap(),
            !saved,
            "{DELIVERED_ONCE}"
        );
        assert_eq!(
            database.load_hook_outbox(session_id).unwrap().len(),
            usize::from(!saved),
            "{DELIVERED_ONCE}"
        );
        let recorded = database
            .record_hook_turn(&[(FIRE_ID.into(), 0)], TURN_OUTCOME, Some(TURN_COST))
            .unwrap();
        assert_eq!(recorded, usize::from(saved));
        let item = database
            .load_hook_action(FIRE_ID, 0)
            .unwrap()
            .unwrap()
            .summary;
        if !saved {
            assert_eq!(item.status, HookActionStatus::Queued);
            return;
        }
        assert_eq!(
            (item.status, item.turn_outcome.as_deref(), item.turn_cost),
            (
                HookActionStatus::Delivered,
                Some(TURN_OUTCOME),
                Some(TURN_COST)
            )
        );
        assert!(item.delivered_ms.is_some());
        assert_eq!(
            refusal(database.finish_hook_action(
                FIRE_ID,
                0,
                &HookActionEnd {
                    status: HookActionStatus::Dropped,
                    ..done(None)
                },
            )),
            HOOK_ACTION_FINISHED,
            "{DELIVERED_ONCE}"
        );
    }

    #[test]
    fn a_queued_delivery_keeps_its_whole_request() {
        let (_temp, _state_dir, database, session_id) = open();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        let text = "x".repeat(MAX_REQUEST_BYTES * 2);
        let request = json!({ "text": text }).to_string();
        database
            .start_hook_action(&NewHookAction {
                request: request.clone(),
                ..action(FIRE_ID, 0, HookActionStatus::Queued)
            })
            .unwrap();

        let outbox = database.load_hook_outbox(session_id).unwrap();

        assert!(outbox[0].action.summary.request_cut, "{CUT_IS_FLAGGED}");
        assert_eq!(
            outbox[0].pending.as_deref(),
            Some(request.as_str()),
            "{PENDING_KEPT_WHOLE}"
        );
        database
            .finish_hook_action(
                FIRE_ID,
                0,
                &HookActionEnd {
                    status: HookActionStatus::Dropped,
                    ..done(None)
                },
            )
            .unwrap();
        assert!(database.load_hook_outbox(session_id).unwrap().is_empty());
        let oversized = json!({ "text": "x".repeat(MAX_PENDING_BYTES) }).to_string();
        assert!(
            database
                .start_hook_action(&NewHookAction {
                    request: oversized,
                    ..action(FIRE_ID, 1, HookActionStatus::Queued)
                })
                .is_err(),
            "{NOT_REFUSED}"
        );
    }

    #[test]
    fn startup_interrupts_running_firings_and_keeps_restorable_events() {
        const WAITING: [HookTrigger; 7] = [
            HookTrigger::Armed,
            HookTrigger::MessageReceived,
            HookTrigger::Idle,
            HookTrigger::GoalFinished,
            HookTrigger::NeedsInput,
            HookTrigger::WorkFinished,
            HookTrigger::Schedule,
        ];
        let (_temp, _state_dir, database, session_id) = open();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .start_hook_action(&action(FIRE_ID, 0, HookActionStatus::Queued))
            .unwrap();
        database.start_hook_action(&notify(FIRE_ID, 1)).unwrap();
        for trigger in WAITING {
            database
                .insert_hook_firing(&firing(session_id, trigger.as_str(), trigger))
                .unwrap();
        }
        database
            .defer_hook_firing(HookTrigger::MessageReceived.as_str(), DEFER_UNTIL_MS)
            .unwrap();
        database
            .insert_script_run(&ScriptRunStart {
                run_id: FIRE_ID.to_owned(),
                session_id,
                surface: ScriptSurface::Hook,
                owner: None,
                start: EMPTY_OBJECT.to_owned(),
                tool_use_id: None,
            })
            .unwrap();

        let startup = database.interrupt_hook_firings(session_id).unwrap();

        assert_eq!(
            startup,
            HookStartup {
                interrupted: 1,
                dropped: 4,
                releases: Vec::new(),
            }
        );
        let restored = database.load_pending_hook_firings(session_id).unwrap();
        assert_eq!(
            restored
                .iter()
                .map(|firing| firing.summary.trigger)
                .collect::<Vec<_>>(),
            [
                HookTrigger::MessageReceived,
                HookTrigger::GoalFinished,
                HookTrigger::WorkFinished
            ],
            "{RESUME_RESTORES}"
        );
        assert!(
            restored.iter().all(|firing| firing.event == EVENT),
            "{RESUME_RESTORES}"
        );
        for trigger in [
            HookTrigger::Armed,
            HookTrigger::Idle,
            HookTrigger::NeedsInput,
            HookTrigger::Schedule,
        ] {
            let dropped = summary(&database, trigger.as_str());
            assert_eq!(
                (dropped.status, dropped.reason.as_deref()),
                (HookFiringStatus::Dropped, Some(SUPERSEDED_ON_RESUME)),
                "{RESUME_DROPS}"
            );
        }
        let interrupted = database.load_hook_firing(FIRE_ID).unwrap().unwrap();
        assert_eq!(
            interrupted.firing.summary.status,
            HookFiringStatus::Interrupted
        );
        assert_eq!(
            interrupted
                .actions
                .iter()
                .map(|action| action.status)
                .collect::<Vec<_>>(),
            [HookActionStatus::Queued, HookActionStatus::Interrupted],
            "{RUNNING_ACTIONS_INTERRUPTED}"
        );
        assert_eq!(
            database.load_hook_outbox(session_id).unwrap().len(),
            1,
            "{OUTBOX_SURVIVES}"
        );
        let run = database.load_script_run(FIRE_ID).unwrap().unwrap();
        assert_eq!(
            (run.status, run.detail.as_deref()),
            (ScriptRunStatus::Failed, Some(INTERRUPTED_FIRING_RUN))
        );
    }

    #[test]
    fn retention_keeps_the_newest_finished_firings_and_every_pending_one() {
        let (_temp, _state_dir, database, session_id) = open();
        let fire_id = |index: usize| format!("{RETAINED_FIRE_ID}-{index}");
        database
            .insert_hook_firing(&firing(
                session_id,
                PENDING_FIRE_ID,
                HookTrigger::MessageReceived,
            ))
            .unwrap();
        running(
            &database,
            &NewHookFiring {
                hook: OTHER_HOOK.into(),
                ..firing(session_id, OTHER_FIRE_ID, HookTrigger::Idle)
            },
        );
        database
            .finish_hook_firing(OTHER_FIRE_ID, &end(HookFiringStatus::Failed))
            .unwrap();
        for index in 0..=MAX_FINISHED_FIRINGS {
            running(
                &database,
                &firing(session_id, &fire_id(index), HookTrigger::Idle),
            );
            database
                .finish_hook_firing(&fire_id(index), &end(HookFiringStatus::Failed))
                .unwrap();
        }

        database
            .insert_hook_firing(&firing(session_id, LAST_FIRE_ID, HookTrigger::Idle))
            .unwrap();

        let kept = firings(&database, session_id);
        let finished: HashSet<_> = kept
            .iter()
            .filter(|firing| !firing.status.is_pending())
            .map(|firing| firing.fire_id.clone())
            .collect();
        assert_eq!(
            finished.len(),
            MAX_FINISHED_FIRINGS,
            "{RETENTION_KEEPS_NEWEST}"
        );
        assert!(!finished.contains(&fire_id(0)), "{RETENTION_KEEPS_NEWEST}");
        assert!(
            finished.contains(&fire_id(MAX_FINISHED_FIRINGS)),
            "{RETENTION_KEEPS_NEWEST}"
        );
        assert!(
            kept.iter().any(|firing| firing.fire_id == PENDING_FIRE_ID),
            "{PENDING_NEVER_PRUNED}"
        );
        assert_eq!(
            database
                .load_hook_firings(session_id, Some(OTHER_HOOK), MAX_FIRINGS_PER_LOAD)
                .unwrap()
                .len(),
            1,
            "{RETENTION_KEEPS_NEWEST}"
        );
    }

    #[test]
    fn oversized_bodies_keep_a_flagged_json_preview_within_their_cap() {
        let (_temp, _state_dir, database, session_id) = open();
        let oversized = |maximum: usize| json!({ "text": "é\"".repeat(maximum) }).to_string();
        running(
            &database,
            &NewHookFiring {
                event: oversized(MAX_EVENT_BYTES),
                ..firing(session_id, FIRE_ID, HookTrigger::Idle)
            },
        );
        database
            .start_hook_action(&NewHookAction {
                request: oversized(MAX_REQUEST_BYTES),
                ..notify(FIRE_ID, 0)
            })
            .unwrap();
        database
            .finish_hook_action(FIRE_ID, 0, &done(Some(oversized(MAX_RESULT_BYTES))))
            .unwrap();

        let detail = database.load_hook_firing(FIRE_ID).unwrap().unwrap();
        let action = database.load_hook_action(FIRE_ID, 0).unwrap().unwrap();
        let result = action.result.unwrap_or_default();
        for (body, cut, maximum) in [
            (
                detail.firing.event.as_str(),
                detail.firing.summary.event_cut,
                MAX_EVENT_BYTES,
            ),
            (
                action.request.as_str(),
                action.summary.request_cut,
                MAX_REQUEST_BYTES,
            ),
            (result.as_str(), action.summary.result_cut, MAX_RESULT_BYTES),
        ] {
            assert!(cut, "{CUT_IS_FLAGGED}");
            assert!(
                body.len() <= maximum && body.len() * 2 > maximum,
                "{CUT_IS_FLAGGED}"
            );
            assert!(
                serde_json::from_str::<Value>(body).unwrap().is_string(),
                "{CUT_IS_FLAGGED}"
            );
        }
    }

    #[test]
    fn a_firing_past_its_byte_budget_keeps_previews() {
        let (_temp, _state_dir, database, session_id) = open();
        let body = Value::String("x".repeat(BUDGET_BODY_BYTES)).to_string();
        running(
            &database,
            &NewHookFiring {
                event: body.clone(),
                ..firing(session_id, FIRE_ID, HookTrigger::Idle)
            },
        );
        for seq in 0..BUDGET_ACTIONS {
            database.start_hook_action(&notify(FIRE_ID, seq)).unwrap();
            database
                .finish_hook_action(FIRE_ID, seq, &done(Some(body.clone())))
                .unwrap();
        }

        let event_bytes = summary(&database, FIRE_ID).bytes;
        let actions: Vec<_> = (0..BUDGET_ACTIONS)
            .map(|seq| database.load_hook_action(FIRE_ID, seq).unwrap().unwrap())
            .collect();
        let whole = actions
            .iter()
            .take_while(|action| !action.summary.result_cut)
            .count();
        assert!(whole > 0 && whole < actions.len(), "{BUDGET_PREVIEWS}");
        assert!(
            event_bytes
                + actions[..whole]
                    .iter()
                    .map(|action| action.summary.bytes)
                    .sum::<u64>()
                <= MAX_FIRING_BYTES as u64,
            "{BUDGET_PREVIEWS}"
        );
        assert!(
            actions[whole..]
                .iter()
                .all(|action| action.summary.result_cut
                    && action
                        .result
                        .as_ref()
                        .is_some_and(|result| result.len() <= PREVIEW_BYTES)),
            "{BUDGET_PREVIEWS}"
        );
    }

    #[test_case(SKIP_REASON, false, false, true; "identical_quiet_skip")]
    #[test_case(OTHER_REASON, false, false, false; "different_reason")]
    #[test_case(SKIP_REASON, true, false, false; "consumed_message")]
    #[test_case(SKIP_REASON, false, true, false; "logging_firing")]
    fn a_quiet_skip_merges_only_into_an_identical_quiet_row(
        reason: &str,
        consumed: bool,
        logs: bool,
        merges: bool,
    ) {
        let (_temp, _state_dir, database, session_id) = open();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .finish_hook_firing(FIRE_ID, &skip(SKIP_REASON))
            .unwrap();
        running(
            &database,
            &NewHookFiring {
                consumed,
                ..firing(session_id, OTHER_FIRE_ID, HookTrigger::Idle)
            },
        );
        if logs {
            database
                .start_hook_action(&NewHookAction {
                    kind: HookActionKind::Log,
                    delivery: None,
                    ..action(OTHER_FIRE_ID, 0, HookActionStatus::Done)
                })
                .unwrap();
        }

        let finished = database
            .finish_hook_firing(OTHER_FIRE_ID, &skip(reason))
            .unwrap();

        let rows = firings(&database, session_id);
        assert_eq!(
            finished.absorbed.as_deref(),
            merges.then_some(FIRE_ID),
            "{QUIET_MERGES}"
        );
        assert_eq!(
            rows.iter()
                .map(|row| (row.fire_id.as_str(), row.repeats))
                .collect::<Vec<_>>(),
            if merges {
                vec![(OTHER_FIRE_ID, 2)]
            } else {
                vec![(OTHER_FIRE_ID, 1), (FIRE_ID, 1)]
            },
            "{QUIET_MERGES}"
        );
    }

    #[test]
    fn repeated_quiet_skips_collapse_into_the_newest_row() {
        let (_temp, _state_dir, database, session_id) = open();
        let event = |index: usize| json!({ "index": index }).to_string();
        for (index, fire_id) in QUIET_FIRE_IDS.into_iter().enumerate() {
            running(
                &database,
                &NewHookFiring {
                    event: event(index),
                    ..firing(session_id, fire_id, HookTrigger::Idle)
                },
            );
            database
                .finish_hook_firing(fire_id, &skip(SKIP_REASON))
                .unwrap();
        }

        let rows = firings(&database, session_id);
        let newest = QUIET_FIRE_IDS.len() - 1;

        assert_eq!(
            rows.iter()
                .map(|row| (row.fire_id.as_str(), row.repeats))
                .collect::<Vec<_>>(),
            [(QUIET_FIRE_IDS[newest], QUIET_FIRE_IDS.len() as u64)],
            "{QUIET_MERGES}"
        );
        assert_eq!(
            database
                .load_hook_firing(QUIET_FIRE_IDS[newest])
                .unwrap()
                .unwrap()
                .firing
                .event,
            event(newest),
            "{QUIET_MERGES}"
        );
    }

    #[test]
    fn trim_drops_the_trace_and_keeps_bindings_and_state() {
        let (_temp, state_dir, mut database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        database
            .insert_hook_source(session_id, DIGEST, SOURCE)
            .unwrap();
        database
            .insert_hook_source(session_id, OTHER_DIGEST, SOURCE)
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database.start_hook_action(&notify(FIRE_ID, 0)).unwrap();
        database
            .finish_hook_firing(FIRE_ID, &committing(0, STATE))
            .unwrap();
        database
            .insert_hook_firing(&firing(
                session_id,
                OTHER_FIRE_ID,
                HookTrigger::MessageReceived,
            ))
            .unwrap();
        let bound_source = (DIGEST.len() + SOURCE.len()) as u64;
        let traced = database.hook_bytes(session_id).unwrap()
            - binding(&database, session_id).bytes
            - bound_source;
        let lease = SessionLease::acquire(&state_dir, session_id).unwrap();

        let report = database.trim(&lease).unwrap();

        assert_eq!(
            (
                report.hook_firing_rows,
                report.hook_action_rows,
                report.hook_source_rows
            ),
            (2, 1, 1),
            "{TRIM_DROPS_TRACE}"
        );
        assert_eq!(report.hook_bytes, traced, "{BYTES_ARE_ACCOUNTED}");
        assert!(
            database
                .load_hook_firings(session_id, None, MAX_FIRINGS_PER_LOAD)
                .unwrap()
                .is_empty(),
            "{TRIM_DROPS_TRACE}"
        );
        assert_eq!(
            database.load_hook_source(session_id, OTHER_DIGEST).unwrap(),
            None,
            "{TRIM_DROPS_TRACE}"
        );
        assert_eq!(
            database
                .load_hook_source(session_id, DIGEST)
                .unwrap()
                .as_deref(),
            Some(SOURCE),
            "{TRIM_KEEPS_BINDINGS}"
        );
        let kept = binding(&database, session_id);
        assert_eq!(
            (kept.state.as_str(), kept.armed),
            (STATE, true),
            "{TRIM_KEEPS_BINDINGS}"
        );
        assert_eq!(
            database.hook_bytes(session_id).unwrap(),
            kept.bytes + bound_source,
            "{BYTES_ARE_ACCOUNTED}"
        );
    }

    #[test]
    fn bytes_are_accounted_in_facts_and_stats() {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        database
            .insert_hook_source(session_id, DIGEST, SOURCE)
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database
            .start_hook_action(&action(FIRE_ID, 0, HookActionStatus::Queued))
            .unwrap();
        let detail = database.load_hook_firing(FIRE_ID).unwrap().unwrap();
        let source_bytes = (DIGEST.len() + SOURCE.len()) as u64;

        let bytes = database.hook_bytes(session_id).unwrap();
        let stats = database.stats().unwrap();
        let facts = database.session_facts(None).unwrap();

        assert_eq!(
            bytes,
            binding(&database, session_id).bytes
                + detail.firing.summary.bytes
                + detail.actions[0].bytes
                + source_bytes,
            "{BYTES_ARE_ACCOUNTED}"
        );
        assert_eq!((stats.hook_firing_count, stats.hook_action_count), (1, 1));
        assert_eq!(stats.hook_bytes, bytes, "{BYTES_ARE_ACCOUNTED}");
        assert_eq!(
            facts[0].logical_bytes,
            stats.logical_bytes + bytes,
            "{BYTES_ARE_ACCOUNTED}"
        );
        assert_eq!(database.hook_bytes(SessionId::generate()).unwrap(), 0);
    }

    #[test]
    fn deleting_a_session_removes_its_hook_rows() {
        let (_temp, _state_dir, mut database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        database
            .insert_hook_source(session_id, DIGEST, SOURCE)
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database.start_hook_action(&notify(FIRE_ID, 0)).unwrap();

        database.delete(session_id, None).unwrap();

        assert!(
            database
                .load_hook_binding(session_id, HOOK)
                .unwrap()
                .is_none(),
            "{CASCADE}"
        );
        assert!(
            database.load_hook_firing(FIRE_ID).unwrap().is_none(),
            "{CASCADE}"
        );
        let stats = database.stats().unwrap();
        assert_eq!(
            (
                stats.hook_firing_count,
                stats.hook_action_count,
                stats.hook_bytes
            ),
            (0, 0, 0),
            "{CASCADE}"
        );
    }

    #[test]
    fn a_rewritten_or_forked_session_keeps_hook_rows_apart() {
        let (_temp, _state_dir, mut database, session_id) = open();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        running(&database, &firing(session_id, FIRE_ID, HookTrigger::Idle));
        database.start_hook_action(&notify(FIRE_ID, 0)).unwrap();
        let mut session = database
            .load::<TestMessage, Value, Value>(session_id)
            .unwrap();
        session.push_message(TestMessage(LATER_TEXT.into()));
        database.save(&session, None).unwrap();
        let mut fork = TestSession::new(MODEL, CWD);
        fork.push_message(TestMessage(FORKED_TEXT.into()));
        database.save(&fork, None).unwrap();

        let kept = database.load_hook_firing(FIRE_ID).unwrap().unwrap();
        assert_eq!(kept.actions.len(), 1, "{REWRITE_KEEPS_ROWS}");
        assert!(
            database
                .load_hook_binding(session_id, HOOK)
                .unwrap()
                .is_some(),
            "{REWRITE_KEEPS_ROWS}"
        );
        assert!(
            database.load_hook_bindings(fork.id).unwrap().is_empty(),
            "{FORK_STARTS_EMPTY}"
        );
        assert!(
            firings(&database, fork.id).is_empty(),
            "{FORK_STARTS_EMPTY}"
        );
    }

    #[test]
    fn history_lists_other_sessions_with_armed_or_recent_hooks() {
        let (_temp, _state_dir, mut database, session_id) = open();
        let mut armed = TestSession::new(MODEL, CWD);
        armed.push_message(TestMessage(ARMED_TITLE.into()));
        armed.meta.peer_controls = Some(StoredPeerControls {
            handle: Some(HANDLE.into()),
            ..StoredPeerControls::default()
        });
        database.save(&armed, None).unwrap();
        let mut fired = TestSession::new(MODEL, CWD);
        fired.push_message(TestMessage(FIRED_TITLE.into()));
        database.save(&fired, None).unwrap();
        let disarmed = TestSession::new(MODEL, CWD);
        database.save(&disarmed, None).unwrap();
        database
            .upsert_hook_binding(&arming(session_id, HOOK))
            .unwrap();
        database
            .upsert_hook_binding(&arming(armed.id, HOOK))
            .unwrap();
        database
            .upsert_hook_binding(&HookArming {
                armed: false,
                ..arming(disarmed.id, HOOK)
            })
            .unwrap();
        database
            .insert_hook_firing(&firing(fired.id, FIRE_ID, HookTrigger::Idle))
            .unwrap();

        let history = database
            .load_hook_history(session_id, MAX_HISTORY_SESSIONS)
            .unwrap();
        let limited = database.load_hook_history(session_id, 1).unwrap();
        let traces = database
            .load_hook_firings(fired.id, None, MAX_FIRINGS_PER_LOAD)
            .unwrap();

        assert_eq!(
            history
                .iter()
                .map(|row| row.session_id)
                .collect::<HashSet<_>>(),
            HashSet::from([armed.id, fired.id]),
            "{HISTORY_LISTS_OTHERS}"
        );
        let listed = history
            .iter()
            .find(|row| row.session_id == armed.id)
            .expect(HISTORY_LISTS_OTHERS);
        assert_eq!(
            (listed.title.as_str(), listed.handle.as_deref()),
            (armed.title.as_str(), Some(HANDLE)),
            "{HISTORY_LISTS_OTHERS}"
        );
        assert_eq!(limited.len(), 1);
        assert_eq!(
            traces
                .iter()
                .map(|firing| firing.fire_id.as_str())
                .collect::<Vec<_>>(),
            [FIRE_ID],
            "{HISTORY_LISTS_OTHERS}"
        );
    }

    #[test_case(fire_ago, INSIDE_WINDOW_MS, true; "fired_inside_the_window")]
    #[test_case(fire_ago, OUTSIDE_WINDOW_MS, false; "fired_outside_the_window")]
    #[test_case(arm_ago, OUTSIDE_WINDOW_MS, true; "armed_outside_the_window")]
    fn history_lists_a_session_armed_or_fired_within_the_window(
        seed: fn(&SessionDatabase, SessionId, i64) -> u64,
        age_ms: i64,
        listed: bool,
    ) {
        let (_temp, _state_dir, mut database, session_id) = open();
        let other = other_session(&mut database);
        let activity_ms = seed(&database, other, age_ms);

        let history = database
            .load_hook_history(session_id, MAX_HISTORY_SESSIONS)
            .unwrap();

        assert_eq!(
            activity(&history),
            listed
                .then_some((other, activity_ms))
                .into_iter()
                .collect::<Vec<_>>(),
            "{HISTORY_WINDOW}"
        );
    }

    #[test]
    fn history_lists_the_newest_activity_first_from_bindings_and_firings() {
        let (_temp, _state_dir, mut database, session_id) = open();
        let [binding_newer, firing_newer, armed, fired] =
            array::from_fn(|_| other_session(&mut database));
        let [newest, newer, older, oldest] = RECENT_AGES_MS;
        let armed_ms = arm_ago(&database, armed, newest);
        let fired_ms = fire_ago(&database, fired, newer);
        arm_ago(&database, firing_newer, OUTSIDE_WINDOW_MS);
        let firing_ms = fire_ago(&database, firing_newer, older);
        fire_ago(&database, binding_newer, OUTSIDE_WINDOW_MS);
        let binding_ms = arm_ago(&database, binding_newer, oldest);

        let history = database
            .load_hook_history(session_id, MAX_HISTORY_SESSIONS)
            .unwrap();

        assert_eq!(
            activity(&history),
            [
                (armed, armed_ms),
                (fired, fired_ms),
                (firing_newer, firing_ms),
                (binding_newer, binding_ms),
            ],
            "{NEWEST_FIRST}"
        );
    }

    #[test]
    fn history_keeps_the_newest_sessions_up_to_its_cap() {
        let (_temp, _state_dir, mut database, session_id) = open();
        let oldest = other_session(&mut database);
        arm_ago(&database, oldest, DAY_MS);
        for _ in 0..MAX_HISTORY_SESSIONS {
            let other = other_session(&mut database);
            database.upsert_hook_binding(&arming(other, HOOK)).unwrap();
        }

        let history = database
            .load_hook_history(session_id, MAX_HISTORY_SESSIONS + 1)
            .unwrap();

        assert_eq!(
            (
                history.len(),
                history.iter().any(|row| row.session_id == oldest)
            ),
            (MAX_HISTORY_SESSIONS, false),
            "{HISTORY_CAPPED}"
        );
    }

    #[test_case(true; "online")]
    #[test_case(false; "offline")]
    fn history_names_a_session_by_title_and_handle_online_or_offline(online: bool) {
        let (_temp, state_dir, mut database, session_id) = open();
        let mut named = TestSession::new(MODEL, CWD);
        named.push_message(TestMessage(ARMED_TITLE.into()));
        named.meta.peer_controls = Some(StoredPeerControls {
            handle: Some(HANDLE.into()),
            ..StoredPeerControls::default()
        });
        let lease = SessionLease::acquire(&state_dir, named.id).unwrap();
        database.save(&named, None).unwrap();
        database
            .upsert_hook_binding(&arming(named.id, HOOK))
            .unwrap();
        if !online {
            drop(lease);
        }

        let history = database
            .load_hook_history(session_id, MAX_HISTORY_SESSIONS)
            .unwrap();

        assert_eq!(
            history
                .iter()
                .map(|row| (row.session_id, row.title.as_str(), row.handle.as_deref()))
                .collect::<Vec<_>>(),
            [(named.id, named.title.as_str(), Some(HANDLE))],
            "{NAMED_ONLINE_OR_NOT}"
        );
    }

    #[test]
    fn an_ephemeral_store_and_the_persistent_one_never_list_each_others_sessions() {
        let (_temp, state_dir, mut database, session_id) = open();
        let volatile = TempDir::new().unwrap();
        let mut ephemeral = SessionDatabase::open(&StateDir::split(
            volatile.path().to_path_buf(),
            state_dir.path().to_path_buf(),
        ))
        .unwrap();
        let persistent_peer = other_session(&mut database);
        let ephemeral_session = other_session(&mut ephemeral);
        let peer_ms = arm_ago(&database, persistent_peer, DAY_MS);
        arm_ago(&ephemeral, ephemeral_session, DAY_MS);

        let persistent_view = database
            .load_hook_history(session_id, MAX_HISTORY_SESSIONS)
            .unwrap();
        let ephemeral_view = ephemeral
            .load_hook_history(ephemeral_session, MAX_HISTORY_SESSIONS)
            .unwrap();

        assert_eq!(
            (activity(&persistent_view), activity(&ephemeral_view)),
            (vec![(persistent_peer, peer_ms)], Vec::new()),
            "{EPHEMERAL_APART}"
        );
    }

    #[test]
    fn a_seen_delivery_and_a_kept_source_are_recognized() {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .insert_consuming_hook_firing(&consuming(session_id), DELIVERY)
            .unwrap();

        let first = database
            .insert_hook_source(session_id, DIGEST, SOURCE)
            .unwrap();
        let again = database
            .insert_hook_source(session_id, DIGEST, SOURCE)
            .unwrap();

        assert_eq!(
            database
                .hook_event_seen(session_id, HOOK, EVENT_KEY)
                .unwrap(),
            HookEventSeen::Holding
        );
        assert_eq!(
            database
                .hook_event_seen(session_id, OTHER_HOOK, EVENT_KEY)
                .unwrap(),
            HookEventSeen::Unseen
        );
        assert!(first && !again);
        assert_eq!(
            database
                .load_hook_source(session_id, DIGEST)
                .unwrap()
                .as_deref(),
            Some(SOURCE)
        );
        assert_eq!(
            database.load_hook_source(session_id, OTHER_DIGEST).unwrap(),
            None
        );
    }

    #[test_case(HookFiringStatus::Completed, false; "completed")]
    #[test_case(HookFiringStatus::Skipped, false; "skipped")]
    #[test_case(HookFiringStatus::Released, true; "released")]
    #[test_case(HookFiringStatus::Failed, true; "failed")]
    #[test_case(HookFiringStatus::Cancelled, true; "cancelled")]
    #[test_case(HookFiringStatus::Dropped, true; "dropped")]
    fn a_consumed_message_is_held_until_it_can_no_longer_be_released(
        status: HookFiringStatus,
        releases: bool,
    ) {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .insert_consuming_hook_firing(&consuming(session_id), DELIVERY)
            .unwrap();
        database.start_hook_firing(FIRE_ID).unwrap();

        let finished = database.finish_hook_firing(FIRE_ID, &end(status)).unwrap();

        let held = delivery(&database, FIRE_ID);
        let startup = database.interrupt_hook_firings(session_id).unwrap();
        assert_eq!(finished.release.is_some(), releases, "{FINISH_HANDS_BACK}");
        if releases {
            assert_eq!(held.as_deref(), Some(DELIVERY), "{HELD_UNTIL_RELEASED}");
            assert_eq!(
                startup.releases,
                [HookRelease {
                    fire_id: FIRE_ID.into(),
                    delivery: DELIVERY.into(),
                }],
                "{RELEASED_AT_START}"
            );
        } else {
            assert_eq!(
                (held, startup.releases),
                (None, Vec::new()),
                "{KEPT_FOR_GOOD}"
            );
        }
        assert_eq!(
            database
                .hook_event_seen(session_id, HOOK, EVENT_KEY)
                .unwrap(),
            HookEventSeen::Holding
        );
        database.clear_hook_delivery(FIRE_ID).unwrap();
        let seen = if releases {
            HookEventSeen::Handed
        } else {
            HookEventSeen::Holding
        };
        assert_eq!(
            database
                .hook_event_seen(session_id, HOOK, EVENT_KEY)
                .unwrap(),
            seen
        );
    }

    #[test]
    fn startup_releases_the_message_of_an_interrupted_firing() {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .insert_consuming_hook_firing(&consuming(session_id), DELIVERY)
            .unwrap();
        database.start_hook_firing(FIRE_ID).unwrap();

        let startup = database.interrupt_hook_firings(session_id).unwrap();

        assert_eq!(
            startup,
            HookStartup {
                interrupted: 1,
                dropped: 0,
                releases: vec![HookRelease {
                    fire_id: FIRE_ID.into(),
                    delivery: DELIVERY.into(),
                }],
            },
            "{RELEASED_AT_START}"
        );
    }

    #[test]
    fn a_downgraded_firing_gives_its_message_up() {
        let (_temp, _state_dir, database, session_id) = open();
        database
            .insert_consuming_hook_firing(&consuming(session_id), DELIVERY)
            .unwrap();

        database
            .downgrade_hook_firing(FIRE_ID, DOWNGRADED_EVENT)
            .unwrap();

        let firing = database.load_hook_firing(FIRE_ID).unwrap().unwrap().firing;
        assert_eq!(
            (
                firing.summary.consumed,
                firing.delivery,
                firing.event.as_str()
            ),
            (false, None, DOWNGRADED_EVENT),
            "{DOWNGRADE_GIVES_UP}"
        );
        assert_eq!(
            database
                .hook_event_seen(session_id, HOOK, EVENT_KEY)
                .unwrap(),
            HookEventSeen::Handed,
            "{DOWNGRADE_GIVES_UP}"
        );
        database
            .finish_hook_firing(FIRE_ID, &end(HookFiringStatus::Completed))
            .unwrap();
        assert_eq!(
            refusal(database.downgrade_hook_firing(FIRE_ID, DOWNGRADED_EVENT)),
            HOOK_FIRING_FINISHED
        );
    }

    #[test]
    fn retention_keeps_a_finished_firing_until_its_message_is_released() {
        let (_temp, _state_dir, database, session_id) = open();
        let fire_id = |index: usize| format!("{RETAINED_FIRE_ID}-{index}");
        let kept =
            |database: &SessionDatabase| database.load_hook_firing(FIRE_ID).unwrap().is_some();
        database
            .insert_consuming_hook_firing(&consuming(session_id), DELIVERY)
            .unwrap();
        database.start_hook_firing(FIRE_ID).unwrap();
        database
            .finish_hook_firing(FIRE_ID, &end(HookFiringStatus::Failed))
            .unwrap();
        for index in 0..=MAX_FINISHED_FIRINGS {
            running(
                &database,
                &firing(session_id, &fire_id(index), HookTrigger::Idle),
            );
            database
                .finish_hook_firing(&fire_id(index), &end(HookFiringStatus::Failed))
                .unwrap();
        }
        let releasing = kept(&database);

        database.clear_hook_delivery(FIRE_ID).unwrap();
        database
            .insert_hook_firing(&firing(session_id, LAST_FIRE_ID, HookTrigger::Idle))
            .unwrap();

        assert_eq!(
            (releasing, kept(&database)),
            (true, false),
            "{RELEASE_OUTLIVES_RETENTION}"
        );
    }
}
