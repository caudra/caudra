//! Session state, persisted in SQLite.
//!
//! The one exception is `archive/<id>/<seq>.jsonl`: a shrinking save exports
//! the turns it is about to drop so compaction and rewind stay recoverable.

use std::cmp::{self, Reverse};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{Error as SqliteError, ErrorCode};
use tracing::warn;

use crate::autopilot::StoredAutopilot;
use crate::background::TaskRecord;
use crate::goal_log::StoredGoalCursor;
use crate::id::OutputId;
use crate::id::{ItemId, MessageId, SessionId, SpaceId};
use crate::media::MediaHash;
use crate::permission_state::PermissionRuleRecord;
use crate::spaces::limits::Limits;
use crate::thinking::StoredThinking;
use crate::tool_calls::ToolCallRecord;
use crate::tool_ledger::{Latency, ToolOutcome};
use crate::turn_totals::TurnTotals;
use crate::usage_ledger::LedgerPurpose;
use crate::workspace_binding::StoredWorkspaceBinding;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{StateDir, StorageError, now_epoch};

#[path = "sessions/change_stores.rs"]
pub mod change_stores;
#[path = "sessions/database.rs"]
mod database;
#[path = "sessions/lease.rs"]
mod lease;
#[path = "sessions/progress.rs"]
pub mod progress;
#[path = "sessions/prompts.rs"]
mod prompts;
#[path = "sessions/sweep.rs"]
pub mod sweep;
#[path = "sessions/types.rs"]
mod types;

pub use crate::media::StoredImage;
pub(crate) use database::{
    AFTER_SEPARATOR, MAX_DECOMPRESSED_PAYLOAD_BYTES, MAX_SQLITE_VALUE_BYTES, ProviderKeys,
    WriteTiming, compress_payload, decompress_payload, deserialize_json, from_i64, from_i64_usize,
    id_from_row, insert_usage, merge_tool_bucket, payload_decoder, query_uses, to_i64,
};
#[cfg(test)]
pub(crate) use database::{
    APPS_DOWNGRADE, COLLECTION_GENERATIONS_DOWNGRADE, USAGE_PLACE_DOWNGRADE, WORKFLOWS_DOWNGRADE,
};
pub use database::{
    BackfillStep, CheckpointResult, CheckpointStall, HistoryReadLimits, HistoryReadReport,
    HistoryRecord, HistorySessionReadReport, LedgerEntry, MAX_TITLE_BYTES, Projected,
    ProjectionBackfill, RuntimeDatabase, RuntimeRetry, SESSIONS_DB_FILE, SESSIONS_DB_LOCK_FILE,
    SLOW_WRITE_THRESHOLD, SOURCE_CODE_TOOL_RENAMES, SessionCursor, SessionDatabase,
    SessionOpenEvent, SessionOpenRetry, SessionRecreation, SessionStorageStats, ShownOutputs,
    StreamFacts, ToolBucket, ToolLedgerEntry, TrimReport, UsageBucket, WAL_RETENTION_LIMIT_BYTES,
    WORKSPACE_CHANGES_DIR, WalFrames, describe_open_sessions, eager_load_limit,
    persistent_session_titles, set_eager_load_limit, take_checkpoint_stall, take_sync_time,
};
#[cfg(debug_assertions)]
pub use lease::hold_lease_catalog;
pub use lease::{
    HeldSession, INSTANCES_LOCK_FILE, InstanceHold, InstanceLock, NodeLock, OpenSession, ServeLock,
    SessionLease, hold_instance, is_leased_here, leased_here, migration_lock_pids, node_lock_held,
    node_lock_pid, open_instances, own_sessions, private_sessions, private_sessions_within,
    serve_lock_held, session_holder, session_holders, try_instance_lock, try_node_lock,
    try_serve_lock,
};
#[cfg(any(target_os = "linux", all(target_os = "macos", target_arch = "aarch64")))]
pub use lease::{holds_session_lease, process_started};
pub use prompts::{SessionName, SessionPreview};
pub use types::PermissionMode;

const SESSION_VERSION: u32 = 1;
const LOG_FORMAT_VERSION: u32 = 3;
pub const SESSIONS_DIR: &str = "sessions";
pub const DEFAULT_TITLE: &str = "New session";
pub const DEFAULT_SUBAGENT_PROFILE_NAME: &str = "builtin";
const MAX_TITLE_LEN: usize = 100;
/// What a fork's title adds to its source's base title, around the fork's
/// number.
pub const FORK_NUMBER_OPEN: &str = " (fork #";
pub const FORK_NUMBER_CLOSE: &str = ")";
/// Where a shrink rewrite parks the log it is about to drop, as `archive/<id>/`.
pub(crate) const ARCHIVE_DIR: &str = "archive";
/// Archives kept per session. The extra ones go on the next archive, not on a
/// timer.
const ARCHIVE_KEEP: usize = 3;
/// Three copies of a log full of tool output add up fast, so the bytes get a
/// strict budget of their own. A candidate larger than the budget is skipped.
const ARCHIVE_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// Unrecorded calls a session remembers. Past it the oldest are forgotten, so
/// a file revert can only say how many at least ran unrecorded since then.
pub const MAX_UNRECORDED_CALLS: usize = 512;
const LISTING_CURSOR_SEPARATOR: char = '.';
const LISTING_CURSOR_PARTS: usize = 3;
const AMENDED_UNREAD_RECORD: &str =
    "refused to amend the record of a tool output that was never read in";
const PRUNE_SKIPPED_UNREAD: &str =
    "kept orphan tool outputs: a kept subagent stream was never read in";

/// Hands out the token that tags one append-only run of a message list.
/// Process wide, so two runs never pick the same number.
static EPOCH: AtomicU64 = AtomicU64::new(1);

pub fn next_epoch() -> u64 {
    EPOCH.fetch_add(1, Ordering::Relaxed)
}

/// Records that the user opened `id`, which counts as activity for retention.
/// Separate from loading: startup recovery scans and retitling load sessions
/// nobody opened.
pub fn mark_opened(id: SessionId, dir: &StateDir) -> Result<(), SessionError> {
    SessionDatabase::open(dir)?.mark_opened(id)
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("incompatible session version {found} (expected {expected})")]
    VersionMismatch { found: u32, expected: u32 },
    #[error("session ID mismatch: log owns {log_id}, got {given_id}")]
    IdMismatch {
        log_id: SessionId,
        given_id: SessionId,
    },
    #[error(transparent)]
    Sqlite(#[from] SqliteError),
    #[error("{operation}: session open cancelled")]
    SessionOpenCancelled { operation: &'static str },
    #[error(
        "{operation}: session database remained busy after {attempts} attempts ({waited:?} waiting): {source}"
    )]
    SessionOpenContention {
        operation: &'static str,
        attempts: usize,
        waited: Duration,
        #[source]
        source: SqliteError,
    },
    #[error("{operation}: SQLite rollback failed; session open retry refused: {source}")]
    SessionOpenRollback {
        operation: &'static str,
        #[source]
        source: SqliteError,
    },
    #[error("{operation}: storage operation cancelled")]
    RuntimeCancelled { operation: &'static str },
    #[error("{operation}: storage deadline exceeded")]
    RuntimeDeadline { operation: &'static str },
    #[error(
        "{operation}: SQLite contention exhausted after {attempts} attempts ({elapsed:?}): {source}"
    )]
    RuntimeContention {
        operation: &'static str,
        attempts: usize,
        elapsed: Duration,
        #[source]
        source: SqliteError,
    },
    #[error("{operation}: SQLite rollback failed; retry refused: {source}")]
    RuntimeRollback {
        operation: &'static str,
        #[source]
        source: SqliteError,
    },
    #[error(
        "database schema {found} requires migration to {supported}; restart Caudra to upgrade before runtime persistence"
    )]
    RuntimeMigrationRequired { found: i64, supported: i64 },
    #[error("session {id} already exists")]
    AlreadyExists { id: SessionId },
    #[error("session {id} is already open in another Caudra instance")]
    SessionInUse { id: SessionId },
    /// A process that stopped responding may keep the lock every session
    /// lease takes for as long as it lives.
    #[error("another process kept the session lease lock for {within:?}; try again shortly")]
    LeaseLockBusy { within: Duration },
    #[error("session {id} has active or undelivered background tasks")]
    BackgroundTasksPending { id: SessionId },
    #[error(
        "session {id} was loaded without some of its stored rows and cannot start a new record without them"
    )]
    DeferredRows { id: SessionId },
    #[error(
        "session {id} holds rows unread that a newer save of it replaced or removed; reopen it to read them"
    )]
    StaleUnreadRows { id: SessionId },
    #[error(
        "child invocation {invocation_id} is already checkpointed for a different task than {task_id}"
    )]
    JobOwnerTaskMismatch {
        invocation_id: String,
        task_id: String,
    },
    #[error(
        "session {id} was modified concurrently: expected write version {expected}, found {actual}"
    )]
    ConcurrentSessionWriter {
        id: SessionId,
        expected: i64,
        actual: i64,
    },
    #[error("database schema version {found} is unsupported; expected version {supported}")]
    UnsupportedSchemaVersion { found: i64, supported: i64 },
    /// `holders` names the open sessions when lease files identify them, and
    /// says so plainly when they do not: a storage command, a reader, or an
    /// older binary holds the same lock without ever taking a session lease.
    #[error(
        "session database is at schema {found} and must be upgraded to {supported}, \
         which needs exclusive access; {holders}"
    )]
    MigrationBlocked {
        found: i64,
        supported: i64,
        holders: String,
    },
    #[error("invalid database value in {field}: {reason}")]
    CorruptDatabaseValue { field: &'static str, reason: String },
    #[error("{kind} is {actual}, maximum is {maximum}")]
    LimitExceeded {
        kind: &'static str,
        actual: usize,
        maximum: usize,
    },
    #[error(
        "session {id} requires {logical_bytes} bytes, eager-load limit is {maximum}; \
         raise storage.max_eager_load_mb, or run `caudra storage trim {id}` to drop its \
         large tool outputs, snapshots and rewind archives"
    )]
    LoadBudgetExceeded {
        id: SessionId,
        logical_bytes: usize,
        maximum: usize,
    },
    #[error("a session workspace identity cannot be changed after creation")]
    WorkspaceIdentityImmutable,
    #[error("session relocation selection changed; refresh the confirmation")]
    RelocationSelectionChanged,
    #[error("cannot relocate session {id}: {reason}")]
    RelocationBlocked { id: SessionId, reason: &'static str },
    #[error("session relocation requires an absolute local destination directory")]
    InvalidRelocationDestination,
    #[error("project usage relocation requires an absolute local source directory")]
    InvalidRelocationSource,
    #[error("including project usage requires a full source-directory relocation")]
    ProjectUsageRequiresSource,
}

impl SessionError {
    /// Whether another writer held the database, so the same write can
    /// succeed once it lets go. Everything else fails the same way again.
    pub fn is_contention(&self) -> bool {
        match self {
            Self::RuntimeContention { .. }
            | Self::RuntimeDeadline { .. }
            | Self::SessionOpenContention { .. } => true,
            Self::Sqlite(source) => source.sqlite_error_code() == Some(ErrorCode::DatabaseBusy),
            _ => false,
        }
    }
}

/// Per-model token breakdown entry. Mirrors the four usage counters tracked by
/// the active provider; kept storage-local to avoid a circular dependency on
/// `caudra-providers`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StoredTokenUsage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_creation: u64,
    #[serde(default)]
    pub cache_read: u64,
    /// What the turns billed, in USD. Prices move (some providers by the hour),
    /// so re-pricing these counters later would be fiction. `None` on unpriced
    /// models, and on entries written before we recorded it until the next load
    /// settles an estimate into them, unless `no_cost_estimate` forbids it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// The same figure for turns a subscription covered, kept out of `cost`
    /// because no one is invoiced for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_cost_estimate: bool,
}

/// One tool's calls within a session that ended one way. The session-scoped
/// half of the pair `tool_ledger` keeps globally, and the reason `/tools` can
/// still answer for a session after it is resumed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredToolUsage {
    pub tool: String,
    pub source: String,
    pub outcome: ToolOutcome,
    pub calls: u64,
    pub duration_ms: u64,
    pub tokens: u64,
    pub latency: Latency,
}

/// Something a limit can name that a session used, or was refused by the
/// space `blocked_by`. `kind` is the part of the limits that names `item`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ItemUse {
    pub kind: String,
    pub item: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<SpaceId>,
}

impl StoredTokenUsage {
    pub fn total_input(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_creation)
    }

    pub fn total(&self) -> u64 {
        self.total_input().saturating_add(self.output)
    }

    /// Share of prompt tokens the provider served from its cache. `None` when
    /// nothing was cacheable, so a provider that reports no cache counters
    /// reads as unknown rather than as a perfect miss. A cache write is a miss:
    /// it is a token that had to be sent.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        cache_hit_rate(self.cache_read, self.total_input())
    }
}

/// The one definition of a cache hit rate, shared by the session breakdown, the
/// lifetime ledger and the CLI so none of them can disagree.
pub fn cache_hit_rate(cache_read: u64, prompt_tokens: u64) -> Option<f64> {
    (prompt_tokens > 0).then(|| cache_read as f64 / prompt_tokens as f64)
}

impl std::ops::AddAssign for StoredTokenUsage {
    fn add_assign(&mut self, rhs: Self) {
        self.input = self.input.saturating_add(rhs.input);
        self.output = self.output.saturating_add(rhs.output);
        self.cache_creation = self.cache_creation.saturating_add(rhs.cache_creation);
        self.cache_read = self.cache_read.saturating_add(rhs.cache_read);
        add_cost(&mut self.cost, rhs.cost);
        add_cost(&mut self.subscription_cost, rhs.subscription_cost);
        self.no_cost_estimate = self.no_cost_estimate || rhs.no_cost_estimate;
    }
}

/// The one way costs are summed, re-exported by `caudra-providers` so every
/// running total agrees: `None` until the first priced turn shows up, and from
/// there it only grows.
pub fn add_cost(total: &mut Option<f64>, addend: Option<f64>) {
    if let Some(addend) = addend {
        *total = Some(total.unwrap_or_default() + addend);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredGoalVerdict {
    Met,
    NotMet,
    Impossible,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredGoalResult {
    /// The goal's number in the session's goal log, `0` on a meta written
    /// before goals were numbered.
    #[serde(default)]
    pub goal: u32,
    /// Unix milliseconds, `0` on a meta written before it was kept.
    #[serde(default)]
    pub set_at_ms: u64,
    pub condition: String,
    pub verdict: StoredGoalVerdict,
    pub reason: String,
    pub evaluations: u32,
    pub duration_ms: u64,
    #[serde(default)]
    pub usage: StoredTokenUsage,
}

/// A goal still running when the session was last written. Everything the
/// status panel shows, because a goal that survives a resume and reports zero
/// spend and zero evaluations is worse than one that reports nothing at all.
///
/// `elapsed_ms` accumulates rather than recording a start instant: the session
/// is not running between resumes, and billing a goal for the days it spent
/// closed would be a lie in the other direction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredActiveGoal {
    /// The goal's number in the session's goal log, `0` on a meta written
    /// before goals were numbered.
    #[serde(default)]
    pub goal: u32,
    /// Unix milliseconds, `0` on a meta written before it was kept.
    #[serde(default)]
    pub set_at_ms: u64,
    pub condition: String,
    #[serde(default)]
    pub evaluations: u32,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub usage: StoredTokenUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verdict: Option<StoredGoalVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reason: Option<String>,
    /// The goal's wait on a change outside the session, `None` while it is
    /// not waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<StoredGoalWait>,
    /// Set while the busy session it arrived in still owes the goal its first
    /// run, which starts once the session is quiet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kickoff_pending: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stalled: bool,
}

/// A goal's wait on a change outside the session: its `attempt`th in a row,
/// over at `until_ms`, Unix milliseconds. Wall-clock time, so a session closed
/// past it checks its goal as soon as it is resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGoalWait {
    pub attempt: u32,
    pub until_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPasteRange {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredQueuedDraft {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paste_ranges: Vec<StoredPasteRange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredQueuedPrompt {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<StoredMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<StoredImage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paste_ranges: Vec<StoredPasteRange>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredPromptAdmission {
    #[default]
    Queue,
    Steer,
    Interrupt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredInboundPolicy {
    Accept,
    Auto,
    Hold,
    Refuse,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredPeerControls {
    pub inbound: Option<StoredInboundPolicy>,
    /// The unique messaging name this session reclaims whenever it registers.
    pub handle: Option<String>,
    /// The messaging name the session took from its title, which it keeps
    /// through later titles.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub derived_handle: Option<String>,
    /// Topic patterns whose publications this session receives.
    pub topics: Vec<String>,
    /// Whether broadcasts reach this session.
    pub broadcasts: bool,
    /// Consumer groups whose work this session takes.
    pub groups: Vec<String>,
}

/// Who set a session's hook pause latch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StoredPauseSource {
    /// Esc Esc, Ctrl-C while streaming, or the question form's Cancel.
    User,
    Sdk,
}

/// Holds every hook of the session until human input clears it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPauseLatch {
    pub reason: String,
    pub source: StoredPauseSource,
    /// Unix milliseconds.
    pub at: i64,
}

/// When each hook-started turn of the rolling hour started, ascending unix milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTurnWindow {
    pub turns: Vec<i64>,
}

/// Turns hook messages started since the last human input or met hook goal, and the condition
/// of the last goal a hook set, until that goal ends.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredUnattendedTurns {
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_goal: Option<String>,
}

/// Erroring hook-started runs since the last clean one or human input, and how long the
/// next delivery waits for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredDeliveryBackoff {
    pub errors: u32,
    pub until: Option<i64>,
}

/// The session-wide hook counters, as the hook runtime last published them. Each part has the
/// serialized shape of its `caudra_hooks` counterpart, so converting either way loses nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredHookControls {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause: Option<StoredPauseLatch>,
    pub turn_window: StoredTurnWindow,
    /// Each hook's own turns in the rolling hour, for a hook with a turn budget of its own.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub hook_turns: BTreeMap<String, StoredTurnWindow>,
    pub unattended: StoredUnattendedTurns,
    pub delivery_backoff: StoredDeliveryBackoff,
    /// The armed hooks by name, sorted. Their bindings live in the database, but this is
    /// what keeps a session armed only with a schedule worth saving.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub armed: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionActivity {
    pub user_exchanges: u64,
    pub main_model_turns: u64,
    pub subagent_model_turns: u64,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_group: Option<MessageId>,
}

impl SessionActivity {
    pub fn new() -> Self {
        Self {
            complete: true,
            ..Self::default()
        }
    }

    pub fn record_user_exchange(&mut self, group_id: MessageId) {
        if self.last_user_group == Some(group_id) {
            return;
        }
        self.last_user_group = Some(group_id);
        self.user_exchanges = self.user_exchanges.saturating_add(1);
    }

    pub fn record_model_turn(&mut self, subagent: bool) {
        let count = if subagent {
            &mut self.subagent_model_turns
        } else {
            &mut self.main_model_turns
        };
        *count = count.saturating_add(1);
    }

    pub fn model_turns(&self) -> u64 {
        self.main_model_turns
            .saturating_add(self.subagent_model_turns)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_head: Option<ItemId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_revert: Option<PendingConversationRevert>,
    /// How many times the conversation was rewritten: each compaction,
    /// revert and unrevert counts one, saved with the history it left, so
    /// whatever was said of it before is known to be older than what it
    /// holds since. A count rather than a clock, so no two processes can
    /// disagree on which came first.
    #[serde(default)]
    pub rewrite_generation: u64,
    /// `None` until the session picks a mode, which is what lets a fresh
    /// session take the front end's default instead of a stored choice.
    #[serde(default)]
    pub mode: Option<StoredMode>,
    #[serde(default)]
    pub plan_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<StoredMode>,
    #[serde(default)]
    pub plan_target: Option<StoredPlanTarget>,
    #[serde(default)]
    pub plan_written: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub structured_permission_rules: Vec<PermissionRuleRecord>,
    #[serde(skip)]
    pub permission_generation: u64,
    #[serde(default)]
    pub context_size: u32,
    /// Completed exchanges over the session's whole life. Counted rather than
    /// derived because compaction replaces the history it would be derived
    /// from.
    #[serde(default)]
    pub turns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<SessionActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_draft: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_draft_images: Vec<StoredImage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_draft_pastes: Vec<StoredPasteRange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_messages: Vec<StoredQueuedPrompt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_message_admissions: Vec<StoredPromptAdmission>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued_messages_together: bool,
    /// Queued prompts a reopen brought back, waiting for the user to send them
    /// rather than for the run they were queued behind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_queued_messages: Vec<StoredQueuedPrompt>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub unsent_subagent_messages: HashMap<String, Vec<StoredQueuedDraft>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<StoredThinking>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_goal: Option<Box<StoredActiveGoal>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_result: Option<Box<StoredGoalResult>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_continuation_limit: Option<u32>,
    /// Where goal and evaluation numbering stands, `None` before the first
    /// goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_log: Option<StoredGoalCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autopilot: Option<Box<StoredAutopilot>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automatic_wakes_suppressed: bool,
    /// What suppressed automatic wakes, so a load can tell a runtime failure
    /// the new runtime no longer has from a user's stop. `None` from builds
    /// that did not record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wakes_suppressed_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_controls: Option<StoredPeerControls>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<StoredHookControls>,
    /// Calls that ran without a change record, whose changes a file revert
    /// leaves in place. Oldest first, and only the newest
    /// [`MAX_UNRECORDED_CALLS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unrecorded: Vec<UnrecordedCall>,
    /// `None` while nothing records the session's calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_coverage: Option<RecordCoverage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_run: Option<StoredOpenRun>,
    /// The workbooks the session's `sheet` calls last saw.
    #[serde(default, skip_serializing_if = "StoredSeenVersions::is_empty")]
    pub sheet_seen: StoredSeenVersions,
    /// The drawings the session's `drawing` calls last saw.
    #[serde(default, skip_serializing_if = "StoredSeenVersions::is_empty")]
    pub drawing_seen: StoredSeenVersions,
}

/// The version of each file of one kind the session's calls last saw, by absolute path: what the
/// next turn's start compares the file with, and for a workbook what the next call merges
/// against.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSeenVersions {
    /// The conversation head that had seen them, which tells a conversation that moved since, as
    /// a revert moves it, from one that stands where they were taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<ItemId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub versions: BTreeMap<String, MediaHash>,
}

impl StoredSeenVersions {
    pub fn is_empty(&self) -> bool {
        self.head.is_none() && self.versions.is_empty()
    }
}

/// A main run that started and has not settled. Written as the run starts and cleared when it
/// ends on its own, so a session that reopens with one was cut off mid-turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredOpenRun {
    /// Unix milliseconds.
    pub started_at: i64,
    /// Automatic resumes of this run that never lived to settle it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub resume_attempts: u32,
    /// Unix milliseconds. Set when Caudra shut down on purpose while the run went on; a crash
    /// leaves it unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shut_down_at: Option<i64>,
}

impl StoredOpenRun {
    /// The record a run starting at `now` leaves. A resume counts one more
    /// attempt on the run it picks up.
    pub fn start(previous: Option<&Self>, resumed: bool, now: i64) -> Self {
        let resume_attempts = match (resumed, previous) {
            (true, Some(run)) => run.resume_attempts.saturating_add(1),
            (true, None) => 1,
            (false, _) => 0,
        };
        Self {
            started_at: now,
            resume_attempts,
            shut_down_at: None,
        }
    }

    /// What a run ending leaves of its record: only a shutdown keeps it, for
    /// the next start to resume.
    pub fn settle(run: Option<Self>) -> Option<Self> {
        run.filter(|run| run.shut_down_at.is_some())
    }
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl SessionMeta {
    /// Files `gap` by when it happened, dropping the oldest once the list is
    /// full so a long session's meta stays bounded.
    pub fn push_unrecorded(&mut self, gap: UnrecordedCall) {
        let index = self.unrecorded.partition_point(|known| known.at <= gap.at);
        self.unrecorded.insert(index, gap);
        let excess = self.unrecorded.len().saturating_sub(MAX_UNRECORDED_CALLS);
        self.unrecorded.drain(..excess);
    }
}

/// A call that ran without a change record, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnrecordedCall {
    /// When the record would have been opened, on the clock history ids use.
    pub at: ItemId,
    pub call_id: String,
    pub reason: String,
}

/// Where the session's calls record their changes, and since when. A file
/// revert reaches no further back than `since`: what came before was recorded
/// elsewhere, or not at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordCoverage {
    /// The workspace key.
    pub store: String,
    /// When the store took over, on the clock history ids use. `None` when it
    /// holds every record the session made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<ItemId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingConversationRevert {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_head: Option<ItemId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_head: Option<ItemId>,
    /// The session's copy of the change store's pending reverts, which stay
    /// the truth for the file half.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_status: Option<Value>,
}

/// Messages plus the token of the run they belong to. Comparing tokens tells
/// an append from a rewrite, with no need to diff the lists.
#[derive(Clone)]
pub struct HistorySnapshot<M> {
    pub epoch: u64,
    pub messages: Arc<Vec<M>>,
    /// The session's [`SessionMeta::rewrite_generation`] as of these messages.
    pub rewrite_generation: u64,
    /// What compactions replaced before `messages`, oldest first, for readers
    /// of the whole transcript. Saving adds the items of it the store lacks.
    pub archived: Arc<Vec<M>>,
}

impl<M> HistorySnapshot<M> {
    pub fn new(messages: Vec<M>) -> Self {
        Self {
            epoch: next_epoch(),
            messages: Arc::new(messages),
            rewrite_generation: 0,
            archived: Arc::default(),
        }
    }
}

impl<M> Default for HistorySnapshot<M> {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

/// The conversation collections are private so every change goes through a
/// mutator that classifies itself: `revision` says "this needs writing",
/// `epoch` says append cursors are void, and `rewrites` identifies replacement
/// of existing canonical values, stamping each target it replaced.
///
/// [`SessionMeta`] is the part the owner mirrors from its own live state and
/// hands over whole on every checkpoint. Whatever the session maintains itself
/// gets a field of its own instead, so a checkpoint never copies it out and
/// back in only to compare it against itself.
#[derive(Debug, Serialize, Deserialize)]
pub struct Session<M, U, T> {
    pub version: u32,
    pub id: SessionId,
    pub title: String,
    pub cwd: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_binding: Option<Box<StoredWorkspaceBinding>>,
    /// The space the session works in, once one was decided. Only moving the
    /// session changes a stored one, which a save never writes over, and
    /// another machine decides for itself.
    #[serde(skip)]
    space: Option<SpaceId>,
    messages: Arc<Vec<M>>,
    pub token_usage: U,
    #[serde(default = "HashMap::new")]
    tool_outputs: HashMap<String, Arc<T>>,
    /// How each call went, by the id its output is stored under. A call that
    /// never stored an output keeps its record in memory only.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    tool_records: HashMap<String, ToolCallRecord>,
    /// What each user turn spent and how long it took, by the id of the
    /// message that prompted it.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    turn_totals: HashMap<MessageId, TurnTotals>,
    /// The same for each turn of a subagent run, by the run's invocation id,
    /// kept apart so nothing that reads the main conversation's turns, such
    /// as a rewind or a fork, takes them for its own.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    subagent_turn_totals: HashMap<String, HashMap<MessageId, TurnTotals>>,
    #[serde(default = "HashMap::new", skip_serializing_if = "HashMap::is_empty")]
    subagent_messages: HashMap<String, Arc<Vec<M>>>,
    #[serde(default = "HashMap::new", skip_serializing_if = "HashMap::is_empty")]
    subagent_task_specs: HashMap<String, StoredSubagentTaskSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    subagents: Vec<StoredSubagent>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    usage_by_model: HashMap<String, StoredTokenUsage>,
    /// The same spend keyed by [`LedgerPurpose::storage_name`], so `/usage`
    /// can say what the session spent on chat and what on everything else.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    usage_by_purpose: HashMap<String, StoredTokenUsage>,
    /// A list rather than a map because the key is a triple, and because this
    /// is rewritten whole on every save anyway.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tool_usage: Vec<StoredToolUsage>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    uses: BTreeSet<ItemUse>,
    #[serde(flatten)]
    pub meta: SessionMeta,
    pub created_at: u64,
    pub updated_at: u64,
    /// Bumped by every mutation, so a checkpoint knows if there is anything
    /// to write.
    #[serde(skip)]
    revision: u64,
    /// Bumped by every mutation except `meta`, so a checkpoint can tell a tool
    /// result, which has to reach disk now, from a keystroke in the draft,
    /// which can wait for the keystrokes behind it.
    #[serde(skip)]
    content_revision: u64,
    /// Bumped by every change to `messages` and by nothing else, so an owner
    /// merging its history in can tell the conversation moving from a tool
    /// output or a usage record landing.
    #[serde(skip)]
    messages_revision: u64,
    /// The append-only run `messages` belongs to, adopted from the producer's
    /// snapshot or minted fresh when this session rewrites them itself. Once
    /// it changes, every append cursor into the log is void.
    #[serde(skip, default = "next_epoch")]
    epoch: u64,
    /// A clock ticked when this session rewrites a collection in place
    /// (replaced messages, tool outputs or subagent histories). Kept apart
    /// from `epoch` so `set_history` adopting a producer's snapshot can never
    /// erase a locally minted void: cursor validity is the pair.
    #[serde(skip)]
    rewrites: u64,
    /// The `rewrites` tick at which each target was last replaced, so a save
    /// replaces only what changed since its cursor.
    #[serde(skip)]
    rewritten: RewriteStamps,
    /// Frozen expected database version for this snapshot. Clones capture the
    /// latest committed value from the shared atomic, while a clone already in
    /// flight keeps its base so a later commit makes that snapshot stale.
    #[serde(skip, default = "default_write_version")]
    base_write_version: AtomicI64,
    /// Communicates successful commits only to snapshots cloned afterwards; it
    /// is not itself the expected version of every existing clone.
    #[serde(skip, default = "new_write_version")]
    write_version: Arc<AtomicI64>,
    /// What a fork takes of its source's saved outputs. The save that first
    /// stores the fork copies them in its own transaction.
    #[serde(skip)]
    forked_outputs: Option<Arc<ForkedOutputs>>,
    /// The ids of the tool outputs the record holds that this build cannot
    /// read, which the load left out and the next full save drops. A call must
    /// never go by one of them meanwhile.
    #[serde(skip)]
    unreadable_tool_outputs: Vec<String>,
    /// The fork's records of the source's background tasks it keeps, stored
    /// by the same save with each one's transcript and receipts.
    #[serde(skip)]
    forked_tasks: Option<Arc<ForkedTasks>>,
    /// What the record stores that a selective load left unread: present to
    /// every save, which never rewrites or drops it unless the session
    /// replaces or removes it, and read in by [`SessionDatabase::hydrate`].
    #[serde(skip)]
    deferred: Arc<Deferred>,
}

/// The stored tool outputs and subagent streams a session holds without
/// having read them. Disjoint from the ones it holds in memory.
#[derive(Debug, Clone, Default)]
struct Deferred {
    /// Ordered, so the nested calls of one call are a range.
    tool_outputs: BTreeSet<String>,
    /// Outputs replaced in memory while unread, whose stored records were
    /// never read: a save writes each one's stored record with it.
    records: BTreeSet<String>,
    /// Each stream's stored item count.
    streams: HashMap<String, usize>,
}

/// What a session held unread when the handle was taken. Two handles are
/// equal only while neither session has changed what it holds unread, so a
/// reader that read a copy's rows later can tell that no save of the session
/// since replaced or removed one of them.
#[derive(Clone)]
pub struct UnreadRows(Arc<Deferred>);

impl PartialEq for UnreadRows {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The stored rows a read of a session takes in: the outputs of `calls` and
/// of the calls nested in them, and the histories of `streams`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionRows {
    pub calls: Vec<String>,
    pub streams: Vec<String>,
}

/// What one ask of a projecting load names: the rows it reads in, and the unread
/// streams whose items it only decodes as a projection, which the next ask sees.
/// A projected stream stays unread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectedRows {
    pub rows: SessionRows,
    pub projected: Vec<String>,
}

/// Removing a tool output or stream stamps it too: one re-added under the same
/// id is a replacement, not an append.
#[derive(Debug, Clone, Default)]
struct RewriteStamps {
    history: u64,
    tool_outputs: HashMap<String, u64>,
    streams: HashMap<String, u64>,
}

#[derive(Debug, PartialEq, Eq)]
struct ForkedOutputs {
    source: SessionId,
    ids: Vec<OutputId>,
}

#[derive(Debug)]
struct ForkedTasks {
    source: SessionId,
    records: Vec<TaskRecord>,
}

impl<M: Clone, U: Clone, T: Clone> Clone for Session<M, U, T> {
    fn clone(&self) -> Self {
        let write_version = self.write_version.load(Ordering::Acquire);
        Self {
            version: self.version,
            id: self.id,
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            model: self.model.clone(),
            workspace_binding: self.workspace_binding.clone(),
            space: self.space,
            messages: Arc::clone(&self.messages),
            token_usage: self.token_usage.clone(),
            tool_outputs: self.tool_outputs.clone(),
            tool_records: self.tool_records.clone(),
            turn_totals: self.turn_totals.clone(),
            subagent_turn_totals: self.subagent_turn_totals.clone(),
            subagent_messages: self.subagent_messages.clone(),
            subagent_task_specs: self.subagent_task_specs.clone(),
            subagents: self.subagents.clone(),
            usage_by_model: self.usage_by_model.clone(),
            usage_by_purpose: self.usage_by_purpose.clone(),
            tool_usage: self.tool_usage.clone(),
            uses: self.uses.clone(),
            meta: self.meta.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            revision: self.revision,
            content_revision: self.content_revision,
            messages_revision: self.messages_revision,
            epoch: self.epoch,
            rewrites: self.rewrites,
            rewritten: self.rewritten.clone(),
            base_write_version: AtomicI64::new(write_version),
            write_version: Arc::clone(&self.write_version),
            forked_outputs: self.forked_outputs.clone(),
            unreadable_tool_outputs: self.unreadable_tool_outputs.clone(),
            forked_tasks: self.forked_tasks.clone(),
            deferred: Arc::clone(&self.deferred),
        }
    }
}

fn default_write_version() -> AtomicI64 {
    AtomicI64::new(-1)
}

fn new_write_version() -> Arc<AtomicI64> {
    Arc::new(AtomicI64::new(-1))
}

impl<M, U, T> Session<M, U, T> {
    /// Every tool output the record stores, read in or not.
    pub fn tool_output_ids(&self) -> impl Iterator<Item = &String> {
        self.tool_outputs.keys().chain(&self.deferred.tool_outputs)
    }

    /// Whether the record stores an output under `id`, read in or not.
    pub fn has_tool_output(&self, id: &str) -> bool {
        self.tool_outputs.contains_key(id) || self.deferred.tool_outputs.contains(id)
    }

    /// Every subagent stream the record stores, read in or not.
    pub fn subagent_stream_ids(&self) -> impl Iterator<Item = &String> {
        self.subagent_messages
            .keys()
            .chain(self.deferred.streams.keys())
    }

    /// Whether the record stores the subagent stream `id`, read in or not.
    pub fn has_subagent_stream(&self, id: &str) -> bool {
        self.subagent_messages.contains_key(id) || self.deferred.streams.contains_key(id)
    }

    /// Whether the output stored under `id` is not read in.
    pub fn is_deferred_output(&self, id: &str) -> bool {
        self.deferred.tool_outputs.contains(id)
    }

    /// Whether the subagent stream `id` is stored but not read in.
    pub fn is_deferred_stream(&self, id: &str) -> bool {
        self.deferred.streams.contains_key(id)
    }

    /// The stored subagent streams not read in.
    pub fn deferred_streams(&self) -> impl Iterator<Item = &String> {
        self.deferred.streams.keys()
    }

    pub fn deferred_tool_output_count(&self) -> usize {
        self.deferred.tool_outputs.len()
    }

    pub fn deferred_stream_count(&self) -> usize {
        self.deferred.streams.len()
    }

    pub fn unread_rows(&self) -> UnreadRows {
        UnreadRows(Arc::clone(&self.deferred))
    }

    /// Whether everything the record stores is read in.
    pub fn is_fully_read(&self) -> bool {
        self.deferred.tool_outputs.is_empty()
            && self.deferred.records.is_empty()
            && self.deferred.streams.is_empty()
    }

    /// Whether the stored record of call `id` is not read in.
    fn has_unread_record(&self, id: &str) -> bool {
        self.deferred.tool_outputs.contains(id) || self.deferred.records.contains(id)
    }

    fn stored_tool_output_count(&self) -> usize {
        self.tool_outputs.len() + self.deferred.tool_outputs.len()
    }

    fn stored_subagent_item_count(&self) -> usize {
        self.subagent_messages
            .values()
            .map(|items| items.len())
            .chain(self.deferred.streams.values().copied())
            .sum()
    }

    fn stored_stream_len(&self, id: &str) -> Option<usize> {
        self.subagent_messages
            .get(id)
            .map(|items| items.len())
            .or_else(|| self.deferred.streams.get(id).copied())
    }

    /// Takes the output `id` out of the deferred ones, answering whether it was one.
    fn undefer_output(&mut self, id: &str) -> bool {
        self.deferred.tool_outputs.contains(id)
            && Arc::make_mut(&mut self.deferred).tool_outputs.remove(id)
    }

    /// Takes the stream `id` out of the deferred ones, answering whether it was one.
    fn undefer_stream(&mut self, id: &str) -> bool {
        self.deferred.streams.contains_key(id)
            && Arc::make_mut(&mut self.deferred)
                .streams
                .remove(id)
                .is_some()
    }

    /// Reads in deferred outputs as they are stored, so the next save writes
    /// nothing for them. An output this build cannot read joins the unreadable
    /// ones, which the next save drops as a load's would be, and keeps its
    /// record as a load keeps it.
    fn adopt_outputs(
        &mut self,
        readable: Vec<(String, T)>,
        unreadable: Vec<String>,
        mut records: HashMap<String, ToolCallRecord>,
    ) {
        let mut adopt_record = |session: &mut Self, id: &String| {
            if let Some(record) = records.remove(id) {
                session.tool_records.insert(id.clone(), record);
            }
        };
        for (id, output) in readable {
            if self.undefer_output(&id) {
                adopt_record(self, &id);
                self.tool_outputs.insert(id, Arc::new(output));
            }
        }
        for id in unreadable {
            if self.undefer_output(&id) {
                adopt_record(self, &id);
                self.unreadable_tool_outputs.push(id);
            }
        }
    }

    /// Takes in the stored records of `read`, outputs replaced while unread,
    /// `records` holding those that have one.
    fn adopt_records(&mut self, read: &[String], mut records: HashMap<String, ToolCallRecord>) {
        for id in read {
            if Arc::make_mut(&mut self.deferred).records.remove(id)
                && let Some(record) = records.remove(id)
            {
                self.tool_records.entry(id.clone()).or_insert(record);
            }
        }
    }

    /// Reads in a deferred stream as it is stored, so the next save writes
    /// nothing for it.
    fn adopt_stream(&mut self, id: String, items: Vec<M>) {
        if self.undefer_stream(&id) {
            self.subagent_messages.insert(id, Arc::new(items));
        }
    }
}

fn add_turn_request_in(
    turns: &mut HashMap<MessageId, TurnTotals>,
    prompt: MessageId,
    request: TurnTotals,
) {
    match turns.entry(prompt) {
        Entry::Occupied(mut totals) => totals.get_mut().add(request),
        Entry::Vacant(totals) => {
            totals.insert(request);
        }
    }
}

/// Answers whether `turns` held the turn `prompt` started, which ended.
fn end_turn_in(
    turns: &mut HashMap<MessageId, TurnTotals>,
    prompt: MessageId,
    duration_ms: u64,
) -> bool {
    turns
        .get_mut(&prompt)
        .map(|totals| totals.duration_ms = Some(duration_ms))
        .is_some()
}

#[derive(Serialize)]
pub struct SessionSummary {
    pub id: SessionId,
    pub title: String,
    pub updated_at: u64,
}

/// How the user arranged a session among the others, which no save of the
/// session itself writes: pinned at a place among the pinned sessions,
/// archived out of the listings, both, or neither.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionArrangement {
    /// Its place among the pinned sessions, lowest first. `Some` exactly
    /// while the session is pinned, which also keeps it from retention.
    pub pin_order: Option<i64>,
    /// Unix seconds, as `updated_at` counts them.
    pub archived_at: Option<u64>,
}

/// What pinning asks of a session's place among the pinned ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pin {
    Unpinned,
    /// Pinned where it already is, or after every other pinned session.
    Pinned,
    /// Pinned at this place, which other pinned sessions may share.
    At(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLocation {
    pub id: SessionId,
    pub title: String,
    pub cwd: String,
    pub updated_at: u64,
    pub write_version: i64,
}

/// What a stored session used.
#[derive(Debug, PartialEq, Eq)]
pub struct UsedBySession {
    /// Every tool that answered a call, with its source.
    pub tools: Vec<(String, String)>,
    /// Every model, under the name its spend is filed by.
    pub models: Vec<String>,
}

/// One row of a paged listing of local sessions: the pinned ones first in
/// their order, then the rest newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionListing {
    pub id: SessionId,
    pub title: String,
    pub cwd: String,
    pub model: String,
    pub updated_at: u64,
    pub arrangement: SessionArrangement,
    /// The space it works in, `None` while nobody decided it.
    pub space: Option<SpaceId>,
}

impl SessionListing {
    /// Where the page after this row starts.
    pub fn key(&self) -> ListingKey {
        ListingKey {
            pin_order: self.arrangement.pin_order,
            updated_at: self.updated_at,
            id: self.id,
        }
    }
}

/// A row's place in the listing order, which a page goes on after: the
/// pinned rows first by their place, then the rest, newest first among
/// rows that tie. Spelt `<pin order>.<updated_at>.<id>` as a cursor, the
/// pin order empty for an unpinned row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingKey {
    pub pin_order: Option<i64>,
    pub updated_at: u64,
    pub id: SessionId,
}

#[derive(Debug, thiserror::Error)]
#[error("{0} is no listing cursor")]
pub struct InvalidListingCursor(String);

impl ListingKey {
    fn order(&self) -> (bool, i64, Reverse<u64>, Reverse<SessionId>) {
        (
            self.pin_order.is_none(),
            self.pin_order.unwrap_or_default(),
            Reverse(self.updated_at),
            Reverse(self.id),
        )
    }
}

impl Ord for ListingKey {
    fn cmp(&self, other: &Self) -> cmp::Ordering {
        self.order().cmp(&other.order())
    }
}

impl PartialOrd for ListingKey {
    fn partial_cmp(&self, other: &Self) -> Option<cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for ListingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(order) = self.pin_order {
            write!(f, "{order}")?;
        }
        write!(
            f,
            "{LISTING_CURSOR_SEPARATOR}{}{LISTING_CURSOR_SEPARATOR}{}",
            self.updated_at, self.id
        )
    }
}

impl FromStr for ListingKey {
    type Err = InvalidListingCursor;

    /// Refuses an `updated_at` past what storage keeps, so a cursor never
    /// names a time no row has.
    fn from_str(cursor: &str) -> Result<Self, Self::Err> {
        let parse = || {
            let parts: Vec<&str> = cursor
                .splitn(LISTING_CURSOR_PARTS, LISTING_CURSOR_SEPARATOR)
                .collect();
            let [pin_order, updated_at, id] = parts[..] else {
                return None;
            };
            let pin_order = match pin_order {
                "" => None,
                order => Some(order.parse().ok()?),
            };
            Some(Self {
                pin_order,
                updated_at: u64::try_from(updated_at.parse::<i64>().ok()?).ok()?,
                id: id.parse().ok()?,
            })
        };
        parse().ok_or_else(|| InvalidListingCursor(cursor.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRelocation {
    pub sessions: Vec<SessionLocation>,
    pub source_cwd: Option<String>,
    pub destination: String,
    pub include_project_usage: bool,
    /// Source and destination share their project state, as the checkouts of
    /// one repository do, so the plan a session works on stays attached.
    pub keep_plan: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProjectUsageRelocation {
    pub buckets_moved: usize,
    pub buckets_merged: usize,
    pub tool_buckets_moved: usize,
    pub tool_buckets_merged: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SessionRelocationResult {
    pub sessions_moved: usize,
    pub project_usage: Option<ProjectUsageRelocation>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoredMode {
    #[default]
    Build,
    Plan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StoredPlanTarget {
    LocalPath { path: String },
}

impl fmt::Display for StoredMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Build => f.write_str("build"),
            Self::Plan => f.write_str("plan"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSubagentTaskSpec {
    #[serde(default, skip_serializing_if = "StoredSubagentKind::is_task")]
    pub kind: StoredSubagentKind,
    #[serde(default = "default_subagent_profile_name")]
    pub profile_name: String,
    #[serde(default)]
    pub mode: StoredMode,
    /// The exact model the caller chose for this task. `None` follows the
    /// session's Subagent model or the profile's pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning level the caller chose, as asked rather than as snapped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<StoredThinking>,
    /// What the caller held this task to beyond its own limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Box<Limits>>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoredSubagentKind {
    #[default]
    Task,
    Generic,
    Version,
}

impl StoredSubagentKind {
    fn is_task(&self) -> bool {
        *self == Self::Task
    }
}

impl Default for StoredSubagentTaskSpec {
    fn default() -> Self {
        Self {
            kind: StoredSubagentKind::Task,
            profile_name: default_subagent_profile_name(),
            mode: StoredMode::default(),
            model: None,
            thinking: None,
            limits: None,
        }
    }
}

impl StoredSubagentTaskSpec {
    /// What the user moved the task to. A field left `None` keeps its own.
    pub fn retarget(&mut self, model: Option<String>, thinking: Option<StoredThinking>) {
        if model.is_some() {
            self.model = model;
        }
        if thinking.is_some() {
            self.thinking = thinking;
        }
    }

    pub fn generic() -> Self {
        Self {
            kind: StoredSubagentKind::Generic,
            ..Self::default()
        }
    }

    pub fn is_generic(&self) -> bool {
        self.kind == StoredSubagentKind::Generic
    }

    pub fn version() -> Self {
        Self {
            kind: StoredSubagentKind::Version,
            ..Self::default()
        }
    }

    pub fn is_version(&self) -> bool {
        self.kind == StoredSubagentKind::Version
    }
}

fn default_subagent_profile_name() -> String {
    DEFAULT_SUBAGENT_PROFILE_NAME.to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSubagent {
    pub tool_use_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_tool_use_id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning level this task's own requests carried, as the subagent
    /// resolved it against its own model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    pub outcome: StoredSubagentOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoredSubagentOutcome {
    Unknown,
    Done,
    Killed,
    Error,
}

impl StoredSubagentOutcome {
    pub(crate) const fn storage_name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Done => "done",
            Self::Killed => "killed",
            Self::Error => "error",
        }
    }

    pub(crate) fn from_storage_name(value: &str) -> Option<Self> {
        match value {
            "unknown" => Some(Self::Unknown),
            "done" => Some(Self::Done),
            "killed" => Some(Self::Killed),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

pub trait TitleSource {
    fn first_user_text(&self) -> Option<&str>;

    /// The user turn the item belongs to, as turn totals are keyed. An item
    /// that names none keeps no turn's totals.
    fn turn(&self) -> Option<MessageId> {
        None
    }
}

/// A pasted code block bakes `\n` into a title and skews width-based padding
/// in single-line UI like the picker, so every title entry point calls this.
pub fn normalize_title(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn generate_title<M: TitleSource>(messages: &[M]) -> String {
    derived_title(messages.iter().find_map(|m| m.first_user_text()))
}

/// The title [`generate_title`] derives from the first user text it finds.
fn derived_title(first_user_text: Option<&str>) -> String {
    let Some(text) = first_user_text.map(str::trim).filter(|t| !t.is_empty()) else {
        return DEFAULT_TITLE.into();
    };
    truncate_title(&normalize_title(text))
}

/// Whether `title` is the one a session has before anything names it.
pub fn is_default_title(title: &str) -> bool {
    let title = title.trim();
    title.is_empty() || title == DEFAULT_TITLE
}

/// A fork's title as its base title and its number, else `title` itself and
/// no number.
pub fn split_fork_title(title: &str) -> (&str, Option<u32>) {
    let Some((base, suffix)) = title.rsplit_once(FORK_NUMBER_OPEN) else {
        return (title, None);
    };
    let Some(number) = suffix
        .strip_suffix(FORK_NUMBER_CLOSE)
        .and_then(|number| number.parse().ok())
    else {
        return (title, None);
    };
    (base, Some(number))
}

/// Shared by the heuristic title and the model-written one, so both render the
/// same way in the picker.
pub fn truncate_title(text: &str) -> String {
    if text.len() <= MAX_TITLE_LEN {
        return text.to_owned();
    }

    let boundary = text.floor_char_boundary(MAX_TITLE_LEN);
    let truncated = &text[..boundary];
    match truncated.rfind(' ') {
        Some(pos) if pos > MAX_TITLE_LEN / 2 => format!("{}…", &truncated[..pos]),
        _ => format!("{truncated}…"),
    }
}

// -- JSONL record types --

#[derive(Serialize, Deserialize)]
#[serde(tag = "t")]
enum LogRecord<M, U, T> {
    #[serde(rename = "header")]
    Header {
        v: u32,
        id: SessionId,
        model: String,
        cwd: String,
        created_at: u64,
    },
    #[serde(rename = "msg")]
    Msg { d: M },
    #[serde(rename = "out")]
    Out { id: String, d: T },
    #[serde(rename = "sub_msg")]
    SubMsg { sub: String, d: M },
    #[serde(rename = "meta")]
    Meta {
        title: String,
        token_usage: U,
        updated_at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_binding: Option<Box<StoredWorkspaceBinding>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        subagents: Vec<StoredSubagent>,
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        usage_by_model: HashMap<String, StoredTokenUsage>,
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        usage_by_purpose: HashMap<String, StoredTokenUsage>,
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        subagent_task_specs: HashMap<String, StoredSubagentTaskSpec>,
        #[serde(flatten)]
        meta: Box<SessionMeta>,
    },
}

/// `<seq>.jsonl`, counting up. A number cannot step back the way a clock does
/// after an NTP fix or a suspend, so the order is always the truth and pruning
/// can never mistake the newest archive for the oldest. The mtime says when.
struct Archive {
    seq: u64,
    size: u64,
    path: PathBuf,
}

/// Newest first: the next name comes off the front, pruning walks to the back.
fn is_jsonl(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "jsonl")
}

fn archives_newest_first(archive_dir: &Path) -> Vec<Archive> {
    let Ok(entries) = fs::read_dir(archive_dir) else {
        return Vec::new();
    };
    let mut archives: Vec<Archive> = entries
        .flatten()
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let path = entry.path();
            if !is_jsonl(&path) {
                return None;
            }
            Some(Archive {
                seq: path.file_stem()?.to_str()?.parse().ok()?,
                size: entry.metadata().ok()?.len(),
                path,
            })
        })
        .collect();
    archives.sort_unstable_by_key(|a| Reverse(a.seq));
    archives
}

/// Walks from the newest and keeps what both budgets allow, so the rest go.
/// `new_bytes` is already known to fit the strict byte budget. It is not in
/// `existing`, so pruning only decides which older recovery points still fit.
fn prune_archives(existing: Vec<Archive>, new_bytes: u64) -> Result<(), std::io::Error> {
    let mut total = new_bytes;
    let mut room = ARCHIVE_KEEP.saturating_sub(1);
    for archive in existing {
        total += archive.size;
        if room > 0 && total <= ARCHIVE_MAX_BYTES {
            room -= 1;
            continue;
        }
        fs::remove_file(&archive.path)?;
    }
    Ok(())
}

fn prune_archives_to_budget(archives: Vec<Archive>) -> Result<(), std::io::Error> {
    let mut total = 0u64;
    let mut room = ARCHIVE_KEEP;
    for archive in archives {
        if room > 0 && total.saturating_add(archive.size) <= ARCHIVE_MAX_BYTES {
            room -= 1;
            total += archive.size;
        } else {
            fs::remove_file(&archive.path)?;
        }
    }
    Ok(())
}

fn meta_record<M, U, T>(session: &Session<M, U, T>) -> Result<Vec<u8>, SessionError>
where
    M: Serialize,
    U: Serialize,
    T: Serialize,
{
    let mut buf = Vec::new();
    append_record(
        &mut buf,
        &LogRecord::<&M, &U, &T>::Meta {
            title: session.title.clone(),
            token_usage: &session.token_usage,
            updated_at: session.updated_at,
            workspace_binding: session.workspace_binding.clone(),
            subagents: session.subagents.clone(),
            usage_by_model: session.usage_by_model.clone(),
            usage_by_purpose: session.usage_by_purpose.clone(),
            subagent_task_specs: session.subagent_task_specs.clone(),
            meta: Box::new(session.meta.clone()),
        },
    )?;
    Ok(buf)
}

fn write_full_session<M, U, T>(
    file: &mut File,
    session: &Session<M, U, T>,
) -> Result<(), SessionError>
where
    M: Serialize,
    U: Serialize,
    T: Serialize,
{
    let mut buf = Vec::new();
    append_record(
        &mut buf,
        &LogRecord::<&M, &U, &T>::Header {
            v: LOG_FORMAT_VERSION,
            id: session.id,
            model: session.model.clone(),
            cwd: session.cwd.clone(),
            created_at: session.created_at,
        },
    )?;
    for msg in session.messages.iter() {
        append_record(&mut buf, &LogRecord::<&M, &U, &T>::Msg { d: msg })?;
    }
    for (id, output) in &session.tool_outputs {
        append_record(
            &mut buf,
            &LogRecord::<&M, &U, &T>::Out {
                id: id.clone(),
                d: output,
            },
        )?;
    }
    for (sub_id, msgs) in &session.subagent_messages {
        for msg in msgs.iter() {
            append_record(
                &mut buf,
                &LogRecord::<&M, &U, &T>::SubMsg {
                    sub: sub_id.clone(),
                    d: msg,
                },
            )?;
        }
    }
    buf.extend_from_slice(&meta_record(session)?);
    file.write_all(&buf).map_err(StorageError::from)?;
    Ok(())
}

fn append_record<R: Serialize>(buf: &mut Vec<u8>, record: &R) -> Result<(), SessionError> {
    serde_json::to_writer(&mut *buf, record).map_err(StorageError::from)?;
    buf.push(b'\n');
    Ok(())
}

impl<M, U, T> Session<M, U, T>
where
    M: Serialize + DeserializeOwned + TitleSource + Clone + Send,
    U: Serialize + DeserializeOwned + Default + Send,
    T: Serialize + DeserializeOwned + Send,
{
    pub fn new(model: &str, cwd: &str) -> Self {
        let now = now_epoch();
        Self {
            version: SESSION_VERSION,
            id: SessionId::generate(),
            title: DEFAULT_TITLE.into(),
            cwd: cwd.into(),
            model: model.into(),
            workspace_binding: Some(Box::new(StoredWorkspaceBinding::local_from_cwd(cwd))),
            space: None,
            messages: Arc::default(),
            token_usage: U::default(),
            tool_outputs: HashMap::new(),
            tool_records: HashMap::new(),
            turn_totals: HashMap::new(),
            subagent_turn_totals: HashMap::new(),
            subagent_messages: HashMap::new(),
            subagent_task_specs: HashMap::new(),
            subagents: Vec::new(),
            usage_by_model: HashMap::new(),
            usage_by_purpose: HashMap::new(),
            tool_usage: Vec::new(),
            uses: BTreeSet::new(),
            meta: SessionMeta {
                activity: Some(SessionActivity::new()),
                ..SessionMeta::default()
            },
            created_at: now,
            updated_at: now,
            revision: 0,
            content_revision: 0,
            messages_revision: 0,
            epoch: next_epoch(),
            rewrites: 0,
            rewritten: RewriteStamps::default(),
            base_write_version: AtomicI64::new(-1),
            write_version: new_write_version(),
            forked_outputs: None,
            unreadable_tool_outputs: Vec::new(),
            forked_tasks: None,
            deferred: Arc::default(),
        }
    }

    pub fn messages(&self) -> &[M] {
        &self.messages
    }

    pub fn take_messages(self) -> Vec<M> {
        Arc::unwrap_or_clone(self.messages)
    }

    pub fn tool_outputs(&self) -> &HashMap<String, Arc<T>> {
        &self.tool_outputs
    }

    pub fn unreadable_tool_outputs(&self) -> &[String] {
        &self.unreadable_tool_outputs
    }

    /// Has the session hold `ids` as tool outputs this build cannot read, as
    /// a load of them leaves them.
    #[cfg(debug_assertions)]
    pub fn set_unreadable_tool_outputs(&mut self, ids: Vec<String>) {
        self.unreadable_tool_outputs = ids;
    }

    pub fn tool_records(&self) -> &HashMap<String, ToolCallRecord> {
        &self.tool_records
    }

    pub fn turn_totals(&self) -> &HashMap<MessageId, TurnTotals> {
        &self.turn_totals
    }

    /// Adds one model request to the totals of the turn `prompt` started.
    pub fn add_turn_request(&mut self, prompt: MessageId, request: TurnTotals) {
        add_turn_request_in(&mut self.turn_totals, prompt, request);
        self.touch();
    }

    /// Ends the turn `prompt` started after `duration_ms`. A turn that made
    /// no request has no totals to end.
    pub fn end_turn(&mut self, prompt: MessageId, duration_ms: u64) {
        if end_turn_in(&mut self.turn_totals, prompt, duration_ms) {
            self.touch();
        }
    }

    /// The totals of each turn of every subagent run, by the run's
    /// invocation id, then by the id of the message that prompted the turn.
    pub fn subagent_turn_totals(&self) -> &HashMap<String, HashMap<MessageId, TurnTotals>> {
        &self.subagent_turn_totals
    }

    /// [`Self::add_turn_request`] for a turn of the subagent run `invocation`.
    pub fn add_subagent_turn_request(
        &mut self,
        invocation: &str,
        prompt: MessageId,
        request: TurnTotals,
    ) {
        let turns = self
            .subagent_turn_totals
            .entry(invocation.to_owned())
            .or_default();
        add_turn_request_in(turns, prompt, request);
        self.touch();
    }

    /// [`Self::end_turn`] for a turn of the subagent run `invocation`.
    pub fn end_subagent_turn(&mut self, invocation: &str, prompt: MessageId, duration_ms: u64) {
        if self
            .subagent_turn_totals
            .get_mut(invocation)
            .is_some_and(|turns| end_turn_in(turns, prompt, duration_ms))
        {
            self.touch();
        }
    }

    /// Keeps `totals` for the turn `prompt` started, as another session
    /// kept them.
    pub fn set_turn_totals(&mut self, prompt: MessageId, totals: TurnTotals) {
        self.turn_totals.insert(prompt, totals);
        self.touch();
    }

    /// Forgets how the calls that never stored an output went. A record is
    /// kept only for the output that carries it, so once their turn is over
    /// nothing will.
    pub fn drop_unstored_tool_records(&mut self) {
        let outputs = &self.tool_outputs;
        self.tool_records.retain(|id, _| outputs.contains_key(id));
    }

    pub fn subagent_messages(&self) -> &HashMap<String, Arc<Vec<M>>> {
        &self.subagent_messages
    }

    pub fn subagent_task_specs(&self) -> &HashMap<String, StoredSubagentTaskSpec> {
        &self.subagent_task_specs
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn content_revision(&self) -> u64 {
        self.content_revision
    }

    pub fn messages_revision(&self) -> u64 {
        self.messages_revision
    }

    pub fn persisted_write_version(&self) -> Option<i64> {
        let version = self.base_write_version.load(Ordering::Acquire);
        (version >= 0).then_some(version)
    }

    /// Whether a write of this session has committed, including one made
    /// through a clone, so the session can be reopened by id.
    pub fn is_persisted(&self) -> bool {
        self.write_version.load(Ordering::Acquire) >= 0
    }

    pub fn workspace_binding(&self) -> Option<&StoredWorkspaceBinding> {
        self.workspace_binding.as_deref()
    }

    /// The space the session works in, `None` while none was decided.
    pub fn space(&self) -> Option<SpaceId> {
        self.space
    }

    /// Has the session work in `space`, which its next save stores unless one
    /// is stored already.
    pub fn set_space(&mut self, space: Option<SpaceId>) {
        if self.space != space {
            self.space = space;
            self.touch();
        }
    }

    pub fn set_persisted_write_version(&mut self, version: Option<i64>) {
        let version = version.unwrap_or(-1);
        self.base_write_version.store(version, Ordering::Release);
        self.write_version.store(version, Ordering::Release);
    }

    /// A serialized writer may adopt its own latest commit for a newer queued
    /// snapshot that was cloned while the preceding write was still in flight.
    pub fn adopt_persisted_write_version(&self, version: i64) {
        self.base_write_version.store(version, Ordering::Release);
    }

    fn touch(&mut self) {
        self.content_revision += 1;
        self.touch_soft();
    }

    /// Only UI state moved, so the write can wait for company. Everything a
    /// crash would lose for good goes through `touch`, which is the default a
    /// new mutator gets by not thinking about it.
    fn touch_soft(&mut self) {
        self.updated_at = now_epoch();
        self.revision += 1;
    }

    /// Ticks `rewrites`, which snapshot adoption never touches, so a
    /// same-frame `set_history` cannot erase the void before the writer sees
    /// it. Returns the tick to stamp the replaced target with.
    fn rewrite(&mut self) -> u64 {
        self.rewrites += 1;
        self.touch();
        self.rewrites
    }

    /// [`Self::rewrite`] for local changes to `messages`: they also leave the
    /// producer's run, so the epoch is minted fresh. Once this state is
    /// saved, re-adopting a stale run snapshot keeps diverging instead of
    /// splicing its tail onto a rewound log.
    fn rewrite_messages(&mut self) {
        self.epoch = next_epoch();
        self.messages_revision += 1;
        self.rewritten.history = self.rewrite();
        self.forget_dropped_turns();
    }

    /// Forgets the totals of the turns no stored item belongs to any more,
    /// once a rewrite took their items out of `messages`.
    fn forget_dropped_turns(&mut self) {
        if self.turn_totals.is_empty() {
            return;
        }
        let kept: HashSet<MessageId> = self.messages.iter().filter_map(M::turn).collect();
        self.turn_totals.retain(|prompt, _| kept.contains(prompt));
    }

    pub fn push_message(&mut self, msg: M) {
        Arc::make_mut(&mut self.messages).push(msg);
        self.messages_revision += 1;
        self.touch();
    }

    pub fn replace_messages(&mut self, messages: Vec<M>) {
        self.messages = Arc::new(messages);
        self.rewrite_messages();
    }

    /// Installs an all-node merge of a producer's active history. Appended
    /// nodes retain the producer epoch; changed existing nodes force a rewrite.
    pub fn merge_history(&mut self, snapshot: &HistorySnapshot<M>, messages: Vec<M>)
    where
        M: PartialEq,
    {
        if self.messages.as_slice() == messages.as_slice() {
            return;
        }
        let append_only = messages.starts_with(self.messages.as_slice());
        self.messages = Arc::new(messages);
        self.epoch = snapshot.epoch;
        self.adopt_generation(snapshot);
        self.messages_revision += 1;
        if append_only {
            self.touch();
        } else {
            self.rewritten.history = self.rewrite();
            self.forget_dropped_turns();
        }
    }

    /// [`Self::merge_history`] for a producer that only appended: the items
    /// of `snapshot` past the first `known` join the log as they are, sparing
    /// the clone and compare of everything already in it. The caller vouches
    /// that those first `known` items are already here.
    pub fn append_history(&mut self, snapshot: &HistorySnapshot<M>, known: usize) {
        let Some(added) = snapshot
            .messages
            .get(known..)
            .filter(|added| !added.is_empty())
        else {
            return;
        };
        Arc::make_mut(&mut self.messages).extend_from_slice(added);
        self.epoch = snapshot.epoch;
        self.adopt_generation(snapshot);
        self.messages_revision += 1;
        self.touch();
    }

    pub fn truncate_messages(&mut self, len: usize) {
        if len >= self.messages.len() {
            return;
        }
        Arc::make_mut(&mut self.messages).truncate(len);
        self.rewrite_messages();
    }

    /// Adopting a producer's snapshot inherits its run token, so the log's
    /// cursors survive exactly when the snapshot was an append.
    fn set_history(&mut self, snapshot: &HistorySnapshot<M>) {
        self.messages = Arc::clone(&snapshot.messages);
        self.epoch = snapshot.epoch;
        self.adopt_generation(snapshot);
        self.messages_revision += 1;
        self.touch();
    }

    /// A producer that compacted saves its history a generation on, which
    /// joins the session with it. Never lower: a producer started before a
    /// revert holds the generation it started in.
    fn adopt_generation(&mut self, snapshot: &HistorySnapshot<M>) {
        self.meta.rewrite_generation = self
            .meta
            .rewrite_generation
            .max(snapshot.rewrite_generation);
    }

    /// Applies everything the owner mirrors from live state. It takes an `Arc`
    /// and checks for a real change first because `Arc::make_mut` deep-copies
    /// the whole session while the writer still holds the last snapshot, and an
    /// idle session should not pay for that every frame.
    pub fn checkpoint(
        this: &mut Arc<Self>,
        history: Option<&HistorySnapshot<M>>,
        mut meta: SessionMeta,
        token_usage: U,
    ) where
        M: Clone,
        U: PartialEq + Clone,
        T: Clone,
    {
        let history = history.filter(|h| !Arc::ptr_eq(&this.messages, &h.messages));
        // The owner builds `meta` from what it held before this merge, which
        // may be the one that carried a compaction's generation in.
        meta.rewrite_generation = meta
            .rewrite_generation
            .max(this.meta.rewrite_generation)
            .max(history.map_or(0, |h| h.rewrite_generation));
        if history.is_none() && this.meta == meta && this.token_usage == token_usage {
            return;
        }
        let session = Arc::make_mut(this);
        if let Some(snapshot) = history {
            session.set_history(snapshot);
            // The title comes from the messages, so it goes stale exactly when
            // they move.
            session.update_title_if_default();
        }
        session.set_meta(meta);
        session.set_token_usage(token_usage);
    }

    /// Has the save that first stores this session copy `ids` from `source`'s
    /// saved outputs in its own transaction, so a fork never exists without
    /// the outputs its history references.
    pub fn copy_saved_outputs_from(&mut self, source: SessionId, ids: Vec<OutputId>) {
        self.forked_outputs = (!ids.is_empty()).then(|| Arc::new(ForkedOutputs { source, ids }));
    }

    /// Has the save that first stores this session store `records`, its
    /// versions of `source`'s background task records, with the transcript,
    /// receipts and result output `source` holds for each.
    pub fn copy_background_tasks_from(&mut self, source: SessionId, records: Vec<TaskRecord>) {
        self.forked_tasks =
            (!records.is_empty()).then(|| Arc::new(ForkedTasks { source, records }));
    }

    /// A change under an existing id is not expressible as an append, so it
    /// is stamped for the next save to replace; a new id is a pure append. An
    /// id whose stored output this build cannot read is stored, so it is
    /// replaced too.
    pub fn insert_tool_output(&mut self, id: String, output: T) {
        let unread = self.undefer_output(&id);
        if unread {
            Arc::make_mut(&mut self.deferred).records.insert(id.clone());
        }
        let unreadable = self
            .unreadable_tool_outputs
            .iter()
            .position(|stored| *stored == id)
            .map(|position| self.unreadable_tool_outputs.swap_remove(position))
            .is_some();
        if self
            .tool_outputs
            .insert(id.clone(), Arc::new(output))
            .is_some()
            || unread
            || unreadable
        {
            let tick = self.rewrite();
            self.rewritten.tool_outputs.insert(id, tick);
        } else {
            self.touch();
        }
    }

    /// Changes what is known of how call `id` went. A record whose output is
    /// already stored is stamped for the next save to replace with it; one
    /// without an output is written when its output is. The record of an
    /// output not read in is unknown here, so its output is read in first;
    /// an amendment without it is refused rather than written over the stored one.
    pub fn amend_tool_record(&mut self, id: &str, amend: impl FnOnce(&mut ToolCallRecord)) {
        let unread = self.has_unread_record(id);
        debug_assert!(!unread, "{AMENDED_UNREAD_RECORD}: {id}");
        if unread {
            warn!(session_id = %self.id, tool_id = id, "{AMENDED_UNREAD_RECORD}");
            return;
        }
        let mut record = self.tool_records.get(id).cloned().unwrap_or_default();
        amend(&mut record);
        if self.tool_records.get(id) == Some(&record) {
            return;
        }
        self.tool_records.insert(id.to_owned(), record);
        if self.tool_outputs.contains_key(id) {
            let tick = self.rewrite();
            self.rewritten.tool_outputs.insert(id.to_owned(), tick);
        }
    }

    pub fn set_subagent_messages(&mut self, id: String, msgs: Vec<M>) {
        let spec = self.subagent_task_specs.get(&id).cloned();
        self.set_subagent_history(id, msgs, spec);
    }

    pub fn set_subagent_history(
        &mut self,
        id: String,
        msgs: Vec<M>,
        spec: Option<StoredSubagentTaskSpec>,
    ) {
        // A stream never read in cannot be shown to be a prefix, so it is replaced.
        let unread = self.undefer_stream(&id);
        let append_only = !unread
            && self.subagent_messages.get(&id).is_none_or(|stored| {
                let Some(prefix) = msgs.get(..stored.len()) else {
                    return false;
                };
                match (
                    serde_json::to_vec(stored.as_slice()),
                    serde_json::to_vec(prefix),
                ) {
                    (Ok(stored), Ok(prefix)) => stored == prefix,
                    _ => false,
                }
            });
        let changed = unread
            || self
                .subagent_messages
                .get(&id)
                .is_none_or(|stored| stored.len() != msgs.len() || !append_only);
        let previous_spec = self.subagent_task_specs.get(&id);
        let spec_changed = previous_spec != spec.as_ref();
        self.subagent_messages.insert(id.clone(), Arc::new(msgs));
        if let Some(spec) = spec {
            self.subagent_task_specs.insert(id.clone(), spec);
        } else {
            self.subagent_task_specs.remove(&id);
        }
        if !changed && !spec_changed {
            return;
        }
        if append_only {
            self.touch();
        } else {
            let tick = self.rewrite();
            self.rewritten.streams.insert(id, tick);
        }
    }

    fn set_token_usage(&mut self, usage: U)
    where
        U: PartialEq,
    {
        if self.token_usage == usage {
            return;
        }
        self.token_usage = usage;
        self.touch();
    }

    fn set_meta(&mut self, meta: SessionMeta) {
        if self.meta == meta {
            return;
        }
        self.meta = meta;
        self.touch_soft();
    }

    /// Not a soft change: a crash that loses it makes a finished run, or a
    /// clean shutdown, restore as a crash.
    pub fn set_open_run(&mut self, open_run: Option<StoredOpenRun>) {
        if self.meta.open_run == open_run {
            return;
        }
        self.meta.open_run = open_run;
        self.touch();
    }

    pub fn set_conversation_state(
        &mut self,
        history_head: Option<ItemId>,
        pending_revert: Option<PendingConversationRevert>,
    ) {
        if self.meta.history_head == history_head && self.meta.pending_revert == pending_revert {
            return;
        }
        let unreverted = self
            .meta
            .pending_revert
            .as_ref()
            .is_some_and(|pending| pending.original_head == history_head);
        if self.meta.history_head != history_head && (pending_revert.is_some() || unreverted) {
            self.meta.rewrite_generation += 1;
        }
        self.meta.history_head = history_head;
        self.meta.pending_revert = pending_revert;
        self.touch();
    }

    pub fn subagents(&self) -> &[StoredSubagent] {
        &self.subagents
    }

    pub fn set_subagents(&mut self, subagents: Vec<StoredSubagent>) {
        if self.subagents == subagents {
            return;
        }
        self.subagents = subagents;
        self.touch();
    }

    pub fn usage_by_model(&self) -> &HashMap<String, StoredTokenUsage> {
        &self.usage_by_model
    }

    /// For settling costs on load; every other write goes through
    /// [`Self::add_model_usage`].
    pub fn usage_by_model_mut(&mut self) -> &mut HashMap<String, StoredTokenUsage> {
        self.touch();
        &mut self.usage_by_model
    }

    pub fn set_title(&mut self, title: String) {
        if self.title == title {
            return;
        }
        self.title = title;
        self.touch();
    }

    /// Header field: every save writes the session row whole.
    pub fn set_cwd(&mut self, cwd: String) {
        if self.cwd == cwd {
            return;
        }
        self.cwd = cwd;
        self.touch();
    }

    /// Header field, see [`Self::set_cwd`].
    pub fn set_model(&mut self, model: String) {
        if self.model == model {
            return;
        }
        self.model = model;
        self.touch();
    }

    pub fn usage_by_purpose(&self) -> &HashMap<String, StoredTokenUsage> {
        &self.usage_by_purpose
    }

    pub fn add_model_usage(
        &mut self,
        model: &str,
        purpose: LedgerPurpose,
        mut usage: StoredTokenUsage,
    ) {
        usage.no_cost_estimate |= purpose.never_estimated();
        *self.usage_by_model.entry(model.to_owned()).or_default() += usage;
        *self
            .usage_by_purpose
            .entry(purpose.storage_name().to_owned())
            .or_default() += usage;
        self.touch();
    }

    pub fn tool_usage(&self) -> &[StoredToolUsage] {
        &self.tool_usage
    }

    /// Folds one finished call into the row for its tool, source and outcome.
    /// Linear over a list that holds one entry per tool per outcome, which is
    /// tens of entries in a long session and cheaper than hashing a triple.
    pub fn add_tool_usage(
        &mut self,
        tool: &str,
        source: &str,
        outcome: ToolOutcome,
        duration_ms: u64,
        tokens: u32,
    ) {
        let tokens = u64::from(tokens);
        match self
            .tool_usage
            .iter_mut()
            .find(|entry| entry.tool == tool && entry.source == source && entry.outcome == outcome)
        {
            Some(entry) => {
                entry.calls = entry.calls.saturating_add(1);
                entry.duration_ms = entry.duration_ms.saturating_add(duration_ms);
                entry.tokens = entry.tokens.saturating_add(tokens);
                entry.latency.record(duration_ms);
            }
            None => self.tool_usage.push(StoredToolUsage {
                tool: tool.to_owned(),
                source: source.to_owned(),
                outcome,
                calls: 1,
                duration_ms,
                tokens,
                latency: Latency::of(duration_ms),
            }),
        }
        self.touch();
    }

    pub fn uses(&self) -> &BTreeSet<ItemUse> {
        &self.uses
    }

    /// A use the session has already is no change, so repeating one never
    /// causes a save.
    pub fn add_use(&mut self, used: ItemUse) {
        if self.uses.insert(used) {
            self.touch();
        }
    }

    /// After `messages` is truncated (rewind), state keyed by tool_use_id can
    /// point at calls that no longer exist. On restore that shows up as ghost
    /// subagent tabs and leaked tool outputs, so this drops everything not
    /// reachable from `messages`.
    ///
    /// If you add another field keyed by tool_use_id, prune it here too.
    ///
    /// Outputs stay while a kept stream is not read in, since the calls in it
    /// are unknown.
    pub fn prune_orphans(&mut self, tool_ids: impl Fn(&M) -> Vec<String>) {
        let tick = self.rewrite();
        let main_ids: HashSet<String> = self.messages.iter().flat_map(&tool_ids).collect();
        let streams = &mut self.rewritten.streams;
        let mut keep_stream = |id: &String| {
            let keep = main_ids.contains(id);
            if !keep {
                streams.insert(id.clone(), tick);
            }
            keep
        };
        self.subagent_messages.retain(|id, _| keep_stream(id));
        if self
            .deferred
            .streams
            .keys()
            .any(|id| !main_ids.contains(id))
        {
            Arc::make_mut(&mut self.deferred)
                .streams
                .retain(|id, _| keep_stream(id));
        }
        let (resident, deferred) = (&self.subagent_messages, &self.deferred);
        self.subagent_task_specs
            .retain(|id, _| resident.contains_key(id) || deferred.streams.contains_key(id));
        self.subagents
            .retain(|sa| main_ids.contains(&sa.tool_use_id));
        if !self.deferred.streams.is_empty() {
            warn!(session_id = %self.id, "{PRUNE_SKIPPED_UNREAD}");
            return;
        }

        let live: HashSet<String> = self
            .subagent_messages
            .values()
            .flat_map(|msgs| msgs.iter())
            .flat_map(&tool_ids)
            .chain(main_ids)
            .collect();
        let outputs = &mut self.rewritten.tool_outputs;
        let mut keep_output = |id: &String| {
            let keep = live.contains(id);
            if !keep {
                outputs.insert(id.clone(), tick);
            }
            keep
        };
        self.tool_outputs.retain(|id, _| keep_output(id));
        if self
            .deferred
            .tool_outputs
            .iter()
            .any(|id| !live.contains(id))
        {
            Arc::make_mut(&mut self.deferred)
                .tool_outputs
                .retain(|id| keep_output(id));
        }
        if self.deferred.records.iter().any(|id| !live.contains(id)) {
            Arc::make_mut(&mut self.deferred)
                .records
                .retain(|id| live.contains(id));
        }
        self.tool_records.retain(|id, _| live.contains(id));
    }

    pub fn save(&mut self, dir: &StateDir) -> Result<(), SessionError> {
        self.updated_at = now_epoch();
        let cursor = SessionDatabase::open(dir)?.save(self, None)?;
        self.set_persisted_write_version(Some(cursor.write_version()));
        Ok(())
    }

    pub fn load(id: SessionId, dir: &StateDir) -> Result<Self, SessionError> {
        SessionDatabase::open(dir)?.load(id)
    }

    pub fn list(cwd: &str, dir: &StateDir) -> Result<Vec<SessionSummary>, SessionError> {
        SessionDatabase::open(dir)?.list(cwd)
    }

    pub fn latest(cwd: &str, dir: &StateDir) -> Result<Option<Self>, SessionError> {
        let database = SessionDatabase::open(dir)?;
        database
            .latest_id(cwd, None)?
            .map(|id| database.load(id))
            .transpose()
    }

    pub fn update_title_if_default(&mut self) {
        if self.title == DEFAULT_TITLE {
            self.set_title(generate_title(&self.messages));
        }
    }

    /// A model-written title may land long after the prompt that triggered it,
    /// by which time the user could have renamed the session or forked it.
    /// Only a title Caudra derived itself is safe to replace, and that is
    /// exactly the one [`generate_title`] still reproduces.
    pub fn set_title_if_auto(&mut self, title: String) {
        if self.title == DEFAULT_TITLE || self.title == generate_title(&self.messages) {
            self.set_title(title);
        }
    }

    pub fn delete(id: SessionId, dir: &StateDir) -> Result<(), SessionError> {
        Self::delete_with_version(id, dir, None)
    }

    pub fn delete_with_version(
        id: SessionId,
        dir: &StateDir,
        expected_write_version: Option<i64>,
    ) -> Result<(), SessionError> {
        let recreation = Self::delete_impl(id, dir, expected_write_version)?;
        if !recreation.removed_existing() {
            return Err(StorageError::NotFound(id.to_string()).into());
        }
        Ok(())
    }

    pub fn delete_for_recreation(
        id: SessionId,
        dir: &StateDir,
        expected_write_version: Option<i64>,
    ) -> Result<SessionRecreation, SessionError> {
        Self::delete_impl(id, dir, expected_write_version)
    }

    fn delete_impl(
        id: SessionId,
        dir: &StateDir,
        expected_write_version: Option<i64>,
    ) -> Result<SessionRecreation, SessionError> {
        let mut database = SessionDatabase::open(dir)?;
        let result = database.delete(id, expected_write_version);
        if let Err(error) = database.process_cleanup_jobs() {
            warn!(%error, %id, "session artifact cleanup deferred");
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::LedgerPurpose;
    use super::StoredThinking;
    use super::{
        ARCHIVE_DIR, ARCHIVE_KEEP, ARCHIVE_MAX_BYTES, DEFAULT_TITLE, LOG_FORMAT_VERSION,
        MAX_TITLE_LEN, SESSION_VERSION, SESSIONS_DIR, StoredActiveGoal, StoredDeliveryBackoff,
        StoredHookControls, StoredImage, StoredInboundPolicy, StoredMode, StoredOpenRun,
        StoredPasteRange, StoredPauseLatch, StoredPauseSource, StoredPeerControls,
        StoredPromptAdmission, StoredQueuedDraft, StoredQueuedPrompt, StoredSubagent,
        StoredSubagentOutcome, StoredSubagentTaskSpec, StoredTokenUsage, StoredTurnWindow,
        StoredUnattendedTurns, generate_title, is_default_title, meta_record, next_epoch,
        write_full_session,
    };
    use super::{
        HistorySnapshot, MAX_UNRECORDED_CALLS, PendingConversationRevert, PermissionMode, Session,
        SessionActivity, SessionCursor, SessionDatabase, SessionError, SessionMeta, StorageError,
        TitleSource, UnrecordedCall,
    };
    use crate::StateDir;
    use crate::id::{ItemId, MessageId, SessionId};
    use crate::spaces::limits::Limits;
    use crate::spaces::{ALL_SPACES, GENERAL, NewSpace};
    use crate::tool_outputs::{ToolOutputError, ToolOutputStore};
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tempfile::TempDir;
    use test_case::test_case;

    type TestSession = Session<Value, Value, Value>;

    const RUN_STARTED_AT: i64 = 1_000;

    #[test_case(false; "legacy_active_goal")]
    #[test_case(true; "stalled_goal")]
    fn goal_stall_is_optional_metadata(stalled: bool) {
        const CONDITION: &str = "all tests pass";
        let mut goal: StoredActiveGoal =
            serde_json::from_value(serde_json::json!({"condition": CONDITION})).unwrap();
        assert!(!goal.stalled);
        goal.stalled = stalled;
        let encoded = serde_json::to_value(&goal).unwrap();
        assert_eq!(
            encoded.get("stalled"),
            stalled.then_some(&Value::Bool(true))
        );
        assert_eq!(
            serde_json::from_value::<StoredActiveGoal>(encoded).unwrap(),
            goal
        );
    }

    #[test_case(false; "legacy_unknown")]
    #[test_case(true; "new_exact_zero")]
    fn session_activity_round_trips_without_inventing_legacy_counts(fresh: bool) {
        let mut session = TestSession::new("test", "/project");
        if !fresh {
            session.meta = serde_json::from_str(r#"{"turns":19}"#).unwrap();
        }
        let encoded = serde_json::to_string(&session).unwrap();
        let decoded: TestSession = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.meta.activity, fresh.then(SessionActivity::new));
        assert_eq!(decoded.meta.turns, if fresh { 0 } else { 19 });
    }

    #[test_case(false; "incomplete")]
    #[test_case(true; "complete")]
    fn session_activity_survives_full_incremental_and_rewritten_history(complete: bool) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let mut database = SessionDatabase::open(&dir).unwrap();
        let mut session = TestSession::new("test", "/project");
        let mut activity = SessionActivity {
            complete,
            ..SessionActivity::default()
        };
        let group = MessageId::generate();
        activity.record_user_exchange(group);
        activity.record_user_exchange(group);
        activity.record_model_turn(false);
        activity.record_model_turn(true);
        session.meta.activity = Some(activity.clone());
        session.push_message(user_message("prompt"));
        let cursor = database.save(&session, None).unwrap();
        activity.record_model_turn(false);
        session.meta.activity = Some(activity.clone());
        let cursor = database.save(&session, Some(&cursor)).unwrap();
        session.replace_messages(Vec::new());
        database.save(&session, Some(&cursor)).unwrap();
        let loaded = TestSession::load(session.id, &dir).unwrap();
        assert_eq!(loaded.meta.activity, Some(activity));
        let activity = loaded.meta.activity.unwrap();
        assert_eq!(activity.user_exchanges, 1);
        assert_eq!(activity.model_turns(), 3);
        assert_eq!(activity.subagent_model_turns, 1);
        assert_eq!(activity.complete, complete);
    }

    #[test_case(None, false => 0; "a_fresh_run")]
    #[test_case(Some(2), false => 0; "a_new_turn_forgets_attempts")]
    #[test_case(None, true => 1; "a_resume_without_a_record")]
    #[test_case(Some(1), true => 2; "a_resume_counts_one_more")]
    fn an_open_run_counts_resume_attempts(previous: Option<u32>, resumed: bool) -> u32 {
        let previous = previous.map(|resume_attempts| StoredOpenRun {
            started_at: 0,
            resume_attempts,
            shut_down_at: None,
        });
        let run = StoredOpenRun::start(previous.as_ref(), resumed, RUN_STARTED_AT);
        assert_eq!(run.started_at, RUN_STARTED_AT);
        assert_eq!(run.shut_down_at, None);
        run.resume_attempts
    }

    #[test_case(None => false; "a_finished_run")]
    #[test_case(Some(RUN_STARTED_AT) => true; "a_shut_down_run")]
    fn only_a_shutdown_keeps_an_open_run(shut_down_at: Option<i64>) -> bool {
        StoredOpenRun::settle(Some(StoredOpenRun {
            started_at: 0,
            resume_attempts: 0,
            shut_down_at,
        }))
        .is_some()
    }

    const SONNET_COST: f64 = 0.42;
    const HAIKU_COST: f64 = 0.08;
    const LEGACY_DECISION_MODEL: &str = "decision/gpt-6-luna";
    const OPENAI_DECISION_MODEL: &str = "openai/gpt-6-luna";
    const LEGACY_DECISION_USAGE: StoredTokenUsage = StoredTokenUsage {
        input: 100,
        output: 20,
        cache_creation: 5,
        cache_read: 40,
        cost: Some(0.25),
        subscription_cost: None,
        no_cost_estimate: false,
    };
    const RESUMED_DECISION_USAGE: StoredTokenUsage = StoredTokenUsage {
        input: 30,
        output: 10,
        cache_creation: 2,
        cache_read: 15,
        cost: Some(0.125),
        subscription_cost: None,
        no_cost_estimate: false,
    };
    const PENDING_DRAFT: &str = "half typed thought";
    /// Two of these already break the byte budget.
    const FAKE_ARCHIVE_BYTES: u64 = ARCHIVE_MAX_BYTES / 2;
    const EXISTING_ARCHIVE_SEQ: u64 = 7;
    const SUBAGENT_PROFILE: &str = "review";
    const HEADER_RECORD: &str = "header";
    const MSG_RECORD: &str = "msg";
    const META_RECORD: &str = "meta";
    const LONG_TITLE: &str = "This is a very long title that exceeds the one hundred character cap and should therefore be truncated at a word boundary";
    const LONG_TITLE_TRUNCATED: &str = "This is a very long title that exceeds the one hundred character cap and should therefore be…";
    const MODEL_TITLE: &str = "Session title from a small model";
    const RENAMED_TITLE: &str = "Renamed by hand";
    const TITLE_PROMPT: &str = "add refresh token support";
    const FORK_TITLE: &str = "Renamed by hand (fork #1)";
    const MODE_UNCHOSEN: &str = "a new session must not pretend it picked a mode";
    const QUEUED_PROMPT: &str = "queued prompt";
    const WAKE_SUPPRESSION_FIELD: &str = "automatic_wakes_suppressed";
    const PEER_HANDLE: &str = "ci-watcher";
    const PEER_DERIVED_HANDLE: &str = "peer_nightly-triage";
    const PEER_TOPIC: &str = "ci.*";
    const PEER_GROUP: &str = "reviewers";
    const HOOKS_FIELD: &str = "hooks";
    const HOOK_NAME: &str = "nightly-report";
    const PAUSE_REASON: &str = "stopped by the user";
    const PAUSED_AT: i64 = 1_700_000_000_000;
    const HOOK_GOAL: &str = "the report is sent";

    #[test_case("{}", false; "legacy_default")]
    #[test_case(r#"{"automatic_wakes_suppressed":false}"#, false; "explicit_false")]
    #[test_case(r#"{"automatic_wakes_suppressed":true}"#, true; "suppressed")]
    fn automatic_wake_suppression_round_trips_without_default_bloat(
        source: &str,
        suppressed: bool,
    ) {
        let meta: SessionMeta = serde_json::from_str(source).unwrap();
        assert_eq!(meta.automatic_wakes_suppressed, suppressed);
        let serialized = serde_json::to_value(&meta).unwrap();
        assert_eq!(
            serialized
                .get(WAKE_SUPPRESSION_FIELD)
                .and_then(Value::as_bool),
            suppressed.then_some(true)
        );
        let restored: SessionMeta = serde_json::from_value(serialized).unwrap();
        assert_eq!(restored.automatic_wakes_suppressed, suppressed);
    }

    #[test_case("{}"; "missing_peer_controls")]
    #[test_case(r#"{"peer_controls":null}"#; "null_peer_controls")]
    #[test_case(r#"{"mode":"build","fast":true}"#; "old_metadata")]
    fn peer_controls_missing_from_old_metadata_are_omitted(source: &str) {
        let meta: SessionMeta = serde_json::from_str(source).unwrap();
        assert_eq!(meta.peer_controls, None);
        assert!(
            serde_json::to_value(meta)
                .unwrap()
                .get("peer_controls")
                .is_none()
        );
    }

    #[test_case("{}", None, None; "empty_controls")]
    #[test_case(r#"{"inbound":null}"#, None, None; "no_override")]
    #[test_case(r#"{"inbound":"hold"}"#, Some(StoredInboundPolicy::Hold), None; "override_only")]
    #[test_case(r#"{"handle":"ci-watcher"}"#, None, Some(PEER_HANDLE); "handle_only")]
    #[test_case(r#"{"inbound":"hold","delivered":7,"sends":11}"#, Some(StoredInboundPolicy::Hold), None; "legacy_budget_counters_ignored")]
    fn peer_controls_missing_fields_use_defaults(
        source: &str,
        inbound: Option<StoredInboundPolicy>,
        handle: Option<&str>,
    ) {
        let controls: StoredPeerControls = serde_json::from_str(source).unwrap();
        assert_eq!(
            controls,
            StoredPeerControls {
                inbound,
                handle: handle.map(str::to_owned),
                ..StoredPeerControls::default()
            }
        );
    }

    #[test_case(None, None; "no_override")]
    #[test_case(Some(StoredInboundPolicy::Accept), Some("accept"); "accept")]
    #[test_case(Some(StoredInboundPolicy::Auto), Some("auto"); "auto")]
    #[test_case(Some(StoredInboundPolicy::Hold), Some("hold"); "hold")]
    #[test_case(Some(StoredInboundPolicy::Refuse), Some("refuse"); "refuse")]
    fn peer_controls_survive_storage_and_session_clone(
        inbound: Option<StoredInboundPolicy>,
        serialized_inbound: Option<&str>,
    ) {
        let (_temp, dir) = state_dir();
        let controls = StoredPeerControls {
            inbound,
            handle: Some(PEER_HANDLE.into()),
            derived_handle: Some(PEER_DERIVED_HANDLE.into()),
            topics: vec![PEER_TOPIC.into()],
            broadcasts: true,
            groups: vec![PEER_GROUP.into()],
        };
        let mut session = TestSession::new("model", "/project");
        session.meta.peer_controls = Some(controls.clone());
        let serialized = serde_json::to_value(&session.meta).unwrap();
        assert_eq!(
            serialized["peer_controls"]["inbound"].as_str(),
            serialized_inbound
        );
        assert_eq!(
            serialized["peer_controls"]["handle"].as_str(),
            Some(PEER_HANDLE)
        );
        assert_eq!(
            serialized["peer_controls"]["derived_handle"].as_str(),
            Some(PEER_DERIVED_HANDLE)
        );
        assert_eq!(serialized["peer_controls"]["topics"][0], PEER_TOPIC);
        assert_eq!(serialized["peer_controls"]["broadcasts"], true);
        assert_eq!(serialized["peer_controls"]["groups"][0], PEER_GROUP);
        session.save(&dir).unwrap();

        let mut restored = TestSession::load(session.id, &dir).unwrap();
        assert_eq!(restored.meta.peer_controls, Some(controls.clone()));
        let cloned = restored.clone();
        restored.meta.peer_controls = None;
        assert_eq!(cloned.meta.peer_controls, Some(controls));
    }

    #[test_case("{}"; "missing_hooks")]
    #[test_case(r#"{"hooks":null}"#; "null_hooks")]
    #[test_case(r#"{"automations":{"armed":["nightly-report"]}}"#; "retired_automations")]
    fn hook_controls_missing_from_old_metadata_are_omitted(source: &str) {
        let meta: SessionMeta = serde_json::from_str(source).unwrap();
        assert_eq!(meta.hooks, None);
        assert!(
            serde_json::to_value(meta)
                .unwrap()
                .get(HOOKS_FIELD)
                .is_none()
        );
    }

    #[test]
    fn hook_controls_missing_parts_use_defaults() {
        let controls: StoredHookControls =
            serde_json::from_value(serde_json::json!({"armed": [HOOK_NAME]})).unwrap();

        assert_eq!(
            controls,
            StoredHookControls {
                armed: vec![HOOK_NAME.into()],
                ..StoredHookControls::default()
            }
        );
    }

    #[test]
    fn hook_controls_survive_storage() {
        let (_temp, dir) = state_dir();
        let controls = StoredHookControls {
            pause: Some(StoredPauseLatch {
                reason: PAUSE_REASON.into(),
                source: StoredPauseSource::Sdk,
                at: PAUSED_AT,
            }),
            turn_window: StoredTurnWindow {
                turns: vec![PAUSED_AT - 1, PAUSED_AT],
            },
            hook_turns: BTreeMap::from([(
                HOOK_NAME.into(),
                StoredTurnWindow {
                    turns: vec![PAUSED_AT],
                },
            )]),
            unattended: StoredUnattendedTurns {
                count: 3,
                hook_goal: Some(HOOK_GOAL.into()),
            },
            delivery_backoff: StoredDeliveryBackoff {
                errors: 2,
                until: Some(PAUSED_AT + 1),
            },
            armed: vec![HOOK_NAME.into()],
        };
        let mut session = TestSession::new("model", "/project");
        session.meta.hooks = Some(controls.clone());
        let serialized = serde_json::to_value(&session.meta).unwrap();
        assert_eq!(
            serialized[HOOKS_FIELD]["pause"]["source"],
            serde_json::json!({"kind": "sdk"})
        );
        assert_eq!(serialized[HOOKS_FIELD]["armed"][0], HOOK_NAME);
        session.save(&dir).unwrap();

        let restored = TestSession::load(session.id, &dir).unwrap();

        assert_eq!(restored.meta.hooks, Some(controls));
    }

    #[test_case(None; "legacy_default")]
    #[test_case(Some(StoredMode::Build); "build")]
    #[test_case(Some(StoredMode::Plan); "plan")]
    fn queued_prompt_mode_roundtrips_without_defaulting(mode: Option<StoredMode>) {
        let prompt = StoredQueuedPrompt {
            text: QUEUED_PROMPT.into(),
            mode,
            images: Vec::new(),
            paste_ranges: Vec::new(),
        };
        let serialized = serde_json::to_value(&prompt).unwrap();
        assert_eq!(serialized.get("mode").is_some(), mode.is_some());
        let restored: StoredQueuedPrompt = serde_json::from_value(serialized).unwrap();
        assert_eq!(restored, prompt);
    }

    #[test_case(false; "absent_mode")]
    #[test_case(true; "null_mode")]
    fn legacy_queued_prompt_has_no_captured_mode(explicit_null: bool) {
        let mut serialized = serde_json::json!({"text": QUEUED_PROMPT});
        if explicit_null {
            serialized["mode"] = Value::Null;
        }
        let restored: StoredQueuedPrompt = serde_json::from_value(serialized).unwrap();
        assert_eq!(restored.text, QUEUED_PROMPT);
        assert_eq!(restored.mode, None);
        assert!(restored.images.is_empty());
        assert!(restored.paste_ranges.is_empty());
    }

    #[test_case(None; "absent_intent")]
    #[test_case(Some(PermissionMode::Ask); "ask")]
    #[test_case(Some(PermissionMode::Auto); "auto")]
    #[test_case(Some(PermissionMode::Yolo); "yolo")]
    fn permission_mode_metadata_roundtrips(permission_mode: Option<PermissionMode>) {
        let meta = SessionMeta {
            permission_mode,
            ..Default::default()
        };
        let serialized = serde_json::to_value(&meta).unwrap();
        assert_eq!(
            serialized.get("permission_mode").is_some(),
            meta.permission_mode.is_some()
        );
        let restored: SessionMeta = serde_json::from_value(serialized).unwrap();
        assert_eq!(restored, meta);
    }

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, state_dir)
    }

    fn subagent_spec() -> StoredSubagentTaskSpec {
        StoredSubagentTaskSpec {
            profile_name: SUBAGENT_PROFILE.into(),
            mode: StoredMode::Plan,
            ..StoredSubagentTaskSpec::default()
        }
    }

    #[test]
    fn a_commit_through_a_clone_marks_the_original_persisted() {
        let (_temp, dir) = state_dir();
        let session = TestSession::new("model", "/project");
        let mut snapshot = session.clone();
        assert!(!session.is_persisted());

        snapshot.save(&dir).unwrap();

        assert!(session.is_persisted());
    }

    #[test]
    fn a_chosen_task_model_and_thinking_round_trip() {
        const CHOSEN_MODEL: &str = "anthropic/claude-sonnet-5-5";
        const CHOSEN_LEVEL: &str = "high";
        let spec = StoredSubagentTaskSpec {
            model: Some(CHOSEN_MODEL.into()),
            thinking: Some(StoredThinking::Effort {
                level: CHOSEN_LEVEL.into(),
            }),
            ..subagent_spec()
        };
        let restored: StoredSubagentTaskSpec =
            serde_json::from_value(serde_json::to_value(&spec).unwrap()).unwrap();
        assert_eq!(restored, spec);
    }

    #[test]
    fn an_unchosen_task_model_stays_out_of_the_stored_spec() {
        let stored = serde_json::to_value(subagent_spec()).unwrap();
        assert!(stored.get("model").is_none());
        assert!(stored.get("thinking").is_none());
    }

    #[test]
    fn subagent_task_spec_fields_have_legacy_defaults() {
        let default: StoredSubagentTaskSpec = serde_json::from_str("{}").unwrap();
        assert_eq!(default, StoredSubagentTaskSpec::default());

        let without_mode: StoredSubagentTaskSpec =
            serde_json::from_value(serde_json::json!({"profile_name": SUBAGENT_PROFILE})).unwrap();
        assert_eq!(without_mode.profile_name, SUBAGENT_PROFILE);
        assert_eq!(without_mode.mode, StoredMode::Build);

        let without_profile: StoredSubagentTaskSpec =
            serde_json::from_value(serde_json::json!({"mode": "plan"})).unwrap();
        assert_eq!(
            without_profile.profile_name,
            super::DEFAULT_SUBAGENT_PROFILE_NAME
        );
        assert_eq!(without_profile.mode, StoredMode::Plan);
    }

    #[test_case(StoredSubagentOutcome::Unknown, r#""unknown""# ; "unknown")]
    #[test_case(StoredSubagentOutcome::Done, r#""done""# ; "done")]
    #[test_case(StoredSubagentOutcome::Killed, r#""killed""# ; "killed")]
    #[test_case(StoredSubagentOutcome::Error, r#""error""# ; "error")]
    fn subagent_outcome_has_a_compact_serde_representation(
        outcome: StoredSubagentOutcome,
        expected: &str,
    ) {
        assert_eq!(serde_json::to_string(&outcome).unwrap(), expected);
        assert_eq!(
            serde_json::from_str::<StoredSubagentOutcome>(expected).unwrap(),
            outcome
        );
    }

    #[test]
    fn old_session_meta_defaults_paste_ranges() {
        let meta: SessionMeta = serde_json::from_value(serde_json::json!({
            "input_draft": "plain draft"
        }))
        .unwrap();
        assert_eq!(meta.input_draft.as_deref(), Some("plain draft"));
        assert!(meta.input_draft_pastes.is_empty());
        assert!(meta.input_draft_images.is_empty());
        assert_eq!(meta.history_head, None);
        assert_eq!(meta.pending_revert, None);
        assert!(meta.structured_permission_rules.is_empty());
    }

    #[test]
    fn old_serialized_session_without_workspace_binding_still_loads() {
        let session = TestSession::new("model", "/legacy/cwd");
        let mut value = serde_json::to_value(&session).unwrap();
        value.as_object_mut().unwrap().remove("workspace_binding");

        let restored: TestSession = serde_json::from_value(value).unwrap();

        assert_eq!(restored.cwd, "/legacy/cwd");
        assert_eq!(restored.workspace_binding(), None);
    }

    #[test]
    fn session_meta_roundtrips_paste_ranges() {
        let meta = SessionMeta {
            input_draft: Some("a\nb\nc".into()),
            input_draft_pastes: vec![StoredPasteRange { start: 0, end: 5 }],
            ..SessionMeta::default()
        };
        let value = serde_json::to_value(&meta).unwrap();
        let restored: SessionMeta = serde_json::from_value(value).unwrap();
        assert_eq!(restored, meta);
    }

    #[test]
    fn session_meta_roundtrips_draft_images() {
        let meta = SessionMeta {
            input_draft_images: vec![StoredImage::Base64 {
                media_type: "image/png".into(),
                data: "aW1hZ2U=".into(),
            }],
            ..SessionMeta::default()
        };

        let restored: SessionMeta =
            serde_json::from_value(serde_json::to_value(&meta).unwrap()).unwrap();

        assert_eq!(restored, meta);
    }

    #[test]
    fn session_meta_roundtrips_active_head_and_pending_revert() {
        let original_head = ItemId::generate();
        let target_head = ItemId::generate();
        let meta = SessionMeta {
            history_head: Some(target_head),
            pending_revert: Some(PendingConversationRevert {
                original_head: Some(original_head),
                target_head: Some(target_head),
                file_status: Some(serde_json::json!({"pending": []})),
            }),
            ..SessionMeta::default()
        };

        let restored: SessionMeta =
            serde_json::from_value(serde_json::to_value(&meta).unwrap()).unwrap();

        assert_eq!(restored, meta);
    }

    /// R7-W3: a revert and an unrevert each count one rewrite; an append
    /// and a change to the file half alone count none.
    #[test]
    fn only_a_revert_or_an_unrevert_counts_as_a_rewrite() {
        let (original, target, next) = (ItemId::generate(), ItemId::generate(), ItemId::generate());
        let pending = PendingConversationRevert {
            original_head: Some(original),
            target_head: Some(target),
            file_status: None,
        };
        let mut session = TestSession::new("model", "/project");

        session.set_conversation_state(Some(original), None);
        let appended = session.meta.rewrite_generation;
        session.set_conversation_state(Some(target), Some(pending.clone()));
        let reverted = session.meta.rewrite_generation;
        session.set_conversation_state(
            Some(target),
            Some(PendingConversationRevert {
                file_status: Some(serde_json::json!({"pending": []})),
                ..pending
            }),
        );
        let refiled = session.meta.rewrite_generation;
        session.set_conversation_state(Some(original), None);
        let unreverted = session.meta.rewrite_generation;
        session.set_conversation_state(Some(next), None);

        assert_eq!(
            [
                appended,
                reverted,
                refiled,
                unreverted,
                session.meta.rewrite_generation
            ],
            [0, 1, 1, 2, 2]
        );
    }

    /// R7-W3: a producer that compacted saves its history a generation on,
    /// which joins the session however it lands, and a meta the owner built
    /// before that landing does not take it back.
    #[test_case(|session, produced| session.merge_history(produced, produced.messages.to_vec()) ; "merged")]
    #[test_case(|session, produced| session.append_history(produced, 0) ; "appended")]
    #[test_case(checkpointed ; "checkpointed")]
    fn a_compacted_history_carries_its_generation_into_the_session(
        save: fn(&mut TestSession, &HistorySnapshot<Value>),
    ) {
        let mut session = TestSession::new("model", "/project");
        session.set_conversation_state(Some(ItemId::generate()), None);
        let stale = session.meta.clone();
        let produced = HistorySnapshot {
            rewrite_generation: 3,
            ..HistorySnapshot::new(vec![user_message("summary")])
        };

        save(&mut session, &produced);
        let mut shared = Arc::new(session);
        Session::checkpoint(&mut shared, None, stale, Value::Null);

        assert_eq!(shared.meta.rewrite_generation, 3);
    }

    fn checkpointed(session: &mut TestSession, produced: &HistorySnapshot<Value>) {
        let mut shared = Arc::new(session.clone());
        Session::checkpoint(
            &mut shared,
            Some(produced),
            session.meta.clone(),
            Value::Null,
        );
        *session = Arc::unwrap_or_clone(shared);
    }

    #[test_case(false ; "in_order")]
    #[test_case(true ; "out_of_order")]
    fn unrecorded_calls_keep_the_newest_by_when_they_happened(reversed: bool) {
        const GAP_REASON: &str = "refused";
        let mut ats: Vec<_> = (0..=MAX_UNRECORDED_CALLS)
            .map(|_| ItemId::generate())
            .collect();
        let newest = ats[1..].to_vec();
        if reversed {
            ats.reverse();
        }
        let mut meta = SessionMeta::default();
        for at in ats {
            meta.push_unrecorded(UnrecordedCall {
                at,
                call_id: at.to_string(),
                reason: GAP_REASON.into(),
            });
        }
        assert_eq!(
            meta.unrecorded.iter().map(|gap| gap.at).collect::<Vec<_>>(),
            newest
        );
    }

    impl TitleSource for Value {
        fn first_user_text(&self) -> Option<&str> {
            if self.get("role")?.as_str()? != "user" {
                return None;
            }
            self.get("content")?.as_array()?.iter().find_map(|b| {
                if b.get("type")?.as_str()? == "text" {
                    let text = b.get("text")?.as_str()?;
                    (!text.is_empty()).then_some(text)
                } else {
                    None
                }
            })
        }
    }

    fn user_message(text: &str) -> Value {
        text_message("user", text)
    }

    fn assistant_message(text: &str) -> Value {
        text_message("assistant", text)
    }

    fn text_message(role: &str, text: &str) -> Value {
        serde_json::json!({
            "role": role,
            "content": [{"type": "text", "text": text}]
        })
    }

    fn write_legacy_jsonl(path: &Path, session: &TestSession) {
        let mut file = std::fs::File::create(path).unwrap();
        write_full_session(&mut file, session).unwrap();
    }

    #[test]
    fn prune_orphans_drops_unreachable_tool_state() {
        fn ids(m: &Value) -> Vec<String> {
            vec![m.as_str().unwrap().to_owned()]
        }
        fn subagent(id: &str) -> StoredSubagent {
            StoredSubagent {
                tool_use_id: id.into(),
                parent_tool_use_id: None,
                root_tool_use_id: None,
                name: "sub".into(),
                model: None,
                thinking: None,
                fast: false,
                outcome: StoredSubagentOutcome::Unknown,
            }
        }

        let mut session: TestSession = Session::new("model", "/p");
        session.push_message("task-live".into());
        session
            .subagent_messages
            .insert("task-live".into(), Arc::new(vec!["sub-tool".into()]));
        session
            .subagent_messages
            .insert("task-stale".into(), Arc::new(vec!["stale-sub-tool".into()]));
        for id in ["task-live", "task-stale", "task-without-history"] {
            session
                .subagent_task_specs
                .insert(id.into(), subagent_spec());
        }
        session.set_subagents(vec![subagent("task-live"), subagent("task-stale")]);
        for id in ["task-live", "sub-tool", "stale-sub-tool", "orphan"] {
            session.insert_tool_output(id.into(), Value::Null);
        }

        session.prune_orphans(ids);

        assert_eq!(
            session.subagent_messages().keys().collect::<Vec<_>>(),
            ["task-live"]
        );
        let subagent_ids: Vec<_> = session
            .subagents()
            .iter()
            .map(|sa| sa.tool_use_id.as_str())
            .collect();
        assert_eq!(subagent_ids, ["task-live"]);
        assert_eq!(
            session.subagent_task_specs().keys().collect::<Vec<_>>(),
            ["task-live"]
        );
        let mut outputs: Vec<_> = session.tool_outputs().keys().cloned().collect();
        outputs.sort();
        assert_eq!(outputs, ["sub-tool", "task-live"]);
    }

    #[test]
    fn roundtrip_save_load() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession =
            Session::new("anthropic/claude-sonnet-4", "/home/test/project");
        session.push_message(user_message("hello"));
        session.set_subagent_history(
            "tool-1".into(),
            vec![user_message("sub-prompt"), assistant_message("sub-reply")],
            Some(subagent_spec()),
        );
        session.save(&state_dir).unwrap();

        let loaded = TestSession::load(session.id, &state_dir).unwrap();
        assert_eq!(loaded.id, session.id);
        assert_eq!(loaded.model, "anthropic/claude-sonnet-4");
        assert_eq!(loaded.cwd, "/home/test/project");
        assert_eq!(loaded.messages().len(), 1);
        assert_eq!(loaded.version, SESSION_VERSION);
        assert_eq!(loaded.subagent_messages["tool-1"].len(), 2);
        assert_eq!(loaded.subagent_task_specs()["tool-1"], subagent_spec());
    }

    #[test]
    fn roundtrip_usage_by_model() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("anthropic/claude-sonnet-4", "/project");
        session.add_model_usage(
            "claude-sonnet-4",
            LedgerPurpose::Chat,
            StoredTokenUsage {
                input: 100,
                output: 20,
                cache_creation: 5,
                cache_read: 40,
                cost: Some(SONNET_COST),
                subscription_cost: None,
                no_cost_estimate: false,
            },
        );
        session.add_model_usage(
            "claude-haiku-4",
            LedgerPurpose::Goal,
            StoredTokenUsage {
                input: 30,
                output: 10,
                cost: Some(HAIKU_COST),
                ..Default::default()
            },
        );
        session.save(&state_dir).unwrap();

        let loaded = TestSession::load(session.id, &state_dir).unwrap();
        let sonnet = &loaded.usage_by_model()["claude-sonnet-4"];
        assert_eq!(sonnet.input, 100);
        assert_eq!(sonnet.output, 20);
        assert_eq!(sonnet.cache_read, 40);
        assert_eq!(sonnet.total_input(), 145);
        assert_eq!(sonnet.cost, Some(SONNET_COST));
        assert_eq!(loaded.usage_by_model()["claude-haiku-4"].total(), 40);
        assert_eq!(
            loaded.usage_by_model()["claude-haiku-4"].cost,
            Some(HAIKU_COST)
        );
        assert_eq!(
            loaded.usage_by_purpose()[LedgerPurpose::Chat.storage_name()],
            loaded.usage_by_model()["claude-sonnet-4"]
        );
        assert_eq!(
            loaded.usage_by_purpose()[LedgerPurpose::Goal.storage_name()],
            loaded.usage_by_model()["claude-haiku-4"]
        );
    }

    #[test_case(1; "first_resumed_call")]
    #[test_case(2; "another_call_after_reload")]
    fn resumed_decision_usage_preserves_legacy_keys_and_combines_purpose(calls: u32) {
        let (_temp, state_dir) = state_dir();
        let mut session = TestSession::new("anthropic/claude-sonnet-4", "/project");
        session
            .usage_by_model
            .insert(LEGACY_DECISION_MODEL.to_owned(), LEGACY_DECISION_USAGE);
        session.usage_by_purpose.insert(
            LedgerPurpose::Decision.storage_name().to_owned(),
            LEGACY_DECISION_USAGE,
        );
        session.save(&state_dir).unwrap();

        let mut resumed = TestSession::load(session.id, &state_dir).unwrap();
        assert_eq!(resumed.usage_by_model().len(), 1);
        assert_eq!(
            resumed.usage_by_model()[LEGACY_DECISION_MODEL],
            LEGACY_DECISION_USAGE
        );
        assert_eq!(
            resumed.usage_by_purpose()[LedgerPurpose::Decision.storage_name()],
            LEGACY_DECISION_USAGE
        );

        for _ in 0..calls {
            resumed.add_model_usage(
                OPENAI_DECISION_MODEL,
                LedgerPurpose::Decision,
                RESUMED_DECISION_USAGE,
            );
            resumed.save(&state_dir).unwrap();
            resumed = TestSession::load(session.id, &state_dir).unwrap();
        }

        assert_eq!(resumed.usage_by_model().len(), 2);
        assert_eq!(
            resumed.usage_by_model()[LEGACY_DECISION_MODEL],
            LEGACY_DECISION_USAGE
        );
        assert_eq!(
            resumed.usage_by_model()[OPENAI_DECISION_MODEL],
            StoredTokenUsage {
                input: 30 * u64::from(calls),
                output: 10 * u64::from(calls),
                cache_creation: 2 * u64::from(calls),
                cache_read: 15 * u64::from(calls),
                cost: Some(0.125 * f64::from(calls)),
                subscription_cost: None,
                no_cost_estimate: true,
            }
        );
        assert_eq!(resumed.usage_by_purpose().len(), 1);
        assert_eq!(
            resumed.usage_by_purpose()[LedgerPurpose::Decision.storage_name()],
            StoredTokenUsage {
                input: 100 + 30 * u64::from(calls),
                output: 20 + 10 * u64::from(calls),
                cache_creation: 5 + 2 * u64::from(calls),
                cache_read: 40 + 15 * u64::from(calls),
                cost: Some(0.25 + 0.125 * f64::from(calls)),
                subscription_cost: None,
                no_cost_estimate: true,
            }
        );
    }

    #[test_case("{}", false; "legacy_usage")]
    #[test_case(r#"{"no_cost_estimate":false}"#, false; "explicit_false")]
    #[test_case(r#"{"no_cost_estimate":true}"#, true; "protected_usage")]
    fn usage_cost_estimate_protection_round_trips_without_default_bloat(
        source: &str,
        protected: bool,
    ) {
        let usage: StoredTokenUsage = serde_json::from_str(source).unwrap();
        assert_eq!(usage.no_cost_estimate, protected);
        let serialized = serde_json::to_value(usage).unwrap();
        assert_eq!(
            serialized.get("no_cost_estimate").and_then(Value::as_bool),
            protected.then_some(true)
        );
        assert_eq!(
            serde_json::from_value::<StoredTokenUsage>(serialized).unwrap(),
            usage
        );
    }

    #[test_case(false, false, false; "ordinary_usage")]
    #[test_case(false, true, true; "incoming_protection")]
    #[test_case(true, false, true; "existing_protection")]
    #[test_case(true, true, true; "both_protected")]
    fn usage_merges_protection_without_losing_known_costs(
        existing: bool,
        incoming: bool,
        expected: bool,
    ) {
        let mut total = StoredTokenUsage {
            no_cost_estimate: existing,
            subscription_cost: Some(HAIKU_COST),
            ..usage(100, Some(SONNET_COST))
        };
        total += StoredTokenUsage {
            no_cost_estimate: incoming,
            ..usage(30, None)
        };
        assert_eq!(
            total,
            StoredTokenUsage {
                no_cost_estimate: expected,
                subscription_cost: Some(HAIKU_COST),
                ..usage(130, Some(SONNET_COST))
            }
        );
    }

    #[test_case(LedgerPurpose::Chat, false, false; "chat_can_be_estimated")]
    #[test_case(LedgerPurpose::Chat, true, true; "chat_preserves_explicit_protection")]
    #[test_case(LedgerPurpose::Decision, false, true; "decisions_disable_estimates")]
    #[test_case(LedgerPurpose::Decision, true, true; "decisions_keep_protection")]
    #[test_case(LedgerPurpose::Image, false, true; "images_disable_estimates")]
    fn unpriced_usage_protection_survives_session_reload(
        purpose: LedgerPurpose,
        incoming: bool,
        protected: bool,
    ) {
        let (_temp, state_dir) = state_dir();
        let mut session = TestSession::new(OPENAI_DECISION_MODEL, "/project");
        session.add_model_usage(
            OPENAI_DECISION_MODEL,
            purpose,
            StoredTokenUsage {
                no_cost_estimate: incoming,
                ..usage(30, None)
            },
        );
        session.save(&state_dir).unwrap();
        let mut loaded = TestSession::load(session.id, &state_dir).unwrap();
        let expected = StoredTokenUsage {
            no_cost_estimate: protected,
            ..usage(30, None)
        };
        assert_eq!(loaded.usage_by_model()[OPENAI_DECISION_MODEL], expected);
        assert_eq!(loaded.usage_by_purpose()[purpose.storage_name()], expected);

        loaded.add_model_usage(
            OPENAI_DECISION_MODEL,
            LedgerPurpose::Chat,
            usage(10, Some(HAIKU_COST)),
        );
        loaded.save(&state_dir).unwrap();
        let reloaded = TestSession::load(session.id, &state_dir).unwrap();
        assert_eq!(
            reloaded.usage_by_model()[OPENAI_DECISION_MODEL],
            StoredTokenUsage {
                no_cost_estimate: protected,
                ..usage(40, Some(HAIKU_COST))
            }
        );
    }

    /// A turn that reports no price must not erase what was already billed.
    #[test_case(None, None, None ; "unpriced_stays_unpriced")]
    #[test_case(None, Some(SONNET_COST), Some(SONNET_COST) ; "first_price_starts_the_total")]
    #[test_case(Some(SONNET_COST), Some(HAIKU_COST), Some(SONNET_COST + HAIKU_COST) ; "priced_turns_accumulate")]
    #[test_case(Some(SONNET_COST), None, Some(SONNET_COST) ; "unpriced_turn_keeps_the_total")]
    fn add_cost_only_grows_a_total(
        mut total: Option<f64>,
        addend: Option<f64>,
        expected: Option<f64>,
    ) {
        super::add_cost(&mut total, addend);
        assert_eq!(total, expected);
    }

    fn usage(input: u64, cost: Option<f64>) -> StoredTokenUsage {
        StoredTokenUsage {
            input,
            cost,
            ..Default::default()
        }
    }

    /// A cache write is a token that had to be sent, so it counts against the
    /// rate; a provider that reports no prompt tokens at all reports no rate.
    #[test_case(0, 0, 0, None ; "nothing_cacheable_has_no_rate")]
    #[test_case(0, 0, 100, Some(1.0) ; "wholly_cached_is_a_full_hit")]
    #[test_case(100, 0, 0, Some(0.0) ; "uncached_input_is_a_full_miss")]
    #[test_case(0, 100, 100, Some(0.5) ; "a_cache_write_counts_as_a_miss")]
    #[test_case(50, 50, 100, Some(0.5) ; "hits_over_every_prompt_token")]
    fn cache_hit_rate_scores_prompt_tokens(
        input: u64,
        cache_creation: u64,
        cache_read: u64,
        expected: Option<f64>,
    ) {
        let usage = StoredTokenUsage {
            input,
            cache_creation,
            cache_read,
            output: 999,
            ..Default::default()
        };
        assert_eq!(usage.cache_hit_rate(), expected);
    }

    /// An entry that never reported a price has to come back unpriced rather
    /// than free, or the next priced turn starts a total that claims every
    /// earlier turn cost nothing.
    #[test]
    fn unpriced_usage_entry_stays_unpriced_across_a_reload() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/project");
        session.add_model_usage("m", LedgerPurpose::Chat, usage(7, None));
        session.save(&state_dir).unwrap();

        let entry = TestSession::load(session.id, &state_dir)
            .unwrap()
            .usage_by_model()["m"];

        assert_eq!(entry.cost, None, "no price means unpriced, not free");
        assert_eq!(entry.input, 7);
    }

    /// What a turn billed is written verbatim, read back verbatim, and keeps
    /// adding up after a reload. A later unpriced turn must not throw away what
    /// the earlier ones paid.
    #[test]
    fn recorded_costs_survive_a_reload_and_keep_adding_up() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("anthropic/claude-sonnet-4", "/project");
        session.add_model_usage(
            "claude-sonnet-4",
            LedgerPurpose::Chat,
            usage(100, Some(SONNET_COST)),
        );
        session.add_model_usage("claude-haiku-4", LedgerPurpose::Chat, usage(30, None));
        session.save(&state_dir).unwrap();

        let mut loaded = TestSession::load(session.id, &state_dir).unwrap();
        loaded.add_model_usage("claude-sonnet-4", LedgerPurpose::Chat, usage(50, None));
        loaded.add_model_usage(
            "claude-haiku-4",
            LedgerPurpose::Chat,
            usage(10, Some(HAIKU_COST)),
        );

        let sonnet = loaded.usage_by_model()["claude-sonnet-4"];
        assert_eq!((sonnet.input, sonnet.cost), (150, Some(SONNET_COST)));
        let haiku = loaded.usage_by_model()["claude-haiku-4"];
        assert_eq!((haiku.input, haiku.cost), (40, Some(HAIKU_COST)));
    }

    /// `subagents` and `usage_by_model` moved off `SessionMeta` onto the
    /// session, which must not move them in the archived meta record: they were
    /// flattened in beside the meta fields and they still sit there.
    #[test]
    fn session_owned_fields_keep_their_place_in_the_meta_record() {
        let mut session: TestSession = Session::new("m", "/project");
        session.set_subagents(vec![StoredSubagent {
            tool_use_id: "t1".into(),
            parent_tool_use_id: None,
            root_tool_use_id: None,
            name: "child".into(),
            model: None,
            thinking: None,
            fast: false,
            outcome: StoredSubagentOutcome::Done,
        }]);
        session.add_model_usage("m", LedgerPurpose::Chat, usage(7, None));
        session.meta.fast = true;

        let record: Value = serde_json::from_slice(&meta_record(&session).unwrap()).unwrap();

        assert_eq!(record["t"], META_RECORD);
        assert_eq!(record["subagents"][0]["name"], "child");
        assert_eq!(record["usage_by_model"]["m"]["input"], 7);
        assert_eq!(
            record["usage_by_purpose"][LedgerPurpose::Chat.storage_name()]["input"],
            7
        );
        assert_eq!(record["fast"], true);
    }

    #[test]
    fn empty_subagent_history_roundtrips_with_its_spec() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/project");
        session.set_subagent_history("sub-1".into(), Vec::new(), Some(subagent_spec()));

        session.save(&state_dir).unwrap();

        let loaded = TestSession::load(session.id, &state_dir).unwrap();
        assert!(loaded.subagent_messages()["sub-1"].is_empty());
        assert_eq!(loaded.subagent_task_specs()["sub-1"], subagent_spec());
    }

    #[test]
    fn generic_subagent_kind_roundtrips() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/project");
        session.set_subagent_history(
            "generic-1".into(),
            vec![user_message("prompt")],
            Some(StoredSubagentTaskSpec::generic()),
        );

        session.save(&state_dir).unwrap();

        let loaded = TestSession::load(session.id, &state_dir).unwrap();
        assert!(loaded.subagent_task_specs()["generic-1"].is_generic());
    }

    #[test]
    fn subagent_version_kind_roundtrips() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/project");
        session.set_subagent_history(
            "continuation-call".into(),
            vec![user_message("continued")],
            Some(StoredSubagentTaskSpec::version()),
        );

        session.save(&state_dir).unwrap();

        let loaded = TestSession::load(session.id, &state_dir).unwrap();
        assert!(loaded.subagent_task_specs()["continuation-call"].is_version());
    }

    /// The mirror re-adopts the run's snapshot on every checkpoint; that must
    /// not erase the void minted by a same-frame in-place replacement, or the
    /// writer appends onto a stale prefix and persists a mixed transcript.
    #[test]
    fn snapshot_adoption_does_not_erase_a_local_rewrite() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session: Arc<TestSession> = Arc::new(Session::new("m", "/project"));
        let run = HistorySnapshot {
            epoch: next_epoch(),
            messages: Arc::new(vec![user_message("hi")]),
            rewrite_generation: 0,
            archived: Arc::default(),
        };
        let meta = session.meta.clone();
        Session::checkpoint(&mut session, Some(&run), meta.clone(), Value::Null);
        Arc::make_mut(&mut session)
            .set_subagent_messages("sub-1".into(), vec![user_message("old")]);
        let mut cursor = None;
        write_through(&mut database, &mut cursor, &session);

        Arc::make_mut(&mut session)
            .set_subagent_messages("sub-1".into(), vec![user_message("new")]);
        let advanced = HistorySnapshot {
            epoch: run.epoch,
            messages: Arc::new(vec![user_message("hi"), assistant_message("reply")]),
            rewrite_generation: 0,
            archived: Arc::default(),
        };
        Session::checkpoint(&mut session, Some(&advanced), meta, Value::Null);
        write_through(&mut database, &mut cursor, &session);

        assert_same_session(&load_from(&database, session.id), &session);
    }

    #[test]
    fn replacing_subagent_messages_rewrites_the_stored_history() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session: TestSession = Session::new("m", "/project");
        let mut cursor = None;
        write_through(&mut database, &mut cursor, &session);

        session.set_subagent_messages("sub-1".into(), vec![user_message("old")]);
        write_through(&mut database, &mut cursor, &session);

        session.set_subagent_messages("sub-1".into(), vec![user_message("new")]);
        write_through(&mut database, &mut cursor, &session);

        assert_same_session(&load_from(&database, session.id), &session);
    }

    #[test]
    fn cwd_and_model_changes_survive_reload() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/old");
        session.push_message(user_message("hi"));
        session.save(&state_dir).unwrap();

        session.set_model("m2".into());
        session.set_cwd("/new".into());
        session.save(&state_dir).unwrap();

        let loaded = TestSession::load(session.id, &state_dir).unwrap();
        assert_eq!(loaded.model, "m2");
        assert_eq!(loaded.cwd, "/new");
    }

    #[test]
    fn rewind_compact() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/project");
        for i in 0..10 {
            session.push_message(user_message(&format!("msg-{i}")));
        }
        session.set_subagent_messages(
            "sub-1".into(),
            vec![user_message("sub-prompt"), assistant_message("sub-reply")],
        );
        session.save(&state_dir).unwrap();

        session.truncate_messages(5);
        session.tool_outputs.clear();
        session.subagent_messages.remove("sub-1");
        session.save(&state_dir).unwrap();

        session.push_message(user_message("after-compact-1"));
        session.push_message(user_message("after-compact-2"));
        session.push_message(user_message("after-compact-3"));
        session.save(&state_dir).unwrap();

        let loaded = TestSession::load(session.id, &state_dir).unwrap();
        assert_eq!(loaded.messages().len(), 8);
        assert!(loaded.subagent_messages().is_empty());
    }

    fn archive_dir_for(dir: &StateDir, id: SessionId) -> PathBuf {
        dir.path()
            .join(SESSIONS_DIR)
            .join(ARCHIVE_DIR)
            .join(id.to_string())
    }

    fn archive_paths(dir: &StateDir, id: SessionId) -> Vec<PathBuf> {
        let mut paths = fs::read_dir(archive_dir_for(dir, id))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        paths.sort();
        paths
    }

    fn archive_records(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn archived_messages(path: &Path) -> Vec<Value> {
        archive_records(path)
            .into_iter()
            .filter(|record| record["t"] == MSG_RECORD)
            .map(|record| record["d"].clone())
            .collect()
    }

    #[test]
    fn rewrite_dropping_messages_archives_the_old_file() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("model", "/p");
        for i in 0..5 {
            session.push_message(user_message(&format!("turn {i}")));
        }
        session.save(&state_dir).unwrap();

        session.replace_messages(vec![user_message("summary")]);
        session.save(&state_dir).unwrap();

        let live = TestSession::load(session.id, &state_dir).unwrap();
        assert_eq!(live.messages().len(), 1);
        let archives = archive_paths(&state_dir, session.id);
        assert_eq!(archives.len(), 1);
        assert_eq!(archived_messages(&archives[0]).len(), 5);
    }

    #[test]
    fn rewrite_without_shrink_does_not_archive() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("model", "/p");
        session.push_message(user_message("one"));
        session.save(&state_dir).unwrap();

        session.push_message(user_message("two"));
        session.save(&state_dir).unwrap();

        assert!(!archive_dir_for(&state_dir, session.id).exists());
    }

    /// The archive is the only copy of the dropped turns, so it has to be a
    /// complete session log in the current format, not just the messages.
    #[test]
    fn archived_file_round_trips() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("model", "/p");
        let pre: Vec<Value> = (0..3).map(|i| user_message(&format!("turn {i}"))).collect();
        for msg in &pre {
            session.push_message(msg.clone());
        }
        session.save(&state_dir).unwrap();

        session.replace_messages(vec![assistant_message("summary")]);
        session.save(&state_dir).unwrap();

        let archives = archive_paths(&state_dir, session.id);
        assert_eq!(archives.len(), 1);
        let records = archive_records(&archives[0]);
        assert_eq!(records[0]["t"], HEADER_RECORD);
        assert_eq!(records[0]["v"], LOG_FORMAT_VERSION);
        assert_eq!(records[0]["id"], session.id.to_string());
        assert_eq!(records.last().unwrap()["t"], META_RECORD);
        assert_eq!(archived_messages(&archives[0]), pre);
    }

    #[test]
    fn archive_retention_keeps_newest_three() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("model", "/p");
        session.push_message(user_message("seed"));
        session.save(&state_dir).unwrap();
        for round in 1..=5 {
            for _ in 0..round {
                session.push_message(user_message(&format!("turn {round}")));
            }
            session.save(&state_dir).unwrap();
            session.replace_messages(vec![user_message(&format!("summary {round}"))]);
            session.save(&state_dir).unwrap();
        }

        let archives = archive_paths(&state_dir, session.id);
        assert_eq!(archives.len(), ARCHIVE_KEEP);
        let mut msg_counts: Vec<usize> = archives
            .iter()
            .map(|path| archived_messages(path).len())
            .collect();
        msg_counts.sort_unstable();
        assert_eq!(msg_counts, [4, 5, 6]);
    }

    /// A new name has to beat every name already there, or pruning would read
    /// the fresh archive as the oldest and eat it.
    #[test]
    fn archive_names_count_up_from_the_newest() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("model", "/p");
        session.push_message(user_message("one"));
        session.push_message(user_message("two"));
        session.save(&state_dir).unwrap();

        let archive_dir = archive_dir_for(&state_dir, session.id);
        fs::create_dir_all(&archive_dir).unwrap();
        let existing = archive_dir.join(format!("{EXISTING_ARCHIVE_SEQ}.jsonl"));
        fs::write(&existing, "").unwrap();

        session.replace_messages(vec![user_message("summary")]);
        session.save(&state_dir).unwrap();

        let fresh = archive_dir.join(format!("{}.jsonl", EXISTING_ARCHIVE_SEQ + 1));
        assert_eq!(
            archive_paths(&state_dir, session.id),
            vec![existing, fresh.clone()]
        );
        assert_eq!(archived_messages(&fresh).len(), 2);
    }

    #[test]
    fn archive_retention_honors_the_byte_budget() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("model", "/p");
        session.push_message(user_message("one"));
        session.push_message(user_message("two"));
        session.save(&state_dir).unwrap();

        let archive_dir = archive_dir_for(&state_dir, session.id);
        fs::create_dir_all(&archive_dir).unwrap();
        let fakes: Vec<PathBuf> = (1..=3)
            .map(|seq| {
                let path = archive_dir.join(format!("{seq}.jsonl"));
                // Sparse: the length is all the budget looks at.
                fs::File::create(&path)
                    .unwrap()
                    .set_len(FAKE_ARCHIVE_BYTES)
                    .unwrap();
                path
            })
            .collect();

        session.replace_messages(vec![user_message("summary")]);
        session.save(&state_dir).unwrap();

        let archives = archive_paths(&state_dir, session.id);
        assert_eq!(archives.len(), 2);
        assert!(archives.contains(&fakes[2]));
        assert!(!fakes[0].exists());
        assert!(!fakes[1].exists());
    }

    #[test]
    fn delete_removes_archive_dir() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("model", "/p");
        session.push_message(user_message("one"));
        session.push_message(user_message("two"));
        session.save(&state_dir).unwrap();
        session.replace_messages(vec![user_message("summary")]);
        session.save(&state_dir).unwrap();
        let archive_dir = archive_dir_for(&state_dir, session.id);
        assert!(archive_dir.exists());

        TestSession::delete(session.id, &state_dir).unwrap();

        assert!(!archive_dir.exists());
        assert!(matches!(
            TestSession::load(session.id, &state_dir),
            Err(SessionError::Storage(StorageError::NotFound(_)))
        ));
    }

    #[test]
    fn load_nonexistent_returns_not_found() {
        let (_temp, state_dir) = state_dir();
        let err = TestSession::load(SessionId::generate(), &state_dir).unwrap_err();
        assert!(matches!(
            err,
            SessionError::Storage(StorageError::NotFound(_))
        ));
    }

    #[test]
    fn list_filters_by_cwd() {
        let (_temp, state_dir) = state_dir();
        let mut s1: TestSession = Session::new("m", "/project-a");
        let mut s2: TestSession = Session::new("m", "/project-b");
        let mut s3: TestSession = Session::new("m", "/project-a");
        s1.save(&state_dir).unwrap();
        s2.save(&state_dir).unwrap();
        s3.save(&state_dir).unwrap();

        let list = TestSession::list("/project-a", &state_dir).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|s| s.id != s2.id));
    }

    /// `Session::save` stamps the current time, so ordering is only observable
    /// through the database, which takes the timestamp the session carries.
    fn save_with_time(session: &mut TestSession, dir: &StateDir, time: u64) {
        session.updated_at = time;
        SessionDatabase::open(dir)
            .unwrap()
            .save(session, None)
            .unwrap();
    }

    #[test]
    fn latest_returns_most_recent_for_cwd() {
        let (_temp, state_dir) = state_dir();
        let mut s1: TestSession = Session::new("m", "/project");
        s1.title = "first".into();
        save_with_time(&mut s1, &state_dir, 1000);

        let mut s2: TestSession = Session::new("m", "/other");
        save_with_time(&mut s2, &state_dir, 2000);

        let mut s3: TestSession = Session::new("m", "/project");
        s3.title = "latest".into();
        save_with_time(&mut s3, &state_dir, 3000);

        let latest = TestSession::latest("/project", &state_dir)
            .unwrap()
            .unwrap();
        assert_eq!(latest.title, "latest");
    }

    #[test]
    fn the_latest_of_a_space_counts_one_without_a_space_as_generals() {
        let (_temp, state_dir) = state_dir();
        let [other, empty] = ["Client", "Empty"].map(|name| {
            let space = NewSpace {
                name: name.into(),
                parent: ALL_SPACES,
                limits: Limits::default(),
                default_mode: None,
            };
            let database = SessionDatabase::open(&state_dir).unwrap();
            database.spaces().create(space, "test").unwrap().id
        });
        let [unplaced, placed] = [(None, 1000), (Some(other), 2000)].map(|(space, time)| {
            let mut session = TestSession::new("m", "/project");
            session.set_space(space);
            save_with_time(&mut session, &state_dir, time);
            session.id
        });
        let database = SessionDatabase::open(&state_dir).unwrap();

        let latest = [None, Some(GENERAL), Some(other), Some(empty)]
            .map(|space| database.latest_id("/project", space).unwrap());

        assert_eq!(latest, [Some(placed), Some(unplaced), Some(placed), None]);
    }

    #[test]
    fn latest_follows_a_session_to_its_new_cwd() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/old");
        session.save(&state_dir).unwrap();

        session.set_cwd("/new".into());
        session.save(&state_dir).unwrap();

        assert!(TestSession::latest("/old", &state_dir).unwrap().is_none());
        assert_eq!(
            TestSession::latest("/new", &state_dir).unwrap().unwrap().id,
            session.id
        );
    }

    #[test_case("short title", "short title" ; "short_passthrough")]
    #[test_case("", DEFAULT_TITLE ; "empty_defaults")]
    #[test_case(LONG_TITLE, LONG_TITLE_TRUNCATED ; "long_truncates_at_word")]
    #[test_case("one\n\ntwo\t three", "one two three" ; "whitespace_collapses")]
    fn title_extraction(input: &str, expected: &str) {
        let messages: Vec<Value> = if input.is_empty() {
            vec![]
        } else {
            vec![user_message(input)]
        };
        assert_eq!(generate_title(&messages), expected);
    }

    #[test_case("", true ; "empty")]
    #[test_case(" \t", true ; "blank")]
    #[test_case(DEFAULT_TITLE, true ; "the_default")]
    #[test_case(RENAMED_TITLE, false ; "a_title")]
    fn the_default_title_names_nothing(title: &str, default: bool) {
        assert_eq!(is_default_title(title), default);
    }

    #[test_case(DEFAULT_TITLE, MODEL_TITLE ; "replaces_default")]
    #[test_case(TITLE_PROMPT, MODEL_TITLE ; "replaces_heuristic")]
    #[test_case(RENAMED_TITLE, RENAMED_TITLE ; "keeps_manual_rename")]
    #[test_case(FORK_TITLE, FORK_TITLE ; "keeps_fork_title")]
    fn set_title_if_auto_only_replaces_derived_titles(current: &str, expected: &str) {
        let mut session: TestSession = Session::new("m", "/project");
        session.push_message(user_message(TITLE_PROMPT));
        session.set_title(current.into());

        session.set_title_if_auto(MODEL_TITLE.into());

        assert_eq!(session.title, expected);
    }

    #[test]
    fn delete_removes_only_the_named_session() {
        let (_temp, state_dir) = state_dir();
        let mut doomed: TestSession = Session::new("m", "/project");
        doomed.save(&state_dir).unwrap();
        let mut kept: TestSession = Session::new("m", "/other");
        kept.save(&state_dir).unwrap();

        TestSession::delete(doomed.id, &state_dir).unwrap();

        assert!(matches!(
            TestSession::load(doomed.id, &state_dir),
            Err(SessionError::Storage(StorageError::NotFound(_)))
        ));
        assert_eq!(
            TestSession::latest("/other", &state_dir)
                .unwrap()
                .unwrap()
                .id,
            kept.id
        );
    }

    #[test]
    fn public_delete_removes_managed_outputs() {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/project");
        session.save(&state_dir).unwrap();
        let store = ToolOutputStore::new(state_dir.clone());
        let output = store.put(session.id, "managed output").unwrap();

        TestSession::delete(session.id, &state_dir).unwrap();

        assert!(matches!(
            store.read(session.id, output.id, 1, 1),
            Err(ToolOutputError::NotFound { .. })
        ));
    }

    #[test]
    fn state_dir_session_ids_ignore_jsonl_files() {
        let (_temp, state_dir) = state_dir();
        let sessions_dir = state_dir.ensure_subdir(SESSIONS_DIR).unwrap();
        let mut canonical: TestSession = Session::new("m", "/canonical");
        canonical.save(&state_dir).unwrap();
        let stray: TestSession = Session::new("m", "/stray");
        write_legacy_jsonl(&sessions_dir.join(format!("{}.jsonl", stray.id)), &stray);

        let ids = SessionDatabase::open(&state_dir)
            .unwrap()
            .persisted_session_ids()
            .unwrap();

        assert_eq!(ids, vec![canonical.id]);
    }

    #[test]
    fn delete_nonexistent_returns_not_found() {
        let (_temp, state_dir) = state_dir();
        let err = TestSession::delete(SessionId::generate(), &state_dir).unwrap_err();
        assert!(matches!(
            err,
            SessionError::Storage(StorageError::NotFound(_))
        ));
    }

    #[test]
    fn title_unicode_safe() {
        let input = "あ".repeat(100);
        let title = generate_title(&[user_message(&input)]);
        assert!(title.len() <= MAX_TITLE_LEN * 4);
        assert!(title.is_char_boundary(title.len()));
    }

    #[test]
    fn session_meta_defaults_for_absent_fields() {
        let json = r#"{"mode":"build"}"#;
        let meta: SessionMeta = serde_json::from_str(json).unwrap();
        assert!(meta.thinking.is_none());
        assert!(!meta.fast);
        assert!(!meta.queued_messages_together);
        assert!(meta.queued_message_admissions.is_empty());
        assert!(meta.unsent_subagent_messages.is_empty());
        assert!(meta.permission_mode.is_none());
    }

    /// Sessions saved before the legacy flag was removed still carry its key.
    #[test_case(r#"{"orchestration":true}"# ; "orchestration_key")]
    fn session_meta_ignores_removed_flag_keys(json: &str) {
        let meta: SessionMeta = serde_json::from_str(json).unwrap();
        assert_eq!(meta, SessionMeta::default());
    }

    #[test]
    fn session_meta_rejects_string_queued_messages() {
        let json = r#"{"queued_messages":["legacy"]}"#;
        assert!(serde_json::from_str::<SessionMeta>(json).is_err());
    }

    /// Storing a mode nobody picked would make every front end inherit this
    /// crate's guess instead of its own default.
    #[test]
    fn a_new_session_has_not_chosen_a_mode() {
        let session: TestSession = Session::new("m", "/project");
        assert_eq!(session.meta.mode, None, "{MODE_UNCHOSEN}");
    }

    #[test_case(None; "absent_intent")]
    #[test_case(Some(PermissionMode::Ask); "ask")]
    #[test_case(Some(PermissionMode::Auto); "auto")]
    #[test_case(Some(PermissionMode::Yolo); "yolo")]
    fn session_meta_persists_through_save_load(permission_mode: Option<PermissionMode>) {
        let (_temp, state_dir) = state_dir();
        let mut session: TestSession = Session::new("m", "/project");
        session.meta.thinking = Some(StoredThinking::Budget { tokens: 8192 });
        session.meta.fast = true;
        session.meta.queued_messages_together = true;
        session.meta.queued_messages = vec![
            StoredQueuedPrompt {
                text: "guide".into(),
                mode: Some(StoredMode::Build),
                images: vec![StoredImage::Base64 {
                    media_type: "image/png".into(),
                    data: "aW1hZ2U=".into(),
                }],
                paste_ranges: vec![StoredPasteRange { start: 0, end: 5 }],
            },
            StoredQueuedPrompt {
                text: "next".into(),
                mode: Some(StoredMode::Plan),
                images: Vec::new(),
                paste_ranges: Vec::new(),
            },
        ];
        session.meta.queued_message_admissions =
            vec![StoredPromptAdmission::Steer, StoredPromptAdmission::Queue];
        session.meta.unsent_subagent_messages.insert(
            "task-1".into(),
            vec![StoredQueuedDraft {
                text: "follow up".into(),
                paste_ranges: vec![StoredPasteRange { start: 0, end: 9 }],
            }],
        );
        session.meta.permission_mode = permission_mode.clone();
        session.save(&state_dir).unwrap();

        let loaded = TestSession::load(session.id, &state_dir).unwrap();
        assert_eq!(
            loaded.meta.thinking,
            Some(StoredThinking::Budget { tokens: 8192 })
        );
        assert!(loaded.meta.fast);
        assert!(loaded.meta.queued_messages_together);
        assert_eq!(loaded.meta.queued_messages, session.meta.queued_messages);
        assert_eq!(
            loaded.meta.queued_message_admissions,
            [StoredPromptAdmission::Steer, StoredPromptAdmission::Queue]
        );
        assert_eq!(
            loaded.meta.unsent_subagent_messages["task-1"][0].text,
            "follow up"
        );
        assert_eq!(loaded.meta.permission_mode, permission_mode);
    }

    // -- The writer never guesses --

    const PROPERTY_SEED: u64 = 0x2545_F491_4F6C_DD1D;
    const PROPERTY_STEPS: usize = 500;
    const MUTATION_KINDS: u64 = 9;

    /// Deterministic xorshift so a failure is always the same failure.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn tool_message(id: &str) -> Value {
        serde_json::json!({ "role": "assistant", "tool": id })
    }

    fn tool_ids(m: &Value) -> Vec<String> {
        m.get("tool")
            .and_then(Value::as_str)
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default()
    }

    /// What the storage writer does: hand back the cursor of the last write so
    /// the database can tell an append from a replacement instead of guessing
    /// from the shape of the session.
    fn write_through(
        database: &mut SessionDatabase,
        cursor: &mut Option<SessionCursor>,
        session: &TestSession,
    ) {
        *cursor = Some(database.save(session, cursor.as_ref()).unwrap());
    }

    fn load_from(database: &SessionDatabase, id: SessionId) -> TestSession {
        database.load(id).unwrap()
    }

    #[track_caller]
    fn assert_same_session(loaded: &TestSession, expected: &TestSession) {
        assert_eq!(loaded.messages(), expected.messages(), "messages");
        assert_eq!(loaded.tool_outputs(), expected.tool_outputs(), "outputs");
        assert_eq!(
            loaded.subagent_messages(),
            expected.subagent_messages(),
            "subagent messages",
        );
        assert_eq!(
            loaded.subagent_task_specs(),
            expected.subagent_task_specs(),
            "subagent task specs",
        );
        assert_eq!(loaded.title, expected.title, "title");
        assert_eq!(loaded.meta, expected.meta, "meta");
        assert_eq!(loaded.updated_at, expected.updated_at, "updated_at");
    }

    fn mutate(session: &mut TestSession, rng: &mut Rng, step: usize) {
        let slot = format!("t{}", rng.below(4));
        match rng.below(MUTATION_KINDS) {
            0 => session.push_message(user_message(&format!("msg-{step}"))),
            1 => {
                session.push_message(tool_message(&slot));
                session.push_message(assistant_message("reply"));
            }
            2 => session.insert_tool_output(slot, Value::from(format!("out-{step}"))),
            3 => {
                let len = rng.below(4) as usize;
                let msgs = (0..len)
                    .map(|i| user_message(&format!("sub-{i}")))
                    .collect();
                session.set_subagent_messages(slot, msgs);
            }
            4 => {
                let len = session.messages().len();
                session.truncate_messages(len.saturating_sub(1 + rng.below(3) as usize));
            }
            5 => session.replace_messages(vec![user_message(&format!("fresh-{step}"))]),
            6 => session.prune_orphans(tool_ids),
            7 => {
                let known = session.messages().len();
                let mut items = session.messages().to_vec();
                items.push(user_message(&format!("appended-{step}")));
                let produced = HistorySnapshot {
                    epoch: session.epoch,
                    messages: Arc::new(items),
                    rewrite_generation: 0,
                    archived: Arc::default(),
                };
                session.append_history(&produced, known);
            }
            _ => {
                session.set_title(format!("title-{step}"));
                session.set_meta(SessionMeta {
                    input_draft: Some(format!("draft-{step}")),
                    ..session.meta.clone()
                });
            }
        }
    }

    /// Every mutation kind in random order, with snapshots dropped here and
    /// there like the writer coalescing them. Whatever the script, reloading
    /// must give back the live session.
    #[test]
    fn random_mutation_script_round_trips_through_storage() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session: TestSession = Session::new("m", "/project");
        let mut cursor = None;
        write_through(&mut database, &mut cursor, &session);
        let mut rng = Rng(PROPERTY_SEED);

        for step in 0..PROPERTY_STEPS {
            mutate(&mut session, &mut rng, step);
            // Dropping a snapshot is what coalescing does, and the next write
            // must still land on a store that matches.
            if rng.below(3) == 0 {
                continue;
            }
            write_through(&mut database, &mut cursor, &session);
        }
        write_through(&mut database, &mut cursor, &session);

        assert_same_session(&load_from(&database, session.id), &session);
    }

    /// `Arc::make_mut` deep-copies the session while the writer holds the last
    /// snapshot, and a checkpoint that changes nothing must not pay for it.
    #[test]
    fn unchanged_checkpoint_does_not_clone_the_session() {
        let mut session: TestSession = Session::new("m", "/project");
        session.push_message(user_message("hello"));
        let snapshot = HistorySnapshot::new(session.messages().to_vec());
        let mut session = Arc::new(session);
        let meta = session.meta.clone();
        Session::checkpoint(&mut session, Some(&snapshot), meta.clone(), Value::Null);

        let held = Arc::clone(&session);
        Session::checkpoint(&mut session, Some(&snapshot), meta.clone(), Value::Null);
        assert!(Arc::ptr_eq(&held, &session), "no change, no clone");

        Session::checkpoint(
            &mut session,
            Some(&snapshot),
            SessionMeta {
                input_draft: Some("draft".into()),
                ..meta
            },
            Value::Null,
        );
        assert!(!Arc::ptr_eq(&held, &session));
        assert_eq!(session.meta.input_draft.as_deref(), Some("draft"));
        assert!(session.revision() > held.revision());
    }

    /// What the owner types sits in `meta`, so `content_revision` is what tells
    /// a keystroke, which can wait for the ones behind it, from a tool result,
    /// which has to be on disk before the next crash.
    #[test]
    fn a_meta_only_change_leaves_content_revision_alone() {
        let mut session: TestSession = Session::new("m", "/project");
        let (revision, content) = (session.revision(), session.content_revision());

        session.set_meta(SessionMeta {
            input_draft: Some(PENDING_DRAFT.into()),
            ..session.meta.clone()
        });
        assert!(session.revision() > revision, "still needs writing");
        assert_eq!(session.content_revision(), content, "but it can wait");

        session.push_message(user_message("hello"));
        assert!(session.content_revision() > content);
    }

    #[test_case(None, false; "an_equal_record")]
    #[test_case(Some(RUN_STARTED_AT), true; "a_changed_record")]
    fn an_open_run_change_is_written_at_once(started_at: Option<i64>, changed: bool) {
        let mut session: TestSession = Session::new("m", "/project");
        let (revision, content) = (session.revision(), session.content_revision());

        session.set_open_run(started_at.map(|started_at| StoredOpenRun {
            started_at,
            resume_attempts: 0,
            shut_down_at: None,
        }));

        assert_eq!(
            session.revision() > revision,
            changed,
            "{OPEN_RUN_UNWRITTEN}"
        );
        assert_eq!(
            session.content_revision() > content,
            changed,
            "{OPEN_RUN_UNWRITTEN}"
        );
    }

    const OPEN_RUN_UNWRITTEN: &str = "an open-run change must reach the next save";

    const MESSAGES_REVISION_MSG: &str =
        "messages_revision moves with the conversation and with nothing else";

    fn append_reply(session: &mut TestSession) {
        let known = session.messages().len();
        let mut items = session.messages().to_vec();
        items.push(assistant_message("appended"));
        session.append_history(&HistorySnapshot::new(items), known);
    }

    /// An owner re-merges its history only when `messages_revision` moves, so
    /// a tool output or a usage record landing must leave it where it was.
    #[test_case(|s| s.insert_tool_output("t1".into(), Value::Null), false ; "a_tool_output")]
    #[test_case(|s| s.add_model_usage("m", LedgerPurpose::Chat, StoredTokenUsage::default()), false ; "a_usage_record")]
    #[test_case(|s| s.set_meta(SessionMeta { input_draft: Some(PENDING_DRAFT.into()), ..s.meta.clone() }), false ; "a_meta_change")]
    #[test_case(|s| s.push_message(user_message("b")), true ; "a_pushed_message")]
    #[test_case(append_reply, true ; "an_appended_history")]
    #[test_case(|s| s.merge_history(&HistorySnapshot::new(Vec::new()), vec![user_message("c")]), true ; "a_merged_history")]
    #[test_case(|s| s.truncate_messages(0), true ; "a_truncation")]
    #[test_case(|s| s.replace_messages(vec![user_message("d")]), true ; "a_replacement")]
    fn only_the_conversation_moves_messages_revision(mutate: fn(&mut TestSession), moves: bool) {
        let mut session: TestSession = Session::new("m", "/project");
        session.push_message(user_message("a"));
        let before = session.messages_revision();

        mutate(&mut session);

        assert_eq!(
            session.messages_revision() != before,
            moves,
            "{MESSAGES_REVISION_MSG}"
        );
    }

    /// A mutator called with the value already there is not a change, and a
    /// truncate that cuts nothing must leave the epoch alone or every open
    /// cursor into the store dies for nothing.
    #[test]
    fn no_op_mutators_leave_the_session_and_its_cursors_alone() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let mut session: TestSession = Session::new("m", "/project");
        session.push_message(user_message("a"));
        session.push_message(assistant_message("b"));
        let mut cursor = None;
        write_through(&mut database, &mut cursor, &session);
        let (revision, updated_at, epoch) = (session.revision(), session.updated_at, session.epoch);

        session.set_title(session.title.clone());
        session.set_meta(session.meta.clone());
        session.truncate_messages(session.messages().len());
        session.truncate_messages(session.messages().len() + 1);
        let unchanged = HistorySnapshot {
            epoch: next_epoch(),
            messages: Arc::new(session.messages().to_vec()),
            rewrite_generation: 0,
            archived: Arc::default(),
        };
        session.append_history(&unchanged, session.messages().len());

        assert_eq!(session.revision(), revision);
        assert_eq!(session.updated_at, updated_at);
        assert_eq!(session.epoch, epoch);

        session.push_message(user_message("c"));
        write_through(&mut database, &mut cursor, &session);
        assert_same_session(&load_from(&database, session.id), &session);
    }

    /// The corruption the epoch exists for. A rewind mints a new run, so a
    /// snapshot still in flight carries the pre-rewind messages: longer than
    /// what was rewritten, yet sharing only its head. Going by length alone
    /// would splice its tail on and leave storage holding `[a, d, c]` while the
    /// session holds `[a, b, c]`.
    #[test]
    fn stale_snapshot_after_a_rewind_is_rewritten_not_spliced() {
        let (_temp, state_dir) = state_dir();
        let mut database = SessionDatabase::open(&state_dir).unwrap();
        let produced = HistorySnapshot::new(vec![
            user_message("a"),
            assistant_message("b"),
            user_message("c"),
        ]);
        let mut session: Arc<TestSession> = Arc::new(Session::new("m", "/project"));
        let meta = session.meta.clone();
        Session::checkpoint(&mut session, Some(&produced), meta.clone(), Value::Null);
        let mut cursor = None;
        write_through(&mut database, &mut cursor, &session);

        let live = Arc::make_mut(&mut session);
        live.truncate_messages(1);
        live.push_message(user_message("d"));
        write_through(&mut database, &mut cursor, &session);

        Session::checkpoint(&mut session, Some(&produced), meta, Value::Null);
        write_through(&mut database, &mut cursor, &session);

        assert_same_session(&load_from(&database, session.id), &session);
    }
}
