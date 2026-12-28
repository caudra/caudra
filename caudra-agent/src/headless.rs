use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Instant;
use std::{io, mem};

use arc_swap::{ArcSwap, ArcSwapOption};
use async_lock::Mutex;
use caudra_config::decisions::DecisionsConfig;
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::SpaceContext;
use caudra_config::{
    AutopilotConfig, CODE_TOOL_NAME, HooksConfig, ModelPolicy, ResumeInterrupted, SnapshotsConfig,
};
use caudra_hooks::event::{GoalView, SessionStatus, SessionView, StartedBy, WorkView};
use caudra_hooks::request::OutboxClaim;
use caudra_hooks::snapshot::{HookEvent, SettleBlocker};
use caudra_hooks::untrusted::Untrusted;
use caudra_providers::model::{Billing, Model};
use caudra_providers::pricing::settle_session;
use caudra_providers::provider::{self, Provider};
use caudra_providers::{
    AutopilotMessageKind, AutopilotOrigin, CacheKey, HistoryItem, HistoryItemKind,
    HistoryProjectionError, HookEventOrigin, Message, OutputControls, RequestOptions, Timeouts,
    TranscriptPath, UserOrigin, active_history_items, active_history_refs, resolve_history_head,
    transcript_history_path, transcript_history_refs,
};
#[cfg(debug_assertions)]
use caudra_providers::{ModelInfo, ProviderEvent, StreamResponse};
use caudra_storage::autopilot::{AutopilotEnd, StoredAutopilotDecision, StoredAutopilotEngagement};
use caudra_storage::goal_log::GoalLogWrite;
use caudra_storage::id::{ItemId, MessageId, OperationId, SessionId, SessionRef, SpaceId};
use caudra_storage::permission_state::PermissionRuleRecord;
use caudra_storage::permission_state::mutation::{
    PermissionCommitReceipt, PermissionOwner, PermissionSnapshot, PreparedPermissionMutation,
};
use caudra_storage::prefs::SelectionPrefs;
use caudra_storage::sessions::{
    MAX_TITLE_BYTES, PendingConversationRevert, PermissionMode, Projected, ProjectedRows,
    SessionCursor, SessionDatabase, SessionError, SessionLease, SessionMeta, SessionRows,
    ShownOutputs, StoredMode, StoredOpenRun, StoredSeenVersions, StoredSubagent,
    StoredSubagentOutcome, normalize_title,
};
use caudra_storage::thinking::StoredThinking;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_storage::{StateDir, StorageError, now_epoch};
use event_listener::Event;
use flume::{Receiver, Sender};
use run_loop::{spawn_prepared_session, unprompted_plan};
#[cfg(debug_assertions)]
use serde_json::Value;
use tracing::{error, info, warn};

#[cfg(debug_assertions)]
use crate::agent::aside::SessionAsides;
use crate::agent::cache_warming::{CacheWarmer, WarmerContext, WarmerRef};
use crate::agent::task_runner::{ModeResolver, TaskHostContext};
use crate::agent::{self, History, ProjectedCallIds, SessionCallIds};
use crate::autopilot::{AutopilotHandle, DecisionOutcome, EngagementSpend, autopilot_caveats};
use crate::background::{BackgroundTasks, BackgroundTransition, SessionWork};
use crate::cancel::{CancelMap, CancelToken};
use crate::code::CodeSession;
use crate::code::resume::{self as interrupted_code, CodeResume};
use crate::code::versions::{self, FileVersions, SeenFiles};
use crate::decisions::follow::{self, DecisionsFollow};
use crate::decisions::{DecisionNote, Decisions, resolve_active_decisions};
use crate::hooks::authorization::HookRules;
use crate::hooks::clock::{Clock, SystemClock};
use crate::hooks::entry::Frontend;
use crate::hooks::frontend::{autopilot_view, mode_name, saved_controls, set_claimed_goal};
use crate::hooks::handle::HookHandle;
use crate::hooks::manager::RuntimeDeps as HookDeps;
use crate::learning::LearnerHandle;
use crate::mcp::elicitor::ElicitorFactory;
use crate::mcp::transport::BoxFuture;
use crate::native::carried;
use crate::notice::provider_accounts::provider_account_switch_record;
use crate::peers::{PeerAgent, PeerDescriptor, PeerHost, PeerSession, bound_label};
use crate::permissions::editor::{PermissionEditError, PermissionPublication};
use crate::permissions::{PermissionManager, PluginRuleStore};
use crate::prompt::profile::{BUILTIN_PROFILE_NAME, PromptProfileCatalog, SystemPromptProfile};
use crate::restart::{
    HeldResume, InterruptedJob, InterruptedNotice, Interruption, MainState, RestoredInterruption,
    Resumer,
};
use crate::secrets::SecretVaults;
use crate::session::anchor::{AnchorError, HistoryAnchor};
use crate::session::changes::{
    ChangeStores, ConversationMove, ReconcileReport, RestoreReport, RestoreStep, RevertPending,
    SessionChanges,
};
use crate::session::choice::{ModelChoice, Reasoning};
use crate::session::control::{
    CancelOutcome, CancelTarget, ClientState, ControlError, ControlReply, ForkDraft, ForkInto,
    ForkedSession, QueuedMessage, RestoreMode, RestoreOutcome, RestoreRefusal, Restored,
    SessionModel, SessionSettings, TaskGuideReceipt, TaskSwitched, Transition, TransitionReceipt,
};
use crate::session::goal as goal_admission;
use crate::session::hooks::{HookRelay, SessionHooks};
use crate::session::live_media::LiveMedia;
use crate::session::peer_steward::PeerSlot;
use crate::session::persist::{
    AutopilotWrite, Barrier, SaveAcknowledgment, SessionRecord, SessionWriter, Spend, WarmingWrite,
    answered, file_refusal, file_tool_call, file_uses, session_has_content, tool_calls, turn_usage,
};
#[cfg(debug_assertions)]
use crate::session::queue::{QueueReceiver, queue};
use crate::session::restore_guard::{RestoreGuard, SiblingHold};
use crate::session::scheduler::{DeliveryReport, DeliveryRetry, StopLatch};
use crate::session::session_queue::{SessionQueue, drafted_input};
use crate::session::transition::{BoundarySwap, Swap};
use crate::session::turn::{
    ModelSlot, PromptSlotSource, ToolSurface, TurnAssembler, TurnSession, TurnWiring, tool_names,
};
use crate::session::work::drain_work;
use crate::session::{
    ArmedRun, EnvelopeSender, LiveSettings, NativeSubscription, ObservedSession, RunCancels,
    RunningHooks, SelectedMode, SessionGoal, SessionReadResources, SessionResourceSlot,
    SessionRuntimes, SessionSave, SessionSelection, SessionStateChange, WorkStart,
};
use crate::session_fork::{
    BeforePrompt, ForkStart, ForkTarget, ForkedPlan, PLAN_COPY_FAILED, ReachableTasks,
    SessionForkError, UnreadEdges, all_tool_call_ids, before_prompt, bind_plan, copy_plan,
    fork_stored_session, fork_stored_session_through, last_prompt, stored_anchor_target,
    stored_prompt,
};
use crate::stored_session::{
    Selective, keep_task_spec, open_stored_session_selective_shown,
    open_stored_session_selective_with_cursor,
};
use crate::subagent_history::{
    DeferredTask, SubagentHistoryRecord, TaskHistoryError, TaskHistorySource,
};
use crate::task_guidance::TaskGuidance;
use crate::tools::native::plan::{self, PlanTarget, PlanWriteResult};
use crate::tools::native::{drawing, sheet};
use crate::tools::{
    BATCH_TOOL_NAME, FileReadTracker, LocalTools, PathLocks, TODOWRITE_TOOL_NAME, ToolAudience,
    ToolContext, ToolFilter, ToolRegistry,
};
use crate::types::{AutopilotEvent, HOST_EVENT_RUN_ID, TodoItem};
use crate::{
    AgentConfig, AgentEvent, AgentInput, AgentMode, AgentParams, AnswerBroker, ConversationControl,
    DoneReason, Envelope, EventSender, GoalHandle, GoalSnapshot, McpHandle, McpSession, OpenTurn,
    PermissionsConfig, QueueItemId, QueuePosition, SessionMailbox, SettingsChange, SharedHistory,
    StoredSession, SubagentHistorySnapshot, SubagentHistoryStore, SubagentTaskSpec, ThinkingConfig,
    ToolDoneEvent, ToolOutput, ToolOutputLines, commits, mentions, record_subagent_history,
    record_tool_call, template,
};
#[cfg(debug_assertions)]
use crate::{AgentError, ExtractedCommand, InterruptSource};

mod handle;
mod next_input;
mod params;
mod run_loop;
#[cfg(test)]
mod test_support;

pub use handle::InteractiveHandle;
pub use params::{HeadlessParams, TabRuntime};

const SESSION_DATABASE_UNAVAILABLE: &str = "session database unavailable";

const DECISIONS_STARTUP_FAILED: &str = "Decision engine initialization failed; check decisions configuration, credentials and question overrides";

const PERSIST_FAILED: &str = "Failed to persist session";

const RESTORE_FAILED: &str = "Failed to restore history";

const TASK_NOT_RUNNING: &str = "No running task conversation";

#[cfg(debug_assertions)]
const TEST_SUPPORT_MODEL: &str = "anthropic/claude-test";

#[cfg(debug_assertions)]
const UNBOUND_PROVIDER: &str = "a test handle binds no provider";

const PERSIST_UNAVAILABLE: &str = "Session persistence unavailable";

/// How many times a fork reads what the session holds unread before giving up on a
/// session that keeps changing it meanwhile.
const FORK_READ_ATTEMPTS: usize = 3;
const FORK_READ_RACED: &str =
    "The session kept changing while the fork read its record. Try the fork again";

/// The tools whose outputs can hold a `sheet` or `drawing` call's.
const FILE_VERSION_TOOLS: [&str; 4] = [sheet::NAME, drawing::NAME, CODE_TOOL_NAME, BATCH_TOOL_NAME];

const MILLIS_PER_SECOND: i64 = 1_000;

/// The facts' `status_since`, which the session's tally stamps.
const UNSTAMPED_STATUS: i64 = 0;

const LOCAL_CD_BUSY: &str = "cd: wait for queued prompts and subagents to finish first";

const LOCAL_CD_REVERT_PENDING: &str = "cd: resolve the pending revert first";

const BACKGROUND_UNAVAILABLE: &str = "background tasks unavailable, the session runs without them";

const RECOVERED_WAKES: &str =
    "resumed automatic wakes an earlier build held after losing task results";

/// The provider a test handle's `/btw` prefix names, which no session bound.
#[cfg(debug_assertions)]
struct Unbound;

#[cfg(debug_assertions)]
impl Provider for Unbound {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        _: &'a [Message],
        _: &'a str,
        _: &'a Value,
        _: &'a flume::Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> provider::BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async {
            Err(AgentError::Config {
                message: UNBOUND_PROVIDER.into(),
            })
        })
    }

    fn list_models(&self) -> provider::BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct SessionPermissionPublication {
    database: Arc<StdMutex<SessionDatabase>>,
    lease: Arc<SessionLease>,
}

impl PermissionPublication for SessionPermissionPublication {
    fn snapshot(&self) -> Result<PermissionSnapshot, PermissionEditError> {
        Ok(self
            .database
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .permission_snapshot(PermissionOwner::Conversation(self.lease.id()))?)
    }

    fn commit(
        &self,
        prepared: &PreparedPermissionMutation,
    ) -> Result<PermissionCommitReceipt, PermissionEditError> {
        if prepared.expected().iter().any(|snapshot| {
            matches!(snapshot.revision.owner, PermissionOwner::Conversation(id) if id != self.lease.id())
        }) {
            return Err(PermissionEditError::Conflict);
        }
        Ok(self
            .database
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .commit_permission_mutation(prepared)?)
    }

    fn receipt(
        &self,
        operation_id: OperationId,
    ) -> Result<Option<PermissionCommitReceipt>, PermissionEditError> {
        Ok(self
            .database
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .permission_receipt(operation_id)?)
    }
}

struct SessionStore {
    dir: StateDir,
    lease: Arc<SessionLease>,
    /// Reads, and the conversation's permission rules; every session write
    /// goes through `writer`.
    database: Option<Arc<StdMutex<SessionDatabase>>>,
    writer: Arc<SessionWriter>,
    /// Saves submitted since the last barrier that have not answered yet.
    unacked: Vec<SaveAcknowledgment>,
    /// The first of those saves that failed, which the next barrier reports.
    failed: Option<SessionError>,
    session: StoredSession,
    created: bool,
    subagent_history: SubagentHistoryStore,
    persisted_subagent_history: SubagentHistorySnapshot,
    /// The call ids of the subagent streams the load projected and left unread.
    projected_call_ids: ProjectedCallIds,
    /// Restored from the session and written back on every save.
    goal: GoalHandle,
    /// The workbook and drawing versions the session's `sheet` and `drawing` calls last saw,
    /// which its code session works with. The record takes them only with the conversation that
    /// saw them, so a save during a run never stores a version a crash would leave its
    /// conversation without; see [`seen_files`].
    seen: SeenFiles,
    /// The runtime serving the session, whose controls every save keeps; `None` leaves the
    /// stored controls as they are.
    hooks: Option<HookHandle>,
    /// The session's autopilot, whose engagement every save keeps; `None` leaves the stored
    /// engagement as it is.
    autopilot: Option<AutopilotHandle>,
    /// The session's queue, which every save keeps; `None` leaves the stored
    /// queue as it is.
    queue: Option<SessionQueue>,
    /// What a controller last asked every save to keep; `None` leaves the stored draft and
    /// unsent work as they are.
    client: Option<ClientState>,
    /// The model and reasoning a client that holds the model slot last committed, which every
    /// save keeps whether or not a run took them; empty leaves what the runs stored. The
    /// session's handle sets it as each commit arrives, so saves keep the picks' order.
    selection: Arc<ArcSwapOption<SessionModel>>,
    /// What the runtime serving the session holds live, which every save keeps; `None` leaves
    /// the stored permission mode, modes and peer controls as they are.
    live: Option<LiveMeta>,
    /// See [`TabRuntime::drops_empty`]. `None` from the moment something needs the row.
    drops_empty: Option<StoredMode>,
    /// Whether this store wrote the record since it opened, the only one an emptied session
    /// deletes.
    wrote: bool,
    /// The session's runs: an emptied record stays while one goes.
    cancels: Option<Arc<RunCancels>>,
    turn: OpenTurn,
    /// Where every save says whether the session stands in a revert.
    revert_pending: Option<Arc<RevertPending>>,
    /// What the session's running calls showed its clients before a save names it.
    live_media: LiveMedia,
    /// What the session's runs are held to, which knows the refusal an error quotes.
    space: Option<SpaceContext>,
}

/// The session's permission mode, the mode it is in and runs in, and its peer's controls, as
/// the runtime serving it holds them.
struct LiveMeta {
    permissions: Arc<PermissionManager>,
    mode_route: Arc<InteractiveModeRoute>,
    execution_mode: Arc<ArcSwap<AgentMode>>,
    peer: PeerSlot,
}

impl LiveMeta {
    fn keep(&self, meta: &mut SessionMeta) {
        meta.permission_mode = self.permissions.persisted_mode();
        if let Some(mode) = self.mode_route.mode.load().as_deref().and_then(stored_mode) {
            meta.mode = Some(mode);
        }
        meta.execution_mode = Some(if self.execution_mode.load().is_planning() {
            StoredMode::Plan
        } else {
            StoredMode::Build
        });
        if let Some(controls) = self.peer.controls() {
            meta.peer_controls = Some(controls);
        }
    }
}

impl SessionStore {
    /// The todo list the selected transcript last committed, read back across
    /// its compaction seams; see [`agent::stored_todos`].
    fn todos(&self) -> Option<Vec<TodoItem>> {
        let transcript = transcript_history_refs(self.session.messages(), self.history_head())
            .inspect_err(|error| warn!(%error, "failed to read the transcript for its todo list"))
            .ok()?;
        agent::stored_todos(transcript.into_iter(), |call_id| {
            self.session.tool_outputs().get(call_id).map(Arc::as_ref)
        })
    }

    /// Keeps in the record the workbook and drawing versions the conversation it stages saw.
    fn keep_seen(&mut self) {
        let head = self.history_head();
        let FileVersions { sheets, drawings } = self.seen.stored();
        let meta = &mut self.session.meta;
        meta.sheet_seen = StoredSeenVersions {
            head,
            versions: sheets,
        };
        meta.drawing_seen = StoredSeenVersions {
            head,
            versions: drawings,
        };
    }

    /// Takes the versions the selected transcript's `sheet` and `drawing` calls last saw, for the
    /// code session and the record alike.
    fn retrace_seen(&mut self) {
        let versions = retraced_files(&self.session, self.history_head());
        self.seen.replace(versions);
        self.keep_seen();
    }

    /// What the selected transcript's compactions replaced, which no request carries again.
    /// Empty when the transcript cannot be read, so a broken graph costs only the archive.
    fn archived(&self) -> Vec<HistoryItem> {
        let messages = self.session.messages();
        let head = self.history_head();
        let Ok(transcript) = transcript_history_refs(messages, head) else {
            return Vec::new();
        };
        let active = active_history_refs(messages, head).map_or(0, |items| items.len());
        let archived = transcript.len().saturating_sub(active);
        transcript.into_iter().take(archived).cloned().collect()
    }

    fn history_head(&self) -> Option<ItemId> {
        resolve_history_head(
            self.session.messages(),
            self.session.meta.history_head,
            self.session.meta.pending_revert.is_some(),
        )
    }

    fn open(
        session_id: SessionId,
        cwd: &str,
        model_spec: &str,
        lease: Arc<SessionLease>,
    ) -> Result<Self, caudra_storage::sessions::SessionError> {
        let dir = StateDir::resolve()?;
        Self::open_in_with_lease(dir, session_id, cwd, model_spec, lease)
    }

    #[cfg(test)]
    fn open_in(
        dir: StateDir,
        session_id: SessionId,
        cwd: &str,
        model_spec: &str,
    ) -> Result<Self, caudra_storage::sessions::SessionError> {
        let lease = Arc::new(SessionLease::acquire(&dir, session_id)?);
        let mut store = Self::open_in_with_lease(dir, session_id, cwd, model_spec, lease)?;
        if store.created {
            store.save()?;
        }
        Ok(store)
    }

    /// Opens the stored session, or makes a new one that nothing stores before
    /// it has [entered](Self::enter) its space.
    fn open_in_with_lease(
        dir: StateDir,
        session_id: SessionId,
        cwd: &str,
        model_spec: &str,
        lease: Arc<SessionLease>,
    ) -> Result<Self, caudra_storage::sessions::SessionError> {
        lease.validate(&dir, session_id)?;
        let opened = OpenedSession::timed(&dir, |walk| {
            open_stored_session_selective_with_cursor(session_id, &dir, walking_start_rows(walk))
                .map(|read| (read, ()))
        });
        match opened {
            Ok((opened, ())) => {
                let database = open_database(&dir);
                Ok(Self::adopted(opened, lease, database))
            }
            Err(caudra_storage::sessions::SessionError::Storage(
                caudra_storage::StorageError::NotFound(_),
            )) => {
                let mut session = StoredSession::new(model_spec, cwd);
                session.id = session_id;
                Ok(Self::from_session(dir, session, true, lease))
            }
            Err(error) => Err(error),
        }
    }

    fn adopted(
        opened: OpenedSession,
        lease: Arc<SessionLease>,
        database: Option<SessionDatabase>,
    ) -> Self {
        let OpenedSession {
            storage,
            session,
            cursor,
            unread,
            unfilled,
            walked,
        } = opened;
        let session_id = session.id;
        let store = Self::restored(storage, session, walked, false, lease, database, unread);
        store.writer.adopt_cursor(cursor);
        if unfilled {
            store.writer.backfill(session_id);
        }
        store
    }

    /// The store of `opened` where neither its write version nor its permission generation
    /// moved since it was read, else read again, as it is where they cannot be read.
    fn reread_if_changed(
        opened: OpenedSession,
        cwd: &str,
        model_spec: &str,
        lease: Arc<SessionLease>,
    ) -> Result<Self, SessionError> {
        let session_id = opened.session.id;
        lease.validate(&opened.storage, session_id)?;
        let read = opened
            .session
            .persisted_write_version()
            .map(|version| (version, opened.session.meta.permission_generation));
        let database = open_database(&opened.storage);
        match database
            .as_ref()
            .map(|database| database.record_versions(session_id))
        {
            Some(Ok(stored)) if stored == read => {
                info!(%session_id, load_ms = opened.unread.load_ms, "session store took the front end's read");
                return Ok(Self::adopted(opened, lease, database));
            }
            Some(Ok(stored)) => {
                warn!(%session_id, ?read, ?stored, "session written since its front end read it; reading it again");
            }
            Some(Err(error)) => {
                warn!(%session_id, %error, "session versions unreadable; reading the session again");
            }
            None => {}
        }
        Self::open_in_with_lease(opened.storage, session_id, cwd, model_spec, lease)
    }

    fn from_session(
        dir: StateDir,
        session: StoredSession,
        created: bool,
        lease: Arc<SessionLease>,
    ) -> Self {
        let database = open_database(&dir);
        let walked = walk_history(&session);
        Self::restored(
            dir,
            session,
            walked,
            created,
            lease,
            database,
            UnreadStreams::default(),
        )
    }

    /// `walked` is the walk of `session`'s history, and `unread` what reading `session` from the
    /// record learned of the subagent streams it left unread, and how long the read took. The
    /// tasks the conversation reaches stay unread until a continuation reads one in.
    fn restored(
        dir: StateDir,
        mut session: StoredSession,
        walked: HistoryWalk,
        created: bool,
        lease: Arc<SessionLease>,
        database: Option<SessionDatabase>,
        unread: UnreadStreams,
    ) -> Self {
        let started = Instant::now();
        session.meta.activity = Some(crate::recover_session_activity(&session));
        let head = resolve_history_head(
            session.messages(),
            session.meta.history_head,
            session.meta.pending_revert.is_some(),
        );
        let active_history = walked
            .and_then(|path| {
                let active = path.active(session.messages())?;
                Ok(active.into_iter().cloned().collect())
            })
            .unwrap_or_else(|error| {
                warn!(%error, "failed to resolve active history for subagent restoration");
                Vec::new()
            });
        let reachability_started = Instant::now();
        let tasks = ReachableTasks::with_unread(&active_history, &session, &unread.edges);
        let reachability_ms = reachability_started.elapsed().as_millis() as u64;
        let deferred: HashMap<_, _> = tasks
            .selected_streams(&session)
            .map(|(task_id, _)| {
                let task = DeferredTask {
                    spec: task_spec(&session, task_id).cloned(),
                    version_id: tasks.versions.get(task_id).cloned(),
                };
                (task_id.clone(), task)
            })
            .collect();
        let selected_versions = tasks
            .versions
            .iter()
            .filter(|(task_id, _)| !deferred.contains_key(*task_id))
            .map(|(task_id, version)| (task_id.clone(), version.clone()))
            .collect();
        info!(
            session_id = %session.id,
            reachable_ids = tasks.ids.len(),
            deferred_tasks = deferred.len(),
            resident_outputs = session.tool_outputs().len(),
            resident_streams = session.subagent_messages().len(),
            deferred_outputs = session.deferred_tool_output_count(),
            deferred_streams = session.deferred_stream_count(),
            projected_streams = unread.edges.len(),
            load_ms = unread.load_ms,
            reachability_ms,
            total_ms = started.elapsed().as_millis() as u64,
            "session store restored"
        );
        let subagent_history = SubagentHistoryStore::deferring(deferred, selected_versions);
        let persisted_subagent_history = subagent_history.snapshot();
        Self {
            writer: SessionWriter::shared(&dir),
            live_media: LiveMedia::new(dir.clone(), session.id),
            dir,
            lease,
            database: database.map(|database| Arc::new(StdMutex::new(database))),
            unacked: Vec::new(),
            failed: None,
            goal: GoalHandle::from_meta(&session.meta),
            seen: SeenFiles::restored(seen_files(&session, head)),
            session,
            created,
            subagent_history,
            persisted_subagent_history,
            projected_call_ids: unread.call_ids,
            hooks: None,
            autopilot: None,
            queue: None,
            client: None,
            selection: Arc::default(),
            live: None,
            drops_empty: None,
            wrote: false,
            cancels: None,
            turn: OpenTurn::default(),
            revert_pending: None,
            space: None,
        }
    }

    /// The session database, opened again if it was unavailable before.
    fn database(&mut self) -> Result<Arc<StdMutex<SessionDatabase>>, SessionError> {
        if self.database.is_none() {
            self.database = SessionDatabase::open(&self.dir)
                .map_err(|error| warn!(%error, "session database unavailable"))
                .ok()
                .map(|database| Arc::new(StdMutex::new(database)));
        }
        self.database
            .clone()
            .ok_or_else(|| StorageError::Io(io::Error::other(SESSION_DATABASE_UNAVAILABLE)).into())
    }

    /// Reads in what the record stores of `rows` that the session never read.
    fn hydrate(&mut self, rows: &SessionRows) -> Result<(), SessionError> {
        if self.session.is_fully_read() {
            return Ok(());
        }
        self.database()?
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .hydrate(&mut self.session, rows)
    }

    /// Tells the session's readers whether its record stands in a revert.
    fn publish_revert_pending(&self) {
        if let Some(pending) = &self.revert_pending {
            pending.set(self.session.meta.pending_revert.is_some());
        }
    }

    /// Queues the session as it stands now, with what the runtime keeps in
    /// its meta, behind every save submitted before it. What the write
    /// reports reaches the next [`Self::barrier`].
    fn submit(&mut self) -> Result<(), SessionError> {
        self.session.updated_at = caudra_storage::now_epoch();
        let meta = &mut self.session.meta;
        SessionRecord::keep_runtime(meta, &self.goal, self.hooks.as_ref());
        if let Some(autopilot) = &self.autopilot {
            meta.autopilot = autopilot.stored().map(Box::new);
        }
        if let Some(queue) = &self.queue {
            queue.save(meta);
        }
        if let Some(live) = &self.live {
            live.keep(meta);
        }
        if let Some(client) = &self.client {
            client.apply(meta);
        }
        self.publish_revert_pending();
        if let Some(SessionModel {
            model,
            thinking,
            fast,
        }) = self.selection.load_full().as_deref()
        {
            self.session.set_model(model.spec());
            self.session.meta.thinking = Some(thinking.clone().into());
            self.session.meta.fast = *fast;
        }
        let database = self.database()?;
        database
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .permission_snapshot(PermissionOwner::Conversation(self.session.id))
            .and_then(|snapshot| {
                if snapshot.revision.row_present {
                    snapshot.apply_to_meta(self.session.id, &mut self.session.meta)?;
                }
                Ok(())
            })
            .map_err(|error| StorageError::Io(io::Error::other(error)))?;
        self.settle_answered();
        if let Some(default_mode) = self.drops_empty
            && !session_has_content(&self.session, default_mode)
        {
            self.drop_empty();
            return Ok(());
        }
        self.wrote = true;
        self.unacked
            .push(self.writer.save_acked(Arc::new(self.session.clone())));
        self.write_goal_log();
        Ok(())
    }

    /// Writes nothing for a session with nothing in it, and deletes the record this store
    /// wrote once nothing runs, waits or was claimed: a prompt leaves the draft empty before
    /// its run takes it in, and the queue is empty from its claim until its run starts, and
    /// neither gap is an emptied session. The delete supersedes every save queued before it.
    fn drop_empty(&mut self) {
        let Some(queue) = self.queue.as_ref().filter(|_| self.wrote) else {
            return;
        };
        let sender = queue.sender();
        let dispatch = sender.lock_dispatch();
        let busy = !sender.is_empty()
            || sender.is_processing()
            || self
                .cancels
                .as_ref()
                .is_none_or(|cancels| cancels.current().is_some());
        drop(dispatch);
        if busy {
            return;
        }
        self.wrote = false;
        let (deleted, ack) = flume::bounded(1);
        self.writer.delete(self.session.id, move |result| {
            let _ = deleted.send(result);
        });
        self.unacked = vec![ack.into()];
    }

    /// Keeps the record from now on, whatever it holds: its permissions are published against
    /// the row, or its hooks bind to it.
    fn keep_record(&mut self) {
        self.drops_empty = None;
    }

    /// Keeps the first failure among the saves that answered, and drops them.
    fn settle_answered(&mut self) {
        let failed = &mut self.failed;
        self.unacked.retain(|ack| match answered(ack) {
            None => true,
            Some(result) => {
                if let Err(error) = result {
                    failed.get_or_insert(error);
                }
                false
            }
        });
    }

    /// Submits the session and covers every write since the last barrier:
    /// its acknowledgment fails if any of them failed, and waits for a whole
    /// writer pass, so the rows queued meanwhile are written too.
    fn barrier(&mut self) -> Barrier {
        let submitted = self.submit().err();
        self.settle_answered();
        self.writer.barrier(
            mem::take(&mut self.unacked),
            self.failed.take().or(submitted),
        )
    }

    /// Resolves once the record holds what the runtime just changed in it.
    async fn record_kept(&mut self) -> Result<(), SessionError> {
        self.barrier().acked().await
    }

    /// A barrier for a caller that cannot wait without blocking: opening a
    /// session, and publishing its permissions before its first run.
    fn save(&mut self) -> Result<(), SessionError> {
        smol::block_on(self.barrier().acked())
    }

    /// Queues what the goal journaled since the last write, in order, so a goal's end never
    /// lands before its start.
    /// Nothing is queued before the session's own record exists, which the next save
    /// writes. The log is a record, so a row that cannot be written is reported and the
    /// session carries on.
    fn write_goal_log(&mut self) {
        if !self.session.is_persisted() || !self.goal.has_unlogged() {
            return;
        }
        let history_len = self.autopilot_history_len();
        self.goal.take_log_into(|mut writes| {
            GoalLogWrite::stamp_batch(&mut writes, history_len);
            for write in writes {
                self.writer.record_goal_log(self.session.id, write);
            }
        });
    }

    fn permission_publication(
        &mut self,
    ) -> Result<Arc<SessionPermissionPublication>, PermissionEditError> {
        self.lease
            .validate(&self.dir, self.session.id)
            .map_err(|error| PermissionEditError::Storage(error.to_string()))?;
        self.keep_record();
        self.save()
            .map_err(|error| PermissionEditError::Storage(error.to_string()))?;
        self.stored_permission_publication()
    }

    /// [`Self::permission_publication`] for a session whose row is already stored.
    fn stored_permission_publication(
        &self,
    ) -> Result<Arc<SessionPermissionPublication>, PermissionEditError> {
        let database = self
            .database
            .as_ref()
            .ok_or_else(|| PermissionEditError::Storage(SESSION_DATABASE_UNAVAILABLE.into()))?;
        Ok(Arc::new(SessionPermissionPublication {
            database: Arc::clone(database),
            lease: Arc::clone(&self.lease),
        }))
    }

    fn sync_permissions(&mut self, permissions: &PermissionManager) {
        self.session.meta.permission_mode = permissions.persisted_mode();
    }

    /// Reopens the engagement the session stored, still engaged if it was, under `limits`.
    /// Every save keeps it from then on.
    fn restore_autopilot(&mut self, limits: AutopilotConfig) -> AutopilotHandle {
        let handle = if self.session.meta.autopilot.is_some() {
            let decisions = self.autopilot_decisions();
            AutopilotHandle::from_meta(&self.session.meta, decisions, Arc::new(SystemClock::new()))
        } else {
            AutopilotHandle::default()
        };
        handle.set_limits(limits);
        self.autopilot = Some(handle.clone());
        handle
    }

    fn autopilot_decisions(&mut self) -> Vec<StoredAutopilotDecision> {
        let session_id = self.session.id;
        self.database()
            .and_then(|database| {
                database
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .load_autopilot_decisions(session_id)
            })
            .unwrap_or_else(|error| {
                warn!(%error, %session_id, "autopilot decisions unreadable; resuming without them");
                Vec::new()
            })
    }

    /// The decision log is a record of what autopilot did, so the writer reports a decision
    /// it cannot write and the session carries on.
    fn record_autopilot_decision(&self, decision: StoredAutopilotDecision) {
        self.writer.record_autopilot(
            self.session.id,
            AutopilotWrite::Decision(Box::new(decision)),
        );
    }

    fn settle_autopilot_decision(&self, seq: u32, outcome: &DecisionOutcome) {
        self.writer.record_autopilot(
            self.session.id,
            AutopilotWrite::Settle {
                seq: u64::from(seq),
                outcome: outcome.clone(),
            },
        );
    }

    fn begin_autopilot_engagement(&self, engagement: u32, goal: Option<String>) {
        let Some(autopilot) = &self.autopilot else {
            return;
        };
        let stored = autopilot.stored();
        let row = StoredAutopilotEngagement {
            engagement,
            engaged_at_ms: stored
                .as_ref()
                .and_then(|stored| stored.engaged_at_ms)
                .unwrap_or_else(|| autopilot.now_ms()),
            engaged_history_len: self.autopilot_history_len(),
            goal,
            owns_goal: stored.is_some_and(|stored| stored.owns_goal),
            ended_at_ms: None,
            ended_history_len: None,
            end: None,
            continuations: 0,
            cost_usd: 0.0,
            subscription_cost_usd: 0.0,
            elapsed_ms: 0,
            retries: 0,
        };
        self.writer
            .record_autopilot(self.session.id, AutopilotWrite::Engaged(row));
    }

    fn end_autopilot_engagement(
        &self,
        engagement: u32,
        end: &AutopilotEnd,
        spend: &EngagementSpend,
    ) {
        let Some(autopilot) = &self.autopilot else {
            return;
        };
        let ended_at_ms = autopilot.now_ms();
        let row = StoredAutopilotEngagement {
            engagement,
            engaged_at_ms: ended_at_ms,
            engaged_history_len: 0,
            goal: None,
            owns_goal: false,
            ended_at_ms: Some(ended_at_ms),
            ended_history_len: Some(self.autopilot_history_len()),
            end: Some(end.clone()),
            continuations: spend.continuations,
            cost_usd: spend.cost_usd,
            subscription_cost_usd: spend.subscription_cost_usd,
            elapsed_ms: spend.elapsed_ms,
            retries: spend.retries,
        };
        self.writer
            .record_autopilot(self.session.id, AutopilotWrite::Ended(row));
    }

    /// History items the session holds, counted as a decision's or a goal check's row counts
    /// them. The snapshot autopilot last saw is newer during a run, and the stored transcript
    /// is newer between engagements, so the larger of the two is the nearer.
    fn autopilot_history_len(&self) -> usize {
        let messages = self.session.messages();
        let head = resolve_history_head(
            messages,
            self.session.meta.history_head,
            self.session.meta.pending_revert.is_some(),
        );
        let stored = transcript_history_refs(messages, head).map_or(0, |items| items.len());
        self.autopilot
            .as_ref()
            .and_then(AutopilotHandle::snapshot)
            .map_or(stored, |snapshot| snapshot.history_len.max(stored))
    }

    /// Kept for display alone, so the writer reports a row it cannot write and the session
    /// carries on.
    fn record_engine_decision(&self, note: &DecisionNote, agent: Option<String>) {
        let at_ms = u64::try_from(SystemClock::new().now_ms()).unwrap_or_default();
        self.writer
            .record_engine_decision(self.session.id, note.stored(at_ms, agent));
    }

    /// Kept so a restore draws the row again, which the writer reports if it cannot write.
    fn record_provider_account_switch(&self, event: &AgentEvent) {
        let at_ms = u64::try_from(SystemClock::new().now_ms()).unwrap_or_default();
        if let Some(switch) =
            provider_account_switch_record(event, at_ms, self.autopilot_history_len())
        {
            self.writer
                .record_provider_account_switch(self.session.id, switch);
        }
    }

    /// What `event` adds to the spend, tool and cache ledgers, as the TUI
    /// records it for the sessions it runs.
    fn record_ledgers(&self, event: &AgentEvent) {
        let event = ledgered(event);
        let cwd = &self.session.cwd;
        if let Some(turn) = turn_usage(event, cwd) {
            self.writer.record_usage(turn);
        }
        match event {
            AgentEvent::ToolDone(done) if self.counted(done) => {}
            AgentEvent::ToolDone(done) => {
                for call in tool_calls(done, cwd) {
                    self.writer.record_tool_call(call);
                }
            }
            AgentEvent::CacheWarmEpisode(episode) => {
                self.writer
                    .record_cache_warm(WarmingWrite::Episode(episode.clone()));
            }
            AgentEvent::CacheHitSamples(samples) => {
                self.writer
                    .record_cache_warm(WarmingWrite::Samples(samples.clone()));
            }
            AgentEvent::TokenCalibration(calibration) => {
                self.writer.record_calibration(calibration.clone());
            }
            _ => {}
        }
    }

    /// A plan write the session already holds was counted when it first arrived.
    fn counted(&self, done: &ToolDoneEvent) -> bool {
        &*done.tool == plan::NAME && self.session.has_tool_output(&done.id)
    }

    /// Folds what `envelope` spent, the context its main chat now takes and the calls it
    /// finished into the session's own totals, as the TUI folds them for `/usage` and `/tools`,
    /// with what they used and were refused. `true` when any of them moved.
    fn fold_usage(&mut self, envelope: &Envelope) -> bool {
        let event = ledgered(&envelope.event);
        match event {
            AgentEvent::ToolDone(done) if self.counted(done) => false,
            AgentEvent::ToolDone(done) => {
                let calls = tool_calls(done, &self.session.cwd);
                for call in &calls {
                    file_tool_call(&mut self.session, call);
                }
                file_uses(&mut self.session, done);
                !calls.is_empty()
            }
            AgentEvent::Error { message } => {
                let refusal = self
                    .space
                    .as_ref()
                    .and_then(|space| space.refusal_in(message));
                let Some(refusal) = refusal else {
                    return false;
                };
                let before = self.session.revision();
                file_refusal(&mut self.session, &refusal);
                self.session.revision() != before
            }
            AgentEvent::TurnComplete(_)
            | AgentEvent::ModelUsage { .. }
            | AgentEvent::SessionTitle { .. } => {
                let Some(spend) = Spend::of(event) else {
                    return false;
                };
                spend.file_in(&mut self.session);
                self.session.token_usage += spend.usage;
                if let AgentEvent::TurnComplete(turn) = event
                    && envelope.subagent.is_none()
                {
                    self.session.meta.context_size = turn.context_used();
                }
                true
            }
            _ => false,
        }
    }

    /// Stores the session under the space it works in, unless it is stored
    /// under one already.
    fn enter(&mut self, space: &SpaceContext) {
        self.session.set_space(Some(space.held().space()));
        self.space = Some(space.clone());
    }

    fn set_system_prompt_profile(&mut self, name: Option<&str>) {
        if let Some(name) = name {
            self.session.meta.system_prompt_profile = Some(name.to_owned());
        }
    }

    fn set_mode(&mut self, mode: &AgentMode) {
        if let Some(mode) = stored_mode(mode) {
            self.session.meta.mode = Some(mode);
        }
    }

    /// The reasoning a turn ran with, as asked rather than as snapped, so a
    /// resume reopens on the level the user chose.
    fn set_reasoning(&mut self, thinking: &ThinkingConfig, fast: bool) {
        self.session.meta.thinking = Some(thinking.clone().into());
        self.session.meta.fast = fast;
    }

    fn bind_plan(&mut self, plan: PlanTarget) {
        bind_plan(&mut self.session.meta, plan);
    }

    fn verify_start_version(
        &self,
        expected_write_version: Option<i64>,
    ) -> Result<(), caudra_storage::sessions::SessionError> {
        let actual = self.session.persisted_write_version();
        match (expected_write_version, actual, self.created) {
            (Some(expected), Some(actual), _) if expected == actual => Ok(()),
            (Some(expected), actual, _) => Err(
                caudra_storage::sessions::SessionError::ConcurrentSessionWriter {
                    id: self.session.id,
                    expected,
                    actual: actual.unwrap_or(-1),
                },
            ),
            (None, _, true) => Ok(()),
            (None, _, false) => Err(caudra_storage::sessions::SessionError::AlreadyExists {
                id: self.session.id,
            }),
        }
    }

    /// Records the main run as open, so a session reopened with it still set
    /// knows the run was cut off.
    fn open_run(&mut self, resumed: bool) -> Barrier {
        let meta = &mut self.session.meta;
        meta.open_run = Some(StoredOpenRun::start(
            meta.open_run.as_ref(),
            resumed,
            SystemClock::new().now_ms(),
        ));
        self.barrier()
    }

    /// A run that ended on its own leaves nothing to resume; one a shutdown
    /// cut off stays open for the next start.
    fn settle_open_run(&mut self, shutting_down: bool) {
        let meta = &mut self.session.meta;
        if shutting_down && let Some(run) = &mut meta.open_run {
            run.shut_down_at = Some(SystemClock::new().now_ms());
        }
        meta.open_run = StoredOpenRun::settle(meta.open_run.take());
    }

    #[cfg(test)]
    fn record_turn(
        &mut self,
        history: &History,
        model_spec: String,
        permissions: &PermissionManager,
    ) -> Result<(), SessionError> {
        smol::block_on(self.stage_turn(history, model_spec, permissions)?.acked())
    }

    /// Merges what the run left in `history` and the subagents' histories,
    /// and covers it with a barrier. The run's results are its turns' from
    /// here, so their live grants go. Saves submitted during the run carry
    /// no transcript: storage holds a run only once this barrier answers,
    /// which is what an ACP replay's [`SavedRun`] fence promises.
    fn stage_turn(
        &mut self,
        history: &History,
        model_spec: String,
        permissions: &PermissionManager,
    ) -> Result<Barrier, SessionError> {
        self.stage(history, None, model_spec, permissions)?;
        let barrier = self.barrier();
        self.live_media.stored();
        Ok(barrier)
    }

    /// Merges what the run left in `history` and the subagents' histories
    /// into the record, with `pending` as the revert it stands in and no
    /// save queued yet.
    fn stage(
        &mut self,
        history: &History,
        pending: Option<PendingConversationRevert>,
        model_spec: String,
        permissions: &PermissionManager,
    ) -> Result<(), SessionError> {
        let merge = SessionRecord::new(&self.session)
            .merge(history.snapshot(), None)
            .map_err(|error| {
                warn!(%error, "refusing to persist invalid history graph");
                SessionError::CorruptDatabaseValue {
                    field: "history",
                    reason: error.to_string(),
                }
            })?;
        if let Some(merge) = merge {
            merge.apply(&mut self.session, history.snapshot());
        }
        self.session
            .set_conversation_state(history.item_head(), pending);
        self.keep_seen();
        self.session.set_model(model_spec);
        let snapshot = self.subagent_history.snapshot();
        if snapshot.revision() != self.persisted_subagent_history.revision() {
            let persisted = self.persisted_subagent_history.records();
            let (respecified, rewritten): (Vec<_>, Vec<_>) = snapshot
                .records()
                .iter()
                .filter(|(task_id, record)| {
                    !persisted
                        .get(*task_id)
                        .is_some_and(|persisted| Arc::ptr_eq(persisted, record))
                })
                .partition(|(task_id, record)| {
                    persisted.get(*task_id).is_some_and(|persisted| {
                        Arc::ptr_eq(persisted.messages(), record.messages())
                            && persisted.version_id() == record.version_id()
                    })
                });
            let retargeted: Vec<_> = snapshot
                .deferred()
                .iter()
                .filter_map(|(task_id, task)| {
                    let spec = task.spec()?;
                    (task_spec(&self.session, task_id) != Some(spec)).then_some((task_id, spec))
                })
                .collect();
            let versioned = respecified
                .iter()
                .chain(&rewritten)
                .filter(|(task_id, record)| {
                    record
                        .version_id()
                        .is_some_and(|version| version != task_id.as_str())
                });
            self.hydrate(&SessionRows {
                calls: Vec::new(),
                streams: versioned
                    .map(|(task_id, _)| *task_id)
                    .chain(retargeted.iter().map(|(task_id, _)| *task_id))
                    .cloned()
                    .collect(),
            })?;
            for (task_id, record) in respecified {
                let stream = record.version_id().unwrap_or(task_id);
                let kept = self
                    .session
                    .subagent_messages()
                    .get(stream)
                    .cloned()
                    .unwrap_or_default();
                keep_task_spec(&mut self.session, task_id, record.spec(), &kept);
            }
            for (task_id, record) in rewritten {
                record_subagent_history(
                    &mut self.session,
                    task_id,
                    record.version_id().unwrap_or(task_id),
                    record.messages(),
                    record.spec(),
                );
            }
            for (task_id, spec) in retargeted {
                keep_task_spec(&mut self.session, task_id, Some(spec), &[]);
            }
        }
        self.sync_permissions(permissions);
        self.session.update_title_if_default();
        self.persisted_subagent_history = snapshot;
        Ok(())
    }

    /// Reads in the stored history of `task_id`, a task the store opened without it, and
    /// installs it in the store and as already saved. A task that no longer waits to be read in
    /// needs nothing.
    fn load_task_history(&mut self, task_id: &str) -> Result<(), TaskHistoryError> {
        let Some(task) = self.subagent_history.deferred(task_id) else {
            return Ok(());
        };
        let stream = task.stream(task_id).to_owned();
        self.hydrate(&SessionRows {
            calls: Vec::new(),
            streams: vec![stream.clone()],
        })
        .map_err(|error| match error {
            SessionError::StaleUnreadRows { .. } => TaskHistoryError::Stale {
                task_id: task_id.to_owned(),
            },
            error => TaskHistoryError::Storage {
                task_id: task_id.to_owned(),
                error: Box::new(error),
            },
        })?;
        let items = self
            .session
            .subagent_messages()
            .get(&stream)
            .ok_or_else(|| TaskHistoryError::Missing {
                task_id: task_id.to_owned(),
                stream: stream.clone(),
            })?;
        let history = History::restored(items.as_ref().clone()).map_err(|error| {
            TaskHistoryError::Invalid {
                task_id: task_id.to_owned(),
                error: Box::new(error),
            }
        })?;
        let Some(installed) =
            self.subagent_history
                .install(task_id, &stream, Arc::new(history.into_vec()))
        else {
            return Ok(());
        };
        let stored_spec = task_spec(&self.session, task_id);
        let saved = if installed.spec() == stored_spec {
            installed
        } else {
            Arc::new(SubagentHistoryRecord {
                spec: stored_spec.cloned(),
                ..SubagentHistoryRecord::clone(&installed)
            })
        };
        self.persisted_subagent_history
            .adopt(task_id.to_owned(), saved);
        Ok(())
    }

    /// The task records with the histories of `task_ids` read in, for the recovery of results
    /// a load found lost. A history that cannot be read leaves its task unrecovered.
    fn recovery_histories(&mut self, task_ids: &HashSet<String>) -> SubagentHistorySnapshot {
        for task_id in task_ids {
            if let Err(error) = self.load_task_history(task_id) {
                warn!(%task_id, %error, "could not read a task's history to recover its result");
            }
        }
        self.subagent_history.snapshot()
    }

    /// [`Self::stage_turn`] for a run `saved` fences: it learns the run is on
    /// its way before the save is queued.
    fn stage_run(
        &mut self,
        saved: &SavedRun,
        history: &History,
        model_spec: String,
        permissions: &PermissionManager,
    ) -> Result<(StoringRun, Barrier), SessionError> {
        let storing = saved.begin();
        Ok((storing, self.stage_turn(history, model_spec, permissions)?))
    }

    /// Takes the conversation back to before the prompt committed as
    /// `message`, as the TUI's rewind does: the history returned starts
    /// again from there, and what came after stays stored, so the TUI can
    /// still undo the rewind until the next turn.
    async fn rewind_before(
        &mut self,
        history: &History,
        message: Option<MessageId>,
        saving: Saving<'_>,
    ) -> Result<(BeforePrompt, History, RestoreReport), RewindError> {
        let message = message
            .or_else(|| last_prompt(history.active_items()))
            .ok_or(RewindError::NoPrompt)?;
        let before = before_prompt(history.active_items(), message)
            .ok_or(RewindError::UnknownPrompt(message))?;
        let kept_revert = self.session.meta.pending_revert.as_ref();
        let pending = PendingConversationRevert {
            original_head: kept_revert.map_or(history.item_head(), |pending| pending.original_head),
            target_head: before.head,
            file_status: kept_revert.and_then(|pending| pending.file_status.clone()),
        };
        let rewound = self
            .restore_at(before.head, Some(pending.clone()), saving)
            .await?;
        let moved = ConversationMove {
            head: before.head,
            pending: Some(pending),
            draft: Some((before.text.clone(), before.images.clone())),
        };
        let report = self.restore_report(None, false, Some(moved));
        Ok((before, rewound, report))
    }

    /// [`Self::restore`] of the stored conversation at `head`, with `pending`
    /// as the revert it stands in.
    async fn restore_at(
        &mut self,
        head: Option<ItemId>,
        pending: Option<PendingConversationRevert>,
        saving: Saving<'_>,
    ) -> Result<History, RewindError> {
        let history = History::restored(active_history_items(self.session.messages(), head)?)?;
        let rewrite_generation = self.session.meta.rewrite_generation;
        Ok(self
            .restore(history, rewrite_generation, pending, saving)
            .await?)
    }

    /// Makes `history` the stored conversation, in `rewrite_generation`,
    /// with `pending` as the revert it stands in, and returns it with its
    /// archive and the todo list it last committed. The workbook and drawing
    /// versions become the ones it saw. On failure the record and the
    /// versions stay as they were.
    async fn restore(
        &mut self,
        history: History,
        rewrite_generation: u64,
        pending: Option<PendingConversationRevert>,
        saving: Saving<'_>,
    ) -> Result<History, SessionError> {
        self.live_media.clear();
        let history = history.with_rewrite_generation(rewrite_generation);
        let previous = (
            self.session.clone(),
            self.persisted_subagent_history.clone(),
        );
        let seen = self.seen.stored();
        self.session.meta.rewrite_generation = rewrite_generation;
        let staged = self
            .stage(&history, pending, saving.model_spec, saving.permissions)
            .and_then(|()| {
                let calls = transcript_calls(&self.session, self.history_head(), |_| true);
                self.hydrate(&SessionRows {
                    calls,
                    streams: Vec::new(),
                })
            });
        let saved = match staged {
            Ok(()) => {
                self.retrace_seen();
                self.barrier().acked().await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = saved {
            (self.session, self.persisted_subagent_history) = previous;
            self.seen.replace(seen);
            self.publish_revert_pending();
            return Err(error);
        }
        Ok(history
            .with_archived(self.archived())
            .with_todos(self.todos())
            .with_rewrite_generation(self.session.meta.rewrite_generation))
    }

    /// Moves the session's record to the local directory `cwd`, covering the change records
    /// kept there, and resolves once stored. On failure the record stays where it was.
    async fn move_local(
        &mut self,
        cwd: &Path,
        stores: &ChangeStores,
        snapshots: &SnapshotsConfig,
    ) -> Result<SessionChanges, SessionError> {
        let previous = self.session.clone();
        self.session.set_cwd(cwd.to_string_lossy().into_owned());
        let moved = SessionChanges::open(&mut self.session, stores, snapshots);
        match self.record_kept().await {
            Ok(()) => Ok(moved),
            Err(error) => {
                self.session = previous;
                Err(error)
            }
        }
    }

    /// Saves `name` as the session's system prompt profile. On failure the
    /// record stays as it was.
    async fn save_profile(&mut self, name: &str) -> Result<(), SessionError> {
        let previous = self.session.meta.system_prompt_profile.clone();
        self.set_system_prompt_profile(Some(name));
        let saved = self.barrier().acked().await;
        if saved.is_err() {
            self.session.meta.system_prompt_profile = previous;
        }
        saved
    }

    /// Saves what a file revert or unrevert left in the session. The files
    /// moved whatever the save does, so a failure is only logged; the next
    /// save carries the session again.
    async fn save_file_state(&mut self) {
        if let Err(error) = self.barrier().acked().await {
            warn!(%error, "files were reverted, but saving the session failed");
        }
    }

    /// Reverts the conversation, its files or both to `at` through the
    /// session's change engine, then restores the conversation where it
    /// goes.
    async fn revert(
        &mut self,
        changes: &mut SessionChanges,
        config: &SnapshotsConfig,
        at: &HistoryAnchor,
        mode: RestoreMode,
        saving: Saving<'_>,
    ) -> Result<Reverted, RewindError> {
        let step = changes
            .revert_session(&mut self.session, at, mode, config)
            .await;
        self.finish_restore(step, saving).await
    }

    /// Undoes the session's pending revert: its files first, then the
    /// conversation, which stays when the files cannot follow.
    async fn unrevert(
        &mut self,
        changes: &mut SessionChanges,
        saving: Saving<'_>,
    ) -> Result<Reverted, RewindError> {
        let step = changes.unrevert_session(&mut self.session).await;
        self.finish_restore(step, saving).await
    }

    /// Saves what `step` moved and restores the conversation it moves.
    async fn finish_restore(
        &mut self,
        step: RestoreStep,
        saving: Saving<'_>,
    ) -> Result<Reverted, RewindError> {
        let RestoreStep {
            outcome,
            notice,
            files_moved,
            conversation,
        } = step;
        if files_moved {
            self.save_file_state().await;
        }
        if let Some(notice) = &notice {
            info!(%notice, ?outcome, "revert answered");
        }
        let restored = match &conversation {
            Some(moved) => Some(
                self.restore_at(moved.head, moved.pending.clone(), saving)
                    .await?,
            ),
            None => None,
        };
        let report = self.restore_report(notice, files_moved, conversation);
        Ok((outcome, restored, report))
    }

    /// What the restore just stored left the conversation at, for the tab that asked for it.
    fn restore_report(
        &self,
        notice: Option<String>,
        files_moved: bool,
        conversation: Option<ConversationMove>,
    ) -> RestoreReport {
        RestoreReport {
            notice,
            files_moved,
            history_head: self.session.meta.history_head,
            pending_revert: self.session.meta.pending_revert.clone(),
            conversation,
        }
    }

    /// A cancelled turn never delivers the `ToolDone` that resolves a running
    /// task, so its children would persist as `Unknown` forever. Mirrors the
    /// TUI, which kills unfinished subagents on cancel.
    fn kill_unfinished_subagents(&mut self) {
        let mut subagents = self.session.subagents().to_vec();
        let mut killed = false;
        for subagent in &mut subagents {
            if subagent.outcome == StoredSubagentOutcome::Unknown {
                subagent.outcome = StoredSubagentOutcome::Killed;
                killed = true;
            }
        }
        if killed {
            self.session.set_subagents(subagents);
        }
    }

    /// A title the model proposed that the session kept none of, since its
    /// user named it, goes on as no title, so no client shows it.
    fn withhold_untaken_title(&self, event: &mut AgentEvent) {
        if let AgentEvent::SessionTitle { title, .. } = event
            && title
                .as_deref()
                .is_some_and(|title| title != self.session.title)
        {
            *title = None;
        }
    }

    /// Takes what `envelope` changes in the session and submits it, without
    /// waiting for the write: its failure reaches the next barrier. The error
    /// returned here is one the save could not even be queued for. The media a
    /// running call shows the session's clients is granted to them before they
    /// see it, and a settled call's grant gives way to its result's once the
    /// result's save is queued.
    fn record_event(&mut self, envelope: &Envelope) -> Result<(), SessionError> {
        let recorded = self.record(envelope);
        self.live_media.observe(envelope);
        recorded
    }

    fn record(&mut self, envelope: &Envelope) -> Result<(), SessionError> {
        self.hydrate(&event_rows(&envelope.event))?;
        self.write_goal_log();
        self.record_ledgers(&envelope.event);
        let folded = self.fold_usage(envelope);
        record_tool_call(&envelope.event, || &mut self.session);
        self.turn.record(envelope, || &mut self.session);
        match &envelope.event {
            AgentEvent::UserExchangeAdmitted { group_id } if envelope.subagent.is_none() => {
                self.session
                    .meta
                    .activity
                    .get_or_insert_with(Default::default)
                    .record_user_exchange(*group_id);
            }
            AgentEvent::TurnComplete(turn)
                if turn.purpose == LedgerPurpose::Chat && !turn.interrupted =>
            {
                self.session
                    .meta
                    .activity
                    .get_or_insert_with(Default::default)
                    .record_model_turn(envelope.subagent.is_some());
            }
            AgentEvent::SessionTitle {
                title: Some(title), ..
            } => {
                self.session.set_title_if_auto(title.clone());
            }
            AgentEvent::Unrecorded { gap, .. } => {
                self.session.meta.push_unrecorded(gap.clone());
            }
            AgentEvent::ToolDone(done) => {
                let plan_written = self
                    .session
                    .meta
                    .plan_path
                    .as_deref()
                    .is_some_and(|path| done.wrote_to(Path::new(path)));
                self.session.meta.plan_written |= plan_written;
                self.session
                    .insert_tool_output(done.id.clone(), done.output.clone());
                let mut subagents = self.session.subagents().to_vec();
                if let Some(subagent) = subagents.iter_mut().find(|subagent| {
                    subagent.parent_tool_use_id.as_deref() == Some(done.id.as_str())
                        && subagent.outcome == StoredSubagentOutcome::Unknown
                }) {
                    subagent.outcome = if done.is_error {
                        StoredSubagentOutcome::Error
                    } else {
                        StoredSubagentOutcome::Done
                    };
                    self.session.set_subagents(subagents);
                }
            }
            AgentEvent::SubagentHistory {
                task_id,
                parent_tool_use_id,
                root_tool_use_id,
                name,
                model,
                messages,
                spec,
            } => {
                record_subagent_history(
                    &mut self.session,
                    task_id,
                    parent_tool_use_id,
                    messages,
                    spec.as_ref(),
                );
                let mut subagents = self.session.subagents().to_vec();
                if let Some(stored) = subagents
                    .iter_mut()
                    .find(|stored| stored.tool_use_id == *task_id)
                {
                    stored.parent_tool_use_id = Some(parent_tool_use_id.clone());
                    stored.root_tool_use_id = Some(root_tool_use_id.clone());
                    stored.name.clone_from(name);
                    stored.model = Some(model.clone());
                    stored.outcome = StoredSubagentOutcome::Unknown;
                } else {
                    subagents.push(StoredSubagent {
                        tool_use_id: task_id.clone(),
                        parent_tool_use_id: Some(parent_tool_use_id.clone()),
                        root_tool_use_id: Some(root_tool_use_id.clone()),
                        name: name.clone(),
                        model: Some(model.clone()),
                        thinking: None,
                        fast: false,
                        outcome: StoredSubagentOutcome::Unknown,
                    });
                }
                self.session.set_subagents(subagents);
            }
            AgentEvent::Autopilot(AutopilotEvent::Decided(decision)) => {
                self.record_autopilot_decision((**decision).clone().into());
                return Ok(());
            }
            AgentEvent::Autopilot(AutopilotEvent::StoodDown(stood_down)) => {
                self.record_autopilot_decision((**stood_down).clone().into());
                return Ok(());
            }
            AgentEvent::Autopilot(AutopilotEvent::Settled { seq, outcome }) => {
                self.settle_autopilot_decision(*seq, outcome);
                return Ok(());
            }
            AgentEvent::Decision(note) => {
                let agent = envelope.subagent.as_ref().map(|info| info.task_id.clone());
                self.record_engine_decision(note, agent);
                return Ok(());
            }
            AgentEvent::DecisionPending(_) | AgentEvent::DecisionSettled(_) => return Ok(()),
            AgentEvent::ProviderAccountRouted {
                switch: Some(_), ..
            }
            | AgentEvent::ModelRerouted(_)
                if envelope.subagent.is_none() && envelope.task.is_none() =>
            {
                // The switch's row references the session's, which goes ahead of it.
                self.submit()?;
                self.record_provider_account_switch(&envelope.event);
                return Ok(());
            }
            AgentEvent::Autopilot(AutopilotEvent::Engaged { engagement, goal })
                if self.autopilot.is_some() =>
            {
                // The engagement's row references the session's, which a tab that never ran has
                // not stored: its save goes ahead of the row so the writer stores it first.
                self.submit()?;
                self.begin_autopilot_engagement(*engagement, goal.clone());
                return Ok(());
            }
            AgentEvent::Autopilot(AutopilotEvent::Ended {
                reason,
                engagement,
                spend,
            }) if self.autopilot.is_some() => {
                self.end_autopilot_engagement(*engagement, reason, spend);
            }
            _ if folded => {}
            _ => return Ok(()),
        }
        self.submit()
    }
}

/// What the ledgers read of `event`: a call that a side question finished is one of the
/// session's.
fn ledgered(event: &AgentEvent) -> &AgentEvent {
    match carried(event) {
        done @ AgentEvent::ToolDone(_) => done,
        _ => event,
    }
}

/// What the record must have read in before `event` changes it: the record of the call it
/// tells of, or the stored history of the task whose new version it stores.
fn event_rows(event: &AgentEvent) -> SessionRows {
    let call = match event {
        AgentEvent::ToolStart(start) => Some(&start.id),
        AgentEvent::ToolDone(done) => Some(&done.id),
        AgentEvent::ToolAdopted { id, .. } | AgentEvent::ToolAbandoned { id, .. } => Some(id),
        _ => None,
    };
    let stream = match event {
        AgentEvent::SubagentHistory {
            task_id,
            parent_tool_use_id,
            ..
        } if parent_tool_use_id != task_id => Some(task_id),
        _ => None,
    };
    SessionRows {
        calls: call.into_iter().cloned().collect(),
        streams: stream.into_iter().cloned().collect(),
    }
}

/// The stored rows a session store reads in to start: the outputs of the tasks its active
/// history reaches, of the calls the active history makes, not those its compactions retained,
/// and of the transcript's calls that may have set the todo list, and of those that may have
/// seen a file when the file versions its record keeps were not taken at its head and must be
/// retraced. The tasks' histories stay unread: only the edges that reach further tasks are
/// projected from them.
fn start_rows(
    session: &StoredSession,
    walked: &HistoryWalk,
    unread: &UnreadEdges,
) -> ProjectedRows {
    let head = resolve_history_head(
        session.messages(),
        session.meta.history_head,
        session.meta.pending_revert.is_some(),
    );
    let messages = session.messages();
    let active: Vec<HistoryItem> = walked
        .as_ref()
        .ok()
        .and_then(|path| path.active(messages).ok())
        .map_or_else(Vec::new, |active| active.into_iter().cloned().collect());
    let tasks = ReachableTasks::with_unread(&active, session, unread);
    let retrace = [&session.meta.sheet_seen, &session.meta.drawing_seen]
        .iter()
        .any(|seen| seen.head != head);
    let mut calls = all_tool_call_ids(&active);
    calls.extend(tasks.ids.iter().cloned());
    let transcript = walked
        .as_ref()
        .map_or_else(|_| Vec::new(), |path| path.items(messages));
    calls.extend(calls_named(transcript, |name| {
        name == TODOWRITE_TOOL_NAME
            || name == BATCH_TOOL_NAME
            || (retrace && FILE_VERSION_TOOLS.contains(&name))
    }));
    ProjectedRows {
        rows: SessionRows {
            calls: calls.into_iter().collect(),
            streams: Vec::new(),
        },
        projected: tasks.ids.into_iter().collect(),
    }
}

/// [`start_rows`] of each session a read projects, keeping the walk of its history in `walk`
/// for what reads the session after. A read that retries keeps the walk of the session it
/// answers, which it projects last.
fn walking_start_rows(
    walk: &Cell<Option<HistoryWalk>>,
) -> impl Fn(&StoredSession, &UnreadEdges) -> ProjectedRows + '_ {
    move |session, unread| {
        let walked = walk_history(session);
        let rows = start_rows(session, &walked, unread);
        walk.set(Some(walked));
        rows
    }
}

/// A stored session's history walked once from the head it selects: its transcript, with the
/// active history at its end.
pub type HistoryWalk = Result<TranscriptPath, HistoryProjectionError>;

/// Walks the history of `session` from the head it selects.
pub fn walk_history(session: &StoredSession) -> HistoryWalk {
    let head = resolve_history_head(
        session.messages(),
        session.meta.history_head,
        session.meta.pending_revert.is_some(),
    );
    transcript_history_path(session.messages(), head)
}

/// The spec `session` stores for task `task_id`, none for a stream that only holds a version.
fn task_spec<'a>(session: &'a StoredSession, task_id: &str) -> Option<&'a SubagentTaskSpec> {
    session
        .subagent_task_specs()
        .get(task_id)
        .filter(|spec| !spec.is_version())
}

/// The calls of `session`'s transcript at `head` whose tool names `wanted` takes, none when
/// the transcript cannot be read.
fn transcript_calls(
    session: &StoredSession,
    head: Option<ItemId>,
    wanted: impl Fn(&str) -> bool,
) -> Vec<String> {
    transcript_history_refs(session.messages(), head)
        .map(|transcript| calls_named(transcript, wanted))
        .unwrap_or_default()
}

/// The calls of `items` whose tool names `wanted` takes.
fn calls_named<'a>(
    items: impl IntoIterator<Item = &'a HistoryItem>,
    wanted: impl Fn(&str) -> bool,
) -> Vec<String> {
    items
        .into_iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::ToolCall { call_id, name, .. } if wanted(name) => {
                Some(call_id.clone())
            }
            _ => None,
        })
        .collect()
}

/// The workbook and drawing versions `session`'s conversation at `head` had seen: for each kind,
/// the ones its record keeps when they were taken there, else the ones its transcript's calls
/// left. A conversation moved without its versions, or a fork's, which keeps none, goes by its
/// calls alone, so it hears again of a change a turn's start reported after its file's last call.
fn seen_files(session: &StoredSession, head: Option<ItemId>) -> FileVersions {
    let taken_at_head =
        |stored: &StoredSeenVersions| (stored.head == head).then(|| stored.versions.clone());
    let meta = &session.meta;
    match (
        taken_at_head(&meta.sheet_seen),
        taken_at_head(&meta.drawing_seen),
    ) {
        (Some(sheets), Some(drawings)) => FileVersions { sheets, drawings },
        (sheets, drawings) => {
            let retraced = retraced_files(session, head);
            FileVersions {
                sheets: sheets.unwrap_or(retraced.sheets),
                drawings: drawings.unwrap_or(retraced.drawings),
            }
        }
    }
}

/// What the `sheet` and `drawing` calls of `session`'s transcript at `head` last saw of each
/// file; see [`versions::retraced`]. Empty when the transcript cannot be read.
fn retraced_files(session: &StoredSession, head: Option<ItemId>) -> FileVersions {
    transcript_history_refs(session.messages(), head)
        .map(|transcript| {
            versions::retraced(transcript, |call_id| {
                session.tool_outputs().get(call_id).map(Arc::as_ref)
            })
        })
        .unwrap_or_else(|error| {
            warn!(%error, "failed to read the transcript for its file versions");
            FileVersions::default()
        })
}

/// Settles the fence on run `run_id` once its barrier answers: stored if
/// every covered write succeeded, as it was otherwise.
async fn store_run(
    staged: Result<(StoringRun, Barrier), SessionError>,
    run_id: u64,
) -> Result<(), SessionError> {
    let (storing, barrier) = staged?;
    barrier.acked().await?;
    storing.stored(run_id);
    Ok(())
}

pub fn direct_shell_command(prompt: &str) -> Option<&str> {
    let command = prompt
        .strip_prefix("!!")
        .or_else(|| prompt.strip_prefix('!'))?
        .trim();
    (!command.is_empty()).then_some(command)
}

pub struct HeadlessHandle {
    pub event_rx: Receiver<Envelope>,
    /// The run's final answer once it ends, without the text that compaction summaries and
    /// earlier turns streamed.
    pub answer: Receiver<Option<String>>,
    pub tool_names: Vec<String>,
    pub session_id: SessionRef,
    pub cwd: String,
    pub goal: GoalHandle,
    pub task: smol::Task<()>,
}

fn session_vars(working_dir: &Path) -> template::Vars {
    template::env_vars()
        .set("{cwd}", working_dir.to_string_lossy().into_owned())
        .set(
            crate::prompt::CHECKOUT_SLOT,
            template::checkout_section(working_dir),
        )
}

pub fn spawn(mut params: HeadlessParams) -> Result<HeadlessHandle, InteractiveStartError> {
    params.model_policy = Arc::new(params.model_policy.within(&params.space));
    let registry = ToolRegistry::global_arc();
    let profile_tool_policy = Arc::new(
        params
            .system_prompt_profile
            .as_ref()
            .map(|profile| profile.tools().clone())
            .unwrap_or_default(),
    );
    profile_tool_policy
        .validate_bindings(registry.iter().iter().map(|entry| entry.name()))
        .map_err(InteractiveStartError)?;
    let tool_ceiling = ToolFilter::ceiling_from_config(&params.config, &params.excluded_tools);
    let peer_host = params.peer_host.take();
    if peer_host.is_none() {
        params
            .excluded_tools
            .extend_from_slice(crate::tools::native::peers::TOOL_NAMES);
    }
    let state_dir =
        StateDir::resolve().map_err(|error| InteractiveStartError(error.to_string()))?;
    let decisions = initialize_decisions(&params.decisions_config, &state_dir)?;
    let provider_model = params.model.clone();
    if let Err(error) = provider::adjust_model(&mut params.model, params.timeouts) {
        warn!(%error, "failed to adjust headless model before setup");
    }
    let working_dir = params.initial_wd.to_string_lossy().into_owned();
    let mode = AgentMode::Build;
    let vars = session_vars(&params.initial_wd);
    let tool_names = {
        let bindings = params.prompt_profiles.bind_for_tasks(
            &params.model,
            &params.model,
            &params.thinking,
            &params.model_policy,
            params.timeouts,
            params.space.shown().limits(),
        );
        let surface = ToolSurface {
            registry,
            config: &params.config,
            excluded: &params.excluded_tools,
            profile: &profile_tool_policy,
            background_available: false,
            permissions: None,
            space: &params.space,
        };
        tool_names(
            &surface
                .definitions(&params.model, &vars, &mode, false, &bindings)
                .declared,
        )
    };
    let mcp = params.mcp_handle.clone().map(|h| {
        McpSession::new(h, &params.space)
            .with_config_tools(&params.config)
            .with_actor_policy(Arc::clone(&profile_tool_policy))
    });

    let (raw_tx, event_rx) = flume::unbounded::<Envelope>();
    let (run_tx, run_rx) = flume::unbounded::<Envelope>();
    let (answer_tx, answer) = flume::bounded(1);

    let session_id = params.session_id;
    let hooks = params.session_hooks.take().map(|hooks| {
        let dir = params.initial_wd.clone();
        HookRelay::new(hooks, session_id, move || Some(dir.clone()))
    });
    let mut store = open_print_store(&params, state_dir, &working_dir)?;
    let secrets = SecretVaults::for_session(&store.dir, session_id);
    let session_ref = SessionRef::from(session_id);
    let session_ref_clone = session_ref.clone();
    let mailbox = SessionMailbox::register(session_id);
    let fast = params.fast;
    let goal = params.goal.clone();
    let active_prompt_profile_name: Arc<str> = Arc::from(
        params
            .system_prompt_profile
            .as_ref()
            .map_or(BUILTIN_PROFILE_NAME, |profile| profile.name()),
    );
    let run = {
        let mcp_shutdown = params.mcp_handle.clone();
        let working_dir_path = params.initial_wd.clone();
        async move {
            let event_tx = EventSender::new(run_tx, 0);
            let mut model = provider_model;
            let provider: Arc<dyn Provider> =
                match provider::from_model_async(&mut model, params.timeouts).await {
                    Ok(p) => Arc::from(p),
                    Err(e) => {
                        error!(error = %e, "provider error");
                        let _ = event_tx.send(AgentEvent::Error {
                            message: e.user_message(),
                        });
                        return;
                    }
                };
            let error_tx = event_tx.clone();
            let (agent_tx, agent_rx) = flume::unbounded();
            let mut history = History::new(Vec::new());
            let permissions = Arc::new(PermissionManager::new_persistent(
                params.permissions_config,
                working_dir_path,
                params.plugin_rules,
            ));
            permissions.enter(&params.space);
            if let Some(mode) = params.seed_permission_mode {
                permissions.set_seed_mode(mode);
            }
            permissions.set_decisions(decisions.map(|service| service.for_session(session_id)));
            permissions.set_autopilot(params.autopilot.clone());
            if let Some(autopilot) = &params.autopilot
                && let Some(caveats) = autopilot_caveats(
                    autopilot,
                    permissions.decisions(),
                    Arc::new(model.clone()),
                    Arc::clone(&params.model_policy),
                )
                .await
            {
                caveats.announce(autopilot, |caveat| {
                    let _ = event_tx.send(AgentEvent::Autopilot(caveat));
                });
            }
            let changes =
                SessionChanges::open(&mut store.session, &params.change_stores, &params.snapshots)
                    .recorder;
            let peer_session = peer_host.as_ref().and_then(|host| {
                match host.register_in(
                    PeerDescriptor {
                        session_id,
                        name: peer_name(&store.session.title),
                        cwd: params.initial_wd.clone(),
                        mode: mode.clone(),
                        permission_mode: permissions.mode(),
                        inbound: params.config.messaging.inbound.clone(),
                        blocked: false,
                        busy: true,
                    },
                    &params.config.messaging,
                    None,
                    None,
                    None,
                    params.space.clone(),
                ) {
                    Ok(session) => {
                        if let Err(error) = session.claim_handle() {
                            warn!(%error, "agent messaging name unavailable");
                        }
                        Some(session)
                    }
                    Err(error) => {
                        warn!(%error, "agent messaging registration unavailable");
                        None
                    }
                }
            });
            let cache_warmer = CacheWarmer::new(
                params.config.cache_warming,
                WarmerContext {
                    session_id: session_ref_clone.id().to_string(),
                    subagent: None,
                    cwd: vars.apply("{cwd}").into_owned(),
                },
            );
            let base = AgentParams {
                provider: Arc::clone(&provider),
                model: model.clone(),
                chat_provider: Arc::clone(&provider),
                chat_model: model.clone(),
                config: params.config,
                tool_output_lines: ToolOutputLines::default(),
                tool_output_store: crate::tool_output::default_store(),
                permissions,
                session_id: Some(session_ref_clone.clone()),
                secrets: Some(secrets),
                cache_key: Some(CacheKey::session(&session_ref_clone)),
                task_environment: vars.clone(),
                root_tool_use_id: None,
                mailbox: Some(mailbox.clone()),
                context_publisher: None,
                timeouts: params.timeouts,
                file_tracker: FileReadTracker::fresh(),
                path_locks: PathLocks::fresh(),
                call_ids: SessionCallIds::stored(
                    &store.session,
                    &store.dir,
                    &store.projected_call_ids,
                ),
                changes,
                prompt_slots: Arc::new(params.prompt_slots.clone()),
                prompt_profiles: Arc::clone(&params.prompt_profiles),
                default_task_prompt_profile_name: Arc::clone(&active_prompt_profile_name),
                active_prompt_profile_name: Some(active_prompt_profile_name),
                subagent_cancels: Arc::new(CancelMap::new()),
                subagent_history: store.subagent_history.clone(),
                registry: Arc::clone(registry),
                audience: ToolAudience::MAIN,
                tool_filter: ToolFilter::All,
                tool_ceiling,
                profile_tool_policy,
                model_policy: Arc::clone(&params.model_policy),
                space: params.space,
                background: None,
                jobs: None,
                task_id: None,
            };
            let root = params.initial_wd.clone();
            let mentions = mentions::scan(&params.prompt, |path| root.join(path).exists())
                .into_iter()
                .map(|(_, mention)| mention)
                .collect();
            // Every well-formed hash is admitted here rather than checked
            // against a log window. A headless prompt is scanned once and named
            // a revision on purpose, so an unknown one is worth an error note;
            // the composer is the surface that must not misread prose, because
            // it rescans on every keystroke.
            let commits = commits::scan(&params.prompt, |_| true)
                .into_iter()
                .map(|(_, commit)| commit)
                .collect();
            store.set_mode(&mode);
            store.set_reasoning(&params.thinking, fast);
            let mut input = AgentInput {
                paste_ranges: Vec::new(),
                message: params.prompt,
                mode,
                plan: None,
                images: params.images,
                documents: Vec::new(),
                mentions,
                commits,
                preamble: Vec::new(),
                thinking: params.thinking,
                fast,
                prompt: None,
                resume: false,
                message_id: None,
            };
            let model_slot = Arc::new(ArcSwap::from_pointee(ModelSlot {
                model,
                provider,
                home: None,
            }));
            let mut assembler = TurnAssembler::new(TurnSession {
                base,
                profile: params.system_prompt_profile.clone(),
                mcp,
                elicitors: None,
                slots: Arc::new(params.prompt_slots),
                settings: LiveSettings::default(),
                effective_model_slot: Arc::new(ArcSwap::new(model_slot.load_full())),
                model_slot,
                mode: Arc::new(ArcSwap::from_pointee(input.mode.clone())),
                excluded_tools: params.excluded_tools,
                system_override: params.system_prompt,
                append_system: params.append_system_prompt,
                output: params.output,
                local_tools: LocalTools::default(),
                main_prefix: None,
                prefix_hook: None,
            });
            let prepared = async {
                assembler.initialize(&mut history).await?;
                let route = assembler.route(&input.mode, false).await?;
                assembler
                    .prepare(&history, std::slice::from_mut(&mut input), route)
                    .await
            }
            .await;
            let turn = match prepared {
                Ok(turn) => turn,
                Err(error) => {
                    let _ = error_tx.send(AgentEvent::Error {
                        message: error.user_message(),
                    });
                    return;
                }
            };
            let code = CodeSession::new(history.as_slice()).with_seen(store.seen.clone());
            let mut agent = assembler
                .build_agent(
                    &mut history,
                    turn,
                    TurnWiring {
                        event_tx: event_tx.rebind(agent_tx),
                        answers: None,
                        interrupts: None,
                        cancel: CancelToken::none(),
                        goal: params.goal,
                        code,
                        cache_warmer,
                        autopilot: params.autopilot,
                        retry_now: None,
                        live: None,
                        peer_checkpoint: false,
                    },
                )
                .with_background_wait()
                .with_peer_exit();
            let result = futures_lite::future::or(agent.run(input), async {
                while let Ok(envelope) = agent_rx.recv_async().await {
                    forward_print_event(&mut store, envelope, &error_tx);
                }
                futures_lite::future::pending().await
            })
            .await;
            let _ = answer_tx.send(agent.response_text().map(str::to_owned));
            drop(agent);
            for envelope in agent_rx.try_iter() {
                forward_print_event(&mut store, envelope, &error_tx);
            }
            if let Some(peer) = peer_session {
                peer.close();
            }

            if let Err(e) = &result {
                error!(error = %e, "agent error");
                forward_print_failure(&mut store, e.user_message(), &error_tx);
            }
            if matches!(result, Ok(DoneReason::Cancelled)) {
                store.kill_unfinished_subagents();
            }
            let base = assembler.base();
            let stored = match store.stage_turn(&history, base.model.spec(), &base.permissions) {
                Ok(barrier) => barrier.acked().await,
                Err(error) => Err(error),
            };
            if let Err(error) = stored {
                let _ = error_tx.send(AgentEvent::Error {
                    message: format!("{PERSIST_FAILED}: {error}"),
                });
            }

            if let Some(handle) = mcp_shutdown {
                handle.shutdown().await;
            }
        }
    };
    if let Some(hooks) = &hooks {
        hooks.turn_started();
    }
    let task = smol::spawn(async move {
        futures_lite::future::zip(run, relay_print_events(hooks, run_rx, raw_tx)).await;
    });

    Ok(HeadlessHandle {
        event_rx,
        answer,
        tool_names,
        session_id: session_ref,
        cwd: working_dir,
        goal,
        task,
    })
}

/// Passes every envelope a print run sends on to its reader until the run ends, firing `hooks`
/// on the way.
async fn relay_print_events(
    hooks: Option<HookRelay>,
    from: Receiver<Envelope>,
    to: Sender<Envelope>,
) {
    while let Ok(envelope) = from.recv_async().await {
        if let Some(hooks) = &hooks {
            hooks.observe(&envelope);
        }
        let _ = to.send(envelope);
    }
}

fn forward_print_event(store: &mut SessionStore, envelope: Envelope, events: &EventSender) {
    if let Err(error) = store.record_event(&envelope) {
        let _ = events.send(AgentEvent::Error {
            message: format!("{PERSIST_FAILED}: {error}"),
        });
    }
    let _ = events.send_envelope(envelope);
}

/// Records a print run's failure as it tells it, so the turn the failure
/// ends is stored with its length.
fn forward_print_failure(store: &mut SessionStore, message: String, events: &EventSender) {
    let failed = Envelope {
        event: AgentEvent::Error { message },
        subagent: None,
        run_id: events.run_id(),
        task: None,
    };
    forward_print_event(store, failed, events);
}

/// Saves a print run's session row before anything can spill an output into
/// it, so the run is listed and resumable like any other session.
fn open_print_store(
    params: &HeadlessParams,
    state_dir: StateDir,
    working_dir: &str,
) -> Result<SessionStore, InteractiveStartError> {
    let session_id = params.session_id;
    let unavailable =
        |error: String| InteractiveStartError(format!("{PERSIST_UNAVAILABLE}: {error}"));
    let lease = SessionLease::acquire(&state_dir, session_id)
        .map_err(|error| unavailable(error.to_string()))?;
    let mut store = SessionStore::open_in_with_lease(
        state_dir,
        session_id,
        working_dir,
        &params.model.spec(),
        Arc::new(lease),
    )
    .map_err(|error| unavailable(error.to_string()))?;
    store.enter(&params.space);
    store.set_system_prompt_profile(
        params
            .system_prompt_profile
            .as_deref()
            .map(SystemPromptProfile::name),
    );
    store.goal = params.goal.clone();
    store.autopilot = params.autopilot.clone();
    store
        .save()
        .map_err(|error| unavailable(error.to_string()))?;
    Ok(store)
}

pub struct InteractiveParams {
    /// The space the session works in.
    pub space: SpaceContext,
    pub model: Model,
    pub config: AgentConfig,
    pub permissions_config: PermissionsConfig,
    pub decisions_config: DecisionsConfig,
    pub snapshots: SnapshotsConfig,
    /// Where a local session records its file changes.
    pub change_stores: ChangeStores,
    pub timeouts: Timeouts,
    pub prompt_slots: Arc<dyn PromptSlotSource>,
    /// What hears the session's turns and tool calls, such as the plugin autocmds of the host
    /// running it.
    pub session_hooks: Option<Arc<dyn SessionHooks>>,
    pub thinking: crate::ThinkingConfig,
    /// Whether prompts ask for the model's fast tier, until a controller selects otherwise.
    pub fast: bool,
    pub system_prompt_profile: Option<Arc<crate::prompt::profile::SystemPromptProfile>>,
    pub system_prompt_profile_name: Option<String>,
    pub prompt_profiles: Arc<PromptProfileCatalog>,
    pub excluded_tools: Vec<&'static str>,
    /// The tools this session and every agent it spawns dispatch to. A host
    /// running one session per process passes the global registry.
    pub registry: Arc<ToolRegistry>,
    pub mcp_handle: Option<McpHandle>,
    /// Starts the servers a local cd moves the session to; without one, it keeps the ones it has.
    pub mcp_start: Option<McpStart>,
    pub initial_wd: PathBuf,
    pub session_id: SessionRef,
    pub session_lease: Arc<SessionLease>,
    pub expected_write_version: Option<i64>,
    pub initial_history: Vec<HistoryItem>,
    /// What the session starts from in place of reading storage.
    pub prepared_session: Option<HandedSession>,
    pub seed_permission_mode: Option<PermissionMode>,
    pub structured_permission_rules: Vec<PermissionRuleRecord>,
    pub session_permission_mode: Option<PermissionMode>,
    pub system_prompt_override: Option<String>,
    pub append_system_prompt: Option<String>,
    /// What every answer of the main conversation must look like.
    pub output: Option<Arc<OutputControls>>,
    pub model_policy: Arc<ModelPolicy>,
    pub plugin_rules: Arc<PluginRuleStore>,
    /// Host-side overrides that shadow a registered tool's execution while
    /// keeping its advertised schema (e.g. ACP answers `question` via elicitation).
    pub local_tools: LocalTools,
    /// How the front end asks the user what an MCP server wants to know.
    /// `None` declines every such request, for a front end that cannot ask.
    pub mcp_elicitors: Option<Arc<dyn ElicitorFactory>>,
    /// `Some` serves the session's hooks.
    pub hooks: Option<HookParams>,
    /// `Some` gives the session an autopilot.
    pub autopilot: Option<AutopilotParams>,
    /// The process's agent messaging, which a local session registers with for the
    /// peer tools and peer wakes.
    pub peer_host: Option<Arc<PeerHost>>,
    /// The persistent agent the session runs as, whose hub mail it takes.
    pub peer_agent: Option<PeerAgent>,
    /// What a front end that shows the session in a tab of its own asks of the runtime.
    pub tab: TabRuntime,
}

/// A session its front end hands over.
pub enum HandedSession {
    /// The session as the front end holds it, prepared for its runtime, and the state
    /// directory the front end keeps it in, where the session runs its storage from in place
    /// of the process's. Its workspace comes resumed, so the session runs in the one the params
    /// name as it stands, and its file reverts come reconciled.
    Prepared {
        session: Box<StoredSession>,
        storage: StateDir,
    },
    /// The session as the front end read it from storage for this start, under the lease the
    /// params hold. The start reads it again only where the record was written since.
    Read(Box<OpenedSession>),
}

impl HandedSession {
    /// The space the session was opened in, as its front end holds it.
    pub fn space(&self) -> Option<SpaceId> {
        match self {
            Self::Prepared { session, .. } => session.space(),
            Self::Read(opened) => opened.session.space(),
        }
    }
}

/// A session read from storage as a start reads it.
pub struct OpenedSession {
    storage: StateDir,
    session: StoredSession,
    cursor: SessionCursor,
    unread: UnreadStreams,
    /// Whether the record lacks facts of rows written before it kept them.
    unfilled: bool,
    /// The walk of the session's history the read made.
    walked: HistoryWalk,
}

/// What a load learned of the subagent streams it left unread: the edges of
/// those it projected, the call ids of those it projected or found facts of,
/// and how long the load took.
#[derive(Default)]
struct UnreadStreams {
    edges: UnreadEdges,
    call_ids: ProjectedCallIds,
    load_ms: u64,
}

impl OpenedSession {
    /// Reads session `session_id` from `storage` as a start does, recording the user opening
    /// it, with the outputs and records of the calls `shown` names as
    /// [`crate::open_stored_session_shown`] reads them. `shown` reads the session with the
    /// walk of its history the read made.
    pub fn read(
        session_id: SessionId,
        storage: &StateDir,
        shown: impl Fn(&StoredSession, &HistoryWalk) -> Vec<String>,
    ) -> Result<(Self, ShownOutputs<ToolOutput>), SessionError> {
        Self::timed(storage, |walk| {
            let shown = |session: &StoredSession| {
                let walked = walk.take().unwrap_or_else(|| walk_history(session));
                let calls = shown(session, &walked);
                walk.set(Some(walked));
                calls
            };
            open_stored_session_selective_shown(
                session_id,
                storage,
                walking_start_rows(walk),
                shown,
            )
        })
    }

    /// The session `read` reads from `storage`, timed, and what else it answers. `read` keeps
    /// the walk of the session's history in the cell it is given.
    fn timed<T>(
        storage: &StateDir,
        read: impl FnOnce(&Cell<Option<HistoryWalk>>) -> Result<(Selective, T), SessionError>,
    ) -> Result<(Self, T), SessionError> {
        let walk = Cell::new(None);
        let started = Instant::now();
        let (
            Projected {
                session,
                cursor,
                projections,
                facts,
                unfilled,
            },
            answered,
        ) = read(&walk)?;
        let load_ms = started.elapsed().as_millis() as u64;
        let walked = walk.into_inner().unwrap_or_else(|| walk_history(&session));
        let opened = Self {
            storage: storage.clone(),
            session,
            cursor,
            unread: UnreadStreams {
                call_ids: ProjectedCallIds::of(&projections, &facts),
                edges: projections,
                load_ms,
            },
            unfilled,
            walked,
        };
        Ok((opened, answered))
    }

    pub fn session(&self) -> &StoredSession {
        &self.session
    }

    pub fn walked(&self) -> &HistoryWalk {
        &self.walked
    }
}

fn open_database(storage: &StateDir) -> Option<SessionDatabase> {
    SessionDatabase::open(storage)
        .map_err(|error| warn!(%error, "session database unavailable"))
        .ok()
}

/// Why the front end refuses what a person submits now, `None` while it refuses nothing.
pub type SubmissionRefusal = Arc<dyn Fn(Submitting) -> Option<&'static str> + Send + Sync>;

/// What a person submits, which a front end may refuse apart: a prompt waits in the queue
/// for what a goal may not start under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submitting {
    Prompt,
    Goal,
}

/// What a session's autopilot needs from its host.
pub struct AutopilotParams {
    /// The `[autopilot]` limits every engagement of the session runs under.
    pub limits: AutopilotConfig,
    /// The mode the check-in a resumed engagement owes starts in, before a prompt sets the
    /// session's mode, thinking and speed.
    pub mode: ModeResolver,
    pub fast: bool,
}

/// What a session's hook runtime needs from its host.
#[derive(Clone)]
pub struct HookParams {
    /// The mode a hook run starts in while no prompt has set the session's mode,
    /// thinking and speed. The session's facts name it too.
    pub mode: ModeResolver,
    pub fast: bool,
    pub config: HooksConfig,
    pub clock: Arc<dyn Clock>,
    /// Where the session runs, which decides the triggers and capabilities its hooks may use.
    pub frontend: Frontend,
}

/// A spawned session split by [`InteractiveHandle::share`].
pub struct SharedSession {
    pub handle: Arc<InteractiveHandle>,
    /// The subscription taken before the session started, which holds every event it published.
    pub events: NativeSubscription,
    pub run: SessionRun,
}

/// What keeps a shared session running, which only the host that spawned it holds.
pub struct SessionRun {
    open: flume::Sender<()>,
    pub task: smol::Task<()>,
}

impl SessionRun {
    /// Lets the session end once nothing it can still claim waits, and waits until it has.
    pub async fn finish(self) {
        drop(self.open);
        self.task.await;
    }
}

#[derive(Clone)]
pub struct InteractiveRun {
    pub run_id: u64,
    pub started: Instant,
    pub automatic: bool,
    /// What started the run, as the session's hooks hear it.
    pub started_by: Option<StartedBy>,
    /// Whether the run closed what the session opened on cut off.
    pub closes_interruption: bool,
    pub task_event_ids: Vec<String>,
    /// The hook deliveries the run starts with.
    pub hook_events: Vec<HookEventOrigin>,
    /// The mode the run executes in.
    pub mode: AgentMode,
}

/// What a settled session put in force between runs, which a tab whose copy cannot read the
/// session's loop shows as applied.
#[derive(Clone)]
pub struct Adoption {
    pub mode: AgentMode,
    /// The spec of the model the session runs on.
    pub model: String,
    /// The spec of the model the user chose while a spent subscription moved the session off it.
    pub home: Option<String>,
}

impl Adoption {
    pub fn new(mode: AgentMode, slot: &ModelSlot) -> Self {
        Self {
            mode,
            model: slot.model.spec(),
            home: slot.home.as_ref().map(|home| home.spec()),
        }
    }
}

/// What a session's runtime tells the tabs that show it, each value sent to every reader from
/// when it subscribed. The latest stays for a reader that comes later.
pub struct Broadcast<T>(Arc<StdMutex<Readers<T>>>);

struct Readers<T> {
    senders: Vec<flume::Sender<T>>,
    latest: Option<T>,
}

/// A session's run starts.
pub type RunStarts = Broadcast<InteractiveRun>;

impl<T> Default for Broadcast<T> {
    fn default() -> Self {
        Self(Arc::new(StdMutex::new(Readers {
            senders: Vec::new(),
            latest: None,
        })))
    }
}

impl<T> Clone for Broadcast<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: Clone> Broadcast<T> {
    pub fn subscribe(&self) -> Receiver<T> {
        self.follow().1
    }

    /// The latest value sent, and every value after it.
    pub fn follow(&self) -> (Option<T>, Receiver<T>) {
        let (sender, receiver) = flume::unbounded();
        let mut readers = self.readers();
        readers.senders.push(sender);
        (readers.latest.clone(), receiver)
    }

    /// The latest value sent.
    pub fn latest(&self) -> Option<T> {
        self.readers().latest.clone()
    }

    pub fn publish(&self, value: &T) {
        let mut readers = self.readers();
        readers
            .senders
            .retain(|reader| reader.send(value.clone()).is_ok());
        readers.latest = Some(value.clone());
    }

    fn readers(&self) -> MutexGuard<'_, Readers<T>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The last run the session's storage holds. Storing a run takes two steps,
/// [`Self::begin`] before its save is queued and [`StoringRun::stored`] once
/// the save is acknowledged, so a host reading storage meanwhile can tell.
#[derive(Clone, Default)]
pub struct SavedRun(Arc<Saved>);

#[derive(Default)]
struct Saved {
    run: StdMutex<Option<u64>>,
    /// Odd while a run is on its way to storage.
    revision: AtomicU64,
    settled: Condvar,
    on_saved: OnceLock<Box<dyn Fn(u64) + Send + Sync>>,
}

/// A run on its way to storage. Dropping it unstored settles the fence with
/// the run storage held before.
#[must_use = "dropping it settles the fence without the run"]
pub struct StoringRun(Option<SavedRun>);

impl SavedRun {
    pub fn lock(&self) -> MutexGuard<'_, Option<u64>> {
        self.0.run.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Equal fences before and after a storage read mean no run was stored
    /// during it, without holding the lock across that read. Blocks while a
    /// run is on its way to storage, which a read could see before the fence.
    pub fn snapshot(&self) -> (u64, Option<u64>) {
        let run = self.hold();
        (self.0.revision.load(Ordering::Relaxed), *run)
    }

    /// Waits out a run on its way to storage, then keeps the next from
    /// starting while the guard lives, so a storage read under it holds
    /// exactly the runs the guard names.
    pub fn hold(&self) -> MutexGuard<'_, Option<u64>> {
        self.0
            .settled
            .wait_while(self.lock(), |_| self.storing())
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks a run as on its way to storage. Call it before queueing the
    /// run's save.
    pub fn begin(&self) -> StoringRun {
        let _run = self.lock();
        debug_assert!(!self.storing(), "a run is already on its way to storage");
        self.0.revision.fetch_add(1, Ordering::Relaxed);
        StoringRun(Some(self.clone()))
    }

    fn storing(&self) -> bool {
        self.0.revision.load(Ordering::Relaxed) % 2 == 1
    }

    fn settle(&self, stored: Option<u64>) {
        {
            let mut run = self.lock();
            self.0.revision.fetch_add(1, Ordering::Relaxed);
            if stored.is_some() {
                *run = stored;
            }
        }
        self.0.settled.notify_all();
    }

    /// Output delivery must not wait for a database writer under its own lock.
    pub fn try_saved(&self) -> Option<Option<u64>> {
        self.0.run.try_lock().ok().map(|run| *run)
    }

    /// Calls `saved` each time storage took a run, after the lock is
    /// released. Only the first call sets it.
    pub fn on_saved(&self, saved: impl Fn(u64) + Send + Sync + 'static) {
        let _ = self.0.on_saved.set(Box::new(saved));
    }
}

impl StoringRun {
    /// Storage holds run `run_id`: its save was acknowledged.
    pub fn stored(mut self, run_id: u64) {
        let Some(saved) = self.0.take() else {
            return;
        };
        saved.settle(Some(run_id));
        if let Some(on_saved) = saved.0.on_saved.get() {
            on_saved(run_id);
        }
    }
}

impl Drop for StoringRun {
    fn drop(&mut self) {
        if let Some(saved) = self.0.take() {
            saved.settle(None);
        }
    }
}

/// When a mode selection takes over, as the session's opener says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdoptionPolicy {
    /// A selection takes over between runs and calls off every run owed since, such as a goal's
    /// check-in or a plan's implement run, and runs nobody prompted take it up.
    #[default]
    Immediate,
    /// As a tab selects: a selection calls off nothing, the runs a person starts take it up,
    /// and runs nobody prompted keep the mode in force. A tab names its plan in every prompt
    /// it sends.
    Deferred,
}

#[derive(Default)]
struct InteractiveModeRoute {
    policy: AdoptionPolicy,
    mode: ArcSwapOption<AgentMode>,
    /// The plan a tab named last, in a prompt it sent or a mode it picked, which the runs it
    /// does not prompt plan in. Unset until it names one, when they plan in the record's.
    named_plan: ArcSwapOption<Option<PlanTarget>>,
    admission: Mutex<()>,
    turn: Mutex<()>,
    /// A mode change a run is still finishing under, adopted once it ends.
    adoption: StdMutex<Option<ModeAdoption>>,
    /// Notified by each selection and adoption, so a move into plan that waits on the
    /// session's work is weighed again.
    changed: Event,
    /// The selection the session's record keeps, which a front end that selects its own mode
    /// has yet to select: its first selection is weighed against it.
    baseline: Option<AgentMode>,
    /// Whether runs nobody prompted wait for such a front end's first selection.
    front_end_pending: AtomicBool,
}

struct ModeAdoption {
    permission_mode: Option<PermissionMode>,
    /// Whether the mode last adopted plans, so only a move into plan stops work.
    applied_planning: bool,
}

impl InteractiveModeRoute {
    /// The route of a session that opens with `selected` chosen while `in_force` runs, which
    /// leaves a selection the session has yet to adopt pending. A front end that
    /// `selects_own_mode` selects nothing yet: `selected` is only what its first selection is
    /// weighed against, and runs nobody prompted wait for that selection.
    fn new(
        policy: AdoptionPolicy,
        selected: Option<AgentMode>,
        in_force: &AgentMode,
        selects_own_mode: bool,
    ) -> Self {
        if selects_own_mode {
            return Self {
                policy,
                baseline: selected,
                front_end_pending: AtomicBool::new(true),
                ..Self::default()
            };
        }
        let adoption = selected
            .as_ref()
            .filter(|selected| *selected != in_force)
            .map(|_| ModeAdoption {
                permission_mode: None,
                applied_planning: in_force.is_planning(),
            });
        Self {
            policy,
            mode: ArcSwapOption::from_pointee(selected),
            adoption: StdMutex::new(adoption),
            ..Self::default()
        }
    }

    fn adoption(&self) -> MutexGuard<'_, Option<ModeAdoption>> {
        self.adoption.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Selects `mode` for the next run, leaves its adoption pending, and lets runs nobody
    /// prompted start. Changes that pile up before one is adopted keep the mode the session last
    /// applied: `in_force` in a session that adopts at once. Says whether that session's
    /// selection changed, weighed before anything was selected against the record's selection,
    /// else the mode in force.
    fn select(
        &self,
        mode: AgentMode,
        permission_mode: Option<PermissionMode>,
        in_force: &AgentMode,
    ) -> bool {
        let previous = self.mode.swap(Some(Arc::new(mode.clone())));
        let mut adoption = self.adoption();
        let (applied_planning, permission_mode) = match adoption.take() {
            Some(pending) => (
                pending.applied_planning,
                permission_mode.or(pending.permission_mode),
            ),
            None => (
                match self.policy {
                    AdoptionPolicy::Immediate => in_force.is_planning(),
                    AdoptionPolicy::Deferred => {
                        previous.as_deref().is_some_and(AgentMode::is_planning)
                    }
                },
                permission_mode,
            ),
        };
        *adoption = Some(ModeAdoption {
            permission_mode,
            applied_planning,
        });
        drop(adoption);
        self.front_end_pending.store(false, Ordering::Release);
        self.changed.notify(usize::MAX);
        self.policy == AdoptionPolicy::Immediate
            && previous
                .as_deref()
                .or(self.baseline.as_ref())
                .unwrap_or(in_force)
                != &mode
    }

    /// Lets runs nobody prompted start, as a front end's first selection does, and weighs a
    /// waiting move into plan again.
    fn release_front_end(&self) {
        self.front_end_pending.store(false, Ordering::Release);
        self.changed.notify(usize::MAX);
    }

    /// Resolves once a front end that selects its own mode selected one, at once for any other.
    async fn front_end_selected(&self) {
        loop {
            let listener = self.changed.listen();
            if !self.front_end_pending.load(Ordering::Acquire) {
                return;
            }
            listener.await;
        }
    }

    fn planning(&self) -> bool {
        self.mode
            .load()
            .as_deref()
            .is_some_and(AgentMode::is_planning)
    }

    /// Whether a move into plan waits to be adopted while the mode in force does not plan.
    fn plan_pending(&self) -> bool {
        self.policy == AdoptionPolicy::Immediate
            && self.planning()
            && self
                .adoption()
                .as_ref()
                .is_some_and(|adoption| !adoption.applied_planning)
    }

    /// The mode `in_force` while plan is selected and not yet in force, in a session that adopts
    /// at once: a move into plan waits, or its adoption failed.
    fn pending_in_force(&self, in_force: &AgentMode) -> Option<SelectedMode> {
        (self.policy == AdoptionPolicy::Immediate && self.planning() && !in_force.is_planning())
            .then(|| SelectedMode::from(in_force))
    }

    /// Adopts a pending mode change between runs, with both locks held. Only a move into plan
    /// calls off the work build mode admitted, as `work` says; then the new mode is in force,
    /// as [`Self::put_in_force`] puts it.
    async fn adopt(
        &self,
        permissions: &PermissionManager,
        work: &SessionRuntimes,
        events: &flume::WeakSender<Envelope>,
        in_force: &ArcSwap<AgentMode>,
    ) -> Result<(), String> {
        let Some(adoption) = self.adoption().take() else {
            return Ok(());
        };
        if self.planning() && !adoption.applied_planning {
            work.enter_plan().await?;
        }
        self.put_in_force(Some(adoption), permissions, events, in_force);
        Ok(())
    }

    /// Puts the selection in force once whatever its adoption stops has stopped: its
    /// permission mode takes over, every controller hears of it, and a session that adopts at
    /// once publishes the mode it runs in now.
    fn put_in_force(
        &self,
        adoption: Option<ModeAdoption>,
        permissions: &PermissionManager,
        events: &flume::WeakSender<Envelope>,
        in_force: &ArcSwap<AgentMode>,
    ) {
        if let Some(permission_mode) = adoption.and_then(|adoption| adoption.permission_mode) {
            let before = permissions.mode();
            permissions.set_session_mode(Some(permission_mode));
            let mode = permissions.mode();
            if mode != before {
                announce_host(events, SessionStateChange::PermissionMode { mode });
            }
        }
        if self.policy == AdoptionPolicy::Immediate
            && let Some(mode) = self.mode.load_full()
        {
            in_force.store(mode);
        }
        self.changed.notify(usize::MAX);
    }
}

/// What selecting a mode reaches, so the selection can outlive the call that
/// made it.
struct ModeSelector {
    news: SelectionNews,
    cancels: Arc<RunCancels>,
    permissions: Arc<PermissionManager>,
    work: SessionRuntimes,
    background: Option<BackgroundTasks>,
    subagents: Arc<CancelMap<String>>,
    queue: SessionQueue,
    latch: Arc<StopLatch>,
    store: Weak<Mutex<Option<SessionStore>>>,
    mailbox: Option<SessionMailbox>,
}

impl ModeSelector {
    /// A session that adopts at once calls off the runs owed since a selection that changed
    /// its mode, adopts a move into plan only once the work outside plan finished, and saves
    /// the modes it keeps when they changed, adopted or not, as the run loop does. Hooks the
    /// loop observes hear of the selection before it returns, so a request made next meets it.
    async fn select(
        self,
        mode: AgentMode,
        permission_mode: Option<PermissionMode>,
    ) -> Result<(), String> {
        let route = &self.news.route;
        let admission = route.admission.lock().await;
        let kept = self.kept();
        let before = self.news.selection();
        let hook_mode = mode_name(&mode);
        if route.select(mode, permission_mode, &self.news.in_force.load()) {
            self.cancels.bump_epoch();
        }
        if !self.queue.client_observes_hooks()
            && let Some(hooks) = self.work.hooks()
        {
            hooks.select_mode(hook_mode);
        }
        let adopted = if self.adoption_waits() {
            self.news.announce_change(&before);
            drop(admission);
            Ok(())
        } else {
            // Adopted at once, so no controller hears of a mode in force it is about to leave
            // unless the adoption fails.
            let announced = SessionSelection {
                in_force: None,
                ..self.news.selection()
            };
            self.news.announce(&before, announced.clone());
            let turn = route.turn.lock().await;
            let adopted = route
                .adopt(
                    &self.permissions,
                    &self.work,
                    &self.news.events,
                    &self.news.in_force,
                )
                .await;
            self.news.announce_change(&announced);
            drop((turn, admission));
            adopted
        };
        if route.policy == AdoptionPolicy::Immediate
            && self.kept() != kept
            && let Some(store) = self.store.upgrade()
        {
            save_mode_in_force(&store, &self.news.events).await;
        }
        adopted
    }

    /// Whether the selection is left to the loop: a run is current, or a move into plan waits.
    fn adoption_waits(&self) -> bool {
        if self.cancels.current().is_some() {
            return true;
        }
        // Whether results waiting on a wake are held is the loop's to know: counting them
        // here only leaves the adoption to the loop, which weighs it at once.
        let work = WorkTest {
            background: self.background.as_ref(),
            subagents: &self.subagents,
            mailbox: self.mailbox.as_ref(),
            wakes_deliver: true,
        };
        self.news.route.plan_pending() && work.holds_adoption(&self.queue, &self.latch)
    }

    /// What a save keeps of the session's modes: the selection, else the mode in force, the
    /// mode in force, and the permission mode.
    fn kept(&self) -> (Arc<AgentMode>, Arc<AgentMode>, Option<PermissionMode>) {
        let in_force = self.news.in_force.load_full();
        let selected = self
            .news
            .route
            .mode
            .load_full()
            .unwrap_or_else(|| Arc::clone(&in_force));
        (selected, in_force, self.permissions.persisted_mode())
    }
}

/// Whether a prompt stamped `stamp` moves the session into plan from the mode `in_force`.
fn starts_in_plan(stamp: &AgentMode, in_force: &AgentMode) -> bool {
    stamp.is_planning() && !in_force.is_planning()
}

/// The session's work that can still finish, which a move into plan waits on. A runtime that
/// failed or is unavailable can never finish its work, so none of it counts.
struct WorkTest<'a> {
    background: Option<&'a BackgroundTasks>,
    subagents: &'a CancelMap<String>,
    /// Where mail that wakes the session, such as a restarted `code` run's report, waits for the
    /// run that takes it.
    mailbox: Option<&'a SessionMailbox>,
    /// Whether results waiting for delivery wake a run, as they do until a stop or a run that
    /// ended badly holds wakes.
    wakes_deliver: bool,
}

impl WorkTest<'_> {
    fn finishing(&self) -> bool {
        work_finishes(
            self.subagents.active_count() > 0,
            self.background
                .map(BackgroundTasks::work)
                .unwrap_or_default(),
            self.wakes_deliver,
            self.mailbox.is_some_and(SessionMailbox::wake_pending),
        )
    }

    /// Whether mail waits for a wake that will deliver it.
    fn mail_waits(&self) -> bool {
        self.wakes_deliver && self.mailbox.is_some_and(SessionMailbox::wake_pending)
    }

    /// Whether a move into plan waits: on work that can still finish, on a prompt queued in
    /// another mode, which runs in that mode first, or on a stop that failed, which only a plan
    /// prompt's stop or an interrupt settles.
    fn holds_adoption(&self, queue: &SessionQueue, latch: &StopLatch) -> bool {
        self.finishing()
            || queue.sender().has_stamped(|mode| !mode.is_planning())
            || latch.refusal().is_some()
    }

    /// Whether a prompt sent now could start behind work outside plan: a run, a claim, or work
    /// that can still finish.
    fn outstanding(&self, cancels: &RunCancels, queue: &SessionQueue) -> bool {
        cancels.current().is_some() || queue.sender().is_processing() || self.finishing()
    }
}

/// Whether subagents or the background tasks can still finish, or, while wakes deliver, an
/// undelivered report or waiting mail will start a run, as [`WorkTest::finishing`] weighs them.
/// With wakes held, the next run carries the reports, whoever starts it.
fn work_finishes(
    subagents: bool,
    background: SessionWork,
    wakes_deliver: bool,
    mail_waits: bool,
) -> bool {
    let background = if background.unavailable {
        SessionWork::default()
    } else {
        background
    };
    subagents
        || background.running
        || background.active
        || (wakes_deliver && (background.undelivered || mail_waits))
}

/// Whether `work`, as [`SessionWork::capture`] reads it, keeps the session from settling as
/// its hooks see it. Completions keep it busy while a wake may deliver them, and while
/// wakes are suppressed the next run carries them, whoever starts it.
fn work_unsettles(work: &SessionWork, completions: bool, wakes_deliver: bool) -> bool {
    work.running
        || work.unavailable
        || ((work.active || work.undelivered) && (wakes_deliver || !completions))
}

/// Whether mail keeps the session from settling: completions a wake delivers, or a mailbox
/// that waits for a wake.
fn mail_unsettles(completions: bool, wakes_deliver: bool, mail_waits: bool) -> bool {
    (wakes_deliver && completions) || mail_waits
}

/// The mode a model pick is remembered against: the one selected for the next run, else the
/// one the session's record keeps.
async fn picking_mode(
    route: &InteractiveModeRoute,
    store: &Weak<Mutex<Option<SessionStore>>>,
) -> StoredMode {
    if let Some(mode) = route.mode.load().as_deref().and_then(stored_mode) {
        return mode;
    }
    let Some(store) = store.upgrade() else {
        return StoredMode::Build;
    };
    let store = store.lock().await;
    store
        .as_ref()
        .and_then(|store| store.session.meta.mode)
        .unwrap_or(StoredMode::Build)
}

async fn stored_plan(store: &Weak<Mutex<Option<SessionStore>>>) -> Option<PlanTarget> {
    let store = store.upgrade()?;
    let store = store.lock().await;
    store
        .as_ref()?
        .session
        .meta
        .plan_target
        .as_ref()
        .map(PlanTarget::from)
}

struct BackgroundDelivery {
    tasks: BackgroundTasks,
    messages: Vec<Message>,
}

impl Drop for BackgroundDelivery {
    fn drop(&mut self) {
        self.tasks.release_messages(&self.messages);
    }
}

/// Closes the session's answers once its task ends; the task's queue
/// receiver goes with it, so a prompt sent after that fails to send.
struct CloseAnswers(Arc<AnswerBroker>);

impl Drop for CloseAnswers {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// One place the loop stops at once when a test armed it, until the test lets it go.
#[cfg(debug_assertions)]
#[derive(Default)]
struct HoldPoint(StdMutex<Option<(flume::Sender<()>, flume::Receiver<()>)>>);

#[cfg(debug_assertions)]
impl HoldPoint {
    fn arm(&self) -> (flume::Receiver<()>, flume::Sender<()>) {
        let (held_tx, held_rx) = flume::bounded(1);
        let (release_tx, release_rx) = flume::bounded(1);
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((held_tx, release_rx));
        (held_rx, release_tx)
    }

    fn hold(&self) {
        let armed = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some((held, release)) = armed {
            let _ = held.send(());
            let _ = release.recv();
        }
    }
}

/// Holds the loop between picking the next run, prompted or not, and arming it, between
/// finding no stop waiting and claiming from the queue, or as a run looks for steers, so a test
/// acts inside that window.
#[cfg(debug_assertions)]
#[derive(Default)]
pub struct PickHold {
    pick: HoldPoint,
    claim: HoldPoint,
    steers: HoldPoint,
}

#[cfg(debug_assertions)]
impl PickHold {
    /// Holds the next pick: the receiver hears it held, and the sender lets it go.
    pub fn arm(&self) -> (flume::Receiver<()>, flume::Sender<()>) {
        self.pick.arm()
    }

    /// Holds the loop's next look at its queue, which comes after it found no stop waiting and
    /// before it takes the queue's dispatch lock, as [`Self::arm`] holds a pick.
    pub fn arm_claim(&self) -> (flume::Receiver<()>, flume::Sender<()>) {
        self.claim.arm()
    }

    fn hold(&self) {
        self.pick.hold();
    }

    /// Holds the running run's next look for steers, before it takes any, as [`Self::arm`]
    /// holds a pick.
    pub fn arm_steers(&self) -> (flume::Receiver<()>, flume::Sender<()>) {
        self.steers.arm()
    }

    fn hold_claim(&self) {
        self.claim.hold();
    }
}

/// The queue a run takes its steers from, held where a test armed [`PickHold::arm_steers`].
#[cfg(debug_assertions)]
struct HeldSteers {
    queue: Arc<QueueReceiver>,
    hold: Arc<PickHold>,
}

#[cfg(debug_assertions)]
impl InterruptSource for HeldSteers {
    fn poll(&self) -> Option<ExtractedCommand> {
        self.hold.steers.hold();
        self.queue.poll()
    }

    fn has_pending_input(&self) -> bool {
        self.queue.has_pending_input()
    }
}

/// Spawns `future` on an executor of its own, whose thread runs nothing else until the future
/// ends or its task is dropped. A [`PickHold`] blocks the thread polling the loop it holds, so
/// a loop a test may hold runs there, never stalling the global executor its session's other
/// tasks and links run on.
#[cfg(debug_assertions)]
fn spawn_apart<T: Send + 'static>(
    future: Pin<Box<dyn Future<Output = T> + Send + 'static>>,
) -> smol::Task<T> {
    let executor = smol::Executor::new();
    let (running, ended) = flume::bounded::<()>(1);
    let task = executor.spawn(async move {
        let _running = running;
        future.await
    });
    std::thread::spawn(move || smol::block_on(executor.run(ended.recv_async())));
    task
}

/// Tells a test when the loop next finds nothing to take up and waits for its next input, so the
/// test reads what the loop settled before that wait.
#[cfg(test)]
#[derive(Default)]
struct IdleWatch(StdMutex<Option<flume::Sender<()>>>);

#[cfg(test)]
impl IdleWatch {
    /// Hears the loop's next wait for input.
    fn arm(&self) -> flume::Receiver<()> {
        let (idle_tx, idle_rx) = flume::bounded(1);
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(idle_tx);
        idle_rx
    }

    fn waiting(&self) {
        let armed = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(idle) = armed {
            let _ = idle.send(());
        }
    }
}

/// The main run whose goal evaluation last deferred behind session work, as
/// the event stream reports it. Every forwarded event wakes the check-in and
/// the hooks' settle watch, since any of them can be that work settling.
#[derive(Default)]
struct GoalDeferral {
    run_id: StdMutex<Option<u64>>,
    changed: Event,
}

impl GoalDeferral {
    fn observe(&self, envelope: &Envelope) {
        if matches!(envelope.event, AgentEvent::GoalDeferred { .. }) {
            *self.lock() = Some(envelope.run_id);
        }
        self.wake();
    }

    /// Has the check-in and the settle watch look again.
    fn wake(&self) {
        self.changed.notify(usize::MAX);
    }

    fn deferred(&self, run_id: u64) -> bool {
        *self.lock() == Some(run_id)
    }

    fn lock(&self) -> MutexGuard<'_, Option<u64>> {
        self.run_id
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

/// Keeps the main run's `Done` from hosts until the run's end is stored, so
/// a host that reads storage once a run is done finds the run there.
#[derive(Default)]
struct RunEndHold(StdMutex<HeldRunEnd>);

#[derive(Default)]
struct HeldRunEnd {
    run_id: Option<u64>,
    done: Vec<Envelope>,
}

impl RunEndHold {
    fn lock(&self) -> MutexGuard<'_, HeldRunEnd> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn arm(&self, run_id: u64) {
        self.lock().run_id = Some(run_id);
    }

    /// Keeps `envelope` if it ends the armed run, and hands it back otherwise.
    fn hold(&self, envelope: Envelope) -> Option<Envelope> {
        let mut held = self.lock();
        let ends_run = held.run_id == Some(envelope.run_id)
            && envelope.subagent.is_none()
            && envelope.task.is_none()
            && matches!(envelope.event, AgentEvent::Done { .. });
        if !ends_run {
            return Some(envelope);
        }
        held.done.push(envelope);
        None
    }

    /// Disarms, handing back what was kept for the hosts.
    fn release(&self) -> Vec<Envelope> {
        let mut held = self.lock();
        held.run_id = None;
        mem::take(&mut held.done)
    }
}

/// Asks the event forwarder to record every envelope sent before the ask,
/// so a run is staged for storage only with everything it said, the spend
/// of each of its requests and its end among them.
struct ForwarderFlush(Sender<Sender<()>>);

impl ForwarderFlush {
    fn channel() -> (Self, Receiver<Sender<()>>) {
        let (asks, asked) = flume::unbounded();
        (Self(asks), asked)
    }

    /// Waits until the forwarder recorded every envelope sent before this
    /// call, or until it lets the ask go: when it is gone, or once a record
    /// failed and it stops the background, which may take as long as the
    /// database stays busy.
    async fn flushed(&self) {
        let (ack, acked) = flume::bounded(1);
        if self.0.send(ack).is_ok() {
            let _ = acked.recv_async().await;
        }
    }
}

/// Lets every ask to flush go unanswered for as long as the forwarder is
/// held up, so the loop stages its run without waiting on it, counting them
/// in `released`.
async fn let_flushes_go<T>(flushes: &Receiver<Sender<()>>, released: &mut usize) -> T {
    while flushes.recv_async().await.is_ok() {
        *released += 1;
    }
    futures_lite::future::pending().await
}

/// Holds the event forwarder back from every envelope until the loop asks
/// it to record them or stages a run, so a test sees what a run stores while
/// its forwarder is behind.
#[cfg(test)]
#[derive(Default)]
struct ForwardHold {
    held: AtomicBool,
    released: Event,
}

#[cfg(test)]
impl ForwardHold {
    fn arm(&self) {
        self.held.store(true, Ordering::Relaxed);
    }

    fn release(&self) {
        self.held.store(false, Ordering::Relaxed);
        self.released.notify(usize::MAX);
    }

    /// Resolves once the forwarder may take envelopes.
    async fn passable(&self) {
        loop {
            let released = self.released.listen();
            if !self.held.load(Ordering::Relaxed) {
                return;
            }
            released.await;
        }
    }
}

/// Resolves once `goal`'s wait on an outside change is over, never while it
/// is not waiting or already over.
async fn goal_wait_over(goal: &GoalHandle) {
    match goal.wait_left().filter(|left| !left.is_zero()) {
        Some(left) => {
            smol::Timer::after(left).await;
        }
        None => futures_lite::future::pending().await,
    }
}

/// The plan autopilot chose to implement, as the event stream reports it.
#[derive(Default)]
struct PlanHandoff(StdMutex<HandoffState>);

#[derive(Default)]
struct HandoffState {
    /// What the main agent last wrote to the session plan.
    written: Option<PlanWriteResult>,
    /// The main run whose review chose to implement it, and the decision's seq.
    chosen: Option<(u64, u32)>,
}

/// What the session's settings resolve against, and what its prompts run
/// with: what a controller selects lands here, the one copy every host shares.
#[derive(Clone)]
struct SessionChoices {
    models: ModelChoice,
    selected: Arc<StdMutex<Selected>>,
    cwd: PathBuf,
    /// What the user chose across sessions: the model per mode and the level per model.
    prefs: Arc<SelectionPrefs>,
}

struct Selected {
    model: Model,
    reasoning: Reasoning,
}

impl Selected {
    fn session_model(&self) -> SessionModel {
        SessionModel {
            model: self.model.clone(),
            thinking: self.reasoning.thinking.clone(),
            fast: self.reasoning.fast,
        }
    }

    fn request_options(&self) -> RequestOptions {
        RequestOptions {
            thinking: self.reasoning.thinking.clone(),
            fast: self.reasoning.fast,
            ..RequestOptions::default()
        }
    }
}

impl SessionChoices {
    fn new(params: &InteractiveParams, model: &Model, state_dir: &StateDir) -> Self {
        Self {
            models: ModelChoice::new(Arc::clone(&params.model_policy), params.timeouts),
            selected: Arc::new(StdMutex::new(Selected {
                reasoning: Reasoning::fitted(params.thinking.clone(), params.fast, model),
                model: model.clone(),
            })),
            cwd: params.initial_wd.clone(),
            prefs: SelectionPrefs::shared(state_dir),
        }
    }

    fn selected(&self) -> MutexGuard<'_, Selected> {
        lock_selected(&self.selected)
    }

    fn selection(&self, mode: Option<&AgentMode>) -> SessionSelection {
        let selected = self.selected();
        SessionSelection {
            mode: mode.map(SelectedMode::from),
            model: selected.model.spec(),
            thinking: selected.reasoning.thinking.label_for(&selected.model),
            fast: selected.reasoning.fast,
            in_force: None,
        }
    }
}

/// Tells every controller of the session what the next prompted run starts with, once a
/// selection changed it.
#[derive(Clone)]
struct SelectionNews {
    events: flume::WeakSender<Envelope>,
    choices: SessionChoices,
    route: Arc<InteractiveModeRoute>,
    in_force: Arc<ArcSwap<AgentMode>>,
}

impl SelectionNews {
    fn selection(&self) -> SessionSelection {
        SessionSelection {
            in_force: self.route.pending_in_force(&self.in_force.load()),
            ..self.choices.selection(self.route.mode.load().as_deref())
        }
    }

    fn announce_change(&self, before: &SessionSelection) {
        self.announce(before, self.selection());
    }

    fn announce(&self, before: &SessionSelection, after: SessionSelection) {
        if after != *before {
            announce_host(&self.events, SessionStateChange::Selection(after));
        }
    }
}

/// Where a model pick reaches the main run that is already under way.
struct MainSwitch {
    cancels: Arc<RunCancels>,
    effective: Arc<ArcSwap<ModelSlot>>,
    mode_route: Arc<InteractiveModeRoute>,
}

impl MainSwitch {
    /// Whether a pick that replaced `replaced` reaches the run under way, as the TUI's does:
    /// a prompted run on that model takes it, unless a mode change waits for the run to end
    /// and brings a model of its own then.
    fn takes(&self, replaced: &str) -> bool {
        self.cancels
            .current()
            .is_some_and(|run| !self.cancels.automatic(run))
            && self.effective.load().model.spec() == replaced
            && self.mode_route.adoption().is_none()
    }

    /// Whether a main run is under way, which a level pick reaches whatever started it.
    fn running(&self) -> bool {
        self.cancels.current().is_some()
    }

    fn request(&self, change: SettingsChange) {
        self.cancels.control().live.request(change);
    }
}

fn lock_selected(selected: &StdMutex<Selected>) -> MutexGuard<'_, Selected> {
    selected.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A user's guidance answered from what the session holds in memory, or
/// one that looks its task up in storage first.
enum Guided {
    Answered(Result<TaskGuideReceipt, GuideError>),
    Stored(Pin<Box<dyn Future<Output = Result<TaskGuideReceipt, GuideError>> + Send>>),
}

/// The controls of the task conversations running now, as their events announce them, so a
/// retry-now or a live switch can reach one.
#[derive(Default)]
struct TaskConversations(StdMutex<HashMap<String, ConversationControl>>);

impl TaskConversations {
    fn observe(&self, envelope: &Envelope) {
        let Some(task) = &envelope.subagent else {
            return;
        };
        let mut tasks = self.lock();
        if matches!(envelope.event, AgentEvent::Done { .. }) {
            tasks.remove(&task.task_id);
            return;
        }
        if let Some(control) = &task.control {
            tasks
                .entry(task.task_id.clone())
                .or_insert_with(|| control.clone());
        }
    }

    fn get(&self, task_id: &str) -> Option<ConversationControl> {
        self.lock().get(task_id).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, ConversationControl>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reads in the histories of the tasks a running session opened without them, through the
/// store that holds its record.
#[derive(Debug)]
struct StoredTaskHistories(Weak<Mutex<Option<SessionStore>>>);

impl TaskHistorySource for StoredTaskHistories {
    fn load(&self, task_id: &str) -> Result<(), TaskHistoryError> {
        let closed = || TaskHistoryError::Closed {
            task_id: task_id.to_owned(),
        };
        let store = self.0.upgrade().ok_or_else(closed)?;
        let mut store = store.lock_blocking();
        store
            .as_mut()
            .ok_or_else(closed)?
            .load_task_history(task_id)
    }
}

/// Moves a task's conversation to other settings, as the TUI's model and thinking pickers do.
#[derive(Clone)]
struct TaskSwitch {
    conversations: Arc<TaskConversations>,
    history: SubagentHistoryStore,
    store: Weak<Mutex<Option<SessionStore>>>,
}

impl TaskSwitch {
    /// Moves the running task `task_id` to `change` from its next request, or a stopped one
    /// for its next continuation.
    fn apply(&self, task_id: &str, change: SettingsChange) -> Result<TaskSwitched, ControlError> {
        if let Some(control) = self.conversations.get(task_id) {
            control.live.request(change);
            return Ok(TaskSwitched::Live);
        }
        self.history
            .retarget(
                task_id,
                change.model_spec(),
                change.thinking.map(StoredThinking::from),
            )
            .map(TaskSwitched::Retargeted)
            .map_err(|error| ControlError::Failed(error.to_string()))
    }

    /// The spec of a retarget the runtime still has to save.
    fn unsaved<'a>(&self, switched: &'a TaskSwitched) -> Option<&'a SubagentTaskSpec> {
        match switched {
            TaskSwitched::Retargeted(spec) => Some(spec),
            TaskSwitched::Live => None,
        }
    }

    /// Stores `spec` as the stopped task `task_id`'s, and resolves once it is saved.
    async fn save(&self, task_id: String, spec: SubagentTaskSpec) -> Result<(), ControlError> {
        let store = self.store.upgrade().ok_or(ControlError::Closed)?;
        let mut store = store.lock().await;
        let store = store
            .as_mut()
            .ok_or_else(|| ControlError::Failed(PERSIST_UNAVAILABLE.into()))?;
        store
            .hydrate(&SessionRows {
                calls: Vec::new(),
                streams: vec![task_id.clone()],
            })
            .map_err(|error| ControlError::Failed(format!("{PERSIST_FAILED}: {error}")))?;
        let messages = store
            .session
            .subagent_messages()
            .get(&task_id)
            .map(|messages| messages.as_ref().clone())
            .unwrap_or_default();
        store
            .session
            .set_subagent_history(task_id, messages, Some(spec));
        store
            .barrier()
            .acked()
            .await
            .map_err(|error| ControlError::Failed(format!("{PERSIST_FAILED}: {error}")))
    }

    /// [`Self::apply`], then [`Self::save`] what it left unsaved.
    async fn switch(
        self,
        task_id: String,
        change: SettingsChange,
    ) -> Result<TaskSwitched, ControlError> {
        let switched = self.apply(&task_id, change)?;
        if let Some(spec) = self.unsaved(&switched) {
            self.save(task_id, spec.clone()).await?;
        }
        Ok(switched)
    }
}

impl PlanHandoff {
    /// Records what `envelope` says of the plan, and returns a plan it wrote that differs from
    /// the last one.
    fn observe(&self, envelope: &Envelope) -> Option<PlanWriteResult> {
        if envelope.subagent.is_some() || envelope.task.is_some() {
            return None;
        }
        match &envelope.event {
            AgentEvent::ToolDone(done) => {
                let written = done.written_plan()?;
                let mut state = self.lock();
                (state.written.as_ref() != Some(&written))
                    .then(|| state.written.insert(written).clone())
            }
            AgentEvent::Autopilot(AutopilotEvent::ImplementPlan { seq }) => {
                self.lock().chosen = Some((envelope.run_id, *seq));
                None
            }
            _ => None,
        }
    }

    fn chosen_by(&self, run_id: u64) -> bool {
        self.lock().chosen.is_some_and(|(run, _)| run == run_id)
    }

    /// Takes the choice run `run_id` made, with the plan it chose, `None` when it made none
    /// or the plan is empty.
    fn take(&self, run_id: u64) -> Option<(u32, PlanWriteResult)> {
        let mut state = self.lock();
        let (_, seq) = state.chosen.take_if(|(run, _)| *run == run_id)?;
        let plan = state
            .written
            .clone()
            .filter(|plan| !plan.content().trim().is_empty())?;
        Some((seq, plan))
    }

    fn lock(&self) -> MutexGuard<'_, HandoffState> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// The implement run's opening, as the plan card's Implement words it. It is an autopilot
/// observation rather than a message, so the run reads as no human's.
fn implement_message(seq: u32, written: &PlanWriteResult) -> Message {
    Message::autopilot_observation(
        format!(
            "{}\n\n{}",
            plan::implement_header(written.target()),
            written.content()
        ),
        AutopilotOrigin {
            seq,
            kind: AutopilotMessageKind::Implement,
        },
    )
}

/// Sends what the host did outside any agent into the session's event stream, so it is
/// recorded and passed on as an agent's event is. The sender is weak, so the session's
/// forwarder still ends with its agents; past that the announcement has no one to reach.
fn announce_host(events: &flume::WeakSender<Envelope>, event: impl Into<AgentEvent>) {
    if let Some(sender) = events.upgrade() {
        EventSender::new(sender, HOST_EVENT_RUN_ID).try_send(event);
    }
}

/// `title` as a user names a session, its whitespace collapsed.
fn user_title(title: &str) -> Result<String, TitleError> {
    let title = normalize_title(title);
    if title.len() > MAX_TITLE_BYTES {
        return Err(TitleError::TooLong);
    }
    Ok(title)
}

/// Tells every controller the goal the session pursues now, once one set or cleared it.
fn announce_goal(events: &flume::WeakSender<Envelope>, goal: Option<&GoalSnapshot>) {
    announce_host(
        events,
        SessionStateChange::Goal {
            goal: goal.map(SessionGoal::from),
        },
    );
}

/// What an interactive session reads an engagement's caveats from, and where it announces them.
#[derive(Clone)]
struct AutopilotCheck {
    autopilot: AutopilotHandle,
    permissions: Arc<PermissionManager>,
    live_model: Arc<ArcSwap<LiveModel>>,
    model_policy: Arc<ModelPolicy>,
    events: flume::WeakSender<Envelope>,
}

impl AutopilotCheck {
    fn spawn(&self) {
        let check = self.clone();
        smol::spawn(async move {
            let chat_model = Arc::clone(&check.live_model.load().1);
            if let Some(caveats) = autopilot_caveats(
                &check.autopilot,
                check.permissions.decisions(),
                chat_model,
                Arc::clone(&check.model_policy),
            )
            .await
            {
                caveats.announce(&check.autopilot, |caveat| {
                    announce_host(&check.events, caveat);
                });
            }
        })
        .detach();
    }
}

/// Counts a run autopilot starts without a human. A budget that runs out ends autopilot,
/// never the run.
fn count_autopilot_continuation(autopilot: &AutopilotHandle, events: &flume::WeakSender<Envelope>) {
    if let Err(ended) = autopilot.try_continue(&autopilot.limits()) {
        announce_host(events, ended);
    }
}

/// What a subagent spent, which an engaged autopilot counts as the goal does. The main
/// agent counts its own turns, and the delegate's spend is counted where it is made.
fn record_subagent_autopilot_spend(
    autopilot: &AutopilotHandle,
    envelope: &Envelope,
    events: &flume::WeakSender<Envelope>,
) {
    if envelope.subagent.is_none() {
        return;
    }
    let (cost, billing) = match &envelope.event {
        AgentEvent::TurnComplete(turn) if turn.purpose != LedgerPurpose::Autopilot => {
            (turn.cost, turn.billing)
        }
        AgentEvent::ModelUsage {
            cost,
            billing,
            purpose,
            ..
        } if *purpose != LedgerPurpose::Autopilot => (*cost, *billing),
        _ => return,
    };
    if let Some(ended) = autopilot.record_spend(cost, billing, &autopilot.limits()) {
        announce_host(events, ended);
    }
}

/// What a side question, a controller's extraction or change request text, or the session's
/// title spent, which the goal and an engaged autopilot count as spend outside the agent's turns.
fn record_aside_spend(
    goal: &GoalHandle,
    autopilot: Option<&AutopilotHandle>,
    envelope: &Envelope,
    events: &flume::WeakSender<Envelope>,
) {
    let (usage, cost, billing) = match &envelope.event {
        AgentEvent::ModelUsage {
            usage,
            cost,
            billing,
            purpose: LedgerPurpose::Btw | LedgerPurpose::Extract | LedgerPurpose::ChangeRequest,
            ..
        } if envelope.run_id == HOST_EVENT_RUN_ID => (usage, cost, billing),
        AgentEvent::SessionTitle {
            usage,
            cost,
            billing,
            ..
        } => (usage, cost, billing),
        _ => return,
    };
    goal.record_external_usage(*usage, *cost, *billing);
    if let Some(autopilot) = autopilot
        && let Some(ended) = autopilot.record_spend(*cost, *billing, &autopilot.limits())
    {
        announce_host(events, ended);
    }
}

/// Resolves once `due` holds, looking again whenever an event is forwarded,
/// background work changes, the last foreground task ends, or the goal's wait
/// is over.
async fn until_due(
    due: impl Fn() -> bool,
    deferral: &GoalDeferral,
    goal: &GoalHandle,
    background: Option<&BackgroundTasks>,
    tasks: &CancelMap<String>,
) {
    loop {
        let forwarded = deferral.changed.listen();
        let background_changed = background.map(BackgroundTasks::listen);
        if due() {
            return;
        }
        futures_lite::future::or(
            futures_lite::future::or(
                futures_lite::future::or(forwarded, goal_wait_over(goal)),
                async {
                    match background_changed {
                        Some(changed) => changed.await,
                        None => futures_lite::future::pending().await,
                    }
                },
            ),
            async {
                if tasks.active_count() == 0 {
                    futures_lite::future::pending::<()>().await;
                }
                tasks.wait_for_idle().await;
            },
        )
        .await;
    }
}

/// The plan a session's record binds.
fn record_plan(meta: &SessionMeta) -> Option<PlanTarget> {
    match &meta.plan_target {
        Some(target) => Some(PlanTarget::from(target)),
        None => meta
            .plan_path
            .as_ref()
            .map(|path| PlanTarget::Local(path.into())),
    }
}

/// How a session's record keeps `mode`, unless it is one a record never keeps.
fn stored_mode(mode: &AgentMode) -> Option<StoredMode> {
    match mode {
        AgentMode::Build => Some(StoredMode::Build),
        AgentMode::Plan(_) => Some(StoredMode::Plan),
        AgentMode::ReadOnly => None,
    }
}

/// Saves the record, so a reopened session restores the mode now in force, and tells every
/// controller when it could not.
async fn save_mode_in_force(
    store: &Mutex<Option<SessionStore>>,
    events: &flume::WeakSender<Envelope>,
) {
    let barrier = store.lock().await.as_mut().map(SessionStore::barrier);
    if let Some(barrier) = barrier
        && let Err(error) = barrier.acked().await
    {
        warn!(%error, "the mode in force was not saved");
        announce_host(
            events,
            AgentEvent::Error {
                message: format!("{PERSIST_FAILED}: {error}"),
            },
        );
    }
}

/// The mode and plan the session was last saved in.
async fn stored_selection(
    store: &Mutex<Option<SessionStore>>,
) -> (Option<AgentMode>, Option<PlanTarget>) {
    let store = store.lock().await;
    let meta = store.as_ref().map(|store| &store.session.meta);
    let plan = meta.and_then(record_plan);
    let mode = meta
        .and_then(|meta| meta.mode)
        .and_then(|mode| agent_mode(mode, plan.as_ref()));
    (mode, plan)
}

/// The mode `mode` runs in, planning in `plan`; none for plan without one.
fn agent_mode(mode: StoredMode, plan: Option<&PlanTarget>) -> Option<AgentMode> {
    match (mode, plan) {
        (StoredMode::Build, _) => Some(AgentMode::Build),
        (StoredMode::Plan, Some(PlanTarget::Local(path))) => Some(AgentMode::Plan(path.clone())),
        (StoredMode::Plan, None) => None,
    }
}

/// The mode a reopened session ran in and the one it had selected, as its record keeps them.
/// A record saved before the mode in force was kept restores neither.
fn restored_modes(meta: &SessionMeta) -> Option<(AgentMode, Option<AgentMode>)> {
    let plan = record_plan(meta);
    let in_force = agent_mode(meta.execution_mode?, plan.as_ref())?;
    let selected = meta.mode.and_then(|mode| agent_mode(mode, plan.as_ref()));
    Some((in_force, selected))
}

/// What a run nobody typed starts under before a prompt set the session's
/// continuation: the mode the session was saved in, and the reasoning chosen for it.
async fn resting_continuation(
    store: &Mutex<Option<SessionStore>>,
    selected: &StdMutex<Selected>,
) -> (AgentMode, ThinkingConfig, bool) {
    let mode = stored_selection(store).await.0.unwrap_or(AgentMode::Build);
    let selected = lock_selected(selected);
    (
        mode,
        selected.reasoning.thinking.clone(),
        selected.reasoning.fast,
    )
}

/// A run nobody typed, under the mode of the last prompt that was typed. Like every run, it
/// takes the thinking and speed selected as it starts.
fn automatic_input(
    (mode, thinking, fast): &(AgentMode, ThinkingConfig, bool),
    preamble: Vec<Message>,
) -> AgentInput {
    AgentInput {
        paste_ranges: Vec::new(),
        message: String::new(),
        mode: mode.clone(),
        plan: None,
        thinking: thinking.clone(),
        fast: *fast,
        images: Vec::new(),
        documents: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        preamble,
        prompt: None,
        resume: false,
        message_id: None,
    }
}

/// A queue no session task claims from: the caller holds its receiver.
#[cfg(debug_assertions)]
fn detached_queue() -> (SessionQueue, QueueReceiver) {
    let (sender, receiver) = queue();
    (
        SessionQueue::new(sender, Arc::default(), Arc::new(|| None)),
        receiver,
    )
}

/// A goal's first run, which takes its condition as the prompt.
fn goal_kickoff_input(condition: &str) -> AgentInput {
    let mut input = drafted_input(QueuedMessage {
        text: condition.to_owned(),
        images: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    });
    input
        .preamble
        .push(goal_admission::kickoff_preamble(condition));
    input
}

/// The main agent records its own turns into the goal; what its subagents
/// spend is added here, as the TUI and print mode add it.
fn record_subagent_goal_usage(goal: &GoalHandle, envelope: &Envelope) {
    if envelope.subagent.is_none() {
        return;
    }
    match &envelope.event {
        AgentEvent::TurnComplete(turn) => {
            goal.record_external_usage(turn.usage, turn.cost, turn.billing);
        }
        AgentEvent::ModelUsage {
            usage,
            cost,
            billing,
            ..
        } => goal.record_external_usage(*usage, *cost, *billing),
        _ => {}
    }
}

/// What restarts the tasks the main chat started, and the `code` runs its open calls left running.
#[derive(Clone)]
struct TaskRestarter {
    background: BackgroundTasks,
    host: TaskHostContext,
    events: EventSender,
    state_dir: StateDir,
    /// The session's reasoning, which each restart reads as it runs.
    selected: Arc<StdMutex<Selected>>,
    /// The plan a tab's resume restarts under, as the host's tab restarts its own. A restart the
    /// session starts as it opens has none and plans in the host's context alone.
    selection: Option<RestartSelection>,
}

/// The plan a tab's resume restarts work under: the one its tab named.
#[derive(Clone)]
struct RestartSelection {
    route: Arc<InteractiveModeRoute>,
    store: Weak<Mutex<Option<SessionStore>>>,
}

impl RestartSelection {
    /// `host`'s context, planning in the plan its mode plans in, else the one the session
    /// names now.
    async fn context(
        &self,
        host: &TaskHostContext,
        cancel: CancelToken,
        events: EventSender,
        call_id: &str,
    ) -> Result<ToolContext, String> {
        let mut ctx = host.tool_context(cancel, events, call_id).await?;
        ctx.plan = match (ctx.mode.plan_target(), self.store.upgrade()) {
            (Some(plan), _) => Some(plan),
            (None, Some(store)) => unprompted_plan(&self.route, &store).await,
            (None, None) => None,
        };
        Ok(ctx)
    }
}

/// The context `selection` restarts work in, else `host`'s own, at the reasoning `selected`
/// holds now, stopped by `cancel`.
async fn restart_context(
    host: &TaskHostContext,
    selected: &StdMutex<Selected>,
    selection: Option<&RestartSelection>,
    cancel: CancelToken,
    events: EventSender,
    call_id: &str,
) -> Result<ToolContext, String> {
    let mut ctx = match selection {
        Some(selection) => selection.context(host, cancel, events, call_id).await?,
        None => host.tool_context(cancel, events, call_id).await?,
    };
    ctx.opts = lock_selected(selected).request_options();
    Ok(ctx)
}

impl Resumer for TaskRestarter {
    /// Admits the restart as a task of its own: awaited inside the session's
    /// start, the admission future overflows the executor thread's stack.
    fn resume_task(&mut self, job: &InterruptedJob, prompt: String) {
        let (background, host, events, selected, selection, job) = (
            self.background.clone(),
            self.host.clone(),
            self.events.clone(),
            Arc::clone(&self.selected),
            self.selection.clone(),
            job.clone(),
        );
        let held = background.hold_restart();
        smol::spawn(async move {
            let _held = held;
            let call_id = host.call_ids.fresh();
            let resumed = async {
                let mut ctx = restart_context(
                    &host,
                    &selected,
                    selection.as_ref(),
                    CancelToken::none(),
                    events,
                    &call_id,
                )
                .await?;
                ctx.jobs = Some(background.main_scope());
                background
                    .resume_interrupted(&ctx, &job, call_id.clone(), prompt)
                    .await
            };
            match resumed.await {
                Ok(card) => {
                    info!(task_id = %card.task_id, invocation_id = %card.invocation_id, "interrupted task resumed");
                }
                Err(error) => {
                    warn!(task_id = %job.task_id, %error, "interrupted task did not resume");
                    background.report_unresumed(&job, error).await;
                }
            }
        })
        .detach();
    }

    /// Picks a `code` run a crash cut off back up from its journal, its result mailed to the main
    /// chat as a report. The run counts as the session's work until it reports, and the
    /// session's next stop ends it.
    fn resume_code(&mut self, code_resume: CodeResume) {
        let (host, events, state_dir, session, selected, selection) = (
            self.host.clone(),
            self.events.clone(),
            self.state_dir.clone(),
            self.background.session_id(),
            Arc::clone(&self.selected),
            self.selection.clone(),
        );
        let (held, cancel) = self
            .background
            .hold_cancellable_restart(&code_resume.call_id);
        smol::spawn(async move {
            let _held = held;
            let ctx = restart_context(
                &host,
                &selected,
                selection.as_ref(),
                cancel,
                events,
                &code_resume.call_id,
            )
            .await;
            match ctx {
                Ok(ctx) => interrupted_code::resume(&ctx, state_dir, session, code_resume).await,
                Err(error) => {
                    warn!(run_id = %code_resume.run_id, %error, "interrupted code run did not resume");
                    interrupted_code::abandon(state_dir, vec![code_resume.run_id]).await;
                }
            }
        })
        .detach();
    }
}

impl TaskRestarter {
    fn abandon_code(&self, run_ids: Vec<String>) {
        if !run_ids.is_empty() {
            smol::spawn(interrupted_code::abandon(self.state_dir.clone(), run_ids)).detach();
        }
    }
}

/// What a session reopened with interrupted work does as it starts. Under
/// `auto` the tasks the main chat started restart at once, and the cut-off
/// turn resumes on its own; otherwise the next run only reads what was cut off.
/// A front end that `handed_resume` to the session, as a TUI tab does, has it start the run it
/// started itself: the cut-off turn even without background tasks, and a main chat that waited
/// on work none of which restarts.
fn start_interrupted(
    interruption: &Interruption,
    config: &AgentConfig,
    mut restarter: Option<TaskRestarter>,
    wakes_suppressed: bool,
    handed_resume: bool,
) -> (Option<HeldResume>, InterruptedNotice) {
    let choice = resume_choice(interruption, config, wakes_suppressed);
    let auto = choice == ResumeInterrupted::Auto;
    if let Some(restarter) = &mut restarter {
        let (resumes, mut abandoned) =
            interrupted_code::plan(&interruption.work, &interruption.dangling);
        match auto {
            true => resumes
                .into_iter()
                .for_each(|code_resume| restarter.resume_code(code_resume)),
            false => abandoned.extend(resumes.into_iter().map(|code_resume| code_resume.run_id)),
        }
        restarter.abandon_code(abandoned);
    }
    let mut restarter = restarter.filter(|_| auto);
    info!(
        main = ?interruption.main,
        cause = ?interruption.cause,
        tasks = interruption.work.resumable().count(),
        shells = interruption.work.shells.len(),
        attempts = interruption.attempts,
        ?choice,
        resuming = restarter.is_some(),
        "session reopened with interrupted work"
    );
    if let Some(restarter) = &mut restarter {
        for job in interruption.work.resumable() {
            restarter.resume_task(job, interruption.task_nudge(job));
        }
    }
    let working = interruption.main == MainState::Working;
    let waits_on_nothing = interruption.main == MainState::AwaitingBackground
        && interruption.work.resumable().next().is_none();
    let handed = auto && handed_resume && (working || waits_on_nothing);
    let resuming = restarter.is_some() || handed;
    let held = interruption.main_nudge(resuming).map(|nudge| HeldResume {
        nudge: Message::synthetic(nudge),
        starts: (restarter.is_some() && working) || handed,
        resume: resuming && working,
        limited: false,
    });
    (held, InterruptedNotice::new(interruption, resuming))
}

/// What `[agent] resume_interrupted` comes to for `interruption` now.
fn resume_choice(
    interruption: &Interruption,
    config: &AgentConfig,
    wakes_suppressed: bool,
) -> ResumeInterrupted {
    interruption.choice(
        config.resume_interrupted,
        config.resume_max_age_hours,
        now_epoch(),
        wakes_suppressed || config.leaves_interrupted,
    )
}

/// Drops the turn the session would take up again by itself, for a person who stopped the
/// session or moved its conversation on. A later opening does not take it up either.
async fn drop_held_turn(held: &RestoredInterruption, store: &Mutex<Option<SessionStore>>) {
    if !held.resume_owed() {
        return;
    }
    held.hold(None);
    if let Some(store) = &mut *store.lock().await {
        store.session.meta.open_run = None;
        if let Err(error) = store.record_kept().await {
            warn!(%error, "a dropped turn is still stored as open");
        }
    }
}

/// `mode`, unless a control has set the session's mode since.
fn routed_mode(route: &Arc<InteractiveModeRoute>, mode: ModeResolver) -> ModeResolver {
    let route = Arc::clone(route);
    Arc::new(move || {
        route
            .mode
            .load_full()
            .map_or_else(|| mode(), |mode| (*mode).clone())
    })
}

/// What `event` adds to the session's API spend, in USD; a subscription pays for the rest.
pub fn billed_cost(event: &AgentEvent) -> Option<f64> {
    let (cost, billing) = match event {
        AgentEvent::TurnComplete(turn) => (turn.cost, turn.billing),
        AgentEvent::ModelUsage { cost, billing, .. }
        | AgentEvent::SessionTitle { cost, billing, .. } => (*cost, *billing),
        _ => return None,
    };
    cost.filter(|_| matches!(billing, Billing::Api))
}

/// What the session billed before it resumed here, priced as the TUI prices a resume, without
/// touching the stored record.
fn restored_cost(session: &StoredSession, model: &Model) -> Option<f64> {
    let fast = session.meta.fast && model.supports_fast();
    settle_session(
        &session.token_usage,
        &mut session.usage_by_model().clone(),
        model,
        fast,
    )
    .billed
}

/// The session as hook events show it. Headless sessions have no `@name`, no groups and
/// no question tool, so they never wait on input, nor on an item autopilot left to them.
#[allow(clippy::too_many_arguments)]
fn session_view(
    session_id: SessionId,
    title: &str,
    mode: &AgentMode,
    goal: &GoalHandle,
    autopilot: Option<&AutopilotHandle>,
    cost: Option<f64>,
    status: SessionStatus,
    status_since: i64,
) -> SessionView {
    SessionView {
        id: session_id.to_string(),
        title: Untrusted::text(title),
        name: None,
        mode: mode_name(mode).into(),
        status,
        status_since,
        goal: goal.snapshot().map(|goal| GoalView {
            condition: goal.condition.to_string(),
            evaluations: goal.evaluations,
        }),
        autopilot: autopilot_view(autopilot, false),
        cost,
        groups: Vec::new(),
        work: WorkView::default(),
    }
}

/// What serves a session now, such as its hook runtime or its MCP servers. A local cd
/// stops it and starts another where the session moved to.
pub struct Live<T>(Arc<StdMutex<Option<T>>>);

impl<T: Clone> Live<T> {
    pub fn current(&self) -> Option<T> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn replace(&self, value: Option<T>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = value;
    }

    /// Takes `value` up while nothing serves the session.
    fn fill(&self, value: Option<&T>) {
        let mut current = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if current.is_none() {
            *current = value.cloned();
        }
    }
}

impl<T> Clone for Live<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Default for Live<T> {
    fn default() -> Self {
        Self::from(None)
    }
}

impl<T> From<Option<T>> for Live<T> {
    fn from(value: Option<T>) -> Self {
        Self(Arc::new(StdMutex::new(value)))
    }
}

/// Starts the MCP servers a session working in a directory has: the global ones, the ones the
/// directory configures, and the ones its client added.
pub type McpStart = Arc<dyn Fn(PathBuf) -> BoxFuture<'static, Option<McpHandle>> + Send + Sync>;

/// A session's hook runtime as the SDK serves it: the session's tally, and what its facts
/// and its hook runs read.
struct SdkHooks {
    shared: Arc<RunningHooks>,
    /// The mode a hook run starts in while no prompt has set the session's continuation.
    mode: ModeResolver,
    fast: bool,
    /// The session's autopilot, when its host gave it one.
    autopilot: Option<AutopilotHandle>,
}

impl SdkHooks {
    fn handle(&self) -> &HookHandle {
        self.shared.handle()
    }

    /// Lets the scripts message other sessions through `peer`, and wakes them for its messages.
    fn attach_peer(&self, peer: &PeerSession) {
        self.handle().attach_messaging(Some(peer.clone()));
        peer.set_observer(Some(self.handle().message_observer()));
    }

    /// Tells the runtime what the session looks like now: its facts, then what keeps it from
    /// settling. A `Busy` session is working.
    fn observe(&self, title: &str, goal: &GoalHandle, blockers: Vec<SettleBlocker>) {
        let status = if blockers.contains(&SettleBlocker::Busy) {
            SessionStatus::Working
        } else {
            SessionStatus::Idle
        };
        let facts = session_view(
            self.handle().session_id(),
            title,
            &(self.mode)(),
            goal,
            self.autopilot.as_ref(),
            self.shared.cost(),
            status,
            UNSTAMPED_STATUS,
        );
        self.shared.observe_in(
            ObservedSession {
                facts,
                goal: goal.snapshot(),
                wait: None,
                blockers,
            },
            || mode_name(&(self.mode)()),
        );
    }

    /// A main run started, so the session is busy until the forwarder hands over its end.
    fn run_started(&self, run_id: u64, started_by: StartedBy, title: &str, goal: &GoalHandle) {
        self.shared
            .run_started(run_id, started_by, self.shared.cost());
        self.observe(title, goal, vec![SettleBlocker::Busy]);
    }

    /// The mode, thinking and speed of a hook run no prompt has set them for.
    fn fallback(&self, thinking: &ThinkingConfig) -> (AgentMode, ThinkingConfig, bool) {
        ((self.mode)(), thinking.clone(), self.fast)
    }

    /// Sets the goal a claim asks for; a refusal reaches the host as a notice, and the turn
    /// starts either way.
    fn set_goal(&self, goal: &GoalHandle, claim: &OutboxClaim) {
        let autopilot_owns_goal = self
            .autopilot
            .as_ref()
            .is_some_and(AutopilotHandle::owns_goal);
        if let Some(requested) = &claim.goal
            && let Some(refusal) = set_claimed_goal(goal, requested, autopilot_owns_goal)
        {
            self.shared.announce(HookEvent::Notice {
                hook: claim.hook.clone(),
                fire_id: Some(claim.fire_id.clone()),
                text: refusal,
            });
        }
    }
}

/// The session's answer to its runtime's `SaveSession`: the record exists before the runtime
/// starts, so a save request only writes it again. A failure reaches the host as a run error.
/// It holds the store weakly: a client holding the runtimes past the session's close must not
/// keep its lease.
fn session_save(store: &Arc<Mutex<Option<SessionStore>>>, errors: EnvelopeSender) -> SessionSave {
    let store = Arc::downgrade(store);
    Arc::new(move |run_id| {
        let store = store.clone();
        let errors = errors.clone();
        Box::pin(async move {
            let Some(store) = store.upgrade() else {
                return false;
            };
            let Some(barrier) = store.lock().await.as_mut().map(|store| {
                store.keep_record();
                store.barrier()
            }) else {
                return false;
            };
            let Err(error) = barrier.acked().await else {
                return true;
            };
            let _ = EventSender::new(errors, run_id).send(AgentEvent::Error {
                message: format!("{PERSIST_FAILED}: {error}"),
            });
            false
        })
    })
}

/// Publishes what the runtime fired and what its scripts asked the session's frontends to show,
/// so every subscriber gets it, and wakes the loop for outbox and session news, until the
/// session's runtimes stop.
async fn serve_host_events(
    events: Receiver<HookEvent>,
    host: flume::WeakSender<Envelope>,
    wake: flume::Sender<()>,
) {
    while let Ok(event) = events.recv_async().await {
        match event {
            HookEvent::Outbox(_) | HookEvent::Session(_) => {
                let _ = wake.try_send(());
            }
            HookEvent::Firing { .. } | HookEvent::Notice { .. } => {
                announce_host(&host, AgentEvent::Hook(Box::new(event)));
            }
            HookEvent::Hook(_) | HookEvent::SaveSession => {}
        }
    }
}

/// What every hook runtime of a session starts from, whichever directory it serves.
#[derive(Clone)]
struct HookLaunch {
    params: HookParams,
    rules: Arc<dyn HookRules>,
}

impl HookLaunch {
    fn new(hook: HookParams, rules: Arc<dyn HookRules>) -> Self {
        Self {
            params: hook,
            rules,
        }
    }
}

/// A session's hook runtime, ready to start.
struct PendingHooks {
    deps: HookDeps,
    mode: ModeResolver,
    fast: bool,
}

impl PendingHooks {
    /// What the runtime starts from: the session as its record has it, working in `cwd`,
    /// having spent `cost`.
    fn new(
        launch: HookLaunch,
        cwd: PathBuf,
        store: &SessionStore,
        mode_route: &Arc<InteractiveModeRoute>,
        cost: Option<f64>,
        autopilot: Option<&AutopilotHandle>,
    ) -> Self {
        let HookLaunch {
            params: hook,
            rules,
        } = launch;
        let session_id = store.session.id;
        let mode = routed_mode(mode_route, hook.mode);
        let facts = session_view(
            session_id,
            &store.session.title,
            &mode(),
            &store.goal,
            autopilot,
            cost,
            SessionStatus::Idle,
            hook.clock.now_ms() / MILLIS_PER_SECOND,
        );
        let deps = HookDeps {
            state_dir: store.dir.clone(),
            session_id,
            cwd,
            frontend: hook.frontend,
            config: hook.config,
            controls: store.session.meta.hooks.clone(),
            facts,
            clock: hook.clock,
            rules: Some(rules),
        };
        Self {
            deps,
            mode,
            fast: hook.fast,
        }
    }

    /// Starts the runtime on `work`, and has every save of `store` keep its controls. Holding
    /// `store` keeps a save the runtime asks for until then. One that cannot start leaves the
    /// session without hooks.
    async fn start(
        self,
        work: &SessionRuntimes,
        store: &mut SessionStore,
        autopilot: Option<AutopilotHandle>,
    ) -> Option<SdkHooks> {
        let Self { deps, mode, fast } = self;
        let shared = work.start_hooks(deps).await?;
        store.hooks = Some(shared.handle().clone());
        Some(SdkHooks {
            shared,
            mode,
            fast,
            autopilot,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TitleError {
    #[error("the session is no longer running")]
    Ended,
    #[error("the session stores no conversation to name")]
    Unstored,
    #[error("a title holds at most {MAX_TITLE_BYTES} bytes")]
    TooLong,
    #[error("save the session's title: {0}")]
    Save(#[from] SessionError),
}

#[derive(Debug, thiserror::Error)]
pub enum GuideError {
    #[error("guidance needs a message")]
    Empty,
    #[error("guidance message is too large")]
    TooLarge,
    #[error("unknown task {0}")]
    UnknownTask(String),
    /// The task cannot take guidance now, such as one that settled.
    #[error("{0}")]
    Refused(String),
}

#[derive(Debug, thiserror::Error)]
pub enum RewindError {
    #[error("{0} is no prompt of the conversation")]
    UnknownPrompt(MessageId),
    #[error("the conversation has no prompt to go back to")]
    NoPrompt,
    #[error("prompts are waiting to run")]
    PromptsWaiting,
    /// A run was going when it was asked.
    #[error("the session is running a turn")]
    Busy,
    #[error("the session is no longer running")]
    Ended,
    #[error("the session stores no conversation to rewind")]
    Unstored,
    #[error("read the conversation: {0}")]
    History(#[from] HistoryProjectionError),
    #[error("save the rewound conversation: {0}")]
    Save(#[from] SessionError),
    /// The conversation has nothing to go back to where the anchor points.
    #[error(transparent)]
    UnknownAnchor(AnchorError),
}

/// An anchor the conversation lacks, or one it could not read for.
impl From<AnchorError> for RewindError {
    fn from(error: AnchorError) -> Self {
        match error {
            AnchorError::History(error) => Self::History(error),
            error => Self::UnknownAnchor(error),
        }
    }
}

/// What the session's loop applies between its runs, through
/// [`LiveSession::transition`].
enum TransitionRequest {
    Rewind {
        message: Option<MessageId>,
        response: flume::Sender<Result<(BeforePrompt, RestoreReport), RewindError>>,
    },
    Revert {
        action: RevertAction,
        response: flume::Sender<Result<(RestoreOutcome, RestoreReport), RewindError>>,
    },
    Apply {
        transition: Transition,
        reply: ControlReply<TransitionReceipt>,
    },
    /// A profile switch whose boundary the asker opened and was answered already, as a client
    /// that runs the session's transitions itself opens it, so the switch never waits for the
    /// run the boundary ends.
    Profile {
        boundary: u64,
        name: String,
        profile: Option<Arc<SystemPromptProfile>>,
    },
    /// What a client that runs the session's transitions itself hands over, as
    /// [`SessionSwaps::send`] maps it.
    Swap(Box<BoundarySwap>),
}

/// The rewinds and other transitions a test session was asked for, each waiting on the test's
/// answer.
#[cfg(debug_assertions)]
pub struct HeldRewinds(flume::Receiver<TransitionRequest>);

#[cfg(debug_assertions)]
impl HeldRewinds {
    /// The next transition applied in place: what it moves to and where its receipt goes.
    pub async fn next_applied(&self) -> (Transition, ControlReply<TransitionReceipt>) {
        match self.0.recv_async().await {
            Ok(TransitionRequest::Apply { transition, reply }) => (transition, reply),
            Ok(_) => panic!("the session was asked for a transition it does not apply in place"),
            Err(_) => panic!("the session ended before it was asked for a transition"),
        }
    }

    /// Whether nothing was asked of the session yet.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The next rewind asked for: the prompt it targets and where its answer goes.
    pub async fn next(
        &self,
    ) -> (
        Option<MessageId>,
        flume::Sender<Result<(BeforePrompt, RestoreReport), RewindError>>,
    ) {
        match self.0.recv_async().await {
            Ok(TransitionRequest::Rewind { message, response }) => (message, response),
            Ok(_) => panic!("the session was asked for a transition other than a rewind"),
            Err(_) => panic!("the session ended before it was asked to rewind"),
        }
    }
}

/// Where a client that opens the session's transition boundaries itself hands
/// the session each swap, which the session's loop takes up as the client's
/// own loop did.
#[derive(Clone)]
pub struct SessionSwaps {
    requests: flume::Sender<TransitionRequest>,
    /// Where the session's MCP commands go.
    mcp: Live<McpHandle>,
    ledger: Arc<SwapLedger>,
}

impl SessionSwaps {
    fn new(requests: flume::Sender<TransitionRequest>, mcp: Live<McpHandle>) -> Self {
        Self {
            requests,
            mcp,
            ledger: Arc::default(),
        }
    }

    /// Never waits for the loop: it takes `swap` up before it starts another run. The servers
    /// a local swap names take the session's MCP commands at once, as the client's own did.
    pub fn send(&self, swap: BoundarySwap) -> Result<(), ControlError> {
        if let Swap::Local { mcp: Some(mcp), .. } = &swap.swap {
            self.mcp.replace(mcp.clone());
        }
        self.ledger.handed.fetch_add(1, Ordering::SeqCst);
        self.requests
            .send(TransitionRequest::Swap(Box::new(swap)))
            .map_err(|_| ControlError::Closed)
    }
}

/// How many swaps the client handed the session's loop and how many the loop took up, the
/// record keeping what each moved. The loop takes swaps up only between runs, while the
/// client's state is saved mid-run too, so the two cannot share the loop's channel: a save of
/// that state waits here instead for every swap handed before it.
#[derive(Default)]
struct SwapLedger {
    handed: AtomicU64,
    taken: AtomicU64,
    took: Event,
}

impl SwapLedger {
    fn took_up(&self) {
        self.taken.fetch_add(1, Ordering::SeqCst);
        self.took.notify(usize::MAX);
    }

    /// Resolves once the loop took up every swap handed so far, or ended.
    fn caught_up(self: &Arc<Self>) -> impl Future<Output = ()> + Send + 'static + use<> {
        let ledger = Arc::clone(self);
        let handed = ledger.handed.load(Ordering::SeqCst);
        async move {
            loop {
                if ledger.taken.load(Ordering::SeqCst) >= handed {
                    return;
                }
                let listener = ledger.took.listen();
                if ledger.taken.load(Ordering::SeqCst) >= handed {
                    return;
                }
                listener.await;
            }
        }
    }
}

/// Counts every swap the loop will never take up as taken, so no save waits on it.
struct SwapsEnded(Arc<SwapLedger>);

impl Drop for SwapsEnded {
    fn drop(&mut self) {
        self.0.taken.store(u64::MAX, Ordering::SeqCst);
        self.0.took.notify(usize::MAX);
    }
}

/// The handles a session's loop shares with its turns, for a client that reads
/// the session beside them.
#[derive(Clone)]
pub struct SessionShares {
    pub history: SharedHistory,
    /// The model the session chose.
    pub model_slot: Arc<ArcSwap<ModelSlot>>,
    /// The model the session's last turn ran on.
    pub effective_model_slot: Arc<ArcSwap<ModelSlot>>,
    /// The mode the session's last turn ran in.
    pub execution_mode: Arc<ArcSwap<AgentMode>>,
    pub subagent_history: SubagentHistoryStore,
    /// The per-file locks its tools write under.
    pub path_locks: Arc<PathLocks>,
    pub mailbox: Option<SessionMailbox>,
    /// What `RunLearner` asks for a run through, while a learner runs.
    pub learner: Arc<ArcSwapOption<LearnerHandle>>,
    /// What a task continued outside a turn runs with, when [`TabRuntime::task_host`] asked
    /// for one and it could be built.
    pub task_host: Option<Arc<TaskHostContext>>,
    pub swaps: SessionSwaps,
    /// The session's registration with its peers, which follows it as it moves.
    pub peer: PeerSlot,
    /// Settings the next run adopts.
    settings: LiveSettings,
    /// Stopped by a model change, which leaves the warmed prefix behind.
    cache_warmer: WarmerRef,
    /// Whether the session's work failed to stop, which refuses its runs until a stop goes
    /// through.
    pub stop_latch: Arc<StopLatch>,
    /// Whether the session stands in a revert, as its record last said.
    pub revert_pending: Arc<RevertPending>,
    /// The session's side conversations, for a front end's tests to read.
    #[cfg(debug_assertions)]
    pub asides: Option<SessionAsides>,
}

impl SessionShares {
    /// The shares of a front end's copy of a session its host runs, which shows the front end's
    /// own model and writes under its own locks. The rest are inert stand-ins for what only the
    /// host's loop drives, until the host's snapshot fills them. A swap handed here is refused
    /// as closed.
    pub(crate) fn copied(model_slot: Arc<ArcSwap<ModelSlot>>, path_locks: Arc<PathLocks>) -> Self {
        Self {
            history: SharedHistory::default(),
            effective_model_slot: Arc::new(ArcSwap::new(model_slot.load_full())),
            model_slot,
            execution_mode: Arc::default(),
            subagent_history: SubagentHistoryStore::default(),
            path_locks,
            mailbox: None,
            learner: Arc::default(),
            task_host: None,
            swaps: SessionSwaps::new(flume::bounded(0).0, Live::default()),
            peer: PeerSlot::default(),
            settings: LiveSettings::default(),
            cache_warmer: WarmerRef::default(),
            stop_latch: Arc::default(),
            revert_pending: Arc::default(),
            #[cfg(debug_assertions)]
            asides: None,
        }
    }

    /// Hands the session new settings: its cache warming takes their mode at once, and its
    /// next run adopts the rest.
    pub fn publish_settings(&self, settings: SessionSettings) {
        self.cache_warmer.set_mode(settings.config.cache_warming);
        self.settings.publish(settings);
    }
}

/// What a revert or unrevert answers, with the conversation the session
/// starts again from when it moved, and what it left for the tab to follow.
type Reverted = (RestoreOutcome, Option<History>, RestoreReport);

enum RevertAction {
    Revert {
        at: HistoryAnchor,
        mode: RestoreMode,
    },
    Unrevert,
}

/// What a restored conversation is saved under: the session's model and
/// the permissions its record keeps.
struct Saving<'a> {
    model_spec: String,
    permissions: &'a PermissionManager,
}

type LiveModel = (Arc<dyn Provider>, Arc<Model>);

/// The hold `guard` keeps on the session's workspace siblings until the restore it was taken for
/// has answered, its boundary landed. Busy while a sibling works.
async fn hold_siblings(
    guard: Option<&dyn RestoreGuard>,
) -> Result<Option<SiblingHold>, RewindError> {
    match guard {
        Some(guard) => guard
            .hold_siblings()
            .await
            .map(Some)
            .ok_or(RewindError::Busy),
        None => Ok(None),
    }
}

/// What a controller's pick answers once `keeping` stored it, when the session keeps picks.
async fn kept<T>(
    picked: Result<T, ControlError>,
    keeping: Option<impl Future<Output = Result<(), ControlError>>>,
) -> Result<T, ControlError> {
    match keeping {
        Some(keeping) if picked.is_ok() => keeping.await.and(picked),
        _ => picked,
    }
}

/// A revert, unrevert or rewind as a control answers it: refused as busy, as the TUI refuses one
/// while a run goes.
fn restored(
    result: Result<(RestoreOutcome, RestoreReport), RewindError>,
) -> Result<Restored, ControlError> {
    match result {
        Ok((outcome, report)) => Ok(Restored {
            outcome,
            report: Some(report),
        }),
        Err(RewindError::Busy) => Ok(Restored::unreported(RestoreOutcome::Refused(
            RestoreRefusal::Busy,
        ))),
        Err(error) => Err(ControlError::Rewind(error)),
    }
}

/// The prompt that started the run going on `items`, the session's live conversation, as
/// the TUI finds it: past the standing reminders the run announced after it.
fn running_prompt(items: &[HistoryItem]) -> Option<BeforePrompt> {
    let started = items.iter().rev().find(|item| match &item.kind {
        HistoryItemKind::User {
            origin: UserOrigin::Turn,
            ..
        } => true,
        HistoryItemKind::User {
            origin: UserOrigin::Observation,
            text,
            ..
        } => !standing_reminder(text),
        _ => false,
    })?;
    before_prompt(items, started.group_id)
}

/// Whether `text` is a standing reminder a run announces, such as its environment.
fn standing_reminder(text: &str) -> bool {
    crate::prompt::STANDING_KINDS
        .iter()
        .any(|markers| markers.iter().any(|marker| text.contains(marker)))
}

/// What [`InteractiveHandle::fork`] read of the session for [`fork_session`].
struct ForkRequest {
    at: Option<HistoryAnchor>,
    into: Option<Box<ForkInto>>,
    permission_mode: PermissionMode,
    /// The prompt of the run going when the fork was asked.
    running: Option<BeforePrompt>,
    /// The mode the session's next prompted run starts in.
    mode: Option<Arc<AgentMode>>,
    keeps_item_ids: bool,
}

/// `source` with everything it holds unread read in from the record in `dir`.
fn read_in_everything(
    dir: &StateDir,
    mut source: StoredSession,
) -> Result<StoredSession, ControlError> {
    if !source.is_fully_read() {
        SessionDatabase::open(dir)
            .and_then(|database| database.hydrate_all(&mut source))
            .map_err(|error| ControlError::Failed(error.to_string()))?;
    }
    Ok(source)
}

/// Writes the fork [`InteractiveHandle::fork`] describes and reads it back. What `source`
/// holds unread is read in first, so the fork carries every output and stream.
fn fork_session(
    dir: &StateDir,
    source: StoredSession,
    request: ForkRequest,
) -> Result<ForkedSession, ControlError> {
    let failed = |error: &dyn Display| ControlError::Failed(error.to_string());
    let source = &read_in_everything(dir, source)?;
    let unknown = |error| match error {
        SessionForkError::UnknownPrompt(message) => {
            ControlError::Rewind(RewindError::UnknownPrompt(message))
        }
        error => failed(&error),
    };
    let ForkRequest {
        at,
        into,
        permission_mode,
        running,
        mode,
        keeps_item_ids,
    } = request;
    let drafted = |text, images| Some(ForkDraft { text, images });
    let (through, draft) = match (at, running) {
        (Some(HistoryAnchor::Prompt { message }), _) => {
            let prompt = stored_prompt(source, message).map_err(unknown)?;
            (Some(prompt.head), drafted(prompt.text, prompt.images))
        }
        (Some(at), _) => {
            let target = stored_anchor_target(source, &at)
                .map_err(|error| ControlError::Rewind(error.into()))?;
            let draft = target
                .draft
                .and_then(|(text, images)| drafted(text, images));
            (Some(target.head), draft)
        }
        (None, Some(running)) => (
            stored_prompt(source, running.message)
                .ok()
                .map(|prompt| prompt.head),
            drafted(running.text, running.images),
        ),
        (None, None) => (None, None),
    };
    let ForkInto {
        session: fork,
        lease,
        place,
    } = match into {
        Some(into) => *into,
        None => {
            let session = SessionRef::generate();
            let lease = SessionLease::acquire(dir, session.id()).map_err(|error| failed(&error))?;
            ForkInto {
                session,
                lease: Arc::new(lease),
                place: None,
            }
        }
    };
    let (plan, warning) = match stored_plan_copy(source, mode.as_deref()) {
        Some(copy) => match copy_plan(dir, source, copy) {
            Ok(plan) => (Some(plan), None),
            Err(error) => (None, Some(format!("{PLAN_COPY_FAILED}: {error}"))),
        },
        None => (None, None),
    };
    let target = ForkTarget {
        start: ForkStart {
            mode: mode.as_deref().and_then(stored_mode).or(source.meta.mode),
            system_prompt_profile: Some(
                source
                    .meta
                    .system_prompt_profile
                    .clone()
                    .unwrap_or_else(|| BUILTIN_PROFILE_NAME.to_owned()),
            ),
            plan,
            draft: draft.clone(),
            keeps_item_ids,
        },
        ..ForkTarget::placed(&fork, source, place.as_ref(), Some(permission_mode))
    };
    match through {
        Some(head) => fork_stored_session_through(dir, source, target, head),
        None => fork_stored_session(dir, source, target),
    }
    .map_err(unknown)?;
    let session = crate::load_stored_session(fork.id(), dir).map_err(|error| failed(&error))?;
    Ok(ForkedSession {
        session,
        lease,
        draft,
        warning,
    })
}

/// The plan a fork of `source` copies: the one its next prompted run plans in, else the
/// one its record binds, ready when the record says so.
fn stored_plan_copy(source: &StoredSession, mode: Option<&AgentMode>) -> Option<ForkedPlan> {
    let stored = record_plan(&source.meta);
    let target = mode.and_then(AgentMode::plan_target).or(stored.clone())?;
    Some(ForkedPlan {
        written: source.meta.plan_written && stored.as_ref() == Some(&target),
        target,
    })
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InteractiveStartError(String);

/// The shared settings joined with the endpoint active when the run starts.
/// Without one the service has no engine and every feature stays off.
fn initialize_decisions(
    config: &DecisionsConfig,
    state_dir: &StateDir,
) -> Result<Option<Decisions>, InteractiveStartError> {
    resolve_active_decisions(config, state_dir, ProvidersConfig::load)
        .and_then(|config| Decisions::new(config, state_dir))
        .map(Some)
        .map_err(|error| InteractiveStartError(format!("{DECISIONS_STARTUP_FAILED}: {error}")))
}

/// The permissions the session checks with: its tab's, which come set up, or ones it builds
/// and sets up from its params and its record. Those it builds with an engine of its own
/// come with the follow that keeps that engine on the active decision endpoint.
fn session_permissions(
    params: &mut InteractiveParams,
    store: &mut SessionStore,
    autopilot: Option<&AutopilotHandle>,
) -> Result<(Arc<PermissionManager>, Option<DecisionsFollow>), InteractiveStartError> {
    if let Some(permissions) = &params.tab.permissions {
        permissions.enter(&params.space);
        return Ok((Arc::clone(permissions), None));
    }
    let (decisions, follows) = match params.tab.decisions.clone() {
        Some(decisions) => (Some(decisions), false),
        None => (
            initialize_decisions(&params.decisions_config, &store.dir)?,
            true,
        ),
    };
    let permissions = Arc::new(PermissionManager::new_persistent_in(
        params.permissions_config.clone(),
        params.initial_wd.clone(),
        Arc::clone(&params.plugin_rules),
        store.dir.clone(),
    ));
    permissions.enter(&params.space);
    if let Some(mode) = params.seed_permission_mode.take() {
        permissions.set_seed_mode(mode);
    }
    permissions.set_decisions(decisions.map(|service| service.for_session(store.session.id)));
    permissions.set_autopilot(autopilot.cloned());
    permissions.load_structured_conversation_rules(std::mem::take(
        &mut params.structured_permission_rules,
    ));
    permissions.set_session_mode(params.session_permission_mode.take());
    permissions
        .attach_permission_publication(store.permission_publication().map_err(|error| {
            InteractiveStartError(format!(
                "Conversation permission storage unavailable: {error}"
            ))
        })?)
        .map_err(|error| {
            InteractiveStartError(format!(
                "Failed to attach conversation permissions: {error}"
            ))
        })?;
    let decisions_follow =
        follows.then(|| follow::follow_session(&permissions, store.session.id, &store.dir));
    Ok((permissions, decisions_follow))
}

pub struct PreparedInteractive {
    params: InteractiveParams,
    /// The stored transcript, restored once the background runtime has said
    /// which of its open calls Caudra stopping cut off.
    items: Vec<HistoryItem>,
    model: Model,
    provider: Arc<dyn Provider>,
    store: SessionStore,
    changes: SessionChanges,
}

impl PreparedInteractive {
    /// The session's MCP servers, and how a local cd starts the ones of where it moved to.
    pub fn set_mcp(&mut self, mcp_handle: Option<McpHandle>, start: McpStart) {
        self.params.mcp_handle = mcp_handle;
        self.params.mcp_start = Some(start);
    }

    /// Replaces the provider the model resolved to, so a frontend's tests can
    /// script the model while the rest of the session runs for real.
    #[cfg(debug_assertions)]
    pub fn set_provider(&mut self, provider: Arc<dyn Provider>) {
        self.provider = provider;
    }
}

/// The process's messaging host, or `None` if it failed to start.
pub fn messaging_host() -> Option<Arc<PeerHost>> {
    PeerHost::start()
        .inspect_err(|error| warn!(%error, "agent messaging unavailable"))
        .ok()
        .map(Arc::new)
}

fn messaging_eligible(params: &InteractiveParams) -> bool {
    params
        .peer_host
        .as_ref()
        .is_some_and(|host| host.messaging())
}

pub async fn prepare_interactive(
    mut params: InteractiveParams,
) -> Result<PreparedInteractive, InteractiveStartError> {
    params.model_policy = Arc::new(params.model_policy.within(&params.space));
    params
        .prompt_profiles
        .resolve(params.system_prompt_profile_name.as_deref())
        .map_err(|error| InteractiveStartError(error.to_string()))?;
    if let Some(profile) = &params.system_prompt_profile {
        profile
            .tools()
            .validate_bindings(params.registry.iter().iter().map(|entry| entry.name()))
            .map_err(InteractiveStartError)?;
    }
    if !messaging_eligible(&params) {
        params.peer_host = None;
        params
            .excluded_tools
            .extend_from_slice(crate::tools::native::peers::TOOL_NAMES);
    }
    let items = std::mem::take(&mut params.initial_history);
    let (model, provider) = match &params.tab.model {
        Some(slot) => {
            let slot = slot.load();
            (slot.model.clone(), Arc::clone(&slot.provider))
        }
        None => {
            let mut model = params.model.clone();
            let provider: Arc<dyn Provider> =
                provider::from_model_async(&mut model, params.timeouts)
                    .await
                    .map(Arc::from)
                    .map_err(|error| InteractiveStartError(error.user_message()))?;
            (model, provider)
        }
    };
    let working_dir = params.initial_wd.to_string_lossy().into_owned();
    let session_id = params.session_id.id();
    let (spec, lease) = (model.spec(), Arc::clone(&params.session_lease));
    let unavailable =
        |error: SessionError| InteractiveStartError(format!("{PERSIST_UNAVAILABLE}: {error}"));
    let mut store = match params.prepared_session.take() {
        Some(HandedSession::Prepared { session, storage }) => {
            prepared_store(session, storage, lease)?
        }
        Some(HandedSession::Read(opened)) => {
            SessionStore::reread_if_changed(*opened, &working_dir, &spec, lease)
                .map_err(unavailable)?
        }
        None => SessionStore::open(session_id, &working_dir, &spec, lease).map_err(unavailable)?,
    };
    store.drops_empty = params.tab.drops_empty;
    store
        .verify_start_version(params.expected_write_version)
        .map_err(|error| {
            InteractiveStartError(format!("Session changed before startup: {error}"))
        })?;
    store.enter(&params.space);
    store.set_system_prompt_profile(params.system_prompt_profile_name.as_deref());
    let changes =
        SessionChanges::open(&mut store.session, &params.change_stores, &params.snapshots);
    let reconciled = changes
        .reconcile(&mut store.session, changes.first, &params.snapshots)
        .await;
    for notice in &reconciled.notices {
        warn!(%session_id, notice, "file revert reconciled at start");
    }
    let meta = &store.session.meta;
    params.tab.reconcile_reports.publish(&ReconcileReport {
        notices: reconciled.notices,
        pending_revert: meta.pending_revert.clone(),
        unrecorded: meta.unrecorded.clone(),
    });
    store
        .barrier()
        .acked()
        .await
        .map_err(|error| InteractiveStartError(format!("{PERSIST_FAILED}: {error}")))?;
    Ok(PreparedInteractive {
        params,
        items,
        model,
        provider,
        store,
        changes,
    })
}

/// The store of the session its front end prepared, under `lease`. Storage
/// is not read, and the workspace is not resumed again.
fn prepared_store(
    session: Box<StoredSession>,
    storage: StateDir,
    lease: Arc<SessionLease>,
) -> Result<SessionStore, InteractiveStartError> {
    lease
        .validate(&storage, session.id)
        .map_err(|error| InteractiveStartError(error.to_string()))?;
    let created = session.persisted_write_version().is_none();
    Ok(SessionStore::from_session(
        storage, *session, created, lease,
    ))
}

pub async fn spawn_prepared_interactive(
    prepared: PreparedInteractive,
) -> Result<InteractiveHandle, InteractiveStartError> {
    spawn_prepared_session(prepared, false).await
}

pub async fn spawn_persistent_interactive(
    params: InteractiveParams,
) -> Result<InteractiveHandle, InteractiveStartError> {
    spawn_prepared_persistent_interactive(prepare_interactive(params).await?).await
}

/// A prepared session that runs background tasks and delivers their outcomes.
pub async fn spawn_prepared_persistent_interactive(
    prepared: PreparedInteractive,
) -> Result<InteractiveHandle, InteractiveStartError> {
    spawn_prepared_session(prepared, true).await
}

pub(crate) fn peer_name(title: &str) -> String {
    let mut name = title.to_owned();
    bound_label(&mut name);
    name
}

/// Cancels the run `target` names. The group work that run took in pauses before the cancel
/// lands, so no other member takes it over.
fn cancel_session_run(
    cancels: &RunCancels,
    peer: Option<&PeerSession>,
    target: CancelTarget,
) -> CancelOutcome {
    if let Some(peer) = peer
        && cancels.current().is_some_and(|running| match target {
            CancelTarget::Current => true,
            CancelTarget::Run(run_id) => run_id == running,
        })
    {
        peer.pause_for_cancel();
    }
    cancels.cancel(target)
}

/// A tab's session earns its row at its first run, which publishes the conversation's
/// permissions on it. Nobody waits on the outcome, so a failure is logged.
async fn publish_stored_permissions(
    store: &Mutex<Option<SessionStore>>,
    permissions: &PermissionManager,
) {
    let Some(publication) = store.lock().await.as_mut().map(|store| {
        store.keep_record();
        store.stored_permission_publication()
    }) else {
        return;
    };
    if let Err(error) =
        publication.and_then(|publication| permissions.attach_permission_publication(publication))
    {
        warn!(%error, "the session's conversation permissions were not published");
    }
}

async fn session_title(store: &Mutex<Option<SessionStore>>) -> String {
    store
        .lock()
        .await
        .as_ref()
        .map(|store| store.session.title.clone())
        .unwrap_or_default()
}

/// Puts the session's stop signal on `run`, which took `queued` from the queue, until the
/// returned task is cancelled. It names the run, so a stop meant for it never reaches a later
/// one. A stop sent before `queued` was queued was meant for the idle session, so it never
/// cancels the run.
fn cancel_on_stop(
    cancels: &Arc<RunCancels>,
    run: &ArmedRun,
    stops: &flume::Receiver<QueuePosition>,
    queued: Option<QueueItemId>,
) -> smol::Task<bool> {
    let cancels = Arc::clone(cancels);
    let stops = stops.clone();
    let run_id = run.run_id();
    smol::spawn(async move {
        while let Ok(seen) = stops.recv_async().await {
            if queued.is_some_and(|item| item.queued_since(seen)) {
                continue;
            }
            cancels.cancel(CancelTarget::Run(run_id));
            return true;
        }
        false
    })
}

#[cfg(debug_assertions)]
static BACKGROUND_REFUSED: AtomicBool = AtomicBool::new(false);

/// Refuses background tasks to the next session that starts them, until dropped.
#[cfg(debug_assertions)]
pub struct Refuse;

#[cfg(debug_assertions)]
impl Refuse {
    pub fn next() -> Self {
        BACKGROUND_REFUSED.store(true, Ordering::SeqCst);
        Self
    }
}

#[cfg(debug_assertions)]
impl Drop for Refuse {
    fn drop(&mut self) {
        BACKGROUND_REFUSED.store(false, Ordering::SeqCst);
    }
}

/// The session's background tasks, their guidance routed through `guidance`, or none when they
/// cannot start: the session then runs without them until a boundary starts them.
async fn start_background(
    state_dir: StateDir,
    session_id: SessionId,
    guidance: &TaskGuidance,
) -> Option<BackgroundTasks> {
    #[cfg(debug_assertions)]
    if BACKGROUND_REFUSED.swap(false, Ordering::SeqCst) {
        return None;
    }
    let tasks = BackgroundTasks::spawn(state_dir, session_id)
        .await
        .map_err(|error| warn!(%error, %session_id, "{BACKGROUND_UNAVAILABLE}"))
        .ok()?;
    tasks.attach_guidance(guidance.clone());
    Some(tasks)
}

/// Starts what a boundary owes the session when no owner handed it runtimes: the background
/// tasks that never started, and the hooks that start stopped.
struct OwedRuntimes {
    background_enabled: bool,
    state_dir: StateDir,
    session_id: SessionId,
    work: SessionRuntimes,
    resources: SessionResourceSlot,
    hook_launch: Option<HookLaunch>,
    store: Arc<Mutex<Option<SessionStore>>>,
    mode_route: Arc<InteractiveModeRoute>,
    autopilot: Option<AutopilotHandle>,
    live_hooks: Live<HookHandle>,
    task_guidance: TaskGuidance,
}

impl OwedRuntimes {
    /// Starts `background` when it never started, and brings the turns and readers up to date
    /// with it.
    async fn start(&self, assembler: &mut TurnAssembler, background: &mut Option<BackgroundTasks>) {
        assembler.adopt_settings();
        if !self.background_enabled || background.is_some() {
            return;
        }
        *background =
            start_background(self.state_dir.clone(), self.session_id, &self.task_guidance).await;
        self.work
            .start(WorkStart {
                background: background.clone(),
                hooks: None,
            })
            .await;
        assembler.base_mut().background = background.clone();
        let readers = SessionReadResources {
            background: background.clone(),
            ..SessionReadResources::clone(&self.resources.load())
        };
        self.resources.replace(Arc::new(readers));
    }

    /// Restarts at `cwd` the hooks that stopped, or that served the directory the
    /// session left when it `relocated`, with the controls they had.
    async fn restart_hooks(
        &self,
        hooks: &mut Option<Arc<SdkHooks>>,
        peer: Option<&PeerSession>,
        cwd: PathBuf,
        relocated: bool,
    ) {
        if relocated {
            self.work.stop_hooks().await;
        }
        if self.work.hooks().is_some() {
            return;
        }
        let Some(previous) = hooks.take() else {
            return;
        };
        *hooks = match (&self.hook_launch, &mut *self.store.lock().await) {
            (Some(launch), Some(store)) => {
                if previous.handle().is_booted() {
                    store.session.meta.hooks = Some(saved_controls(previous.handle()));
                }
                PendingHooks::new(
                    launch.clone(),
                    cwd,
                    store,
                    &self.mode_route,
                    previous.shared.cost(),
                    self.autopilot.as_ref(),
                )
                .start(&self.work, store, self.autopilot.clone())
                .await
                .map(Arc::new)
            }
            _ => None,
        };
        if let (Some(peer), Some(hooks)) = (peer, &*hooks) {
            hooks.attach_peer(peer);
        }
        self.live_hooks
            .replace(hooks.as_ref().map(|hooks| hooks.handle().clone()));
    }
}

/// Stops the session's work, or says why it did not stop.
pub(crate) async fn stop_session_work(background: Option<&BackgroundTasks>) -> Result<(), String> {
    drain_work(background)
        .await
        .inspect_err(|error| warn!(%error, "session work stop failed"))
}

/// Stops the session's work for its loop, latching its runs while a stop failed and rearming the
/// background work its front end rearmed meanwhile once one went through, and tells the
/// session's tab what its deliveries and stops came to.
#[derive(Clone)]
struct WorkStop {
    latch: Arc<StopLatch>,
    reports: Broadcast<DeliveryReport>,
}

impl WorkStop {
    async fn stop(&self, background: Option<&BackgroundTasks>) {
        let _ = self.settle(background, stop_session_work(background)).await;
    }

    /// Stops what can still stop, as [`Self::stop`] does. A failed background still has its
    /// tasks stopped, and fails the stop only with a failure it meets while stopping. Counting
    /// its standing failure would hold the latch for good. Says why the work did not stop.
    async fn stop_live(&self, background: Option<&BackgroundTasks>) -> Result<(), String> {
        let failed = background.filter(|tasks| tasks.failure().is_some());
        let live = background.filter(|_| failed.is_none());
        let stopped = async {
            if let Some(tasks) = failed
                && let Err(error) = tasks.stop_after_failure().await
            {
                warn!(%error, "session work stop failed");
                return Err(error);
            }
            stop_session_work(live).await
        };
        self.settle(live, stopped).await
    }

    /// Settles the latch on `stopped`, rearming `background` once a stop went through.
    async fn settle(
        &self,
        background: Option<&BackgroundTasks>,
        stopped: impl Future<Output = Result<(), String>>,
    ) -> Result<(), String> {
        let covered = self.latch.begin();
        let stopped = stopped.await;
        if self.latch.settle(stopped.is_ok(), covered)
            && let Some(background) = background
        {
            background.rearm();
        }
        if let Err(error) = &stopped {
            self.reports
                .publish(&DeliveryReport::StopFailed(error.clone()));
        }
        stopped
    }
}

/// Holds `background` still for a workspace change, through `held` when that already holds it.
pub(crate) async fn prepare_background_transition(
    background: Option<&BackgroundTasks>,
    held: Option<BackgroundTransition>,
) -> Result<Option<BackgroundTransition>, String> {
    let Some(background) = background else {
        return Ok(None);
    };
    if background.active_count() > 0 || background.has_pending() {
        return Err("Workspace changes require quiescent background tasks".into());
    }
    let transition = match held.filter(|held| held.holds(background)) {
        Some(held) => held,
        None => background.suspend()?,
    };
    transition.drain().await?;
    Ok(Some(transition))
}

async fn finalize_background_history(
    background: &BackgroundTasks,
    messages: &[Message],
) -> Result<(), String> {
    background.finalize_messages(messages).await?;
    background.settle_launches(messages).await?;
    Ok(())
}

/// Settles what runs delivered once a save holding them went through: the background
/// reports and peer messages `history` carries are accepted, and a retrying delivery
/// recovers. Work whose state cannot be settled stops through `work_stop`.
async fn settle_saved_delivery(
    background: Option<&BackgroundTasks>,
    peer: Option<&PeerSession>,
    history: &History,
    retry: &mut DeliveryRetry,
    events: &EventSender,
    work_stop: &WorkStop,
) {
    if let Some(recovered) = retry.recover() {
        info!(
            attempts = recovered.attempts,
            "session save recovered; deliveries resume"
        );
        work_stop
            .reports
            .publish(&DeliveryReport::Recovered(recovered));
    }
    if let Some(peer) = peer {
        peer.checkpoint(history.active_items(), &[]);
    }
    if let Some(tasks) = background
        && let Err(message) = finalize_background_history(tasks, history.as_slice()).await
    {
        let _ = events.send(AgentEvent::Error { message });
        work_stop.stop(background).await;
    }
}

/// Backs delivery off after a failed save, leaving running work alone: what the save
/// held stays claimed until a later one goes through.
fn owe_save(retry: &mut DeliveryRetry, error: &str, reports: &Broadcast<DeliveryReport>) {
    let scheduled = retry.fail(Instant::now());
    warn!(
        attempt = scheduled.attempt,
        retry_in_ms = scheduled.delay.as_millis(),
        %error,
        "session save failed; delivery retrying"
    );
    reports.publish(&DeliveryReport::Retrying {
        retry: scheduled,
        error: error.to_owned(),
    });
}

pub async fn spawn_interactive(
    params: InteractiveParams,
) -> Result<InteractiveHandle, InteractiveStartError> {
    let prepared = prepare_interactive(params).await?;
    spawn_prepared_interactive(prepared).await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ToolOutput;
    use crate::session::control::QueueControl;
    use caudra_storage::id::ControllerId;

    use caudra_config::ToolKey;
    use caudra_config::decisions::{AutoRestriction, FeatureMode};
    use caudra_config::limits::{Blocked, LevelOwner, LimitPart, ModelUse, Refusal};
    use caudra_hooks::event::{ArmedReason, EventDetail, GoalVerdict as FinishedVerdict};
    use caudra_hooks::request::GoalClaim;
    use caudra_hooks::snapshot::FiringStatus;
    use caudra_providers::{ContentBlock, Role};
    use caudra_providers::{HistoryItemKind, TokenUsage};
    use caudra_storage::autopilot::{AutopilotBudget, AutopilotStopper};
    use caudra_storage::background::{JobKind, JobOwner};
    use caudra_storage::engine_decisions::StoredDecisionAnchor;
    use caudra_storage::media::StoredMedia;
    use caudra_storage::permission_state::PermissionRuleRecord;
    use caudra_storage::permission_state::mutation::{
        PermissionMutation, PermissionRecordIdentity, prepare_mutation,
    };
    use caudra_storage::sessions::{RecordCoverage, generate_title};
    use caudra_storage::spaces::GENERAL;
    use caudra_storage::tool_ledger::ToolOutcome;
    use caudra_storage::tool_outputs::ToolOutputStore;
    use caudra_storage::usage_ledger::UsageLedger;
    use caudra_workspace::WorkspaceChangeService;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;

    use crate::agent::aside::{AsideStep, AsideStepKind};
    use crate::agent::change_recording::ChangeRecorder;
    use crate::agent::change_recording::fixture::FakeChanges;
    use crate::agent::tool_dispatch::SOURCE_NATIVE;
    use crate::autopilot::{ActionName, AutopilotDecision, DecisionKind, StoodDown};
    use crate::decisions::{DecisionFeature, NoteAnchor, NoteOutcome};
    use crate::headless::test_support::{
        ANSWER, ARMED_TRIGGER, CHANGE_PROMPT, CHILD_TASK, COMPACTION_SUMMARY, CONTROLLER_LABEL,
        COURIER, CWD, ENGAGEMENT_LOGGED, EVENT_WRITE_FAILED, FIRST_ENGAGEMENT, FIRST_RUN, GOAL,
        GOAL_FINISHED_TRIGGER, GOAL_REASON, GOALS, GREETER, IDLE_CARRIES_RUN, IDLE_TRIGGER,
        LOG_BODY, MODEL_SPEC, NO_HOOKS, OTHER_GOAL, PERMISSION_COMMAND, PERMISSION_REQUEST_ID,
        PERMISSION_TOOL, PLAN_ANNOUNCED, PLAN_FILE, PLAN_TEXT, PLAN_WRITE_CALL, PLANNING_PROMPT,
        PROMPT, REFUSAL_NOTICED, RETRY_UNREPORTED, STOP_FAILURE_UNREPORTED, STOP_LATCH_IGNORED,
        TestSession, WATCHER, answered, background_child, barrier, child, displayed, ended,
        fired_on, firing, load, message_body, notice, pending_permission, permission_manager,
        prompt, register, run_turn, served, served_beside, session_id, shutdown_interactive,
        store_in, stored, text_answer, unoffered_call, within,
    };
    #[cfg(unix)]
    use crate::headless::test_support::{CANCEL_PAUSES, PAUSING};
    use crate::hooks::clock::FakeClock;
    use crate::hooks::frontend::stop_runtime;
    use crate::hooks::manager::{GOAL_OWNED_BY_AUTOPILOT, HookRuntime};
    use crate::hooks::testing::HookFixture;
    use crate::permissions::{PermissionAnswer, PermissionLifetime, PermissionRequest};
    use crate::prompt::ResolvedSlots;
    use crate::restart::{RestoredInterruption, RestoredWork, StopCause};

    use crate::code::output::{
        CodeCall, CodeCallStatus, CodeOutput, CodeProgressEvent, HostedResult,
    };
    use crate::session::changes::ChangeServiceFactory;
    #[cfg(unix)]
    use crate::session::control::CancelTarget;
    use crate::session::control::Controller;
    use crate::session::live_media::{Served, publishers};
    use crate::session::scheduler::{DELIVERY_NOTICE_AFTER, Recovered, STOP_FAILED_REFUSAL};
    use crate::session::shown_media::saved_session_shows;
    use crate::session::turn::refreshed_environment;
    use crate::tools::TODOWRITE_TOOL_NAME;
    use crate::tools::native::plan::{self, PlanTarget, PlanWriteResult};

    use crate::types::{RenderDisplay, TodoPriority, TodoStatus};
    use crate::worktree::git::fixture::{Repository, git};
    use crate::{
        GoalResult, GoalVerdict, PromptAdmission, SubagentHistoryError, SubagentInfo, TextOutput,
    };

    const PERMISSION_OPTION: &str = "allow_exact";

    const LOST_PERMISSION_ACK: &str = "permission committed but acknowledgment lost";

    const FIRST_COST: f64 = 1.0;

    const SECOND_COST: f64 = 2.0;

    const AT_SOURCE_COST: f64 = 4.0;

    const FENCED_RUN: u64 = 7;

    const REQUEST_TOKENS: u64 = 100;

    /// The unoffered call, then the answer.
    const REQUESTS_MADE: usize = 2;

    const RUN_STORED_WHOLE: &str =
        "a stored run must hold the spend of every request it made, and its end";

    const FLUSH_LET_GO: &str = "a flush no forwarder can answer must return";

    const COVERED_STORE: &str = "covered-store";

    const QUEUED_PROMPT: &str = "queued while a controller held it";

    const FIRST_TODO_CALL: &str = "todo-1";

    const REVISED_TODO_CALL: &str = "todo-2";

    const FIRST_TODO: &str = "draft the schema";

    const REVISED_TODO: &str = "backfill the rows";

    const CONTINUATION: &str = "continuation-call";

    /// A stop that reaches a run late, though it was sent before the run's input was queued,
    /// leaves the run alone, and one sent after cancels it.
    #[test_case(false ; "sent_before_the_input_was_queued")]
    #[test_case(true ; "sent_after_the_input_was_queued")]
    fn a_stop_cancels_a_run_only_when_sent_after_its_input_was_queued(after: bool) {
        smol::block_on(async {
            let cancels = Arc::new(RunCancels::default());
            let run = cancels.arm(FIRST_RUN);
            let before = QueuePosition::now();
            let queued = QueueItemId::new();
            let (stops, stopped) = flume::unbounded();
            let stop = cancel_on_stop(&cancels, &run, &stopped, Some(queued));
            stops
                .send(if after { QueuePosition::now() } else { before })
                .unwrap();
            drop(stops);

            assert_eq!(stop.await, after);
            assert_eq!(run.token().is_cancelled(), after);
        });
    }

    #[test]
    fn print_session_is_saved_before_it_can_hold_outputs() {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let session = session_id();
        let params = HeadlessParams {
            session_id: session,
            space: SpaceContext::detached(),
            model: Model::from_spec(MODEL_SPEC).unwrap(),
            config: AgentConfig::default(),
            permissions_config: PermissionsConfig::default(),
            decisions_config: DecisionsConfig::default(),
            seed_permission_mode: None,
            snapshots: SnapshotsConfig::default(),
            change_stores: ChangeStores::default(),
            timeouts: Timeouts::default(),
            prompt: String::new(),
            thinking: crate::ThinkingConfig::default(),
            images: Vec::new(),
            prompt_slots: ResolvedSlots::default(),
            session_hooks: None,
            system_prompt_profile: None,
            system_prompt: None,
            append_system_prompt: None,
            output: None,
            prompt_profiles: Arc::new(PromptProfileCatalog::default()),
            excluded_tools: Vec::new(),
            mcp_handle: None,
            initial_wd: PathBuf::from(CWD),
            fast: false,
            model_policy: Arc::new(ModelPolicy::default()),
            plugin_rules: Arc::default(),
            goal: GoalHandle::default(),
            autopilot: None,
            peer_host: None,
        };

        let _store = open_print_store(&params, state_dir.clone(), CWD).unwrap();

        let stored = StoredSession::load(session, &state_dir).unwrap();
        assert_eq!((stored.cwd.as_str(), stored.space()), (CWD, Some(GENERAL)));
        assert_eq!(write_version(&temp), 0);
        let outputs = ToolOutputStore::new(state_dir);
        let output = outputs.put(session, CHANGE_PROMPT).unwrap();
        assert_eq!(
            outputs.load_text(session, output.id).unwrap(),
            CHANGE_PROMPT
        );
    }

    #[test]
    fn refreshed_checkout_follows_the_session_directory_and_current_branch() {
        const WORKTREE: &str = "headless-checkout";
        const FIRST_BRANCH: &str = "before-refresh";
        const SECOND_BRANCH: &str = "after-refresh";
        let repository = Repository::new();
        let worktree = repository.sibling(WORKTREE);
        git(
            &repository.root,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                FIRST_BRANCH,
                &worktree.to_string_lossy(),
            ],
        );
        let vars = template::Vars::new().set("{cwd}", worktree.to_string_lossy().into_owned());
        let vars = refreshed_environment(&vars, template::env_vars());
        assert!(
            vars.apply(crate::prompt::CHECKOUT_SLOT)
                .contains(FIRST_BRANCH)
        );
        git(&worktree, &["checkout", "--quiet", "-b", SECOND_BRANCH]);
        let refreshed = refreshed_environment(&vars, template::env_vars());
        assert!(
            refreshed
                .apply(crate::prompt::CHECKOUT_SLOT)
                .contains(SECOND_BRANCH)
        );
        assert!(
            !refreshed
                .apply(crate::prompt::CHECKOUT_SLOT)
                .contains(FIRST_BRANCH)
        );
        assert_eq!(refreshed.apply("{cwd}"), worktree.to_string_lossy());
    }

    #[test_case(true, Some(CWD) ; "a_local_run_records_in_its_directory")]
    #[test_case(false, None ; "a_local_run_without_a_store_records_nothing")]
    fn a_run_records_where_its_session_lives(store: bool, root: Option<&str>) {
        let factory: ChangeServiceFactory = Arc::new(|_: &Path| {
            Some(Arc::new(FakeChanges::default()) as Arc<dyn WorkspaceChangeService>)
        });
        let mut session = StoredSession::new(MODEL_SPEC, CWD);

        let changes = SessionChanges::open(
            &mut session,
            &ChangeStores::new(store.then_some(factory)),
            &SnapshotsConfig::default(),
        );

        assert_eq!(
            changes.recorder.as_ref().map(ChangeRecorder::root),
            root.map(Path::new)
        );
    }

    #[test]
    fn a_local_run_without_a_store_covers_nothing() {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session
            .replace_messages(History::new(vec![Message::user(CHANGE_PROMPT.into())]).into_items());
        session.meta.record_coverage = Some(RecordCoverage {
            store: COVERED_STORE.to_owned(),
            since: None,
        });

        SessionChanges::open(
            &mut session,
            &ChangeStores::default(),
            &SnapshotsConfig::default(),
        );

        assert_eq!(session.meta.record_coverage, None);
    }

    #[test_case(AutoRestriction::None, false; "passive_config")]
    #[test_case(AutoRestriction::Always, true; "restricted_without_endpoint")]
    fn decision_startup_preserves_marker_only_config_and_session_isolation(
        auto_restriction: AutoRestriction,
        restricted: bool,
    ) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let config = DecisionsConfig {
            auto_restriction,
            ..DecisionsConfig::default()
        };
        let first = initialize_decisions(&config, &state).unwrap().unwrap();
        let second = initialize_decisions(&config, &state).unwrap().unwrap();
        let manager = permission_manager();
        manager.set_decisions(Some(first.clone()));
        assert_eq!(
            manager.decisions().unwrap().config().restricts_auto(),
            restricted
        );
        first.mark_flagged();
        assert!(manager.decisions().unwrap().is_tainted());
        assert!(!second.is_tainted());
    }

    #[test]
    fn invalid_decision_startup_is_an_actionable_error_not_an_absent_service() {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let config = DecisionsConfig {
            timeout_ms: 0,
            ..DecisionsConfig::default()
        };
        let error = initialize_decisions(&config, &state).err().unwrap();
        assert!(error.to_string().contains(DECISIONS_STARTUP_FAILED));
    }

    #[test]
    fn no_active_endpoint_starts_a_service_without_an_engine() {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let decisions = initialize_decisions(&DecisionsConfig::default(), &state)
            .unwrap()
            .unwrap();
        assert!(decisions.endpoint().is_none());
        assert!(
            DecisionFeature::ALL
                .iter()
                .all(|feature| !decisions.enabled(feature))
        );
    }

    #[test_case("!pwd", Some("pwd"); "visible_command")]
    #[test_case("!! pwd", Some("pwd"); "hidden_command")]
    #[test_case("!  printf ok", Some("printf ok"); "extra_spacing")]
    #[test_case("!", None; "empty_command")]
    #[test_case("not a command", None; "ordinary_prompt")]
    #[test_case(" !pwd", None; "leading_space")]
    fn direct_shell_commands_require_a_nonempty_leading_sigil(
        prompt: &str,
        expected: Option<&str>,
    ) {
        assert_eq!(direct_shell_command(prompt), expected);
    }

    #[test]
    fn session_store_rejects_duplicate_active_open() {
        let tmp = TempDir::new().unwrap();
        let first = store_in(&tmp);

        assert!(matches!(
            SessionStore::open_in(
                StateDir::from_path(tmp.path().to_path_buf()),
                session_id(),
                CWD,
                MODEL_SPEC,
            ),
            Err(caudra_storage::sessions::SessionError::SessionInUse { id }) if id == session_id()
        ));

        drop(first);
        assert_eq!(store_in(&tmp).session.id, session_id());
    }

    #[test]
    fn a_new_session_is_first_stored_with_its_space() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let lease = Arc::new(SessionLease::acquire(&dir, session_id()).unwrap());
        let mut store =
            SessionStore::open_in_with_lease(dir.clone(), session_id(), CWD, MODEL_SPEC, lease)
                .unwrap();
        assert!(!store.session.is_persisted());

        store.enter(&SpaceContext::enter(&dir, None, GENERAL).unwrap());
        store.save().unwrap();

        let database = SessionDatabase::open_state(&dir).unwrap();
        let stored = database.spaces().session_space(session_id()).unwrap();
        assert_eq!(stored, Some(GENERAL));
    }

    fn write_version(tmp: &TempDir) -> i64 {
        SessionDatabase::open(&StateDir::from_path(tmp.path().to_path_buf()))
            .unwrap()
            .load_with_cursor::<HistoryItem, TokenUsage, ToolOutput>(session_id())
            .unwrap()
            .1
            .write_version()
    }

    fn conversation_permission() -> PermissionRuleRecord {
        let request = PermissionRequest::from_legacy(
            PERMISSION_REQUEST_ID.into(),
            ToolKey::native(PERMISSION_TOOL),
            vec![PERMISSION_COMMAND.into()],
            serde_json::json!({"command": PERMISSION_COMMAND}),
            Path::new(CWD),
            false,
        );
        PermissionRuleRecord::conversation(
            request
                .option_rule(PERMISSION_OPTION, PermissionLifetime::Conversation)
                .unwrap(),
        )
        .unwrap()
    }

    struct LostAckPublication(Arc<SessionPermissionPublication>);

    impl PermissionPublication for LostAckPublication {
        fn snapshot(&self) -> Result<PermissionSnapshot, PermissionEditError> {
            self.0.snapshot()
        }

        fn commit(
            &self,
            prepared: &PreparedPermissionMutation,
        ) -> Result<PermissionCommitReceipt, PermissionEditError> {
            self.0.commit(prepared)?;
            Err(PermissionEditError::Storage(LOST_PERMISSION_ACK.into()))
        }

        fn receipt(
            &self,
            operation_id: OperationId,
        ) -> Result<Option<PermissionCommitReceipt>, PermissionEditError> {
            self.0.receipt(operation_id)
        }
    }

    #[test_case(false; "revoked")]
    #[test_case(true; "deleted")]
    fn publication_receipts_never_replay_retired_authority(deleted: bool) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let lease = Arc::new(SessionLease::acquire(&dir, session_id()).unwrap());
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.id = session_id();
        let mut store = SessionStore::from_session(dir, session, true, lease);
        let publication = store.permission_publication().unwrap();
        let initial = publication.snapshot().unwrap();
        assert!(initial.revision.row_present);
        assert_eq!(load(&tmp).id, session_id());
        let record = conversation_permission();
        let owner = PermissionOwner::Conversation(session_id());
        let approval = prepare_mutation(
            vec![initial],
            PermissionMutation::Create {
                destination: owner.clone(),
                records: Box::new([record.clone()]),
            },
        )
        .unwrap();
        let receipt = publication.commit(&approval).unwrap();
        let approved = publication.snapshot().unwrap();
        if deleted {
            publication
                .database
                .lock()
                .unwrap()
                .delete(session_id(), None)
                .unwrap();
        } else {
            let revoke = prepare_mutation(
                vec![approved.clone()],
                PermissionMutation::Revoke {
                    source: PermissionRecordIdentity {
                        owner,
                        record_id: record.id,
                    },
                },
            )
            .unwrap();
            publication.commit(&revoke).unwrap();
        }
        let retired = publication.snapshot().unwrap();
        assert_eq!(
            publication.receipt(approval.operation_id()).unwrap(),
            Some(receipt.clone())
        );
        assert_eq!(publication.commit(&approval).unwrap(), receipt);
        assert_eq!(publication.snapshot().unwrap(), retired);
        assert!(!retired.records.iter().any(PermissionRuleRecord::is_active));
        approved
            .apply_to_meta(session_id(), &mut store.session.meta)
            .unwrap();
        if deleted {
            assert!(store.save().is_err());
            assert!(!publication.snapshot().unwrap().revision.row_present);
        } else {
            store.save().unwrap();
            assert_eq!(
                store.session.meta.structured_permission_rules,
                retired.records
            );
            assert_eq!(
                store.session.meta.permission_generation,
                retired.revision.generation
            );
            assert_eq!(load(&tmp).meta.structured_permission_rules, retired.records);
        }
    }

    #[test_case(false; "other_conversation")]
    #[test_case(true; "other_database")]
    fn publication_rejects_foreign_permission_owners(other_database: bool) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let publication = store.permission_publication().unwrap();
        let other_tmp = TempDir::new().unwrap();
        let mut other = SessionStore::open_in(
            if other_database {
                StateDir::from_path(other_tmp.path().to_path_buf())
            } else {
                store.dir.clone()
            },
            if other_database {
                session_id()
            } else {
                SessionId::generate()
            },
            CWD,
            MODEL_SPEC,
        )
        .unwrap();
        let other_publication = other.permission_publication().unwrap();
        let before = publication.snapshot().unwrap();
        let other_before = other_publication.snapshot().unwrap();
        let mutation = prepare_mutation(
            vec![other_before.clone()],
            PermissionMutation::Create {
                destination: other_before.revision.owner.clone(),
                records: Box::new([conversation_permission()]),
            },
        )
        .unwrap();
        assert!(publication.commit(&mutation).is_err());
        assert_eq!(publication.snapshot().unwrap(), before);
        assert_eq!(other_publication.snapshot().unwrap(), other_before);
        assert!(
            publication
                .receipt(mutation.operation_id())
                .unwrap()
                .is_none()
        );
    }

    #[test_case(false; "publisher")]
    #[test_case(true; "attached_manager")]
    fn publication_retains_the_session_lease(attached: bool) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let publication = store.permission_publication().unwrap();
        let permissions = permission_manager();
        if attached {
            permissions
                .attach_permission_publication(publication.clone())
                .unwrap();
        }
        drop(store);
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        assert!(matches!(
            SessionLease::acquire(&dir, session_id()),
            Err(SessionError::SessionInUse { .. })
        ));
        drop(publication);
        if attached {
            assert!(matches!(
                SessionLease::acquire(&dir, session_id()),
                Err(SessionError::SessionInUse { .. })
            ));
        }
        drop(permissions);
        assert!(SessionLease::acquire(&dir, session_id()).is_ok());
    }

    #[test]
    fn new_session_is_loadable_before_first_turn() {
        let tmp = TempDir::new().unwrap();
        store_in(&tmp);
        let loaded = load(&tmp);
        assert_eq!(loaded.id, session_id());
        assert_eq!(loaded.cwd, CWD);
        assert_eq!(loaded.model, MODEL_SPEC);
        assert!(loaded.messages().is_empty());
        assert_eq!(write_version(&tmp), 0);
    }

    #[test]
    fn startup_rejects_a_cursor_newer_than_the_caller_snapshot() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        assert!(store.verify_start_version(None).is_ok());
        store
            .record_turn(
                &History::new(vec![Message::user("newer".into())]),
                MODEL_SPEC.into(),
                &permission_manager(),
            )
            .unwrap();
        drop(store);
        let reopened = store_in(&tmp);

        assert!(matches!(
            reopened.verify_start_version(Some(0)),
            Err(caudra_storage::sessions::SessionError::ConcurrentSessionWriter { .. })
        ));
        assert!(reopened.verify_start_version(Some(1)).is_ok());
        assert!(matches!(
            reopened.verify_start_version(None),
            Err(caudra_storage::sessions::SessionError::AlreadyExists { .. })
        ));
    }

    #[test]
    fn record_turn_persists_messages_and_title() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let messages = vec![Message::user("fix the login bug".into())];
        let history = History::new(messages.clone());
        store
            .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();

        let loaded = load(&tmp);
        assert_eq!(loaded.messages().len(), 1);
        assert_eq!(loaded.title, generate_title(&messages));
    }

    #[test]
    fn record_turn_persists_observations() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let history = History::new(vec![
            Message::user("fix the login bug".into()),
            Message::observation("build failed".into()),
        ]);
        store
            .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();

        let loaded = load(&tmp);
        assert_eq!(loaded.messages().len(), 2);
        let restored = History::restored(loaded.messages().to_vec()).unwrap();
        assert!(restored.as_slice()[1].is_observation());
    }

    #[test]
    fn record_turn_round_trips_managed_output_ref() {
        let tmp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(tmp.path().to_path_buf());
        let mut store = store_in(&tmp);
        let output_ref = ToolOutputStore::new(state_dir)
            .put(session_id(), "full output")
            .unwrap();
        let history = History::new(vec![
            Message::user("inspect".into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    "read-1",
                    "read",
                    serde_json::json!({}),
                )],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "read-1".into(),
                    content: "preview".into(),
                    is_error: false,
                    output_ref: Some(output_ref.clone()),
                }],
                ..Default::default()
            },
        ]);

        store
            .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();

        let loaded = load(&tmp);
        let restored = loaded.messages().iter().find_map(|item| match &item.kind {
            HistoryItemKind::ToolResult { output_ref, .. } => output_ref.as_ref(),
            _ => None,
        });
        assert_eq!(restored, Some(&output_ref));
    }

    #[test]
    fn reopening_resumes_existing_session() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        store
            .record_turn(
                &History::new(vec![Message::user("first prompt".into())]),
                MODEL_SPEC.into(),
                &permission_manager(),
            )
            .unwrap();
        drop(store);
        let version_before_reopen = write_version(&tmp);

        let mut store = store_in(&tmp);
        assert_eq!(store.session.messages().len(), 1);
        assert_eq!(write_version(&tmp), version_before_reopen);

        let mut history = History::restored(store.session.messages().to_vec()).unwrap();
        history.push(Message::user("second prompt".into()));
        store
            .record_turn(&history, "other/model".into(), &permission_manager())
            .unwrap();

        let loaded = load(&tmp);
        assert_eq!(loaded.messages().len(), 2);
        assert_eq!(loaded.model, "other/model");
    }

    fn open_todo(content: &str) -> Vec<TodoItem> {
        vec![TodoItem {
            content: content.into(),
            status: TodoStatus::InProgress,
            priority: TodoPriority::High,
        }]
    }

    fn record_todo_update(
        store: &mut SessionStore,
        history: &mut History,
        call_id: &str,
        todos: Vec<TodoItem>,
    ) {
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                call_id,
                TODOWRITE_TOOL_NAME,
                serde_json::json!({}),
            )],
            ..Default::default()
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: call_id.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        });
        store
            .session
            .insert_tool_output(call_id.into(), ToolOutput::TodoList(todos));
        store
            .record_turn(history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();
    }

    /// The first list is compacted away before the second is written, so a
    /// reopened session reads across the seam, and a head rewound to the
    /// compaction summary predates the second list.
    #[test_case(false => Some(open_todo(REVISED_TODO)) ; "the_latest_list")]
    #[test_case(true => Some(open_todo(FIRST_TODO)) ; "the_list_at_a_rewound_head")]
    fn a_reopened_session_restores_its_todo_list(rewound: bool) -> Option<Vec<TodoItem>> {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let mut history = History::new(vec![Message::user(PLANNING_PROMPT.into())]);
        record_todo_update(
            &mut store,
            &mut history,
            FIRST_TODO_CALL,
            open_todo(FIRST_TODO),
        );
        let seam = history.item_at_message_boundary(history.len());
        history.replace_superseding(vec![Message::user(COMPACTION_SUMMARY.into())], seam);
        let summary_head = history.item_head();
        record_todo_update(
            &mut store,
            &mut history,
            REVISED_TODO_CALL,
            open_todo(REVISED_TODO),
        );
        if rewound {
            store.session.meta.history_head = summary_head;
            store.save().unwrap();
        }
        drop(store);

        store_in(&tmp).todos()
    }

    #[test]
    fn newer_cursor_never_authenticates_an_older_headless_snapshot() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let mut original = StoredSession::new(MODEL_SPEC, CWD);
        original.id = session_id();
        original.save(&dir).unwrap();
        let stale = crate::load_stored_session(session_id(), &dir).unwrap();
        let mut current = crate::load_stored_session(session_id(), &dir).unwrap();
        current.set_title("current".into());
        current.save(&dir).unwrap();
        let lease = Arc::new(SessionLease::acquire(&dir, stale.id).unwrap());
        let mut store = SessionStore::from_session(dir, stale, false, lease);
        store.session.set_title("stale".into());

        let error = store.save().unwrap_err();

        assert!(matches!(
            error,
            caudra_storage::sessions::SessionError::ConcurrentSessionWriter { .. }
        ));
    }

    /// Which submit fails: either event's, or the barrier's own.
    #[test_case(0; "first_event")]
    #[test_case(1; "second_event")]
    #[test_case(2; "the_barrier")]
    fn a_barrier_never_reports_success_over_a_failed_write(failing: usize) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let fail = |store: &SessionStore| {
            store
                .writer
                .fail_next_save_sync(StorageError::Io(io::Error::other(EVENT_WRITE_FAILED)).into());
        };
        for event in 0..2 {
            if event == failing {
                fail(&store);
            }
            store.record_event(&main_run(answered(0.0))).unwrap();
        }
        if failing == 2 {
            fail(&store);
        }

        let error = smol::block_on(store.barrier().acked()).unwrap_err();

        assert!(error.to_string().contains(EVENT_WRITE_FAILED), "{error}");
        smol::block_on(store.barrier().acked()).unwrap();
        assert_eq!(load(&tmp).meta.activity.unwrap().main_model_turns, 2);
    }

    #[test]
    fn a_barrier_answers_once_the_writes_it_covers_are_on_disk() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let pause = store.writer.pause();
        store.record_event(&main_run(answered(0.0))).unwrap();
        let mut acked = Box::pin(store.barrier().acked());

        assert!(smol::block_on(future::poll_once(&mut acked)).is_none());
        assert_eq!(
            load(&tmp)
                .meta
                .activity
                .map_or(0, |activity| activity.main_model_turns),
            0
        );
        drop(pause);
        smol::block_on(acked).unwrap();
        assert_eq!(load(&tmp).meta.activity.unwrap().main_model_turns, 1);
    }

    #[test]
    fn a_session_opens_on_the_writer_its_state_dir_already_has() {
        let tmp = TempDir::new().unwrap();
        let screen = SessionWriter::shared(&StateDir::from_path(tmp.path().to_path_buf()));

        let store = store_in(&tmp);

        assert!(Arc::ptr_eq(&store.writer, &screen));
    }

    /// Spend rows ride the writer beside the session, so the barrier that
    /// answers has them on disk, each once; spend its maker ledgers is left
    /// to it.
    #[test]
    fn event_spend_is_ledgered_once_by_the_barrier_that_covers_it() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let mut at_source = main_run(answered(AT_SOURCE_COST));
        if let AgentEvent::TurnComplete(turn) = &mut at_source.event {
            turn.purpose = LedgerPurpose::Decision;
        }
        for event in [
            main_run(answered(FIRST_COST)),
            main_run(answered(SECOND_COST)),
            at_source,
        ] {
            store.record_event(&event).unwrap();
        }

        smol::block_on(store.barrier().acked()).unwrap();
        smol::block_on(store.barrier().acked()).unwrap();

        let total = UsageLedger::open(&store.dir).unwrap().lifetime().unwrap();
        assert_eq!(total.cost, FIRST_COST + SECOND_COST);
        assert_eq!(total.priced_turns, 2);
    }

    #[test]
    fn a_run_is_saved_only_once_its_barrier_answers() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let saved = SavedRun::default();
        let pause = store.writer.pause();
        let staged = store.stage_run(
            &saved,
            &History::default(),
            MODEL_SPEC.into(),
            &permission_manager(),
        );
        let mut storing = Box::pin(store_run(staged, FENCED_RUN));

        assert!(smol::block_on(future::poll_once(&mut storing)).is_none());
        assert_eq!(*saved.lock(), None);
        drop(pause);
        smol::block_on(storing).unwrap();
        assert_eq!(saved.snapshot().1, Some(FENCED_RUN));
    }

    #[test]
    fn a_run_whose_save_failed_settles_the_fence_without_it() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let saved = SavedRun::default();
        store
            .writer
            .fail_next_save_sync(StorageError::Io(io::Error::other(EVENT_WRITE_FAILED)).into());
        let staged = store.stage_run(
            &saved,
            &History::default(),
            MODEL_SPEC.into(),
            &permission_manager(),
        );

        assert!(smol::block_on(store_run(staged, FENCED_RUN)).is_err());
        let (revision, run) = saved.snapshot();
        assert_eq!(revision % 2, 0);
        assert_eq!(run, None);
    }

    /// The forwarder records nothing of the run until the loop asks it to or
    /// stages the run, so only a loop that waits for the forwarder stores the
    /// run's spend.
    #[test]
    fn a_run_is_stored_with_every_request_its_forwarder_was_behind_on() {
        smol::block_on(async {
            let hold = Arc::new(ForwardHold::default());
            hold.arm();
            let mut session = TestSession::new(false);
            session.tab.forward_hold = Some(hold);
            let (responses, answers) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(answers);
            for mut response in [unoffered_call(), text_answer()] {
                response.usage = TokenUsage {
                    input: REQUEST_TOKENS,
                    output: REQUEST_TOKENS,
                    ..TokenUsage::default()
                };
                responses.send(response).unwrap();
            }
            let handle = session.spawn().await;
            let prompt_id = MessageId::generate();

            handle
                .queue
                .prompt(AgentInput {
                    message_id: Some(prompt_id),
                    ..prompt(PROMPT)
                })
                .unwrap();
            let (run_id, events) = within(RUN_STORED_WHOLE, run_turn(&handle.event_rx)).await;
            let fence = handle.saved_run.snapshot().1;
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            shutdown_interactive(handle).await;

            let requests: Vec<&TokenUsage> = events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::TurnComplete(turn) => Some(&turn.usage),
                    _ => None,
                })
                .collect();
            let totals = stored.turn_totals().get(&prompt_id).map(|totals| {
                (
                    totals.input_tokens,
                    totals.output_tokens,
                    totals.duration_ms.is_some(),
                )
            });
            assert_eq!(fence, Some(run_id), "{RUN_STORED_WHOLE}");
            assert_eq!(requests.len(), REQUESTS_MADE, "{RUN_STORED_WHOLE}");
            assert_eq!(
                totals,
                Some((
                    requests.iter().map(|usage| usage.input).sum(),
                    requests.iter().map(|usage| usage.output).sum(),
                    true
                )),
                "{RUN_STORED_WHOLE}"
            );
        });
    }

    enum Forwarder {
        Gone,
        StoppingTheBackground,
    }

    /// A loop never waits on a forwarder that is gone, or that a failed
    /// record holds up stopping the background.
    #[test_case(Forwarder::Gone ; "a_forwarder_that_is_gone")]
    #[test_case(Forwarder::StoppingTheBackground ; "a_forwarder_stopping_the_background")]
    fn a_flush_returns_without_a_forwarder_to_answer_it(forwarder: Forwarder) {
        let (flush, asks) = ForwarderFlush::channel();
        let _stopping = match forwarder {
            Forwarder::Gone => {
                drop(asks);
                None
            }
            Forwarder::StoppingTheBackground => Some(smol::spawn(async move {
                future::or(future::pending::<()>(), let_flushes_go(&asks, &mut 0)).await
            })),
        };

        smol::block_on(within(FLUSH_LET_GO, flush.flushed()));
    }

    /// Who queued a prompt is never saved, so a restored prompt has no
    /// controller.
    #[test]
    fn a_restored_queue_keeps_its_prompts_and_none_of_their_controllers() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let (queue, _receiver) = detached_queue();
        queue
            .submit(
                prompt(QUEUED_PROMPT),
                PromptAdmission::Queue,
                Some(Controller {
                    id: ControllerId::generate(),
                    label: CONTROLLER_LABEL.into(),
                }),
            )
            .unwrap();
        store.queue = Some(queue);
        smol::block_on(store.barrier().acked()).unwrap();

        let (restored, _receiver) = detached_queue();
        restored.restore(&load(&tmp).meta);

        let entries = restored.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].summary, QUEUED_PROMPT);
        assert_eq!(entries[0].controller, None);
    }

    const EMPTY_TAB_DRAFT: &str = "a draft worth a row";

    const EMPTY_RUN_ID: u64 = 3;

    const EMPTY_RECORD_KEPT: &str = "a session's record is kept as headless and ACP keep it";

    const EMPTY_RECORD_DROPPED: &str = "a tab's record with nothing in it must not be stored";

    /// A new session's store, which has written nothing yet.
    fn unwritten_store(tmp: &TempDir, drops_empty: Option<StoredMode>) -> SessionStore {
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let lease = Arc::new(SessionLease::acquire(&dir, session_id()).unwrap());
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.id = session_id();
        let mut store = SessionStore::from_session(dir, session, true, lease);
        store.drops_empty = drops_empty;
        store
    }

    #[test_case(None, true; "headless_stores_it")]
    #[test_case(Some(StoredMode::Build), false; "a_tab_stores_nothing")]
    fn an_empty_session_is_stored_unless_its_tab_drops_it(
        drops_empty: Option<StoredMode>,
        kept: bool,
    ) {
        let tmp = TempDir::new().unwrap();
        let mut store = unwritten_store(&tmp, drops_empty);

        store.save().unwrap();

        let message = if kept {
            EMPTY_RECORD_KEPT
        } else {
            EMPTY_RECORD_DROPPED
        };
        assert_eq!(stored(&tmp), kept, "{message}");
    }

    /// What the session is doing when its tab empties it.
    enum Activity {
        Idle,
        Running,
        /// A prompt the tab shows waits in the queue, outside the record.
        Waiting,
        /// The runtime claimed a prompt and has not started its run: the queue is empty.
        Claimed,
    }

    /// A prompt empties the draft before the run that takes it in shows in the history, so a
    /// record emptied while a prompt waits, is claimed, or runs is no abandoned session.
    #[test_case(Activity::Idle; "idle")]
    #[test_case(Activity::Running; "while_a_run_goes")]
    #[test_case(Activity::Waiting; "while_a_prompt_waits")]
    #[test_case(Activity::Claimed; "while_a_claimed_prompt_waits_for_its_run")]
    fn a_tab_deletes_the_record_it_emptied_only_while_idle(activity: Activity) {
        let tmp = TempDir::new().unwrap();
        let mut store = unwritten_store(&tmp, Some(StoredMode::Build));
        let (queue, receiver) = detached_queue();
        if matches!(activity, Activity::Waiting | Activity::Claimed) {
            queue
                .sender()
                .push(displayed(prompt(QUEUED_PROMPT), EMPTY_RUN_ID));
        }
        if matches!(activity, Activity::Claimed) {
            assert!(!receiver.claim_idle(EMPTY_RUN_ID).is_empty());
        }
        store.queue = Some(queue);
        let cancels = Arc::new(RunCancels::default());
        store.cancels = Some(Arc::clone(&cancels));
        store.session.meta.input_draft = Some(EMPTY_TAB_DRAFT.into());
        store.save().unwrap();
        assert!(stored(&tmp), "{EMPTY_RECORD_KEPT}");
        let _run = matches!(activity, Activity::Running).then(|| cancels.arm(EMPTY_RUN_ID));

        store.session.meta.input_draft = None;
        store.save().unwrap();

        let kept = !matches!(activity, Activity::Idle);
        assert_eq!(stored(&tmp), kept, "{EMPTY_RECORD_DROPPED}");
    }

    /// Conversation grants are fenced against the session's row, so publishing them stores an
    /// empty session, and its row outlives whatever empties it next.
    #[test]
    fn publishing_permissions_keeps_an_empty_tab_on_disk() {
        let tmp = TempDir::new().unwrap();
        let mut store = unwritten_store(&tmp, Some(StoredMode::Build));
        let (queue, _receiver) = detached_queue();
        store.queue = Some(queue);
        store.cancels = Some(Arc::default());

        let publication = store.permission_publication().unwrap();
        store.save().unwrap();

        assert!(publication.snapshot().unwrap().revision.row_present);
        assert!(stored(&tmp), "{EMPTY_RECORD_KEPT}");
    }

    /// The runtime publishes a tab's permissions on the row its first run stored, so that row
    /// outlives whatever empties the session next.
    #[test]
    fn a_runtime_publication_keeps_its_tab_on_disk() {
        let tmp = TempDir::new().unwrap();
        let mut store = unwritten_store(&tmp, Some(StoredMode::Build));
        let (queue, _receiver) = detached_queue();
        store.queue = Some(queue);
        store.cancels = Some(Arc::default());
        store.session.meta.input_draft = Some(EMPTY_TAB_DRAFT.into());
        store.save().unwrap();
        let store = Mutex::new(Some(store));
        let permissions = permission_manager();

        smol::block_on(publish_stored_permissions(&store, &permissions));
        let mut store = store.into_inner().unwrap();
        store.session.meta.input_draft = None;
        store.save().unwrap();

        assert!(permissions.is_published());
        assert!(stored(&tmp), "{EMPTY_RECORD_KEPT}");
    }

    /// A record the tab opened rather than wrote may be all that is left of what another
    /// writer kept, so emptying the tab leaves it alone.
    #[test]
    fn a_tab_keeps_an_empty_record_it_did_not_write() {
        let tmp = TempDir::new().unwrap();
        store_in(&tmp).save().unwrap();
        let mut store = store_in(&tmp);
        store.drops_empty = Some(StoredMode::Build);
        let (queue, _receiver) = detached_queue();
        store.queue = Some(queue);
        store.cancels = Some(Arc::default());

        store.save().unwrap();

        assert!(stored(&tmp), "{EMPTY_RECORD_KEPT}");
    }

    const TASK_READ_AT_OPEN: &str = "opening a session must leave its tasks' histories unread";

    #[test]
    fn record_turn_syncs_and_reloads_subagent_history() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        store
            .subagent_history
            .reserve("task-1")
            .unwrap()
            .complete(vec![Message::user("investigate".into())]);
        store
            .record_turn(
                &History::default(),
                MODEL_SPEC.into(),
                &permission_manager(),
            )
            .unwrap();

        let loaded = load(&tmp);
        let task_history =
            History::restored(loaded.subagent_messages()["task-1"].as_ref().clone()).unwrap();
        assert_eq!(task_history.as_slice()[0].user_text(), Some("investigate"));

        drop(store);
        let (_running, history) = running(store_in(&tmp));
        assert!(
            history.snapshot().records().is_empty(),
            "{TASK_READ_AT_OPEN}"
        );
        assert_eq!(
            history.continue_task("task-1").unwrap_err(),
            SubagentHistoryError::Unloaded {
                task_id: "task-1".into()
            }
        );
        let (first, second) = smol::block_on(future::zip(
            history.ensure("task-1"),
            history.ensure("task-1"),
        ));
        first.unwrap();
        second.unwrap();
        let lease = history.continue_task("task-1").unwrap();
        assert_eq!(lease.history().unwrap()[0].user_text(), Some("investigate"));
        assert_eq!(
            history.continue_task("task-1").unwrap_err(),
            SubagentHistoryError::AlreadyActive {
                task_id: "task-1".into()
            }
        );
    }

    /// `store` as a running session holds it: its tasks' histories are read in through it.
    fn running(store: SessionStore) -> (Arc<Mutex<Option<SessionStore>>>, SubagentHistoryStore) {
        let history = store.subagent_history.clone();
        let running = Arc::new(Mutex::new(Some(store)));
        history.bind_source(Arc::new(StoredTaskHistories(Arc::downgrade(&running))));
        (running, history)
    }

    fn finish_subagent(store: &mut SessionStore, stream: &str, messages: Vec<Message>) {
        let lease = if store.session.has_subagent_stream(CHILD_TASK) {
            store.subagent_history.continue_task(CHILD_TASK)
        } else {
            store.subagent_history.reserve(CHILD_TASK)
        }
        .unwrap();
        let spec = lease.spec().cloned();
        lease.complete_version(messages.clone(), stream.into());
        store
            .record_event(&Envelope {
                event: AgentEvent::SubagentHistory {
                    task_id: CHILD_TASK.into(),
                    parent_tool_use_id: stream.into(),
                    root_tool_use_id: stream.into(),
                    name: CHILD_TASK.into(),
                    model: MODEL_SPEC.into(),
                    messages,
                    spec,
                },
                subagent: None,
                run_id: FIRST_RUN,
                task: None,
            })
            .unwrap();
        store.save().unwrap();
    }

    fn save_subagent_turn(store: &mut SessionStore) {
        store
            .record_turn(
                &History::default(),
                MODEL_SPEC.into(),
                &permission_manager(),
            )
            .unwrap();
    }

    #[test]
    fn subagent_history_is_not_rewritten_at_turn_end() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        finish_subagent(
            &mut store,
            CHILD_TASK,
            vec![Message::user(PROMPT.into()), text_answer().message],
        );
        let event = load(&tmp);
        let revision = store.session.content_revision();

        save_subagent_turn(&mut store);

        assert_eq!(
            load(&tmp).subagent_messages()[CHILD_TASK],
            event.subagent_messages()[CHILD_TASK]
        );
        assert_eq!(store.session.content_revision(), revision);
    }

    #[test_case(false ; "an_appended_message")]
    #[test_case(true ; "a_partly_matching_message")]
    fn subagent_history_keeps_only_whole_messages(partial: bool) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let prompt = Message::user(PROMPT.into());
        let mut answer = text_answer().message;
        let mut first = vec![prompt.clone()];
        if partial {
            first.push(answer.clone());
        }
        finish_subagent(&mut store, CHILD_TASK, first);
        let before = load(&tmp);
        let old = &before.subagent_messages()[CHILD_TASK];

        answer.content.push(ContentBlock::Text {
            text: COMPACTION_SUMMARY.into(),
        });
        finish_subagent(&mut store, CHILD_TASK, vec![prompt, answer]);
        let after = load(&tmp);
        let [kept, start, end] = after.subagent_messages()[CHILD_TASK].first_chunk().unwrap();
        assert_eq!(kept, &old[0]);
        assert_eq!(start.parent_id, Some(kept.id));
        assert_eq!(end.parent_id, Some(start.id));
        assert_eq!(start.group_id, end.group_id);
        assert!(
            old.iter()
                .all(|item| item.id != start.id && item.group_id != start.group_id)
        );
    }

    #[test_case(CHILD_TASK, COMPACTION_SUMMARY ; "a_compaction")]
    #[test_case(CONTINUATION, PROMPT ; "a_new_version")]
    fn subagent_history_starts_a_fresh_chain_and_keeps_it(stream: &str, first: &str) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        finish_subagent(
            &mut store,
            CHILD_TASK,
            vec![Message::user(PROMPT.into()), text_answer().message],
        );
        let before = load(&tmp);
        let old = &before.subagent_messages()[CHILD_TASK];

        finish_subagent(
            &mut store,
            stream,
            vec![Message::user(first.into()), text_answer().message],
        );
        let event = load(&tmp);
        let fresh = &event.subagent_messages()[stream];
        assert_eq!(fresh[0].parent_id, None);
        assert!(fresh.iter().all(|item| {
            old.iter()
                .all(|prior| prior.id != item.id && prior.group_id != item.group_id)
        }));

        save_subagent_turn(&mut store);
        let saved = load(&tmp);
        assert_eq!(&saved.subagent_messages()[stream], fresh);
        if stream != CHILD_TASK {
            assert_eq!(&saved.subagent_messages()[CHILD_TASK], old);
        }
    }

    #[test]
    fn record_event_persists_tool_state_and_subagent_descriptor() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let mut done = crate::ToolDoneEvent::error("batch-call".into(), "batch output");
        done.is_error = false;
        done.output = crate::ToolOutput::Plain(crate::TextOutput {
            text: "batch output".into(),
            instructions: None,
            state: Some(serde_json::json!({ "task_id": "nested-task" })),
            lua_provenance: None,
        });
        store
            .record_event(&Envelope {
                event: AgentEvent::ToolDone(Box::new(done)),
                subagent: None,
                run_id: 0,
                task: None,
            })
            .unwrap();
        store
            .record_event(&Envelope {
                event: AgentEvent::SubagentHistory {
                    task_id: "nested-task".into(),
                    parent_tool_use_id: "nested-call".into(),
                    root_tool_use_id: "batch-call".into(),
                    name: "researcher".into(),
                    model: MODEL_SPEC.into(),
                    messages: vec![Message::user("investigate".into())],
                    spec: Some(crate::SubagentTaskSpec::default()),
                },
                subagent: None,
                run_id: 0,
                task: None,
            })
            .unwrap();
        let mut nested_done = crate::ToolDoneEvent::error("nested-call".into(), "nested output");
        nested_done.is_error = false;
        store
            .record_event(&Envelope {
                event: AgentEvent::ToolDone(Box::new(nested_done)),
                subagent: None,
                run_id: 0,
                task: None,
            })
            .unwrap();
        store.save().unwrap();

        let loaded = load(&tmp);
        assert_eq!(
            loaded.tool_outputs()["batch-call"].state(),
            Some(&serde_json::json!({ "task_id": "nested-task" }))
        );
        assert!(loaded.subagent_messages().contains_key("nested-task"));
        assert!(loaded.subagent_messages().contains_key("nested-call"));
        assert!(loaded.subagents().iter().any(|subagent| {
            subagent.tool_use_id == "nested-task"
                && subagent.parent_tool_use_id.as_deref() == Some("nested-call")
                && subagent.root_tool_use_id.as_deref() == Some("batch-call")
                && subagent.outcome == StoredSubagentOutcome::Done
        }));
    }

    const LIVE_PAGE: &str = "3333333333333333333333333333333333333333333333333333333333333333";
    const LIVE_CALL: &str = "live-code";

    /// A `code` call whose snippet rendered `LIVE_PAGE`, as the run shows it live and as its
    /// result saves it.
    fn live_page_call() -> CodeCall {
        CodeCall {
            status: CodeCallStatus::Success,
            hosted: Some(Box::new(HostedResult {
                output: Some(ToolOutput::HtmlRender {
                    media: StoredMedia {
                        sha256: LIVE_PAGE.parse().unwrap(),
                        bytes: 1,
                        width: None,
                        height: None,
                    },
                    title: None,
                    bytes: 1,
                    display: RenderDisplay::Artifact,
                }),
                ..HostedResult::default()
            })),
            ..CodeCall::default()
        }
    }

    fn rendered_live(store: &mut SessionStore) {
        store
            .record_event(&Envelope {
                event: AgentEvent::CodeProgress(Box::new(CodeProgressEvent {
                    id: LIVE_CALL.into(),
                    index: 0,
                    call: live_page_call(),
                })),
                subagent: None,
                run_id: 0,
                task: None,
            })
            .unwrap();
    }

    fn page_granted(tmp: &TempDir) -> bool {
        !publishers(
            &StateDir::from_path(tmp.path().to_path_buf()),
            &LIVE_PAGE.parse().unwrap(),
            Served::Page,
        )
        .is_empty()
    }

    /// A settled call's result stays granted past the end of its run, until the save of the
    /// transcript whose turn owns it is queued, which then shows it.
    #[test]
    fn a_settled_calls_result_is_granted_until_its_turn_is_stored() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        rendered_live(&mut store);
        assert!(
            page_granted(&tmp),
            "a page a running call rendered is granted"
        );
        let mut done = ToolDoneEvent::success(LIVE_CALL.into(), Arc::from("code"), "");
        done.output = ToolOutput::Code(CodeOutput {
            calls: vec![live_page_call()],
            ..CodeOutput::default()
        });
        for event in [
            AgentEvent::ToolDone(Box::new(done)),
            AgentEvent::Error {
                message: String::new(),
            },
        ] {
            store
                .record_event(&Envelope {
                    event,
                    subagent: None,
                    run_id: 0,
                    task: None,
                })
                .unwrap();
        }
        assert!(
            page_granted(&tmp),
            "a settled call's result is granted until its turn is stored"
        );

        let history = History::new(vec![
            Message::user(PROMPT.into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    LIVE_CALL,
                    "code",
                    serde_json::json!({}),
                )],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: LIVE_CALL.into(),
                    content: String::new(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
        ]);
        store
            .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();

        assert!(!page_granted(&tmp));
        assert!(
            saved_session_shows(
                &SessionDatabase::open(&StateDir::from_path(tmp.path().to_path_buf())).unwrap(),
                store.session.id,
                &LIVE_PAGE.parse().unwrap(),
                Served::Page,
            )
            .unwrap(),
            "the stored turn shows the page"
        );
    }

    #[test]
    fn moving_the_conversation_drops_its_live_grants() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        rendered_live(&mut store);
        let permissions = permission_manager();

        smol::block_on(store.restore(
            History::default(),
            0,
            None,
            Saving {
                model_spec: MODEL_SPEC.into(),
                permissions: &permissions,
            },
        ))
        .unwrap();

        assert!(!page_granted(&tmp));
    }

    #[test]
    fn cancelling_a_turn_kills_only_the_unresolved_subagents() {
        const RESOLVED: &str = "resolved-task";
        const RUNNING: &str = "running-task";

        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        for (task_id, call_id) in [(RESOLVED, "resolved-call"), (RUNNING, "running-call")] {
            store
                .record_event(&Envelope {
                    event: AgentEvent::SubagentHistory {
                        task_id: task_id.into(),
                        parent_tool_use_id: call_id.into(),
                        root_tool_use_id: call_id.into(),
                        name: "researcher".into(),
                        model: MODEL_SPEC.into(),
                        messages: vec![Message::user("investigate".into())],
                        spec: Some(SubagentTaskSpec::default()),
                    },
                    subagent: None,
                    run_id: 0,
                    task: None,
                })
                .unwrap();
        }
        let mut done = crate::ToolDoneEvent::error("resolved-call".into(), "answer");
        done.is_error = false;
        store
            .record_event(&Envelope {
                event: AgentEvent::ToolDone(Box::new(done)),
                subagent: None,
                run_id: 0,
                task: None,
            })
            .unwrap();

        store.kill_unfinished_subagents();
        store.save().unwrap();

        let outcome = |session: &StoredSession, task_id: &str| {
            session
                .subagents()
                .iter()
                .find(|subagent| subagent.tool_use_id == task_id)
                .expect("subagent recorded")
                .outcome
        };
        let loaded = load(&tmp);
        assert_eq!(outcome(&loaded, RESOLVED), StoredSubagentOutcome::Done);
        assert_eq!(outcome(&loaded, RUNNING), StoredSubagentOutcome::Killed);
    }

    #[test]
    fn decision_notes_are_kept_for_the_agent_that_made_them() {
        const SUMMARY: &str = "3 notes ranked";
        const DETAIL: &str = "0.97  release-notes  kept 1st";
        const CALL_ID: &str = "toolu_decision";
        const HISTORY_LEN: usize = 4;

        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        store.save().unwrap();
        let notes = [
            (NoteAnchor::History(HISTORY_LEN), None),
            (NoteAnchor::Tool(CALL_ID.into()), Some(child())),
        ];
        for (anchor, subagent) in notes {
            let note = DecisionNote::new(
                DecisionFeature::MemorySearch,
                FeatureMode::Advise,
                NoteOutcome::Acted,
                SUMMARY,
                vec![DETAIL.into()],
                anchor,
            );
            store
                .record_event(&Envelope {
                    event: note.into(),
                    subagent,
                    run_id: 0,
                    task: None,
                })
                .unwrap();
        }
        store.save().unwrap();

        let session_id = store.session.id;
        let rows = store
            .database()
            .unwrap()
            .lock()
            .unwrap()
            .load_engine_decisions(session_id)
            .unwrap();
        let placed: Vec<_> = rows
            .into_iter()
            .map(|row| (row.anchor, row.agent, row.summary, row.details))
            .collect();
        assert_eq!(
            placed,
            [
                (
                    StoredDecisionAnchor::History(HISTORY_LEN),
                    None,
                    SUMMARY.to_owned(),
                    vec![DETAIL.to_owned()],
                ),
                (
                    StoredDecisionAnchor::Tool(CALL_ID.into()),
                    Some(CHILD_TASK.to_owned()),
                    SUMMARY.to_owned(),
                    vec![DETAIL.to_owned()],
                ),
            ]
        );
    }

    #[test]
    fn record_turn_persists_continuation_version() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        store
            .subagent_history
            .reserve("task-1")
            .unwrap()
            .complete_version(vec![Message::user("continued".into())], CONTINUATION.into());

        store
            .record_turn(
                &History::default(),
                MODEL_SPEC.into(),
                &permission_manager(),
            )
            .unwrap();

        let loaded = load(&tmp);
        assert!(loaded.subagent_messages().contains_key("task-1"));
        assert!(loaded.subagent_messages().contains_key(CONTINUATION));
    }

    #[test_case(false, Some(PermissionMode::Yolo); "acknowledged")]
    #[test_case(true, Some(PermissionMode::Yolo); "lost_acknowledgment")]
    #[test_case(false, Some(PermissionMode::Auto); "auto")]
    #[test_case(false, Some(PermissionMode::Ask); "explicit_ask")]
    #[test_case(false, None; "unset")]
    fn record_turn_checkpoints_restorable_permissions(
        lost_ack: bool,
        mode: Option<PermissionMode>,
    ) {
        smol::block_on(async {
            let tmp = TempDir::new().unwrap();
            let mut store = store_in(&tmp);
            let permissions = Arc::new(permission_manager());
            let publication = store.permission_publication().unwrap();
            let publisher: Arc<dyn PermissionPublication> = if lost_ack {
                Arc::new(LostAckPublication(Arc::clone(&publication)))
            } else {
                publication.clone()
            };
            permissions
                .attach_permission_publication(publisher)
                .unwrap();
            let pending = pending_permission(&permissions).await;
            assert!(permissions.answer(
                PERMISSION_REQUEST_ID,
                PermissionAnswer::AllowOption {
                    option_id: PERMISSION_OPTION.into(),
                    lifetime: PermissionLifetime::Conversation,
                },
            ));
            pending.await.unwrap();
            let approved = publication.snapshot().unwrap();
            assert_eq!(approved.records.len(), 1);
            assert_eq!(
                load(&tmp).meta.structured_permission_rules,
                approved.records
            );
            permissions.set_session_mode(mode.clone());
            store
                .record_turn(&History::default(), MODEL_SPEC.into(), &permissions)
                .unwrap();
            let loaded = load(&tmp);
            assert_eq!(loaded.meta.structured_permission_rules, approved.records);
            assert_eq!(
                store.session.meta.permission_generation,
                approved.revision.generation
            );
            assert_eq!(
                loaded.meta.permission_generation,
                approved.revision.generation
            );
            assert_eq!(loaded.meta.permission_mode, mode);
            let restored = permission_manager();
            restored
                .attach_permission_publication(publication.clone())
                .unwrap();
            restored.set_session_mode(loaded.meta.permission_mode.clone());
            assert_eq!(restored.conversation_permission_snapshot(), Some(approved));
            assert_eq!(restored.mode(), mode.clone().unwrap_or(PermissionMode::Ask));
            assert_eq!(restored.persisted_mode(), mode);
        });
    }

    #[test]
    fn selected_system_prompt_profile_is_persisted() {
        const PROFILE: &str = "review";

        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        store.set_system_prompt_profile(Some(PROFILE));
        store.save().unwrap();

        assert_eq!(
            load(&tmp).meta.system_prompt_profile.as_deref(),
            Some(PROFILE)
        );
    }

    const SHELL_TASK: &str = "cut-off-shell";

    const WAKES_ONLY_HANDED: &str = "a main chat waiting on nothing that restarts wakes only for a tab that hands its resume over";

    /// A main chat that was only waiting on work none of which restarts is woken under `auto`
    /// only for a front end that hands its resume to the session, as a TUI tab woke it.
    #[test]
    fn waiting_on_nothing_resumable_wakes_the_main_chat_only_for_a_tab_that_hands_it_over() {
        let shell = InterruptedJob {
            task_id: SHELL_TASK.into(),
            invocation_id: SHELL_TASK.into(),
            call_id: SHELL_TASK.into(),
            kind: JobKind::Shell,
            owner: JobOwner::Main,
            background: true,
            label: SHELL_TASK.into(),
            cause: StopCause::Shutdown,
            restarts: 0,
            stopped_at: now_epoch(),
        };
        let work = RestoredWork {
            jobs: vec![shell],
            ..RestoredWork::default()
        };
        let interruption = Interruption::new(work, Vec::new(), None, now_epoch()).unwrap();
        let config = AgentConfig {
            resume_interrupted: ResumeInterrupted::Auto,
            ..AgentConfig::default()
        };
        let left = AgentConfig {
            leaves_interrupted: true,
            ..config.clone()
        };
        let owed = [(false, &config), (true, &config), (true, &left)].map(|(handed, config)| {
            let (held, _) = start_interrupted(&interruption, config, None, false, handed);
            let restored = RestoredInterruption::default();
            restored.hold(held);
            let owed = restored.resume_owed();
            (owed, restored.take_reminder().map(|(_, resume)| resume))
        });

        assert_eq!(
            owed,
            [
                (false, Some(false)),
                (true, Some(false)),
                (false, Some(false))
            ],
            "{WAKES_ONLY_HANDED}"
        );
    }

    #[test]
    fn a_goal_deferral_belongs_to_the_run_that_deferred() {
        const DEFERRED_RUN: u64 = 3;
        let deferral = GoalDeferral::default();
        deferral.observe(&Envelope {
            event: AgentEvent::GoalDeferred {
                active_background_tasks: 1,
            },
            subagent: None,
            run_id: DEFERRED_RUN,
            task: None,
        });

        assert!(deferral.deferred(DEFERRED_RUN));
        assert!(!deferral.deferred(DEFERRED_RUN + 1));
    }

    const STANDING_REMINDER: &str = "<system-reminder>\n# Environment\n</system-reminder>";

    const TASK_OBSERVATION: &str = "Task done: success.";

    /// A fork asked during a run drafts the prompt the run started on and cuts before it,
    /// past the standing reminders the run announced after it, and still takes an
    /// observation that started the run.
    #[test_case(STANDING_REMINDER => (PROMPT.to_owned(), Some(0)) ; "past_a_reminder")]
    #[test_case(TASK_OBSERVATION => (TASK_OBSERVATION.to_owned(), Some(1)) ; "woken_by_a_task")]
    fn the_running_prompt_is_the_one_the_run_started_on(observed: &str) -> (String, Option<usize>) {
        let items = History::new(vec![
            Message::user(PROMPT.into()),
            Message::observation(observed.into()),
        ])
        .into_items();

        let running = running_prompt(&items).unwrap();
        let cut = items
            .iter()
            .position(|item| item.group_id == running.message);
        (running.text, cut)
    }

    const FIRE_ID: &str = "fire-1";

    const HOOK_TITLE: &str = "Ship the release";

    const HOOK_RUN: u64 = 0;

    /// USD.
    const TURN_COST: f64 = 0.25;

    const TURN_FAILURE: &str = "boom";

    const NO_CLAIM: &str = "a settled session must claim the queued message";

    const UNTIL_RUN_END: &str =
        "the session must stay busy until the forwarder hands over the run's end";

    const GOAL_REPORTED: &str = "a goal that ends must fire goal_finished with its verdict";

    const ERROR_BACKS_OFF: &str =
        "an error ending a claimed run must back deliveries off without pausing";

    const SAVED_FIRST: &str = "a save request must save the session before its arming binds";

    const REARMS_ON_RESUME: &str = "a binding must re-arm on resume";

    /// The store of the fixture's saved session.
    fn fixture_store(fixture: &HookFixture) -> SessionStore {
        SessionStore::open_in(
            fixture.state_dir().clone(),
            fixture.session_id(),
            &fixture.project().to_string_lossy(),
            MODEL_SPEC,
        )
        .unwrap()
    }

    fn main_run(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id: HOOK_RUN,
            task: None,
        }
    }

    #[test_case(false; "interactive")]
    #[test_case(true; "print_forwarding")]
    fn session_activity_counts_admission_and_chat_events_only(print: bool) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let group_id = MessageId::generate();
        let mut events = vec![
            main_run(AgentEvent::UserExchangeAdmitted { group_id }),
            main_run(AgentEvent::UserExchangeAdmitted { group_id }),
            main_run(answered(0.0)),
            main_run(answered(0.0)),
            main_run(ended()),
            main_run(ended()),
        ];
        let mut child_response = main_run(answered(0.0));
        child_response.subagent = Some(child());
        events.push(child_response);
        let mut auxiliary = main_run(answered(0.0));
        if let AgentEvent::TurnComplete(turn) = &mut auxiliary.event {
            turn.purpose = LedgerPurpose::Compaction;
        }
        events.push(auxiliary);
        let mut partial = main_run(answered(0.0));
        if let AgentEvent::TurnComplete(turn) = &mut partial.event {
            turn.interrupted = true;
        }
        events.push(partial);
        let (sender, receiver) = flume::unbounded();
        let sender = EventSender::new(sender, 0);
        for event in events {
            if print {
                forward_print_event(&mut store, event, &sender);
            } else {
                store.record_event(&event).unwrap();
            }
        }
        assert!(
            !receiver
                .try_iter()
                .any(|event| matches!(event.event, AgentEvent::Error { .. }))
        );
        store
            .record_turn(
                &History::default(),
                MODEL_SPEC.into(),
                &permission_manager(),
            )
            .unwrap();
        store
            .record_turn(
                &History::default(),
                MODEL_SPEC.into(),
                &permission_manager(),
            )
            .unwrap();
        let activity = load(&tmp).meta.activity.unwrap();
        assert_eq!(activity.user_exchanges, 1);
        assert_eq!(activity.main_model_turns, 2);
        assert_eq!(activity.subagent_model_turns, 1);
        assert!(activity.complete);
    }

    const ACCOUNT: &str = "work-api";
    const ACCOUNT_PROVIDER: &str = "openai";

    #[test_case(None; "in_the_main_chat")]
    #[test_case(Some(child()); "in_a_subagent")]
    fn a_finished_turn_files_its_account_and_blocks(subagent: Option<SubagentInfo>) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let space = SpaceContext::detached();
        store.enter(&space);
        let blocked = |part, item: &str| {
            space.refuse(Refusal::Blocked(Blocked {
                part,
                item: item.to_owned(),
                by: LevelOwner::Space {
                    id: GENERAL,
                    name: String::new(),
                },
            }))
        };
        let mut turn = answered(TURN_COST);
        if let AgentEvent::TurnComplete(turn) = &mut turn {
            turn.provider = ACCOUNT_PROVIDER.into();
            turn.provider_account = Some(ACCOUNT.into());
        }
        let tool = blocked(LimitPart::Tool, PERMISSION_TOOL);
        let mut refused = ToolDoneEvent::error(PERMISSION_REQUEST_ID.into(), String::new());
        refused.output = ToolOutput::Plain(TextOutput::refused(tool.to_string(), &tool));
        let message = blocked(LimitPart::Model(ModelUse::Chat), MODEL_SPEC).to_string();
        for event in [
            turn,
            AgentEvent::ToolDone(Box::new(refused)),
            AgentEvent::Error { message },
        ] {
            store
                .record_event(&Envelope {
                    subagent: subagent.clone(),
                    ..main_run(event)
                })
                .unwrap();
        }
        let saves = store.writer.barrier(mem::take(&mut store.unacked), None);
        smol::block_on(saves.acked()).unwrap();

        let loaded = load(&tmp);
        let uses = loaded.uses().iter();
        assert_eq!(
            uses.map(|used| (used.kind.as_str(), used.item.as_str(), used.blocked_by))
                .collect::<Vec<_>>(),
            [
                ("models.chat", MODEL_SPEC, Some(GENERAL)),
                ("provider_accounts", "openai:work-api", None),
                ("tools", PERMISSION_TOOL, Some(GENERAL)),
            ]
        );
    }

    fn from_a_child(event: AgentEvent) -> Envelope {
        Envelope {
            subagent: Some(child()),
            ..main_run(event)
        }
    }

    fn from_a_side_question(event: AgentEvent) -> Envelope {
        main_run(AgentEvent::AsideStep(AsideStep {
            aside_id: 1,
            thread_id: 1,
            task_id: None,
            clarifying: false,
            step: AsideStepKind::Event(Box::new(event)),
        }))
    }

    #[test_case(main_run; "in_the_main_chat")]
    #[test_case(from_a_child; "in_a_subagent")]
    #[test_case(from_a_side_question; "in_a_side_question")]
    fn a_session_files_the_calls_it_made(made: fn(AgentEvent) -> Envelope) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let call = PERMISSION_REQUEST_ID.into();
        let mut done = ToolDoneEvent::success(call, PERMISSION_TOOL.into(), String::new());
        done.accounting.source = Some(SOURCE_NATIVE.into());
        done.accounting.outcome = Some(ToolOutcome::Ok);

        let done = AgentEvent::ToolDone(Box::new(done));
        store.record_event(&made(done)).unwrap();
        let saves = store.writer.barrier(mem::take(&mut store.unacked), None);
        smol::block_on(saves.acked()).unwrap();

        let loaded = load(&tmp);
        let filed = loaded.tool_usage().iter();
        assert_eq!(
            filed
                .map(|row| (row.tool.as_str(), row.source.as_str(), row.calls))
                .collect::<Vec<_>>(),
            [(PERMISSION_TOOL, SOURCE_NATIVE, 1)]
        );
    }

    #[test]
    fn the_session_settles_only_once_the_forwarder_hands_over_the_run_end() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            register(&fixture, WATCHER, &[IDLE_TRIGGER], LOG_BODY);
            let (work, hooks, events, _) = served(&fixture, fixture_store(&fixture)).await;
            fixture.arm(hooks.handle(), WATCHER).await;
            let goal = GoalHandle::default();

            hooks.run_started(HOOK_RUN, StartedBy::User, HOOK_TITLE, &goal);
            hooks
                .shared
                .forwarded(&main_run(answered(TURN_COST)), &goal);
            assert_eq!(
                hooks.shared.blockers(false, Vec::new()),
                [SettleBlocker::Busy],
                "{UNTIL_RUN_END}"
            );
            hooks.shared.forwarded(&main_run(ended()), &goal);
            let blockers = hooks.shared.blockers(false, Vec::new());
            hooks.observe(HOOK_TITLE, &goal, blockers);
            let idle = firing(&events, WATCHER, FiringStatus::Completed).await;
            let EventDetail::Idle(detail) = fired_on(hooks.handle(), &idle.fire_id).await else {
                panic!("{IDLE_CARRIES_RUN}");
            };
            work.shutdown(|| ()).await.unwrap();

            assert_eq!(
                (detail.last_response, detail.cost),
                (Untrusted::text(ANSWER), Some(TURN_COST)),
                "{IDLE_CARRIES_RUN}"
            );
        });
    }

    fn met_goal(autopilot_owned: bool) -> AgentEvent {
        AgentEvent::GoalFinished {
            result: GoalResult {
                goal: 1,
                set_at_ms: 0,
                condition: GOAL.into(),
                verdict: GoalVerdict::Met,
                reason: GOAL_REASON.into(),
                evaluations: 1,
                duration: Duration::ZERO,
                usage: TokenUsage::default(),
                cost: None,
                subscription_cost: None,
            },
            autopilot_owned,
        }
    }

    fn cleared_goal(autopilot_owned: bool) -> AgentEvent {
        AgentEvent::GoalClearedAfterError {
            condition: GOAL.into(),
            message: TURN_FAILURE.into(),
            autopilot_owned,
        }
    }

    #[test_case(met_goal(false), FinishedVerdict::Met, false; "met")]
    #[test_case(met_goal(true), FinishedVerdict::Met, true; "met_while_autopilot_owned_it")]
    #[test_case(cleared_goal(false), FinishedVerdict::Cleared, false; "cleared_after_an_error")]
    #[test_case(cleared_goal(true), FinishedVerdict::Cleared, true; "cleared_while_autopilot_owned_it")]
    fn a_goal_that_ends_fires_goal_finished(
        event: AgentEvent,
        verdict: FinishedVerdict,
        autopilot: bool,
    ) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            register(&fixture, WATCHER, &[GOAL_FINISHED_TRIGGER], LOG_BODY);
            let (work, hooks, events, _) = served(&fixture, fixture_store(&fixture)).await;
            fixture.arm(hooks.handle(), WATCHER).await;

            hooks
                .shared
                .forwarded(&main_run(event), &GoalHandle::default());
            let finished = firing(&events, WATCHER, FiringStatus::Completed).await;
            let EventDetail::GoalFinished(detail) =
                fired_on(hooks.handle(), &finished.fire_id).await
            else {
                panic!("{GOAL_REPORTED}");
            };
            work.shutdown(|| ()).await.unwrap();

            assert_eq!(
                (detail.verdict, detail.condition.as_str(), detail.autopilot),
                (verdict, GOAL, autopilot),
                "{GOAL_REPORTED}"
            );
        });
    }

    #[test]
    fn a_claimed_goal_never_replaces_one_autopilot_owns() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let autopilot = AutopilotHandle::default();
            autopilot.engage(true, None);
            let (work, hooks, host, _) =
                served_beside(&fixture, fixture_store(&fixture), Some(autopilot)).await;
            let goal = GoalHandle::default();
            goal.set(OTHER_GOAL).unwrap();
            let claim = OutboxClaim {
                hook: GOALS.into(),
                fire_id: FIRE_ID.into(),
                seq: 0,
                text: GOAL.into(),
                attach: None,
                done_reason: None,
                goal: Some(GoalClaim {
                    condition: GOAL.into(),
                    continuation_limit: None,
                    replace: true,
                }),
            };

            hooks.set_goal(&goal, &claim);
            let refused = notice(&host).await;
            work.shutdown(|| ()).await.unwrap();

            assert_eq!(goal.active_condition().as_deref(), Some(OTHER_GOAL));
            assert_eq!(
                refused,
                (
                    GOALS.to_owned(),
                    Some(FIRE_ID.to_owned()),
                    GOAL_OWNED_BY_AUTOPILOT.to_owned()
                ),
                "{REFUSAL_NOTICED}"
            );
        });
    }

    #[test]
    fn an_error_ending_a_claimed_run_backs_deliveries_off_without_pausing() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            register(&fixture, COURIER, &[ARMED_TRIGGER], &message_body());
            let (work, hooks, events, _) = served(&fixture, fixture_store(&fixture)).await;
            fixture.arm(hooks.handle(), COURIER).await;
            firing(&events, COURIER, FiringStatus::Completed).await;
            let goal = GoalHandle::default();

            let claim = hooks.shared.claim().await.expect(NO_CLAIM);
            let started_by = StartedBy::Hook {
                hook: claim.hook,
                fire_id: claim.fire_id,
            };
            hooks.run_started(HOOK_RUN, started_by, HOOK_TITLE, &goal);
            hooks.shared.forwarded(
                &main_run(AgentEvent::Error {
                    message: TURN_FAILURE.into(),
                }),
                &goal,
            );
            barrier(hooks.handle()).await;
            let controls = hooks.handle().state().session.controls.clone();
            work.shutdown(|| ()).await.unwrap();

            assert_eq!(
                (controls.delivery_backoff.errors, controls.pause),
                (1, None),
                "{ERROR_BACKS_OFF}"
            );
        });
    }

    /// A tab writes nothing for a session with nothing in it, so its first arming is what
    /// asks for the row, and the row stays once the arming binds to it.
    #[test_case(None; "headless")]
    #[test_case(Some(StoredMode::Build); "a_tab_dropping_empty_sessions")]
    fn a_save_request_saves_the_session_before_its_arming_binds_and_a_resume_rearms_it(
        drops_empty: Option<StoredMode>,
    ) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            register(&fixture, GREETER, &[ARMED_TRIGGER], LOG_BODY);
            let unsaved = StoredSession::new(MODEL_SPEC, &fixture.project().to_string_lossy());
            let session = unsaved.id;
            let lease = Arc::new(SessionLease::acquire(fixture.state_dir(), session).unwrap());
            let mut store =
                SessionStore::from_session(fixture.state_dir().clone(), unsaved, true, lease);
            store.drops_empty = drops_empty;
            let (work, hooks, host, store) = served(&fixture, store).await;

            fixture.arm(hooks.handle(), GREETER).await;
            within(SAVED_FIRST, firing(&host, GREETER, FiringStatus::Completed)).await;
            assert!(
                StoredSession::load(session, fixture.state_dir()).is_ok(),
                "{SAVED_FIRST}"
            );
            work.shutdown(|| ()).await.unwrap();
            let mut closing = store.lock().await.take().unwrap();
            closing.save().unwrap();
            drop(closing);

            let controls = StoredSession::load(session, fixture.state_dir())
                .unwrap()
                .meta
                .hooks;
            let resumed = HookRuntime::spawn(HookDeps {
                frontend: Frontend::Sdk,
                controls,
                ..fixture.deps(session)
            })
            .await
            .expect(NO_HOOKS);
            let rearmed =
                firing(&resumed.handle().events(), GREETER, FiringStatus::Completed).await;
            let reason = fired_on(&resumed.handle(), &rearmed.fire_id).await;
            stop_runtime(resumed).await;

            assert_eq!(
                reason,
                EventDetail::Armed {
                    reason: ArmedReason::Resume
                },
                "{REARMS_ON_RESUME}"
            );
        });
    }

    const OTHER_PLAN_TEXT: &str = "# Plan: a subagent's notes";

    const IMPLEMENT_SEQ: u32 = 3;

    const IMPLEMENT_RUN: u64 = 4;

    const MAIN_PLAN_ONLY: &str = "only the main agent's plan and choice may be implemented";

    const SPEND_COUNTED: &str = "a subagent's spend must reach the autopilot cost limit";

    const AUTOPILOT_START_MS: i64 = 1_790_000_000_000;

    const DECIDED_SEQ: u32 = 0;

    const STOOD_DOWN_SEQ: u32 = 1;

    const LOGGED_SUBJECT: &str = "shell: cargo test";

    const LOGGED_REASON: &str = "the user should decide";

    const HUMAN_ANSWER: &str = "allow";

    const AUTOPILOT_LOGGED: &str =
        "every decision row must reach the session's log, with what became of it";

    fn written_plan(content: &str) -> AgentEvent {
        let mut done = crate::ToolDoneEvent::error(PLAN_WRITE_CALL.into(), "written");
        done.tool = plan::NAME.into();
        done.is_error = false;
        done.annotation = Some(
            PlanWriteResult::new(
                PlanTarget::Local(Path::new(CWD).join(PLAN_FILE)),
                content.into(),
            )
            .annotation()
            .unwrap(),
        );
        AgentEvent::ToolDone(Box::new(done))
    }

    #[test]
    fn the_plan_handoff_tells_only_a_main_plan_that_changed() {
        let handoff = PlanHandoff::default();
        let main = |event| Envelope {
            event,
            subagent: None,
            run_id: IMPLEMENT_RUN,
            task: None,
        };

        let first = handoff.observe(&main(written_plan(PLAN_TEXT)));
        let again = handoff.observe(&main(written_plan(PLAN_TEXT)));
        let child_plan = handoff.observe(&Envelope {
            subagent: Some(child()),
            ..main(written_plan(OTHER_PLAN_TEXT))
        });
        let rewritten = handoff.observe(&main(written_plan(OTHER_PLAN_TEXT)));

        let told = [first, again, child_plan, rewritten];
        let told: Vec<_> = told
            .iter()
            .map(|plan| plan.as_ref().map(PlanWriteResult::content))
            .collect();
        assert_eq!(
            told,
            [Some(PLAN_TEXT), None, None, Some(OTHER_PLAN_TEXT)],
            "{PLAN_ANNOUNCED}"
        );
    }

    #[test]
    fn the_plan_handoff_takes_only_the_main_agent_s_choice_and_plan() {
        let handoff = PlanHandoff::default();
        let main = |event| Envelope {
            event,
            subagent: None,
            run_id: IMPLEMENT_RUN,
            task: None,
        };

        handoff.observe(&main(written_plan(PLAN_TEXT)));
        handoff.observe(&Envelope {
            subagent: Some(child()),
            ..main(written_plan(OTHER_PLAN_TEXT))
        });
        handoff.observe(&Envelope {
            subagent: Some(child()),
            ..main(AgentEvent::Autopilot(AutopilotEvent::ImplementPlan {
                seq: IMPLEMENT_SEQ + 1,
            }))
        });
        assert!(!handoff.chosen_by(IMPLEMENT_RUN), "{MAIN_PLAN_ONLY}");
        handoff.observe(&main(AgentEvent::Autopilot(
            AutopilotEvent::ImplementPlan { seq: IMPLEMENT_SEQ },
        )));

        assert!(
            handoff.take(IMPLEMENT_RUN + 1).is_none(),
            "{MAIN_PLAN_ONLY}"
        );
        let (seq, plan) = handoff.take(IMPLEMENT_RUN).expect(MAIN_PLAN_ONLY);
        assert_eq!(
            (seq, plan.content()),
            (IMPLEMENT_SEQ, PLAN_TEXT),
            "{MAIN_PLAN_ONLY}"
        );
        assert!(handoff.take(IMPLEMENT_RUN).is_none(), "{MAIN_PLAN_ONLY}");
    }

    #[test_case(true, LedgerPurpose::Chat => true; "a_subagent_turn")]
    #[test_case(true, LedgerPurpose::Autopilot => false; "the_delegate_counted_where_it_is_made")]
    #[test_case(false, LedgerPurpose::Chat => false; "the_main_agent_counting_its_own")]
    fn a_subagent_s_spend_reaches_the_autopilot_cost_limit(
        subagent: bool,
        purpose: LedgerPurpose,
    ) -> bool {
        let autopilot = AutopilotHandle::default();
        autopilot.set_limits(AutopilotConfig {
            max_cost: Some(TURN_COST),
            ..AutopilotConfig::default()
        });
        autopilot.engage(false, None);
        let (events_tx, events) = flume::unbounded();
        let AgentEvent::TurnComplete(mut turn) = answered(TURN_COST) else {
            unreachable!("answered is a completed turn");
        };
        turn.purpose = purpose;

        record_subagent_autopilot_spend(
            &autopilot,
            &Envelope {
                event: AgentEvent::TurnComplete(turn),
                subagent: subagent.then(child),
                run_id: IMPLEMENT_RUN,
                task: None,
            },
            &events_tx.downgrade(),
        );

        let ended = events.try_iter().any(|envelope| {
            matches!(
                envelope.event,
                AgentEvent::Autopilot(AutopilotEvent::Ended {
                    reason: AutopilotEnd::Budget {
                        kind: AutopilotBudget::Cost,
                    },
                    ..
                })
            )
        });
        assert_eq!(ended, !autopilot.is_engaged(), "{SPEND_COUNTED}");
        ended
    }

    fn autopilot_row(seq: u32, autopilot: &AutopilotHandle) -> AutopilotDecision {
        AutopilotDecision {
            seq,
            at_ms: autopilot.now_ms(),
            kind: DecisionKind::Permission,
            action: ActionName::Escalate,
            subject: LOGGED_SUBJECT.into(),
            reason: LOGGED_REASON.into(),
            agent: None,
            tool_use_id: None,
            history_len: 0,
            model: None,
            usage: None,
            cost: None,
            engagement: autopilot.engagement(),
            item: Some(LOGGED_SUBJECT.into()),
            payload: None,
            outcome: None,
        }
    }

    /// Every row an engagement writes reaches the session's log: its start and end, a
    /// decision and how it settled, and a decision it stood down from.
    #[test]
    fn the_autopilot_log_keeps_what_an_engagement_writes() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let autopilot = AutopilotHandle::new(FakeClock::new(AUTOPILOT_START_MS));
        store.autopilot = Some(autopilot.clone());
        let stopped = AutopilotEnd::Stopped {
            by: AutopilotStopper::Sdk,
        };
        let answered = DecisionOutcome::Answered {
            answer: HUMAN_ANSWER.into(),
        };
        let engaged = autopilot.engage(false, Some(GOAL.into())).unwrap();
        let decided = autopilot.record(autopilot_row(DECIDED_SEQ, &autopilot));
        let stood_down = StoodDown {
            seq: STOOD_DOWN_SEQ,
            at_ms: autopilot.now_ms(),
            kind: DecisionKind::Question,
            subject: LOGGED_SUBJECT.into(),
            item: None,
            agent: None,
            tool_use_id: None,
            history_len: 0,
            engagement: autopilot.engagement(),
            outcome: DecisionOutcome::TakenOver,
        };
        let settled = autopilot.settle(DECIDED_SEQ, answered.clone());
        let ended = autopilot.end(stopped.clone()).unwrap();

        for event in [
            engaged,
            decided,
            AutopilotEvent::StoodDown(Box::new(stood_down)),
            settled,
            ended,
        ] {
            store
                .record_event(&Envelope {
                    event: AgentEvent::Autopilot(event),
                    subagent: None,
                    run_id: HOST_EVENT_RUN_ID,
                    task: None,
                })
                .unwrap();
        }
        store.save().unwrap();

        let database = SessionDatabase::open(&store.dir).unwrap();
        let rows: Vec<_> = database
            .load_autopilot_decisions(session_id())
            .unwrap()
            .into_iter()
            .map(|row| (row.seq, row.action, row.engagement, row.outcome))
            .collect();
        let escalated = Some(ActionName::Escalate.name().to_owned());
        assert_eq!(
            rows,
            [
                (
                    u64::from(DECIDED_SEQ),
                    escalated,
                    Some(FIRST_ENGAGEMENT),
                    Some(answered)
                ),
                (
                    u64::from(STOOD_DOWN_SEQ),
                    None,
                    Some(FIRST_ENGAGEMENT),
                    Some(DecisionOutcome::TakenOver)
                ),
            ],
            "{AUTOPILOT_LOGGED}"
        );
        let [row] = database
            .load_autopilot_engagements(session_id())
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(
            (row.engagement, row.goal.as_deref(), row.end),
            (FIRST_ENGAGEMENT, Some(GOAL), Some(stopped)),
            "{ENGAGEMENT_LOGGED}"
        );
        let started = u64::try_from(AUTOPILOT_START_MS).unwrap();
        assert_eq!(
            (row.engaged_at_ms, row.ended_at_ms),
            (started, Some(started)),
            "{ENGAGEMENT_LOGGED}"
        );
    }

    const RECOVERY_UNREPORTED: &str =
        "a save that goes through after failing reports what it recovered from";

    /// A background whose stop fails, so a test can make one fail without timing.
    async fn failed_background(temp: &TempDir) -> BackgroundTasks {
        let background =
            BackgroundTasks::spawn(StateDir::from_path(temp.path().to_path_buf()), session_id())
                .await
                .unwrap();
        background.fail_for_test(BACKGROUND_FAILED);
        background
    }

    #[test]
    fn a_stop_that_goes_through_lifts_the_refusal() {
        smol::block_on(async {
            let temp = TempDir::new().unwrap();
            let background = failed_background(&temp).await;
            let work_stop = WorkStop {
                latch: Arc::default(),
                reports: Broadcast::default(),
            };
            work_stop.stop(Some(&background)).await;
            let failed = work_stop.latch.refusal();
            work_stop.stop(None).await;

            assert_eq!(
                (failed, work_stop.latch.refusal()),
                (Some(STOP_FAILED_REFUSAL), None),
                "{STOP_LATCH_IGNORED}"
            );
        });
    }

    /// A rearm the front end asked for while a stop it asked for was pending takes effect once
    /// that stop went through, as the stop would otherwise close what the rearm opened.
    #[test_case(false, false, true; "after_the_stop_goes_through")]
    #[test_case(true, false, false; "never_after_a_failed_stop")]
    #[test_case(false, true, false; "never_once_a_later_stop_is_asked_for")]
    fn a_stop_rearms_what_its_front_end_rearmed_while_it_was_pending(
        fails: bool,
        asked_again: bool,
        rearmed: bool,
    ) {
        const REARM_LOST: &str =
            "a stop decided wrongly whether to rearm what its front end rearmed";
        smol::block_on(async {
            let temp = TempDir::new().unwrap();
            let background = BackgroundTasks::spawn(
                StateDir::from_path(temp.path().to_path_buf()),
                session_id(),
            )
            .await
            .unwrap();
            if fails {
                background.fail_for_test(BACKGROUND_FAILED);
            }
            let work_stop = WorkStop {
                latch: Arc::default(),
                reports: Broadcast::default(),
            };
            work_stop.latch.request();
            assert!(work_stop.latch.rearm(), "{REARM_LOST}");
            if asked_again {
                work_stop.latch.request();
            }

            work_stop.stop(Some(&background)).await;

            assert_eq!(
                background.admission().await.is_ok(),
                rearmed,
                "{REARM_LOST}"
            );
        });
    }

    #[test]
    fn each_failed_save_reports_its_retry() {
        let reports = Broadcast::default();
        let received = reports.subscribe();
        let mut retry = DeliveryRetry::default();
        for _ in 0..DELIVERY_NOTICE_AFTER {
            owe_save(&mut retry, EVENT_WRITE_FAILED, &reports);
        }

        let reported: Vec<_> = received
            .try_iter()
            .map(|report| match report {
                DeliveryReport::Retrying { retry, error } => (retry.attempt, retry.notice, error),
                other => panic!("{RETRY_UNREPORTED}: {other:?}"),
            })
            .collect();
        let expected: Vec<_> = (1..=DELIVERY_NOTICE_AFTER)
            .map(|attempt| {
                let notice = attempt == DELIVERY_NOTICE_AFTER;
                (attempt, notice, EVENT_WRITE_FAILED.to_owned())
            })
            .collect();
        assert_eq!(reported, expected, "{RETRY_UNREPORTED}");
    }

    #[test_case(0, None ; "a_save_that_never_failed_reports_nothing")]
    #[test_case(1, Some(Recovered { attempts: 1, noticed: false }) ; "an_unnoticed_retry")]
    #[test_case(
        DELIVERY_NOTICE_AFTER,
        Some(Recovered { attempts: DELIVERY_NOTICE_AFTER, noticed: true })
        ; "a_noticed_retry"
    )]
    fn a_save_that_goes_through_reports_what_it_recovered_from(
        failures: u32,
        recovered: Option<Recovered>,
    ) {
        smol::block_on(async {
            let reports = Broadcast::default();
            let received = reports.subscribe();
            let work_stop = WorkStop {
                latch: Arc::default(),
                reports,
            };
            let mut retry = DeliveryRetry::default();
            for _ in 0..failures {
                retry.fail(Instant::now());
            }
            let (events, _event_rx) = flume::unbounded();

            settle_saved_delivery(
                None,
                None,
                &History::default(),
                &mut retry,
                &EventSender::new(events, 0),
                &work_stop,
            )
            .await;

            let reported: Vec<_> = received.try_iter().collect();
            let expected: Vec<_> = recovered
                .into_iter()
                .map(DeliveryReport::Recovered)
                .collect();
            assert_eq!(reported, expected, "{RECOVERY_UNREPORTED}");
        });
    }

    #[test]
    fn a_stop_that_fails_reports_why() {
        smol::block_on(async {
            let temp = TempDir::new().unwrap();
            let background = failed_background(&temp).await;
            let reports = Broadcast::default();
            let received = reports.subscribe();
            let work_stop = WorkStop {
                latch: Arc::default(),
                reports,
            };
            work_stop.stop(Some(&background)).await;
            work_stop.stop(None).await;

            let reported: Vec<_> = received.try_iter().collect();
            assert!(
                matches!(
                    reported.as_slice(),
                    [DeliveryReport::StopFailed(error)] if error.contains(BACKGROUND_FAILED)
                ),
                "{STOP_FAILURE_UNREPORTED}: {reported:?}"
            );
        });
    }

    const FINISHING_MISJUDGED: &str =
        "a move into plan must wait on exactly the work that can still finish";
    const IDLE_WORK: SessionWork = SessionWork {
        running: false,
        active: false,
        undelivered: false,
        unavailable: false,
    };
    const RUNNING: SessionWork = SessionWork {
        running: true,
        ..IDLE_WORK
    };
    const ACTIVE: SessionWork = SessionWork {
        active: true,
        ..IDLE_WORK
    };
    const UNDELIVERED: SessionWork = SessionWork {
        undelivered: true,
        ..IDLE_WORK
    };
    const FAILED_RUNNING: SessionWork = SessionWork {
        running: true,
        unavailable: true,
        ..IDLE_WORK
    };

    #[test_case(false, IDLE_WORK, true, false; "nothing")]
    #[test_case(true, IDLE_WORK, true, true; "a_subagent")]
    #[test_case(false, RUNNING, true, true; "a_running_task")]
    #[test_case(false, ACTIVE, false, true; "a_running_shell_with_suppressed_wakes")]
    #[test_case(false, UNDELIVERED, true, true; "a_report_wakes_deliver")]
    #[test_case(false, UNDELIVERED, false, false; "a_report_wakes_hold")]
    #[test_case(false, FAILED_RUNNING, true, false; "a_failed_background_still_reading_running")]
    fn work_that_can_still_finish_holds_a_move_into_plan(
        subagents: bool,
        background: SessionWork,
        wakes_deliver: bool,
        finishing: bool,
    ) {
        assert_eq!(
            work_finishes(subagents, background, wakes_deliver, false),
            finishing,
            "{FINISHING_MISJUDGED}"
        );
    }

    const LIVE_STOP_MISJUDGED: &str = "a plan start's stop must stop a failed background's tasks \
         and fail only on a stop that can still go through";

    const BACKGROUND_FAILED: &str = "the background runtime failed";

    const STOP_NEVER_BEGAN: &str = "the background stop never began";

    /// A failed background fails every stop with its failure, so counting it would latch the
    /// session for good. The stop a plan start makes still stops the failed background's tasks,
    /// and fails only when the background fails again while it stops, even with the same error.
    #[test_case(false, None; "the_tasks_stop")]
    #[test_case(true, Some(BACKGROUND_FAILED.to_owned()); "the_background_fails_again_alike")]
    fn stop_live_stops_what_can_stop_and_fails_only_on_a_live_refusal(
        fails_again: bool,
        stopped: Option<String>,
    ) {
        smol::block_on(async {
            let temp = TempDir::new().unwrap();
            store_in(&temp).save().unwrap();
            let background = BackgroundTasks::spawn(
                StateDir::from_path(temp.path().to_path_buf()),
                session_id(),
            )
            .await
            .unwrap();
            let _child = background_child(&background, CHILD_TASK).await;
            background.fail_for_test(BACKGROUND_FAILED);
            let work_stop = WorkStop {
                latch: Arc::default(),
                reports: Broadcast::default(),
            };
            let held = if fails_again {
                Some(background.hold_stops().await)
            } else {
                None
            };

            let (live, ()) = future::zip(work_stop.stop_live(Some(&background)), async {
                if let Some(held) = held {
                    within(STOP_NEVER_BEGAN, async {
                        while !background.stopping() {
                            future::yield_now().await;
                        }
                    })
                    .await;
                    background.fail_for_test(BACKGROUND_FAILED);
                    drop(held);
                }
            })
            .await;
            let live = live.err();

            assert_eq!(
                (
                    background.active_count(),
                    work_stop.latch.refusal().is_some(),
                    live
                ),
                (0, stopped.is_some(), stopped),
                "{LIVE_STOP_MISJUDGED}"
            );
        });
    }

    #[cfg(unix)]
    const LEASED: &str = "leased";

    #[cfg(unix)]
    #[test_case(CancelTarget::Current, PAUSING ; "the_run_working_on_it")]
    #[test_case(CancelTarget::Run(FIRST_RUN + 1), LEASED ; "another_run")]
    fn cancelling_a_run_pauses_the_work_it_took_in(target: CancelTarget, state: &str) {
        smol::block_on(async {
            let held = crate::peers::held_work().await;
            let cancels = Arc::new(RunCancels::default());
            let _run = cancels.arm(FIRST_RUN);

            cancel_session_run(&cancels, Some(&held.worker), target);

            let owned = held.worker.owned_work().await.unwrap();
            assert_eq!(owned[0].state, state, "{CANCEL_PAUSES}");
        });
    }

    const FRONT_END_UNAWAITED: &str = "runs nobody prompted must wait for a front end that selects its own mode until it selects one or its selection fails";

    #[test_case(true; "a_selection")]
    #[test_case(false; "a_release")]
    fn a_route_waiting_for_its_front_end_opens_on_a_selection_or_a_release(selects: bool) {
        smol::block_on(async {
            let route =
                InteractiveModeRoute::new(AdoptionPolicy::Immediate, None, &AgentMode::Build, true);
            let mut opened = Box::pin(route.front_end_selected());
            let waited = future::poll_once(&mut opened).await.is_none();
            if selects {
                route.select(AgentMode::Build, None, &AgentMode::Build);
            } else {
                route.release_front_end();
            }
            within(FRONT_END_UNAWAITED, opened).await;

            assert!(waited, "{FRONT_END_UNAWAITED}");
        });
    }

    /// `(finishing, unsettled)`: whether the work holds a plan prompt, and whether it keeps the
    /// hooks' session from settling. A plan prompt never waits for a runtime that can
    /// never finish or for mail a stop held. A shell still running beside held reports holds a
    /// plan prompt, while the hooks may start the run that carries the reports.
    #[test_case(false, IDLE_WORK, true, false, false => (false, false) ; "nothing")]
    #[test_case(true, IDLE_WORK, true, false, false => (true, true) ; "a_subagent")]
    #[test_case(false, RUNNING, true, false, false => (true, true) ; "a_running_task")]
    #[test_case(false, ACTIVE, true, false, false => (true, true) ; "a_running_shell")]
    #[test_case(false, ACTIVE, false, false, false => (true, true) ; "a_running_shell_with_wakes_held")]
    #[test_case(false, ACTIVE, false, true, false => (true, false) ; "a_running_shell_beside_held_reports")]
    #[test_case(false, UNDELIVERED, true, true, false => (true, true) ; "a_report_a_wake_delivers")]
    #[test_case(false, UNDELIVERED, false, true, false => (false, false) ; "a_report_the_next_run_carries")]
    #[test_case(false, IDLE_WORK, true, false, true => (true, true) ; "mail_a_wake_delivers")]
    #[test_case(false, IDLE_WORK, false, false, true => (false, true) ; "mail_a_stop_held")]
    #[test_case(false, FAILED_RUNNING, true, false, false => (false, true) ; "a_failed_runtime")]
    fn work_test_matches_settle_blockers(
        subagents: bool,
        background: SessionWork,
        wakes_deliver: bool,
        completions: bool,
        mail_waits: bool,
    ) -> (bool, bool) {
        let captured = SessionWork {
            running: background.running || subagents,
            ..background
        };
        let unsettled = work_unsettles(&captured, completions, wakes_deliver)
            || mail_unsettles(completions, wakes_deliver, mail_waits);
        let finishing = work_finishes(subagents, background, wakes_deliver, mail_waits);
        (finishing, unsettled)
    }

    /// With no work in hand, whether a move into plan waits, given the stamps of the prompts
    /// queued in order (`true` plans) and whether the last stop failed.
    #[test_case(&[], false => false ; "an_empty_queue")]
    #[test_case(&[false], false => true ; "a_build_prompt")]
    #[test_case(&[true], false => false ; "a_plan_prompt_alone")]
    #[test_case(&[true, false], false => true ; "a_build_prompt_behind_a_plan_prompt")]
    #[test_case(&[], true => true ; "a_failed_stop")]
    fn holds_adoption_weighs_queued_stamps(stamps: &[bool], stop_failed: bool) -> bool {
        let (queue, _receiver) = detached_queue();
        for &plans in stamps {
            let mut input = prompt(PROMPT);
            if plans {
                input.mode = AgentMode::Plan(PLAN_FILE.into());
            }
            queue.prompt(input).unwrap();
        }
        let latch = StopLatch::default();
        latch.latch(stop_failed);
        let subagents = CancelMap::new();
        WorkTest {
            background: None,
            subagents: &subagents,
            mailbox: None,
            wakes_deliver: true,
        }
        .holds_adoption(&queue, &latch)
    }

    mod selective_open {
        use std::collections::{BTreeMap, BTreeSet, HashSet};
        use std::fs;
        use std::sync::Arc;

        use caudra_providers::{ContentBlock, HistoryItem, HistoryItemKind, Message, Role};
        use caudra_storage::StateDir;
        use caudra_storage::id::ItemId;
        use caudra_storage::permission_state::PermissionRuleRecord;
        use caudra_storage::permission_state::mutation::{
            PermissionMutation, PermissionOwner, prepare_mutation,
        };
        use caudra_storage::sessions::{
            PermissionMode, SESSIONS_DB_FILE, SessionDatabase, SessionLease, StoredSeenVersions,
            StoredSubagentTaskSpec,
        };
        use serde_json::json;
        use tempfile::TempDir;
        use test_case::test_case;

        use crate::agent::{History, SessionCallIds};
        use crate::headless::test_support::{
            CWD, MODEL_SPEC, load, permission_manager, session_id, store_in,
        };
        use crate::headless::tests::conversation_permission;
        use crate::headless::{
            ForkRequest, HistoryWalk, OpenedSession, Saving, SessionStore, fork_session,
        };
        use crate::permissions::PermissionManager;
        use crate::session::anchor::HistoryAnchor;
        use crate::tools::TASK_TOOL_NAME;
        use crate::tools::native::drawing;
        use crate::{
            AgentEvent, Envelope, StoredSession, SubagentTaskSpec, TextOutput, ToolOutput,
            open_stored_session_with_cursor,
        };

        const UNREAD_TASK: &str = "unread-task";
        const VERSION_CALL: &str = "version-call";
        const MAIN_CALL: &str = "main-call";
        const STRAY_CALL: &str = "stray-call";
        const SHELL_TOOL: &str = "shell";
        const RESEARCHER: &str = "researcher";
        const ORIGINAL_ASK: &str = "investigate";
        const CONTINUED_ASK: &str = "and then the logs";
        const CALL_OUTPUT: &str = "done";
        const KEPT_HISTORY: &str = "a task's new version must leave its stored history in place";
        const BRANCH_CALL: &str = "branch-call";
        const BRANCH_OUTPUT: &str = "what the earlier branch's call wrote";
        const EARLIER_ASK: &str = "the branch a rewind left";
        const LATER_ASK: &str = "the branch after the rewind";
        const FORK_CARRIES_UNREAD: &str =
            "a fork must carry the stored output of a call the open left unread";
        const ARCHIVED_SHELL_CALL: &str = "archived-shell-call";
        const ARCHIVED_DRAWING_CALL: &str = "archived-drawing-call";
        const TASK_CALL: &str = "task-call";
        const COMPACTION_SUMMARY: &str = "what the compaction kept";
        const RENAMED: &str = "renamed after the read";
        const REREAD: &str = "a start reads the session again only where it was written since";
        const SHOWN_UNREAD: &str = "what a reader shows comes read even where the start defers it";
        const FRONT_END_TITLE: &str = "the title only the front end's read holds";
        const START_CHECKED: &str =
            "a start must still refuse a session renamed since its front end read it";
        const CURSOR_ADOPTED: &str = "a start must hand its writer the cursor of the read it keeps";

        fn output(text: &str) -> ToolOutput {
            ToolOutput::Plain(TextOutput {
                text: text.into(),
                instructions: None,
                state: None,
                lua_provenance: None,
            })
        }

        /// A record whose task `UNREAD_TASK` its conversation no longer reaches, beside a call
        /// it does and an output nothing names.
        fn saved_record(tmp: &TempDir) {
            let mut session = StoredSession::new(MODEL_SPEC, CWD);
            session.id = session_id();
            let messages = vec![
                Message::user(ORIGINAL_ASK.into()),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::tool_use(MAIN_CALL, SHELL_TOOL, json!({}))],
                    ..Default::default()
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: MAIN_CALL.into(),
                        content: CALL_OUTPUT.into(),
                        is_error: false,
                        output_ref: None,
                    }],
                    ..Default::default()
                },
            ];
            for item in History::new(messages).into_items() {
                session.push_message(item);
            }
            session.insert_tool_output(MAIN_CALL.into(), output(CALL_OUTPUT));
            session.insert_tool_output(STRAY_CALL.into(), output(CALL_OUTPUT));
            session.set_subagent_history(
                UNREAD_TASK.into(),
                History::new(vec![Message::user(ORIGINAL_ASK.into())]).into_items(),
                Some(StoredSubagentTaskSpec::default()),
            );
            session
                .save(&StateDir::from_path(tmp.path().to_path_buf()))
                .unwrap();
        }

        #[test]
        fn opening_leaves_unreached_rows_unread() {
            let tmp = TempDir::new().unwrap();
            saved_record(&tmp);

            let store = store_in(&tmp);

            assert!(store.session.tool_outputs().contains_key(MAIN_CALL));
            assert!(store.session.is_deferred_output(STRAY_CALL));
            assert!(store.session.is_deferred_stream(UNREAD_TASK));
        }

        #[test]
        fn a_new_version_of_an_unread_task_continues_its_stored_history() {
            let tmp = TempDir::new().unwrap();
            saved_record(&tmp);
            let mut store = store_in(&tmp);

            store
                .record_event(&Envelope {
                    event: AgentEvent::SubagentHistory {
                        task_id: UNREAD_TASK.into(),
                        parent_tool_use_id: VERSION_CALL.into(),
                        root_tool_use_id: VERSION_CALL.into(),
                        name: RESEARCHER.into(),
                        model: MODEL_SPEC.into(),
                        messages: vec![
                            Message::user(ORIGINAL_ASK.into()),
                            Message::user(CONTINUED_ASK.into()),
                        ],
                        spec: Some(SubagentTaskSpec::default()),
                    },
                    subagent: None,
                    run_id: 0,
                    task: None,
                })
                .unwrap();
            store.save().unwrap();

            let loaded = load(&tmp);
            let original =
                History::restored(loaded.subagent_messages()[UNREAD_TASK].to_vec()).unwrap();
            let continued =
                History::restored(loaded.subagent_messages()[VERSION_CALL].to_vec()).unwrap();
            let texts = |history: &History| -> Vec<Option<String>> {
                history
                    .as_slice()
                    .iter()
                    .map(|message| message.user_text().map(str::to_owned))
                    .collect()
            };
            assert_eq!(
                texts(&original),
                [Some(ORIGINAL_ASK.into())],
                "{KEPT_HISTORY}"
            );
            assert_eq!(
                texts(&continued),
                [Some(ORIGINAL_ASK.into()), Some(CONTINUED_ASK.into())]
            );
        }

        /// A record whose conversation a rewind took back to before its first prompt, leaving
        /// the call `BRANCH_CALL` on the earlier branch, and the item holding that call's result.
        fn rewound_record(tmp: &TempDir) -> ItemId {
            let mut session = StoredSession::new(MODEL_SPEC, CWD);
            session.id = session_id();
            let earlier = History::new(vec![
                Message::user(EARLIER_ASK.into()),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::tool_use(BRANCH_CALL, SHELL_TOOL, json!({}))],
                    ..Default::default()
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: BRANCH_CALL.into(),
                        content: BRANCH_OUTPUT.into(),
                        is_error: false,
                        output_ref: None,
                    }],
                    ..Default::default()
                },
            ])
            .into_items();
            let result = earlier
                .iter()
                .find(|item| matches!(item.kind, HistoryItemKind::ToolResult { .. }))
                .unwrap()
                .id;
            let later = History::new(vec![Message::user(LATER_ASK.into())]).into_items();
            session.meta.history_head = later.last().map(|item| item.id);
            for item in earlier.into_iter().chain(later) {
                session.push_message(item);
            }
            session.insert_tool_output(BRANCH_CALL.into(), output(BRANCH_OUTPUT));
            session
                .save(&StateDir::from_path(tmp.path().to_path_buf()))
                .unwrap();
            result
        }

        #[test]
        fn a_fork_through_an_earlier_branch_carries_the_output_the_open_left_unread() {
            let tmp = TempDir::new().unwrap();
            let result = rewound_record(&tmp);
            let dir = StateDir::from_path(tmp.path().to_path_buf());
            let store = store_in(&tmp);
            assert!(store.session.is_deferred_output(BRANCH_CALL));

            let fork = fork_session(
                &dir,
                store.session.clone(),
                ForkRequest {
                    at: Some(HistoryAnchor::Item { item_id: result }),
                    into: None,
                    permission_mode: PermissionMode::Ask,
                    running: None,
                    mode: None,
                    keeps_item_ids: false,
                },
            )
            .unwrap()
            .session;

            let carried = fork
                .tool_outputs()
                .get(BRANCH_CALL)
                .map(|carried| serde_json::to_value(carried.as_ref()).unwrap());
            assert_eq!(
                carried,
                Some(serde_json::to_value(output(BRANCH_OUTPUT)).unwrap()),
                "{FORK_CARRIES_UNREAD}"
            );
            assert!(fork.messages().iter().any(|item| matches!(
                &item.kind,
                HistoryItemKind::ToolResult { call_id, .. } if call_id == BRANCH_CALL
            )));
        }

        fn call_and_result(call_id: &str, tool: &str) -> [Message; 2] {
            [
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::tool_use(call_id, tool, json!({}))],
                    ..Default::default()
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: call_id.into(),
                        content: CALL_OUTPUT.into(),
                        is_error: false,
                        output_ref: None,
                    }],
                    ..Default::default()
                },
            ]
        }

        /// A record whose compaction archived a `shell` call and a `drawing` call, and which
        /// kept no file versions, as an older build's record.
        fn compacted_record(tmp: &TempDir) {
            let mut store = store_in(tmp);
            let mut history = History::new(
                [Message::user(ORIGINAL_ASK.into())]
                    .into_iter()
                    .chain(call_and_result(ARCHIVED_SHELL_CALL, SHELL_TOOL))
                    .chain(call_and_result(ARCHIVED_DRAWING_CALL, drawing::NAME))
                    .collect(),
            );
            store
                .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
                .unwrap();
            let replaced = history.item_head();
            history.replace_superseding(vec![Message::user(COMPACTION_SUMMARY.into())], replaced);
            store
                .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
                .unwrap();
            store.save().unwrap();
            drop(store);

            let mut session = load(tmp);
            for call_id in [ARCHIVED_SHELL_CALL, ARCHIVED_DRAWING_CALL] {
                session.insert_tool_output(call_id.into(), output(CALL_OUTPUT));
            }
            session.meta.sheet_seen = StoredSeenVersions::default();
            session.meta.drawing_seen = StoredSeenVersions::default();
            session
                .save(&StateDir::from_path(tmp.path().to_path_buf()))
                .unwrap();
        }

        #[test]
        fn retracing_file_versions_reads_in_only_the_archived_calls_that_may_have_seen_a_file() {
            let tmp = TempDir::new().unwrap();
            compacted_record(&tmp);

            let store = store_in(&tmp);

            assert!(store.session.is_deferred_output(ARCHIVED_SHELL_CALL));
            assert!(
                store
                    .session
                    .tool_outputs()
                    .contains_key(ARCHIVED_DRAWING_CALL)
            );
        }

        #[test]
        fn opening_leaves_the_calls_the_conversation_compacted_unread() {
            let tmp = TempDir::new().unwrap();
            let mut store = store_in(&tmp);
            let mut history = History::new(
                [Message::user(ORIGINAL_ASK.into())]
                    .into_iter()
                    .chain(call_and_result(ARCHIVED_SHELL_CALL, SHELL_TOOL))
                    .chain(call_and_result(TASK_CALL, TASK_TOOL_NAME))
                    .collect(),
            );
            store
                .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
                .unwrap();
            let replaced = history.item_head();
            let summary = Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: COMPACTION_SUMMARY.into(),
                }],
                retained_subagent_ids: vec![ARCHIVED_SHELL_CALL.into(), TASK_CALL.into()],
                is_compaction_summary: true,
                ..Default::default()
            };
            history.replace_superseding(vec![summary], replaced);
            store
                .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
                .unwrap();
            for call_id in [ARCHIVED_SHELL_CALL, TASK_CALL] {
                store
                    .session
                    .insert_tool_output(call_id.into(), output(CALL_OUTPUT));
            }
            store.session.set_subagent_history(
                TASK_CALL.into(),
                History::new(vec![Message::user(ORIGINAL_ASK.into())]).into_items(),
                Some(StoredSubagentTaskSpec::default()),
            );
            store.save().unwrap();
            drop(store);

            let store = store_in(&tmp);

            assert!(store.session.is_deferred_output(ARCHIVED_SHELL_CALL));
            assert!(store.session.tool_outputs().contains_key(TASK_CALL));
            assert!(store.session.is_deferred_stream(TASK_CALL));
            assert!(store.subagent_history.deferred(TASK_CALL).is_some());
        }

        /// A record whose task `TASK_CALL` compacted its history, retaining the
        /// archived call `ARCHIVED_SHELL_CALL`.
        fn task_compacted_record(tmp: &TempDir) {
            let mut session = StoredSession::new(MODEL_SPEC, CWD);
            session.id = session_id();
            let messages = [Message::user(ORIGINAL_ASK.into())]
                .into_iter()
                .chain(call_and_result(TASK_CALL, TASK_TOOL_NAME))
                .collect();
            for item in History::new(messages).into_items() {
                session.push_message(item);
            }
            let compacted = Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: COMPACTION_SUMMARY.into(),
                }],
                retained_subagent_ids: vec![ARCHIVED_SHELL_CALL.into()],
                is_compaction_summary: true,
                ..Default::default()
            };
            session.set_subagent_history(
                TASK_CALL.into(),
                History::new(vec![compacted]).into_items(),
                Some(StoredSubagentTaskSpec::default()),
            );
            for call_id in [TASK_CALL, ARCHIVED_SHELL_CALL] {
                session.insert_tool_output(call_id.into(), output(CALL_OUTPUT));
            }
            session
                .save(&StateDir::from_path(tmp.path().to_path_buf()))
                .unwrap();
        }

        #[test]
        fn opening_leaves_the_calls_a_task_compacted_unread() {
            let tmp = TempDir::new().unwrap();
            task_compacted_record(&tmp);

            let store = store_in(&tmp);

            assert!(store.session.tool_outputs().contains_key(TASK_CALL));
            assert!(store.session.is_deferred_stream(TASK_CALL));
            assert!(store.subagent_history.deferred(TASK_CALL).is_some());
            assert!(store.session.is_deferred_output(ARCHIVED_SHELL_CALL));
        }

        const NESTED_TASK: &str = "nested-task";
        const NESTED_ASK: &str = "and the nested part";
        const OTHER_MODEL: &str = "provider/other-model";
        const TASKS_UNREAD: &str = "opening a session must leave the histories of its tasks unread";
        const ITEMS_KEPT: &str = "a task whose history nothing changed must keep its stored items";

        /// A record whose conversation launched task `TASK_CALL`, whose own history alone
        /// launched `NESTED_TASK`.
        fn task_record(tmp: &TempDir) {
            task_session()
                .save(&StateDir::from_path(tmp.path().to_path_buf()))
                .unwrap();
        }

        /// The session [`task_record`] stores.
        fn task_session() -> StoredSession {
            let mut session = StoredSession::new(MODEL_SPEC, CWD);
            session.id = session_id();
            let launched = |ask: &str, call_id: &str| -> Vec<Message> {
                [Message::user(ask.into())]
                    .into_iter()
                    .chain(call_and_result(call_id, TASK_TOOL_NAME))
                    .collect()
            };
            for item in History::new(launched(ORIGINAL_ASK, TASK_CALL)).into_items() {
                session.push_message(item);
            }
            session.insert_tool_output(TASK_CALL.into(), output(CALL_OUTPUT));
            session.set_subagent_history(
                TASK_CALL.into(),
                History::new(launched(CONTINUED_ASK, NESTED_TASK)).into_items(),
                Some(StoredSubagentTaskSpec::default()),
            );
            session.set_subagent_history(
                NESTED_TASK.into(),
                History::new(vec![Message::user(NESTED_ASK.into())]).into_items(),
                Some(StoredSubagentTaskSpec::default()),
            );
            session
        }

        fn saving(permissions: &PermissionManager) -> Saving<'_> {
            Saving {
                model_spec: MODEL_SPEC.into(),
                permissions,
            }
        }

        /// Takes the store's conversation one prompt further.
        fn unrelated_turn(store: &mut SessionStore) {
            let mut history = History::restored(store.session.messages().to_vec()).unwrap();
            history.push(Message::user(LATER_ASK.into()));
            store
                .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
                .unwrap();
        }

        /// Task `task_id`'s conversation as `session` stores it.
        fn restored_history(session: &StoredSession, task_id: &str) -> serde_json::Value {
            json!(
                History::restored(session.subagent_messages()[task_id].to_vec())
                    .unwrap()
                    .into_vec()
            )
        }

        #[test]
        fn opening_defers_every_task_it_reaches_and_reads_in_only_the_one_asked_for() {
            let tmp = TempDir::new().unwrap();
            task_record(&tmp);
            let mut store = store_in(&tmp);
            for task_id in [TASK_CALL, NESTED_TASK] {
                assert!(store.session.is_deferred_stream(task_id), "{TASKS_UNREAD}");
                assert!(store.subagent_history.deferred(task_id).is_some());
            }

            store.load_task_history(NESTED_TASK).unwrap();

            let snapshot = store.subagent_history.snapshot();
            assert_eq!(snapshot.records().keys().collect::<Vec<_>>(), [NESTED_TASK]);
            assert_eq!(
                json!(snapshot.records()[NESTED_TASK].messages().as_ref()),
                restored_history(&load(&tmp), NESTED_TASK)
            );
            assert!(
                store.session.is_deferred_stream(TASK_CALL),
                "{TASKS_UNREAD}"
            );
        }

        #[test]
        fn recovering_results_reads_in_only_the_tasks_it_recovers() {
            let tmp = TempDir::new().unwrap();
            task_record(&tmp);
            let mut store = store_in(&tmp);

            let histories = store.recovery_histories(&HashSet::from([NESTED_TASK.to_owned()]));

            assert_eq!(
                histories.records().keys().collect::<Vec<_>>(),
                [NESTED_TASK]
            );
            assert!(histories.deferred().contains_key(TASK_CALL));
        }

        /// A turn that retargets one unread task and continues none rewrites neither the
        /// history it read in nor the one it left unread.
        #[test]
        fn a_turn_keeps_the_items_of_task_histories_it_did_not_change() {
            let tmp = TempDir::new().unwrap();
            task_record(&tmp);
            let stored = load(&tmp);
            let mut store = store_in(&tmp);
            store.load_task_history(NESTED_TASK).unwrap();
            let retargeted = store
                .subagent_history
                .retarget(TASK_CALL, Some(OTHER_MODEL.into()), None)
                .unwrap();

            unrelated_turn(&mut store);
            store.save().unwrap();

            let saved = load(&tmp);
            for task_id in [TASK_CALL, NESTED_TASK] {
                assert_eq!(
                    saved.subagent_messages()[task_id],
                    stored.subagent_messages()[task_id],
                    "{ITEMS_KEPT}"
                );
            }
            assert_eq!(saved.subagent_task_specs()[TASK_CALL], retargeted);
        }

        #[test]
        fn an_unrelated_turn_reads_no_task_history_in() {
            let tmp = TempDir::new().unwrap();
            task_record(&tmp);
            let mut store = store_in(&tmp);

            unrelated_turn(&mut store);

            for task_id in [TASK_CALL, NESTED_TASK] {
                assert!(store.session.is_deferred_stream(task_id), "{TASKS_UNREAD}");
            }
        }

        enum WrittenSince {
            Nothing,
            Renamed,
            PermissionsChanged,
        }

        /// [`task_session`] beside an output its conversation does not reach, with records of
        /// a call it reaches and of one it does not.
        fn shown_session() -> StoredSession {
            let mut session = task_session();
            session.insert_tool_output(STRAY_CALL.into(), output(CALL_OUTPUT));
            for call_id in [TASK_CALL, STRAY_CALL] {
                session.amend_tool_record(call_id, |record| {
                    record.annotation = Some(CALL_OUTPUT.into());
                });
            }
            session
        }

        /// Writes `written` to the record, where a permission change adds `rule`.
        fn write_since(
            dir: &StateDir,
            lease: &SessionLease,
            written: &WrittenSince,
            rule: &PermissionRuleRecord,
        ) {
            let database = SessionDatabase::open(dir).unwrap();
            match written {
                WrittenSince::Nothing => {}
                WrittenSince::Renamed => database.rename(lease, RENAMED).unwrap(),
                WrittenSince::PermissionsChanged => {
                    let owner = PermissionOwner::Conversation(session_id());
                    let snapshot = database.permission_snapshot(owner.clone()).unwrap();
                    let create = PermissionMutation::Create {
                        destination: owner,
                        records: Box::new([rule.clone()]),
                    };
                    let prepared = prepare_mutation(vec![snapshot], create).unwrap();
                    database.commit_permission_mutation(&prepared).unwrap();
                }
            }
        }

        /// What a store holds of its session, as a fresh open compares it.
        fn store_state(store: &SessionStore) -> serde_json::Value {
            let session = &store.session;
            let tasks = store.subagent_history.snapshot();
            json!({
                "title": session.title,
                "write_version": session.persisted_write_version(),
                "permission_generation": session.meta.permission_generation,
                "permissions": session.meta.structured_permission_rules,
                "messages": session.messages().len(),
                "outputs": session.tool_outputs().keys().collect::<BTreeSet<_>>(),
                "unread_outputs": session.deferred_tool_output_count(),
                "records": session.tool_records().keys().collect::<BTreeSet<_>>(),
                "unread_streams": session.deferred_streams().collect::<BTreeSet<_>>(),
                "unread_tasks": tasks.deferred().iter().collect::<BTreeMap<_, _>>(),
                "seeded_cursor": store.writer.seeded_write_version(session.id),
                "read_tasks": tasks.records().keys().collect::<BTreeSet<_>>(),
            })
        }

        /// What a full load of the record holds, as the other record compares it.
        fn saved_state(tmp: &TempDir) -> serde_json::Value {
            let session = load(tmp);
            let streams: BTreeMap<_, _> = session
                .subagent_messages()
                .iter()
                .map(|(task_id, items)| (task_id.clone(), items.len()))
                .collect();
            json!({
                "write_version": session.persisted_write_version(),
                "messages": session.messages().len(),
                "outputs": session.tool_outputs().keys().collect::<BTreeSet<_>>(),
                "records": session.tool_records(),
                "streams": streams,
            })
        }

        #[test_case(WrittenSince::Nothing ; "unchanged since the read")]
        #[test_case(WrittenSince::Renamed ; "renamed since the read")]
        #[test_case(WrittenSince::PermissionsChanged ; "permissions changed since the read")]
        fn a_store_started_from_its_front_ends_read_matches_a_fresh_open(written: WrittenSince) {
            let (handed_tmp, fresh_tmp) = (TempDir::new().unwrap(), TempDir::new().unwrap());
            let dir = |tmp: &TempDir| StateDir::from_path(tmp.path().to_path_buf());
            let mut session = shown_session();
            session.save(&dir(&handed_tmp)).unwrap();
            let read_version = session.persisted_write_version();
            session.set_persisted_write_version(None);
            session.save(&dir(&fresh_tmp)).unwrap();
            let lease =
                |tmp: &TempDir| Arc::new(SessionLease::acquire(&dir(tmp), session_id()).unwrap());
            let (handed_lease, fresh_lease) = (lease(&handed_tmp), lease(&fresh_tmp));
            let shown = |_: &StoredSession, _: &HistoryWalk| vec![STRAY_CALL.to_owned()];
            let (mut opened, shown) =
                OpenedSession::read(session_id(), &dir(&handed_tmp), shown).unwrap();
            opened.session.title = FRONT_END_TITLE.into();
            let rule = conversation_permission();
            write_since(&dir(&handed_tmp), &handed_lease, &written, &rule);
            write_since(&dir(&fresh_tmp), &fresh_lease, &written, &rule);

            let mut handed =
                SessionStore::reread_if_changed(opened, CWD, MODEL_SPEC, handed_lease).unwrap();
            let mut fresh = SessionStore::open_in_with_lease(
                dir(&fresh_tmp),
                session_id(),
                CWD,
                MODEL_SPEC,
                fresh_lease,
            )
            .unwrap();

            let reread = !matches!(written, WrittenSince::Nothing);
            assert_eq!(handed.session.title != FRONT_END_TITLE, reread, "{REREAD}");
            assert_eq!(
                handed.verify_start_version(read_version).is_ok(),
                !matches!(written, WrittenSince::Renamed),
                "{START_CHECKED}"
            );
            assert_eq!(
                handed.writer.seeded_write_version(session_id()),
                handed.session.persisted_write_version(),
                "{CURSOR_ADOPTED}"
            );
            handed.session.title.clone_from(&fresh.session.title);
            assert_eq!(store_state(&handed), store_state(&fresh));
            assert!(shown.outputs.contains_key(STRAY_CALL), "{SHOWN_UNREAD}");
            assert!(shown.records.contains_key(STRAY_CALL), "{SHOWN_UNREAD}");
            assert!(!shown.records.contains_key(TASK_CALL));

            for store in [&mut handed, &mut fresh] {
                store.load_task_history(NESTED_TASK).unwrap();
                unrelated_turn(store);
                store.save().unwrap();
            }

            assert_eq!(store_state(&handed), store_state(&fresh));
            assert_eq!(saved_state(&handed_tmp), saved_state(&fresh_tmp));
        }

        const FACTS_OPEN_ALIKE: &str =
            "a store must open the same whether its record keeps stream facts or not";
        const FACTS_SAVE_ALIKE: &str =
            "a store must save the same whether its record kept stream facts or not";
        const NO_OP_SAVE_WRITES_ONCE: &str =
            "a save that changes nothing must write the record once and leave it as it was";
        const WRITE_VERSION: &str = "write_version";

        #[derive(Clone, Copy, Debug)]
        enum Record {
            Unreached,
            NestedTasks,
            VersionedTask,
            CompactedTask,
            Rewound,
            AppendedAfterFill,
            RewrittenSameLength,
        }

        fn record(tmp: &TempDir, record: Record) {
            match record {
                Record::Unreached => saved_record(tmp),
                Record::NestedTasks => task_record(tmp),
                Record::VersionedTask => versioned_task_record(tmp),
                Record::CompactedTask => task_compacted_record(tmp),
                Record::Rewound => {
                    rewound_record(tmp);
                }
                Record::AppendedAfterFill => {
                    task_record(tmp);
                    let dir = StateDir::from_path(tmp.path().to_path_buf());
                    let (mut session, cursor) =
                        open_stored_session_with_cursor(session_id(), &dir).unwrap();
                    let mut items = session.subagent_messages()[NESTED_TASK].to_vec();
                    items.extend(
                        History::new(call_and_result(STRAY_CALL, SHELL_TOOL).into()).into_items(),
                    );
                    session.set_subagent_history(
                        NESTED_TASK.into(),
                        items,
                        Some(StoredSubagentTaskSpec::default()),
                    );
                    SessionDatabase::open(&dir)
                        .unwrap()
                        .save(&session, Some(&cursor))
                        .unwrap();
                }
                Record::RewrittenSameLength => {
                    task_compacted_record(tmp);
                    let dir = StateDir::from_path(tmp.path().to_path_buf());
                    let (mut session, cursor) =
                        open_stored_session_with_cursor(session_id(), &dir).unwrap();
                    let rewritten =
                        History::new(vec![Message::user(NESTED_ASK.into())]).into_items();
                    let ids = |items: &[HistoryItem]| items.iter().map(|item| item.id).collect();
                    let rewritten_ids: Vec<ItemId> = ids(&rewritten);
                    assert_eq!(
                        rewritten.len(),
                        session.subagent_messages()[TASK_CALL].len()
                    );
                    session.set_subagent_history(
                        TASK_CALL.into(),
                        rewritten,
                        Some(StoredSubagentTaskSpec::default()),
                    );
                    SessionDatabase::open(&dir)
                        .unwrap()
                        .save(&session, Some(&cursor))
                        .unwrap();
                    let saved: Vec<ItemId> = ids(&load(tmp).subagent_messages()[TASK_CALL]);
                    assert_eq!(saved, rewritten_ids);
                }
            }
        }

        /// Copies the record in `from` to `to`, ids and all.
        fn copy_record(from: &TempDir, to: &TempDir) {
            for suffix in ["", "-wal", "-shm"] {
                let file = format!("{SESSIONS_DB_FILE}{suffix}");
                if from.path().join(&file).exists() {
                    fs::copy(from.path().join(&file), to.path().join(&file)).unwrap();
                }
            }
        }

        /// Everything a full load of the record in `tmp` reads back.
        fn written(tmp: &TempDir) -> serde_json::Value {
            let session = load(tmp);
            json!({
                "write_version": session.persisted_write_version(),
                "messages": session.messages(),
                "outputs": session.tool_outputs().keys().collect::<BTreeSet<_>>(),
                "records": session.tool_records(),
                "streams": session.subagent_messages(),
                "specs": session.subagent_task_specs(),
            })
        }

        /// What a store opened on `tmp` holds, with every call id its session
        /// went by once the ids of the histories it left unread are in.
        fn opened_state(tmp: &TempDir) -> serde_json::Value {
            let store = store_in(tmp);
            let dir = StateDir::from_path(tmp.path().to_path_buf());
            let call_ids = SessionCallIds::stored(&store.session, &dir, &store.projected_call_ids);
            smol::block_on(call_ids.scanned());
            json!({
                "store": store_state(&store),
                "call_ids": call_ids.held().into_iter().collect::<BTreeSet<_>>(),
            })
        }

        #[cfg(debug_assertions)]
        #[test_case(Record::Unreached ; "an_unreached_task")]
        #[test_case(Record::NestedTasks ; "nested_tasks")]
        #[test_case(Record::VersionedTask ; "a_versioned_task")]
        #[test_case(Record::CompactedTask ; "a_task_that_compacted")]
        #[test_case(Record::Rewound ; "a_rewound_conversation")]
        #[test_case(Record::AppendedAfterFill ; "a_task_appended_to_after_its_facts_were_stored")]
        #[test_case(Record::RewrittenSameLength ; "a_task_rewritten_to_as_many_items")]
        fn a_store_opens_and_saves_the_same_whether_its_record_keeps_stream_facts_or_not(
            stored: Record,
        ) {
            let (filled, forgotten) = (TempDir::new().unwrap(), TempDir::new().unwrap());
            record(&filled, stored);
            copy_record(&filled, &forgotten);
            SessionDatabase::open(&StateDir::from_path(forgotten.path().to_path_buf()))
                .unwrap()
                .forget_projections(session_id())
                .unwrap();

            assert_eq!(
                opened_state(&filled),
                opened_state(&forgotten),
                "{FACTS_OPEN_ALIKE}"
            );
            let saved_once = [&filled, &forgotten].map(|tmp| {
                let mut record = written(tmp);
                record[WRITE_VERSION] = json!(record[WRITE_VERSION].as_i64().unwrap() + 1);
                record
            });
            for tmp in [&filled, &forgotten] {
                store_in(tmp).save().unwrap();
            }
            assert_eq!(
                [&filled, &forgotten].map(written),
                saved_once,
                "{NO_OP_SAVE_WRITES_ONCE}"
            );
            assert_eq!(written(&filled), written(&forgotten), "{FACTS_SAVE_ALIKE}");
        }

        /// A record whose conversation's task call selected version `VERSION_CALL` of
        /// `UNREAD_TASK`, which stores its own history beside it.
        fn versioned_task_record(tmp: &TempDir) {
            let mut session = StoredSession::new(MODEL_SPEC, CWD);
            session.id = session_id();
            let launch = [Message::user(ORIGINAL_ASK.into())]
                .into_iter()
                .chain(call_and_result(MAIN_CALL, TASK_TOOL_NAME))
                .collect();
            for item in History::new(launch).into_items() {
                session.push_message(item);
            }
            let card: ToolOutput = serde_json::from_value(json!({"Tasks": [{
                "task_id": UNREAD_TASK, "call_id": VERSION_CALL, "invocation_id": VERSION_CALL,
                "root_call_id": MAIN_CALL, "label": UNREAD_TASK, "state": "succeeded",
                "mode": "build", "background": true, "generation": 1, "created_at": 0,
                "updated_at": 0
            }]}))
            .unwrap();
            session.insert_tool_output(MAIN_CALL.into(), card);
            session.set_subagent_history(
                UNREAD_TASK.into(),
                History::new(vec![Message::user(ORIGINAL_ASK.into())]).into_items(),
                Some(StoredSubagentTaskSpec::default()),
            );
            session.set_subagent_history(
                VERSION_CALL.into(),
                History::new(vec![Message::user(CONTINUED_ASK.into())]).into_items(),
                Some(StoredSubagentTaskSpec::version()),
            );
            session
                .save(&StateDir::from_path(tmp.path().to_path_buf()))
                .unwrap();
        }

        /// A read that lands after a retarget the store has not saved yet saves the retarget
        /// alone: every stored history keeps its items.
        #[test_case(task_record, NESTED_TASK, None ; "own_history")]
        #[test_case(versioned_task_record, UNREAD_TASK, Some(VERSION_CALL) ; "selected_version")]
        fn a_task_read_in_after_an_unsaved_retarget_saves_the_retarget_alone(
            record: fn(&TempDir),
            task_id: &str,
            version_id: Option<&str>,
        ) {
            let tmp = TempDir::new().unwrap();
            record(&tmp);
            let stored = load(&tmp);
            let mut store = store_in(&tmp);
            assert_eq!(
                store
                    .subagent_history
                    .deferred(task_id)
                    .unwrap()
                    .version_id(),
                version_id
            );
            let retargeted = store
                .subagent_history
                .retarget(task_id, Some(OTHER_MODEL.into()), None)
                .unwrap();

            store.load_task_history(task_id).unwrap();
            unrelated_turn(&mut store);
            store.save().unwrap();

            let saved = load(&tmp);
            assert_eq!(saved.subagent_task_specs()[task_id], retargeted);
            assert_eq!(
                saved.subagent_messages(),
                stored.subagent_messages(),
                "{ITEMS_KEPT}"
            );
        }

        #[test]
        fn a_rewind_keeps_the_histories_of_tasks_it_left_unread() {
            let tmp = TempDir::new().unwrap();
            task_record(&tmp);
            let stored = load(&tmp);
            let mut store = store_in(&tmp);
            let retargeted = store
                .subagent_history
                .retarget(TASK_CALL, Some(OTHER_MODEL.into()), None)
                .unwrap();
            let permissions = permission_manager();

            smol::block_on(store.restore(History::default(), 0, None, saving(&permissions)))
                .unwrap();

            assert!(
                store.session.is_deferred_stream(NESTED_TASK),
                "{TASKS_UNREAD}"
            );
            let saved = load(&tmp);
            for task_id in [TASK_CALL, NESTED_TASK] {
                assert_eq!(
                    saved.subagent_messages()[task_id],
                    stored.subagent_messages()[task_id],
                    "{ITEMS_KEPT}"
                );
            }
            assert_eq!(saved.subagent_task_specs()[TASK_CALL], retargeted);
        }

        #[test]
        fn a_fork_carries_the_task_histories_the_open_left_unread() {
            let tmp = TempDir::new().unwrap();
            task_record(&tmp);
            let stored = load(&tmp);
            let store = store_in(&tmp);

            let fork = fork_session(
                &StateDir::from_path(tmp.path().to_path_buf()),
                store.session.clone(),
                ForkRequest {
                    at: None,
                    into: None,
                    permission_mode: PermissionMode::Ask,
                    running: None,
                    mode: None,
                    keeps_item_ids: true,
                },
            )
            .unwrap()
            .session;

            for task_id in [TASK_CALL, NESTED_TASK] {
                assert_eq!(
                    restored_history(&fork, task_id),
                    restored_history(&stored, task_id)
                );
            }
        }
    }

    /// Opens real records, as `CAUDRA_PROJECTION_PARITY_STATE` and
    /// `CAUDRA_PROJECTION_PARITY_SESSIONS` name them, before and after their
    /// facts are filled in, and prints what each open and the backfill took.
    /// It migrates and writes the record, so point it at a copy.
    mod real_data_parity {
        use std::cell::Cell;
        use std::collections::{BTreeMap, BTreeSet};
        use std::env;
        use std::fs;
        use std::time::Instant;

        use caudra_providers::{active_history_items, resolve_history_head};
        use caudra_storage::StateDir;
        use caudra_storage::id::SessionId;
        use caudra_storage::sessions::{
            Projected, ProjectionBackfill, SESSIONS_DB_FILE, SessionDatabase,
        };
        use serde_json::json;

        use crate::agent::{ProjectedCallIds, SessionCallIds};
        use crate::headless::walking_start_rows;
        use crate::session_fork::ReachableTasks;
        use crate::stored_session::open_stored_session_selective_with_cursor;

        const PARITY_STATE: &str = "CAUDRA_PROJECTION_PARITY_STATE";
        const PARITY_SESSIONS: &str = "CAUDRA_PROJECTION_PARITY_SESSIONS";
        const PARITY_RUNS: usize = 3;
        const WAL_SUFFIX: &str = "-wal";
        const REAL_DATA_ALIKE: &str =
            "a real record must open the same before and after its facts are filled in";

        #[derive(Debug, PartialEq)]
        struct OpenedState {
            messages: usize,
            outputs: BTreeSet<String>,
            deferred_outputs: usize,
            deferred_streams: BTreeSet<String>,
            tasks: BTreeSet<String>,
            versions: BTreeMap<String, String>,
            call_ids: BTreeSet<String>,
            write_version: i64,
            logical_bytes: usize,
        }

        struct Opened {
            state: OpenedState,
            unfilled: bool,
            load_ms: u128,
            scan_ms: u128,
        }

        fn opened(dir: &StateDir, id: SessionId) -> Opened {
            let started = Instant::now();
            let Projected {
                session,
                cursor,
                projections,
                facts,
                unfilled,
            } = open_stored_session_selective_with_cursor(
                id,
                dir,
                walking_start_rows(&Cell::default()),
            )
            .unwrap();
            let load_ms = started.elapsed().as_millis();
            let head = resolve_history_head(
                session.messages(),
                session.meta.history_head,
                session.meta.pending_revert.is_some(),
            );
            let active = active_history_items(session.messages(), head).unwrap();
            let tasks = ReachableTasks::with_unread(&active, &session, &projections);
            let scan_started = Instant::now();
            let call_ids =
                SessionCallIds::stored(&session, dir, &ProjectedCallIds::of(&projections, &facts));
            smol::block_on(call_ids.scanned());
            let scan_ms = scan_started.elapsed().as_millis();
            Opened {
                state: OpenedState {
                    messages: session.messages().len(),
                    outputs: session.tool_outputs().keys().cloned().collect(),
                    deferred_outputs: session.deferred_tool_output_count(),
                    deferred_streams: session.deferred_streams().cloned().collect(),
                    tasks: tasks.ids.into_iter().collect(),
                    versions: tasks.versions.into_iter().collect(),
                    call_ids: call_ids.held().into_iter().collect(),
                    write_version: cursor.write_version(),
                    logical_bytes: cursor.logical_bytes(),
                },
                unfilled,
                load_ms,
                scan_ms,
            }
        }

        /// The state every open of `PARITY_RUNS` holds, with their load and scan times.
        fn opened_alike(dir: &StateDir, id: SessionId) -> (Opened, Vec<u128>, Vec<u128>) {
            let first = opened(dir, id);
            let (mut loads, mut scans) = (vec![first.load_ms], vec![first.scan_ms]);
            for _ in 1..PARITY_RUNS {
                let again = opened(dir, id);
                assert_eq!(again.state, first.state, "{REAL_DATA_ALIKE}");
                loads.push(again.load_ms);
                scans.push(again.scan_ms);
            }
            (first, loads, scans)
        }

        fn file_bytes(dir: &StateDir) -> (u64, u64) {
            let path = dir.path().join(SESSIONS_DB_FILE);
            let wal = path.with_file_name(format!("{SESSIONS_DB_FILE}{WAL_SUFFIX}"));
            let bytes = |path| fs::metadata(path).map_or(0, |metadata| metadata.len());
            (bytes(&path), bytes(&wal))
        }

        #[test]
        #[ignore = "reads the real records CAUDRA_PROJECTION_PARITY_STATE names"]
        fn real_records_open_the_same_before_and_after_their_facts_are_filled_in() {
            let dir = StateDir::from_path(env::var(PARITY_STATE).unwrap().into());
            let sessions: Vec<SessionId> = env::var(PARITY_SESSIONS)
                .unwrap()
                .split(',')
                .map(|id| id.trim().parse().unwrap())
                .collect();
            let before_open = file_bytes(&dir);
            let started = Instant::now();
            let mut database = SessionDatabase::open_state(&dir).unwrap();
            println!(
                "{}",
                json!({ "open_ms": started.elapsed().as_millis(), "files_before": before_open })
            );
            for id in sessions {
                let (unread, unread_loads, unread_scans) = opened_alike(&dir, id);
                let before_backfill = file_bytes(&dir);
                let mut run = ProjectionBackfill::new(id);
                let mut filled = 0;
                let mut steps = 0;
                let mut longest_step_ms = 0;
                let started = Instant::now();
                while !run.is_finished() {
                    let step_started = Instant::now();
                    let step = database.backfill_projections(&mut run).unwrap();
                    longest_step_ms = longest_step_ms.max(step_started.elapsed().as_millis());
                    filled += step.streams;
                    steps += 1;
                }
                let backfill_ms = started.elapsed().as_millis();
                let after_backfill = file_bytes(&dir);
                let (read, read_loads, read_scans) = opened_alike(&dir, id);

                assert_eq!(read.state, unread.state, "{REAL_DATA_ALIKE}");
                println!(
                    "{}",
                    json!({
                        "session": id.to_string(),
                        "messages": read.state.messages,
                        "deferred_streams": read.state.deferred_streams.len(),
                        "tasks": read.state.tasks.len(),
                        "call_ids": read.state.call_ids.len(),
                        "unfilled_before": unread.unfilled,
                        "load_ms_unfilled": unread_loads,
                        "scan_ms_unfilled": unread_scans,
                        "backfill_ms": backfill_ms,
                        "backfill_steps": steps,
                        "longest_step_ms": longest_step_ms,
                        "unfilled_after": read.unfilled,
                        "backfilled_streams": filled,
                        "load_ms_filled": read_loads,
                        "scan_ms_filled": read_scans,
                        "files_before_backfill": before_backfill,
                        "files_after_backfill": after_backfill,
                    })
                );
            }
            database.checkpoint(true).unwrap();
            println!("{}", json!({ "files_after": file_bytes(&dir) }));
        }
    }
}
