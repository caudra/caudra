use crate::AnswerBroker;
use std::borrow::Cow;
use std::collections::HashMap;
use std::convert::identity;
use std::fmt::Display;
use std::future::Future;
use std::io;
use std::iter;
use std::mem;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::task::Poll;
use std::time::{Duration, Instant};

use crate::agent::cache_warming::{CacheWarmer, WarmStop, WarmerContext, WarmerRef};
use crate::agent::change_recording::RecorderSlot;
use crate::decisions::{DecisionNote, Decisions, resolve_active_decisions};
use crate::secrets::SecretVaults;
use crate::session::{
    EnvelopeSender, NativeSubscription, SelectedMode, SessionEvents, SessionGoal,
    SessionReadResources, SessionResourceSlot, SessionSelection, SessionSnapshot, SessionState,
    SessionStateChange,
};
use arc_swap::{ArcSwap, ArcSwapOption};
use async_lock::Mutex;
use caudra_automation::event::{GoalView, SessionStatus, SessionView, StartedBy, WorkView};
use caudra_automation::request::{
    AutomationError, AutomationRequest, OutboxClaim, ProfileArming, SessionSignal,
};
use caudra_automation::snapshot::{AutomationEvent, PauseSource, SettleBlocker};
use caudra_automation::untrusted::Untrusted;
#[cfg(test)]
use caudra_config::ToolKey;
use caudra_config::decisions::DecisionsConfig;
use caudra_config::providers::ProvidersConfig;
use caudra_config::{
    AutomationsConfig, AutopilotConfig, Feature, FeatureFlags, MessagingConfig, ModelPolicy,
    ResumeInterrupted, SnapshotsConfig,
};
use caudra_providers::Timeouts;
use caudra_providers::model::{Billing, Model};
use caudra_providers::pricing::settle_session;
use caudra_providers::provider::{self, Provider};
use caudra_providers::{
    AutomationEventOrigin, AutopilotMessageKind, AutopilotOrigin, CacheKey, HistoryItem,
    HistoryItemKind, HistoryProjectionError, Message, RequestOptions, TokenUsage, UserOrigin,
    WorkflowEventOrigin, active_history_items, resolve_history_head, transcript_history_items,
};
#[cfg(test)]
use caudra_providers::{ContentBlock, Role};
#[cfg(any(test, feature = "test-support"))]
use caudra_providers::{ModelInfo, ProviderEvent, StreamResponse};
use caudra_storage::autopilot::{
    AutopilotEnd, AutopilotStopper, StoredAutopilotDecision, StoredAutopilotEngagement,
};
use caudra_storage::goal_log::GoalLogWrite;
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::permission_state::PermissionRuleRecord;
use caudra_storage::permission_state::mutation::{
    PermissionCommitReceipt, PermissionOwner, PermissionSnapshot, PreparedPermissionMutation,
};
use caudra_storage::sessions::{
    MAX_TITLE_BYTES, PendingConversationRevert, PermissionMode, SessionDatabase, SessionError,
    SessionLease, SessionMeta, StoredMode, StoredOpenRun, StoredPlanTarget, StoredSubagent,
    StoredSubagentOutcome, normalize_title,
};
use caudra_storage::thinking::StoredThinking;
use caudra_storage::tool_outputs::ToolOutputStore;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_storage::{StateDir, StorageError, now_epoch};
use caudra_workflow::{
    RunSnapshot, WorkflowError, WorkflowEvent, WorkflowRequest, WorkflowResponse,
};
use caudra_workspace::{
    CommandText, DirectoryNavigation, ExecRequest, LocalDocumentRef, OperationProgressKind,
    OperationState, OperationStatus, WorkspaceError, WorkspaceSession,
};
use event_listener::Event;
use flume::{Receiver, SendError, Sender, TrySendError};
use serde::Deserialize;
use serde_json::Value;
use smol::Timer;
use tracing::{error, info, warn};

use crate::agent::aside::{AsideSource, SessionAsides};
use crate::agent::task_runner::{
    HostExtras, ModeResolver, ModelResolver, SubagentTaskRunner, WorkflowHostContext,
};
use crate::agent::{self, History};
use crate::automation::catalog::Frontend;
use crate::automation::clock::{Clock, SystemClock};
use crate::automation::frontend::{
    autopilot_view, launch_armings, mode_name, run_end as run_outcome, saved_controls,
    set_claimed_goal, wake_origin,
};
use crate::automation::handle::AutomationHandle;
use crate::automation::http::HttpClient;
use crate::automation::manager::RuntimeDeps as AutomationDeps;
use crate::automation::outbox::claim_message;
use crate::autopilot::{AutopilotHandle, DecisionOutcome, EngagementSpend, autopilot_caveats};
use crate::background::{
    BackgroundTasks, BackgroundTransition, GuidanceAttachments, SessionWork, guidance_queued,
};
use crate::cancel::{CancelMap, CancelToken};
use crate::code::CodeSession;
use crate::code::render::RenderHost;
use crate::code::resume::{self as interrupted_code, CodeResume};
use crate::commits;
use crate::context::{ContextKey, ContextStore};
use crate::learning::LearnerHandle;
use crate::mcp::elicitor::ElicitorFactory;
use crate::mcp::transport::BoxFuture;
use crate::memory::compactor::Ledger;
use crate::mentions;
use crate::peers::{PeerDescriptor, PeerHost, PeerSession, WORK_POLL, bound_label};
use crate::permissions::editor::{PermissionEditError, PermissionPublication};
use crate::permissions::{PermissionManager, PluginRuleStore};
use crate::prompt::ResolvedSlots;
use crate::prompt::profile::{BUILTIN_PROFILE_NAME, PromptProfileCatalog, SystemPromptProfile};
use crate::restart::{
    self, HeldNotice, HeldResume, InterruptedJob, InterruptedNotice, Interruption, MainState,
    RestoredInterruption, RestoredWork, is_resume_nudge,
};
#[cfg(any(test, feature = "test-support"))]
use crate::session::BtwPrompt;
use crate::session::changes::{
    ChangeStores, ConversationMove, ReconcileReport, RestoreReport, RestoreStep, SessionChanges,
};
use crate::session::choice::{ModelChoice, PlanPlace, Reasoning};
use crate::session::control::{
    AgentCommand, AutomationControl, AutomationFuture, AutopilotReceipt, AutopilotRequest,
    CancelOutcome, CancelTarget, ClientState, ContinuationOutcome, ControlCapabilities,
    ControlError, ControlReply, Departed, ForkDraft, ForkInto, ForkedSession, GoalRequest,
    LearnerControl, Leave, LiveCommand, LiveControl, RemoteDirectoryChange, RestoreMode,
    RestoreOutcome, RestoreRefusal, RunControl, SessionCommand, SessionControl, SessionModel,
    SessionRequest, SessionSettings, TaskControl, TaskFuture, TaskGuideReceipt, TaskGuideState,
    TaskOperation, TaskSwitched, TaskTarget, Transition, TransitionReceipt, UnsupportedControl,
    WorkflowControl, WorkflowFuture, WorkspaceRebindTarget,
};
use crate::session::control::{
    EMPTY_PROMPT_ERR, GoalAdmission, PLAN_TARGET_ERR, QueueAdmission, QueueControl, QueueItem,
    QueueOutcome, QueuePrompt, QueueReceipt, QueueRefusal, QueueRemoval, QueueRequest,
    QueuedMessage, TASK_UNAVAILABLE,
};
use crate::session::goal::{self as goal_admission, GOAL_SUBMISSION_ERR};
use crate::session::peer_steward::{PeerHold, PeerRegistrar, PeerSlot};
use crate::session::persist::{
    AutopilotWrite, Barrier, SaveAcknowledgment, SessionRecord, SessionWriter, Spend, WarmingWrite,
    acknowledged, answered, file_tool_call, tool_calls, turn_usage,
};
use crate::session::queue::{QueueReceiver, queue};
use crate::session::restore_guard::{RestoreGuard, SiblingHold, TurnHold};
use crate::session::scheduler::{
    AutomaticInput, DeliveryRetry, RunGate, SESSION_STOP, STOP_FAILED_REFUSAL, SessionFacts,
    Verdict, WAKES_SUPPRESSED_RUN_ERROR, WAKES_SUPPRESSED_STOP_REQUESTED, WakeSuppression,
    suppression_after_done,
};
use crate::session::session_queue::{QueueGenerations, SessionQueue};
use crate::session::sidecars::{slot_resolver, task_context, task_host};
use crate::session::transition::{BoundarySwap, LiveSession, Swap, WorkspaceReservation};
use crate::session::turn::{
    ModelSlot, PromptSlotSource, RunKind, SessionCwd, ToolSurface, TurnAssembler, TurnSession,
    TurnWiring, is_automatic_input, run_inputs, spawn_mcp_oauth, tool_names,
};
use crate::session::work::drain_work;
use crate::session::{
    ArmedRun, ClientAutomations, Compaction, HeldAutomationEvents, LiveSettings, ObservedSession,
    PlanEntry, PrefixPublisher, RunCancels, SaveResponder, Selection, SessionAutomations,
    SessionRuntimes, SessionSave, SessionSidecars, SharedBtwPrompt, SidecarDeps,
    ToolsPreviewSource, WorkStart, WorkflowStart, compact_between_runs,
};
use crate::session_fork::{
    BeforePrompt, ForkStart, ForkTarget, ForkedPlan, PLAN_COPY_FAILED, ReachableTasks,
    SessionForkError, before_prompt, bind_plan, copy_plan, fork_stored_session,
    fork_stored_session_before, last_prompt, stored_prompt,
};
use crate::template;
use crate::tools::native::plan::{self, PlanTarget, PlanWriteResult};
use crate::tools::{
    FileReadTracker, LocalTools, PathLocks, ToolAudience, ToolFilter, ToolRegistry,
};
use crate::types::{
    AutopilotEvent, BACKGROUND_EVENT_RUN_ID, BatchToolEntry, CompactOutcome, HOST_EVENT_RUN_ID,
    TodoItem,
};
use crate::workflow::{RuntimeDeps, WorkflowHandle, WorkspaceRebind};
use crate::{
    AgentConfig, AgentError, AgentEvent, AgentInput, AgentMode, AgentParams, ConversationControl,
    DoneReason, Envelope, EventSender, GoalHandle, GoalSnapshot, GuidanceOrigin, HistorySnapshot,
    ImageSource, InterruptSource, McpHandle, McpSession, PermissionsConfig, PromptAdmission,
    QueueConsumedItem, QueueItemId, Replacement, SessionMailbox, SettingsChange, SharedHistory,
    SteeringQueue, StoredSession, SubagentHistorySnapshot, SubagentHistoryStore, SubagentTaskSpec,
    TaskCard, ThinkingConfig, ToolDoneEvent, ToolOutput, ToolOutputLines,
    open_stored_session_with_cursor,
};

/// Bytes of a run's report or result carried into the next prompt.
const COMPLETION_TEXT_LIMIT: usize = 8 * 1024;
const TRUNCATED_SUFFIX: &str = "…[truncated]";
const REMOTE_COMMAND_TIMEOUT: Duration = Duration::from_secs(300);
const REMOTE_COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(50);
const REMOTE_COMMAND_PROGRESS_GAP: &str = "[remote progress gap]";
const REMOTE_COMMAND_CANCELLED: &str = "Remote command cancelled";
const REMOTE_COMMAND_FAILED: &str = "Remote command failed";
const REMOTE_COMMAND_INDETERMINATE: &str =
    "Remote command outcome is indeterminate; it will not be retried";
const REMOTE_COMMAND_TRUNCATED: &str = "[truncated]";
const SESSION_DATABASE_UNAVAILABLE: &str = "session database unavailable";
const DECISIONS_STARTUP_FAILED: &str = "Decision engine initialization failed; check decisions configuration, credentials and question overrides";
const STALE_WORKFLOW_CONTROL: &str =
    "Workflow control was superseded by a session stop or mode change";
const PERSIST_FAILED: &str = "Failed to persist session";
const RESTORE_FAILED: &str = "Failed to restore history";
const TASK_NOT_RUNNING: &str = "No running task conversation";
#[cfg(any(test, feature = "test-support"))]
const TEST_SUPPORT_MODEL: &str = "anthropic/claude-test";
#[cfg(any(test, feature = "test-support"))]
const UNBOUND_PROVIDER: &str = "a test handle binds no provider";
const PERSIST_UNAVAILABLE: &str = "Session persistence unavailable";
const MILLIS_PER_SECOND: i64 = 1_000;
/// The facts' `status_since`, which the session's tally stamps.
const UNSTAMPED_STATUS: i64 = 0;
const IMPLEMENT_VERB: &str = "Implement";
const IMPLEMENT_PLAN_PREFIX: &str = "Implement the plan";
const LOCAL_CD_BUSY: &str =
    "cd: wait for queued prompts, subagents and workflow runs to finish first";
const LOCAL_CD_REVERT_PENDING: &str = "cd: resolve the pending revert first";
const BACKGROUND_UNAVAILABLE: &str = "background tasks unavailable, the session runs without them";
const RECOVERED_WAKES: &str =
    "resumed automatic wakes an earlier build held after losing task results";

/// The provider a test handle's `/btw` prefix names, which no session bound.
#[cfg(any(test, feature = "test-support"))]
struct Unbound;

#[cfg(any(test, feature = "test-support"))]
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
        operation_id: CaudraId,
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
    /// Restored from the session and written back on every save.
    goal: GoalHandle,
    /// The runtime serving the session, whose controls every save keeps; `None` leaves the
    /// stored controls as they are.
    automations: Option<AutomationHandle>,
    /// The session's autopilot, whose engagement every save keeps; `None` leaves the stored
    /// engagement as it is.
    autopilot: Option<AutopilotHandle>,
    /// The session's queue, which every save keeps; `None` leaves the stored
    /// queue as it is.
    queue: Option<SessionQueue>,
    /// What a controller last asked every save to keep; `None` leaves the stored draft and
    /// unsent work as they are.
    client: Option<ClientState>,
    /// What the runtime serving the session holds live, which every save keeps; `None` leaves
    /// the stored permission mode, modes and peer controls as they are.
    live: Option<LiveMeta>,
    persistence: Duty,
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
        let transcript = transcript_history_items(self.session.messages(), self.history_head())
            .inspect_err(|error| warn!(%error, "failed to read the transcript for its todo list"))
            .ok()?;
        agent::stored_todos(transcript.iter(), |call_id| {
            self.session.tool_outputs().get(call_id).map(Arc::as_ref)
        })
    }

    /// What the selected transcript's compactions replaced, which no request carries again.
    /// Empty when the transcript cannot be read, so a broken graph costs only the archive.
    fn archived(&self) -> Vec<HistoryItem> {
        let messages = self.session.messages();
        let head = self.history_head();
        let Ok(mut transcript) = transcript_history_items(messages, head) else {
            return Vec::new();
        };
        let active = active_history_items(messages, head).map_or(0, |items| items.len());
        transcript.truncate(transcript.len().saturating_sub(active));
        transcript
    }

    fn history_head(&self) -> Option<CaudraId> {
        resolve_history_head(
            self.session.messages(),
            self.session.meta.history_head,
            self.session.meta.pending_revert.is_some(),
        )
    }

    fn open(
        session_id: CaudraId,
        cwd: &str,
        model_spec: &str,
        lease: Arc<SessionLease>,
        workspace_binding: Option<&StoredWorkspaceBinding>,
        persistence: Duty,
    ) -> Result<Self, caudra_storage::sessions::SessionError> {
        let dir = StateDir::resolve()?;
        Self::open_in_with_lease(
            dir,
            session_id,
            cwd,
            model_spec,
            lease,
            workspace_binding,
            persistence,
        )
    }

    #[cfg(test)]
    fn open_in(
        dir: StateDir,
        session_id: CaudraId,
        cwd: &str,
        model_spec: &str,
    ) -> Result<Self, caudra_storage::sessions::SessionError> {
        let lease = Arc::new(SessionLease::acquire(&dir, session_id)?);
        Self::open_in_with_lease(dir, session_id, cwd, model_spec, lease, None, Duty::Runtime)
    }

    fn open_in_with_lease(
        dir: StateDir,
        session_id: CaudraId,
        cwd: &str,
        model_spec: &str,
        lease: Arc<SessionLease>,
        workspace_binding: Option<&StoredWorkspaceBinding>,
        persistence: Duty,
    ) -> Result<Self, caudra_storage::sessions::SessionError> {
        lease.validate(&dir, session_id)?;
        match open_stored_session_with_cursor(session_id, &dir) {
            Ok((mut session, cursor)) => {
                StoredWorkspaceBinding::validate_resume(
                    session.workspace_binding(),
                    workspace_binding,
                )?;
                if let Some(binding) = workspace_binding.filter(|binding| !binding.is_local()) {
                    session.replace_workspace_cursor(binding.clone())?;
                }
                let store = Self::from_session(dir, session, false, lease, persistence);
                store.writer.adopt_cursor(cursor);
                Ok(store)
            }
            Err(caudra_storage::sessions::SessionError::Storage(
                caudra_storage::StorageError::NotFound(_),
            )) => {
                let mut session = workspace_binding.map_or_else(
                    || StoredSession::new(model_spec, cwd),
                    |binding| StoredSession::new_with_workspace(model_spec, cwd, binding.clone()),
                );
                session.id = session_id;
                let mut store = Self::from_session(dir, session, true, lease, persistence);
                store.save()?;
                Ok(store)
            }
            Err(error) => Err(error),
        }
    }

    fn from_session(
        dir: StateDir,
        mut session: StoredSession,
        created: bool,
        lease: Arc<SessionLease>,
        persistence: Duty,
    ) -> Self {
        session.meta.activity = Some(crate::recover_session_activity(&session));
        let database = SessionDatabase::open(&dir)
            .map_err(|error| warn!(%error, "session database unavailable"))
            .ok();
        let head = resolve_history_head(
            session.messages(),
            session.meta.history_head,
            session.meta.pending_revert.is_some(),
        );
        let active_history =
            active_history_items(session.messages(), head).unwrap_or_else(|error| {
                warn!(%error, "failed to resolve active history for subagent restoration");
                Vec::new()
            });
        let tasks = ReachableTasks::of(&active_history, &session);
        let subagent_messages = tasks
            .histories(&session)
            .filter_map(
                |(task_id, items)| match History::restored(items.as_ref().clone()) {
                    Ok(history) => Some((task_id.clone(), Arc::new(history.into_vec()))),
                    Err(error) => {
                        warn!(%task_id, %error, "failed to restore subagent history");
                        None
                    }
                },
            )
            .collect();
        let specs = session
            .subagent_task_specs()
            .iter()
            .filter(|(task_id, spec)| tasks.ids.contains(*task_id) && !spec.is_version())
            .map(|(task_id, spec)| (task_id.clone(), spec.clone()))
            .collect();
        let subagent_history =
            SubagentHistoryStore::seeded_with_versions(subagent_messages, specs, tasks.versions);
        let persisted_subagent_history = subagent_history.snapshot();
        Self {
            writer: SessionWriter::shared(&dir),
            dir,
            lease,
            database: database.map(|database| Arc::new(StdMutex::new(database))),
            unacked: Vec::new(),
            failed: None,
            goal: GoalHandle::from_meta(&session.meta),
            session,
            created,
            subagent_history,
            persisted_subagent_history,
            automations: None,
            autopilot: None,
            queue: None,
            client: None,
            live: None,
            persistence,
        }
    }

    /// The writer of the session's record and ledgers, unless its client writes them.
    fn ledger(&self) -> Option<&SessionWriter> {
        (self.persistence == Duty::Runtime).then_some(&*self.writer)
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

    /// Queues the session as it stands now, with what the runtime keeps in
    /// its meta, behind every save submitted before it. What the write
    /// reports reaches the next [`Self::barrier`].
    fn submit(&mut self) -> Result<(), SessionError> {
        if self.persistence == Duty::Client {
            return Ok(());
        }
        self.session.updated_at = caudra_storage::now_epoch();
        let meta = &mut self.session.meta;
        SessionRecord::keep_runtime(meta, &self.goal, self.automations.as_ref());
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
        self.unacked
            .push(self.writer.save_acked(Arc::new(self.session.clone())));
        self.write_goal_log();
        Ok(())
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

    /// Resolves once the record holds what the runtime just changed in it. A client that
    /// writes the record saves the change itself, so nothing is awaited then: a barrier would
    /// only wait out every save the process's shared writer queued, none of them this one's.
    async fn record_kept(&mut self) -> Result<(), SessionError> {
        match self.persistence {
            Duty::Client => Ok(()),
            Duty::Runtime => self.barrier().acked().await,
        }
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
        let Some(writer) = self.ledger() else {
            return;
        };
        if !self.session.is_persisted() || !self.goal.has_unlogged() {
            return;
        }
        let mut writes = self.goal.take_log();
        GoalLogWrite::stamp_batch(&mut writes, self.autopilot_history_len());
        for write in writes {
            writer.record_goal_log(self.session.id, write);
        }
    }

    fn permission_publication(
        &mut self,
    ) -> Result<Arc<SessionPermissionPublication>, PermissionEditError> {
        self.lease
            .validate(&self.dir, self.session.id)
            .map_err(|error| PermissionEditError::Storage(error.to_string()))?;
        self.save()
            .map_err(|error| PermissionEditError::Storage(error.to_string()))?;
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
        let Some(writer) = self.ledger() else {
            return;
        };
        writer.record_autopilot(
            self.session.id,
            AutopilotWrite::Decision(Box::new(decision)),
        );
    }

    fn settle_autopilot_decision(&self, seq: u32, outcome: &DecisionOutcome) {
        let Some(writer) = self.ledger() else {
            return;
        };
        writer.record_autopilot(
            self.session.id,
            AutopilotWrite::Settle {
                seq: u64::from(seq),
                outcome: outcome.clone(),
            },
        );
    }

    fn begin_autopilot_engagement(&self, engagement: u32, goal: Option<String>) {
        let (Some(autopilot), Some(writer)) = (&self.autopilot, self.ledger()) else {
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
        writer.record_autopilot(self.session.id, AutopilotWrite::Engaged(row));
    }

    fn end_autopilot_engagement(
        &self,
        engagement: u32,
        end: &AutopilotEnd,
        spend: &EngagementSpend,
    ) {
        let (Some(autopilot), Some(writer)) = (&self.autopilot, self.ledger()) else {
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
        writer.record_autopilot(self.session.id, AutopilotWrite::Ended(row));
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
        let stored = transcript_history_items(messages, head).map_or(0, |items| items.len());
        self.autopilot
            .as_ref()
            .and_then(AutopilotHandle::snapshot)
            .map_or(stored, |snapshot| snapshot.history_len.max(stored))
    }

    /// Kept for display alone, so the writer reports a row it cannot write and the session
    /// carries on.
    fn record_engine_decision(&self, note: &DecisionNote, agent: Option<String>) {
        let Some(writer) = self.ledger() else {
            return;
        };
        let at_ms = u64::try_from(SystemClock::new().now_ms()).unwrap_or_default();
        writer.record_engine_decision(self.session.id, note.stored(at_ms, agent));
    }

    /// What `event` adds to the spend, tool and cache ledgers, as the TUI
    /// records it for the sessions it runs.
    fn record_ledgers(&self, event: &AgentEvent) {
        let Some(writer) = self.ledger() else {
            return;
        };
        let cwd = &self.session.cwd;
        if let Some(turn) = turn_usage(event, cwd, self.chat_provider()) {
            writer.record_usage(turn);
        }
        match event {
            AgentEvent::ToolDone(done) if self.counted(done) => {}
            AgentEvent::ToolDone(done) => {
                for call in tool_calls(done, cwd) {
                    writer.record_tool_call(call);
                }
            }
            AgentEvent::CacheWarmEpisode(episode) => {
                writer.record_cache_warm(WarmingWrite::Episode(episode.clone()));
            }
            AgentEvent::CacheHitSamples(samples) => {
                writer.record_cache_warm(WarmingWrite::Samples(samples.clone()));
            }
            AgentEvent::TokenCalibration(calibration) => {
                writer.record_calibration(calibration.clone());
            }
            _ => {}
        }
    }

    /// The provider of the session's chat model, which stands for a goal check whose spec names
    /// none.
    fn chat_provider(&self) -> &str {
        let model = &self.session.model;
        model
            .split_once('/')
            .map_or(model, |(provider, _)| provider)
    }

    /// A plan write the session already holds was counted when it first arrived.
    fn counted(&self, done: &ToolDoneEvent) -> bool {
        &*done.tool == plan::NAME && self.session.tool_outputs().contains_key(&done.id)
    }

    /// Folds what `envelope` spent, the context its main chat now takes and the calls it
    /// finished into the session's own totals, as the TUI folds them for `/usage` and `/tools`.
    /// `true` when any of them moved.
    fn fold_usage(&mut self, envelope: &Envelope) -> bool {
        let event = &envelope.event;
        match event {
            AgentEvent::ToolDone(done) if self.counted(done) => false,
            AgentEvent::ToolDone(done) => {
                let calls = tool_calls(done, &self.session.cwd);
                for call in &calls {
                    file_tool_call(&mut self.session, call);
                }
                !calls.is_empty()
            }
            AgentEvent::TurnComplete(_)
            | AgentEvent::ModelUsage { .. }
            | AgentEvent::SessionTitle { .. }
            | AgentEvent::GoalEvaluation { .. }
            | AgentEvent::GoalEvaluationFailed { .. } => {
                let chat_provider = self.chat_provider().to_owned();
                let Some(spend) = Spend::of(event, &chat_provider) else {
                    return false;
                };
                spend.file_in(&mut self.session);
                self.session.token_usage += spend.usage;
                if let AgentEvent::TurnComplete(turn) = event
                    && envelope.subagent.is_none()
                {
                    self.session.meta.context_size = turn
                        .context_size
                        .unwrap_or_else(|| turn.usage.context_tokens());
                }
                true
            }
            _ => false,
        }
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
    /// and covers it with a barrier. Saves submitted during the run carry
    /// no transcript: storage holds a run only once this barrier answers,
    /// which is what an ACP replay's [`SavedRun`] fence promises.
    fn stage_turn(
        &mut self,
        history: &History,
        model_spec: String,
        permissions: &PermissionManager,
    ) -> Result<Barrier, SessionError> {
        self.stage(history, None, model_spec, permissions)?;
        Ok(self.barrier())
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
        self.session.set_model(model_spec);
        let snapshot = self.subagent_history.snapshot();
        if snapshot.revision() != self.persisted_subagent_history.revision() {
            for (task_id, record) in snapshot.records() {
                let unchanged = self
                    .persisted_subagent_history
                    .records()
                    .get(task_id)
                    .is_some_and(|persisted| Arc::ptr_eq(persisted, record));
                if !unchanged {
                    let items = History::new(Arc::unwrap_or_clone(Arc::clone(record.messages())))
                        .into_items();
                    if let Some(version_id) = record
                        .version_id()
                        .filter(|version_id| *version_id != task_id)
                    {
                        if let Some(previous) =
                            self.session.subagent_messages().get(task_id).cloned()
                        {
                            self.session.set_subagent_history(
                                task_id.clone(),
                                previous.as_ref().clone(),
                                record.spec().cloned(),
                            );
                        } else {
                            self.session.set_subagent_history(
                                task_id.clone(),
                                items.clone(),
                                record.spec().cloned(),
                            );
                        }
                        self.session.set_subagent_history(
                            version_id.to_owned(),
                            items,
                            Some(caudra_storage::sessions::StoredSubagentTaskSpec::version()),
                        );
                    } else {
                        self.session.set_subagent_history(
                            task_id.clone(),
                            items,
                            record.spec().cloned(),
                        );
                    }
                }
            }
        }
        self.sync_permissions(permissions);
        self.session.update_title_if_default();
        self.persisted_subagent_history = snapshot;
        Ok(())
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
        message: Option<CaudraId>,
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
        head: Option<CaudraId>,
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
    /// archive and the todo list it last committed. On failure the record
    /// stays as it was.
    async fn restore(
        &mut self,
        history: History,
        rewrite_generation: u64,
        pending: Option<PendingConversationRevert>,
        saving: Saving<'_>,
    ) -> Result<History, SessionError> {
        let history = history.with_rewrite_generation(rewrite_generation);
        let previous = (
            self.session.clone(),
            self.persisted_subagent_history.clone(),
        );
        self.session.meta.rewrite_generation = rewrite_generation;
        let saved = match self.stage(&history, pending, saving.model_spec, saving.permissions) {
            Ok(()) => self.barrier().acked().await,
            Err(error) => Err(error),
        };
        if let Err(error) = saved {
            (self.session, self.persisted_subagent_history) = previous;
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
        let moved = SessionChanges::open(&mut self.session, None, stores, snapshots);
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

    /// Reverts the conversation, its files or both to `item_id` through the
    /// session's change engine, then restores the conversation where it
    /// goes.
    async fn revert(
        &mut self,
        changes: &mut SessionChanges,
        files: FileScope<'_>,
        item_id: CaudraId,
        mode: RestoreMode,
        saving: Saving<'_>,
    ) -> Result<Reverted, RewindError> {
        let step = changes
            .revert_session(
                &mut self.session,
                files.workspace,
                item_id,
                mode,
                files.config,
            )
            .await;
        self.finish_restore(step, saving).await
    }

    /// Undoes the session's pending revert: its files first, then the
    /// conversation, which stays when the files cannot follow.
    async fn unrevert(
        &mut self,
        changes: &mut SessionChanges,
        files: FileScope<'_>,
        saving: Saving<'_>,
    ) -> Result<Reverted, RewindError> {
        let step = changes
            .unrevert_session(&mut self.session, files.workspace)
            .await;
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
    /// returned here is one the save could not even be queued for.
    fn record_event(&mut self, envelope: &Envelope) -> Result<(), SessionError> {
        self.write_goal_log();
        self.record_ledgers(&envelope.event);
        let folded = self.fold_usage(envelope);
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
                let local_plan_written = self
                    .session
                    .meta
                    .plan_target
                    .as_ref()
                    .and_then(|target| match target {
                        StoredPlanTarget::PlanRef { reference } => {
                            Some(LocalDocumentRef::Plan(reference.clone()))
                        }
                        StoredPlanTarget::LocalPath { .. } => None,
                    })
                    .is_some_and(|reference| done.wrote_document(&reference));
                let local_path_written = self
                    .session
                    .meta
                    .plan_path
                    .as_deref()
                    .is_some_and(|path| done.wrote_to(Path::new(path)));
                self.session.meta.plan_written |= local_plan_written || local_path_written;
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
                let items = History::new(messages.clone()).into_items();
                if parent_tool_use_id == task_id {
                    self.session
                        .set_subagent_history(task_id.clone(), items, spec.clone());
                } else {
                    if let Some(previous) = self.session.subagent_messages().get(task_id).cloned() {
                        self.session.set_subagent_history(
                            task_id.clone(),
                            previous.as_ref().clone(),
                            spec.clone(),
                        );
                    } else {
                        self.session.set_subagent_history(
                            task_id.clone(),
                            items.clone(),
                            spec.clone(),
                        );
                    }
                    self.session.set_subagent_history(
                        parent_tool_use_id.clone(),
                        items,
                        Some(caudra_storage::sessions::StoredSubagentTaskSpec::version()),
                    );
                }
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

pub struct HeadlessParams {
    pub model: Model,
    pub config: AgentConfig,
    pub permissions_config: PermissionsConfig,
    pub decisions_config: DecisionsConfig,
    pub seed_permission_mode: Option<PermissionMode>,
    pub snapshots: SnapshotsConfig,
    pub change_stores: ChangeStores,
    pub timeouts: Timeouts,
    pub prompt: String,
    pub thinking: crate::ThinkingConfig,
    pub images: Vec<ImageSource>,
    pub prompt_slots: ResolvedSlots,
    pub system_prompt_profile: Option<Arc<crate::prompt::profile::SystemPromptProfile>>,
    pub prompt_profiles: Arc<PromptProfileCatalog>,
    pub excluded_tools: Vec<&'static str>,
    pub mcp_handle: Option<McpHandle>,
    pub initial_wd: PathBuf,
    pub fast: bool,
    pub model_policy: Arc<ModelPolicy>,
    pub plugin_rules: Arc<PluginRuleStore>,
    pub goal: GoalHandle,
    pub remote_environment: Option<RemoteEnvironment>,
    pub workspace_session: Option<WorkspaceSession>,
    pub remote_project_context: Option<Arc<crate::remote_project_context::RemoteProjectContext>>,
    /// The directory Caudra itself runs in. Set only in a sandbox session,
    /// where `{cwd}` names a path inside the VM and this one does not.
    pub host_cwd: Option<PathBuf>,
    pub local_documents: Option<Arc<LocalDocumentStore>>,
    /// The run's autopilot, which answers the prompts no one is present for.
    pub autopilot: Option<AutopilotHandle>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteEnvironment {
    pub cwd: String,
    pub platform: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteCommandOutput {
    pub output: String,
    pub is_error: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteCommandResult {
    exit_code: Option<i32>,
    signal: Option<i32>,
    timed_out: bool,
    output_limit_exceeded: bool,
    stdout: String,
    stderr: String,
}

struct BoundedRemoteOutput {
    text: String,
    max_lines: usize,
    max_bytes: usize,
    lines: usize,
    ends_with_newline: bool,
    truncated: bool,
}

impl BoundedRemoteOutput {
    fn new(max_lines: usize, max_bytes: usize) -> Self {
        Self {
            text: String::new(),
            max_lines: max_lines.max(1),
            max_bytes: max_bytes.max(1),
            lines: 0,
            ends_with_newline: false,
            truncated: false,
        }
    }

    fn push(&mut self, text: &str) {
        if self.truncated {
            return;
        }
        for character in text.chars() {
            let starts_line = self.text.is_empty() || self.ends_with_newline;
            if self.text.len().saturating_add(character.len_utf8()) > self.max_bytes
                || self.lines + usize::from(starts_line) > self.max_lines
            {
                self.truncated = true;
                return;
            }
            self.text.push(character);
            if starts_line {
                self.lines += 1;
            }
            self.ends_with_newline = character == '\n';
        }
    }

    fn finish(mut self) -> String {
        if self.truncated {
            self.marker(REMOTE_COMMAND_TRUNCATED);
        }
        self.text
    }

    fn marker(&mut self, marker: &str) {
        let separator = usize::from(!self.text.is_empty() && !self.text.ends_with('\n'));
        while self
            .text
            .len()
            .saturating_add(separator)
            .saturating_add(marker.len())
            > self.max_bytes
            || remote_output_line_count(&self.text)
                .saturating_add(separator)
                .saturating_add(1)
                > self.max_lines
        {
            if self.text.pop().is_none() {
                break;
            }
        }
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
        let remaining = self.max_bytes.saturating_sub(self.text.len());
        self.text.extend(marker.chars().take(remaining));
        self.truncated = false;
    }
}

fn remote_output_line_count(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.bytes().filter(|byte| *byte == b'\n').count() + usize::from(!text.ends_with('\n'))
}

pub fn direct_shell_command(prompt: &str) -> Option<&str> {
    let command = prompt
        .strip_prefix("!!")
        .or_else(|| prompt.strip_prefix('!'))?
        .trim();
    (!command.is_empty()).then_some(command)
}

pub async fn execute_remote_command(
    workspace: &WorkspaceSession,
    command: &str,
    cancel: &CancelToken,
    max_output_lines: usize,
    max_output_bytes: usize,
    mut progress: impl FnMut(&str),
) -> RemoteCommandOutput {
    let result = run_remote_command(
        workspace,
        command,
        cancel,
        max_output_lines,
        max_output_bytes,
        &mut progress,
    )
    .await;
    match result {
        Ok(output) => RemoteCommandOutput {
            output,
            is_error: false,
        },
        Err(output) => RemoteCommandOutput {
            output,
            is_error: true,
        },
    }
}

async fn run_remote_command(
    workspace: &WorkspaceSession,
    command: &str,
    cancel: &CancelToken,
    max_output_lines: usize,
    max_output_bytes: usize,
    progress: &mut impl FnMut(&str),
) -> Result<String, String> {
    if cancel.is_cancelled() {
        return Err(REMOTE_COMMAND_CANCELLED.into());
    }
    let service = workspace
        .workspace()
        .services()
        .exec
        .as_ref()
        .ok_or_else(|| "Remote command execution is unavailable".to_owned())?;
    let request = ExecRequest {
        command: CommandText::new(command).map_err(|error| error.to_string())?,
        timeout_ms: Some(REMOTE_COMMAND_TIMEOUT.as_millis() as u64),
    };
    let mut status = service
        .execute(workspace.binding(), workspace.cursor(), &request)
        .await
        .map_err(remote_command_error)?;
    let mut output = BoundedRemoteOutput::new(max_output_lines, max_output_bytes);
    let mut next_sequence = None;
    let mut reported_gap = false;
    let mut cancelling = cancel.is_cancelled();

    loop {
        append_remote_command_progress(&status, &mut output, &mut next_sequence, &mut reported_gap);
        if !output.text.is_empty() {
            progress(&output.text);
        }
        match &status.state {
            OperationState::Completed { result, .. } => {
                let terminal = remote_command_terminal(result, output)?;
                progress(&terminal);
                return Ok(terminal);
            }
            OperationState::Failed { .. } => {
                output.marker(REMOTE_COMMAND_FAILED);
                return Err(output.finish());
            }
            OperationState::Cancelled {
                side_effects_possible,
            } => {
                output.marker(if *side_effects_possible {
                    REMOTE_COMMAND_INDETERMINATE
                } else {
                    REMOTE_COMMAND_CANCELLED
                });
                return Err(output.finish());
            }
            OperationState::Indeterminate { .. }
            | OperationState::Forgotten
            | OperationState::NeverSeen => {
                output.marker(REMOTE_COMMAND_INDETERMINATE);
                return Err(output.finish());
            }
            OperationState::Prepared => {
                output.marker("Remote command did not start");
                return Err(output.finish());
            }
            OperationState::Running => {}
        }

        if cancelling {
            let _ = service
                .cancel(workspace.binding(), workspace.cursor(), &status.handle)
                .await;
            status = service
                .status(workspace.binding(), workspace.cursor(), &status.handle)
                .await
                .map_err(remote_command_error)?;
            smol::Timer::after(REMOTE_COMMAND_POLL_INTERVAL).await;
            continue;
        }
        match cancel
            .race(async {
                smol::Timer::after(REMOTE_COMMAND_POLL_INTERVAL).await;
                service
                    .status(workspace.binding(), workspace.cursor(), &status.handle)
                    .await
            })
            .await
        {
            Ok(result) => status = result.map_err(remote_command_error)?,
            Err(_) => cancelling = true,
        }
    }
}

fn append_remote_command_progress(
    status: &OperationStatus<Value>,
    output: &mut BoundedRemoteOutput,
    next_sequence: &mut Option<u64>,
    reported_gap: &mut bool,
) {
    let first = status.progress_metadata.first_retained_sequence;
    let gap = status.progress_metadata.gap_before_first
        || next_sequence
            .zip(first)
            .is_some_and(|(expected, actual)| actual > expected);
    if gap && !*reported_gap {
        output.push(REMOTE_COMMAND_PROGRESS_GAP);
        output.push("\n");
        *reported_gap = true;
    }
    if next_sequence.is_none() {
        *next_sequence = first;
    }
    for item in &status.progress {
        if next_sequence.is_some_and(|expected| item.sequence < expected) {
            continue;
        }
        if next_sequence.is_some_and(|expected| item.sequence > expected) && !*reported_gap {
            output.push(REMOTE_COMMAND_PROGRESS_GAP);
            output.push("\n");
            *reported_gap = true;
        }
        *next_sequence = Some(item.sequence.saturating_add(1));
        match &item.kind {
            OperationProgressKind::Stdout | OperationProgressKind::Stderr => {
                output.push(&item.chunk)
            }
            OperationProgressKind::Started
            | OperationProgressKind::Exited
            | OperationProgressKind::Unknown(_)
                if !item.chunk.is_empty() =>
            {
                output.push("[");
                output.push(&item.chunk);
                output.push("]\n");
            }
            OperationProgressKind::Started
            | OperationProgressKind::Exited
            | OperationProgressKind::Unknown(_) => {}
        }
    }
}

fn remote_command_terminal(
    value: &Value,
    mut output: BoundedRemoteOutput,
) -> Result<String, String> {
    let result: RemoteCommandResult = serde_json::from_value(value.clone())
        .map_err(|_| "Remote command returned an invalid result".to_owned())?;
    if output.text.is_empty() {
        output.push(&result.stdout);
        output.push(&result.stderr);
    }
    let mut statuses = Vec::new();
    if result.timed_out {
        statuses.push("timed out".to_owned());
    }
    if result.output_limit_exceeded {
        statuses.push("output limit exceeded".to_owned());
    }
    if let Some(code) = result.exit_code {
        statuses.push(format!("exit code {code}"));
    } else if let Some(signal) = result.signal {
        statuses.push(format!("signal {signal}"));
    } else if statuses.is_empty() {
        statuses.push("exit unknown".to_owned());
    }
    output.push("\n[shell status: ");
    output.push(&statuses.join("; "));
    output.push("]");
    let output = output.finish();
    if result.exit_code == Some(0) && !result.timed_out && !result.output_limit_exceeded {
        Ok(output)
    } else {
        Err(output)
    }
}

fn remote_command_error(error: WorkspaceError) -> String {
    match error {
        WorkspaceError::PolicyDenied | WorkspaceError::PermissionDenied => {
            "Remote command was denied by policy".into()
        }
        WorkspaceError::Cancelled => REMOTE_COMMAND_CANCELLED.into(),
        WorkspaceError::IndeterminateOutcome => REMOTE_COMMAND_INDETERMINATE.into(),
        _ => "Remote command execution failed".into(),
    }
}

pub struct HeadlessHandle {
    pub event_rx: Receiver<Envelope>,
    pub tool_names: Vec<String>,
    pub session_id: SessionRef,
    pub cwd: String,
    pub goal: GoalHandle,
    pub task: smol::Task<()>,
}

fn session_vars(
    working_dir: &Path,
    remote_environment: Option<&RemoteEnvironment>,
) -> template::Vars {
    match remote_environment {
        Some(environment) => template::env_vars()
            .set("{cwd}", environment.cwd.clone())
            .set("{platform}", environment.platform.clone()),
        None => template::env_vars()
            .set("{cwd}", working_dir.to_string_lossy().into_owned())
            .set(
                crate::prompt::CHECKOUT_SLOT,
                template::checkout_section(working_dir),
            ),
    }
}

/// Puts the model a host picked in force, reusing the provider already routed
/// to it.
async fn select_model(
    assembler: &TurnAssembler,
    live_model: &ArcSwap<LiveModel>,
    mut selected: Model,
    (policy, timeouts): (&ModelPolicy, Timeouts),
) -> Result<(), AgentError> {
    if !policy.allows(&selected.spec())
        || selected.spec() == assembler.model_slot().load().model.spec()
    {
        return Ok(());
    }
    let routed = live_model.load_full();
    let provider = if routed.1.spec() == selected.spec() {
        selected = Model::clone(&routed.1);
        Arc::clone(&routed.0)
    } else {
        let provider: Arc<dyn Provider> =
            Arc::from(provider::from_model_async(&mut selected, timeouts).await?);
        live_model.store(Arc::new((
            Arc::clone(&provider),
            Arc::new(selected.clone()),
        )));
        provider
    };
    assembler.select(
        ModelSlot {
            model: selected,
            provider,
            home: None,
        },
        true,
    );
    Ok(())
}

/// Keeps the route a run ended on, which a failover may have moved.
fn adopt_conversation_route(
    assembler: &TurnAssembler,
    live_model: &ArcSwap<LiveModel>,
    route: agent::ConversationRoute,
) {
    let moved = route.model.spec() != assembler.model_slot().load().model.spec();
    if moved {
        live_model.store(Arc::new((
            Arc::clone(&route.provider),
            Arc::new(route.model.clone()),
        )));
    }
    assembler.select(
        ModelSlot {
            model: route.model,
            provider: route.provider,
            home: route.home,
        },
        moved,
    );
}

pub fn spawn(mut params: HeadlessParams) -> Result<HeadlessHandle, InteractiveStartError> {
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
    let peer_host = if params.workspace_session.is_some() || params.host_cwd.is_some() {
        None
    } else {
        match PeerHost::start(params.config.features, &params.config.messaging) {
            Ok(host) => host,
            Err(error) => {
                warn!(%error, "cross-session messaging unavailable");
                None
            }
        }
    };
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
    let vars = session_vars(&params.initial_wd, params.remote_environment.as_ref());
    let tool_names = {
        let bindings = params.prompt_profiles.bind_for_tasks(
            &params.model,
            &params.model,
            &params.thinking,
            &params.model_policy,
            params.timeouts,
        );
        let surface = ToolSurface {
            registry,
            config: &params.config,
            excluded: &params.excluded_tools,
            profile: &profile_tool_policy,
            workflows_available: false,
            background_available: false,
        };
        tool_names(
            &surface
                .definitions(&params.model, &vars, &mode, false, &bindings)
                .declared,
        )
    };
    let mcp = params.mcp_handle.clone().map(|h| {
        McpSession::new(h)
            .with_disabled_tools(&params.config.disabled_tools)
            .with_actor_policy(Arc::clone(&profile_tool_policy))
    });

    let (raw_tx, event_rx) = flume::unbounded::<Envelope>();

    let session_id = CaudraId::generate();
    let mut store = open_print_store(&params, state_dir, session_id, &working_dir)?;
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
    let task = smol::spawn({
        let mcp_shutdown = params.mcp_handle.clone();
        let working_dir_path = params.initial_wd.clone();
        async move {
            let event_tx = EventSender::new(raw_tx, 0);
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
            if let Err(error) = permissions.replace_remote_permission_asset(
                params
                    .remote_project_context
                    .as_ref()
                    .and_then(|context| context.permissions()),
            ) {
                let _ = error_tx.send(AgentEvent::Error {
                    message: format!("Remote permission policy unavailable: {error}"),
                });
                return;
            }
            let changes = SessionChanges::open(
                &mut store.session,
                params.workspace_session.as_ref(),
                &params.change_stores,
                &params.snapshots,
            )
            .recorder;
            let peer_session = peer_host.as_ref().and_then(|host| {
                match host.register_with_controls(
                    PeerDescriptor {
                        session_id,
                        name: "Print session".into(),
                        cwd: params.initial_wd.clone(),
                        mode: mode.clone(),
                        permission_mode: permissions.mode(),
                        inbound: params.config.messaging.inbound.clone(),
                        blocked: false,
                        busy: true,
                    },
                    &params.config.messaging,
                    None,
                ) {
                    Ok(session) => {
                        if let Err(error) = session.claim_handle() {
                            warn!(%error, "cross-session messaging name unavailable");
                        }
                        Some(session)
                    }
                    Err(error) => {
                        warn!(%error, "cross-session messaging registration unavailable");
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
                workspace_session: params.workspace_session.clone(),
                remote_project_context: params.remote_project_context.clone(),
                host_cwd: params.host_cwd.clone(),
                local_documents: params.local_documents.clone(),
                task_environment: vars.clone(),
                root_tool_use_id: None,
                mailbox: Some(mailbox.clone()),
                context_publisher: None,
                timeouts: params.timeouts,
                file_tracker: FileReadTracker::fresh(),
                path_locks: PathLocks::fresh(),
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
                workflow: None,
                background: None,
                jobs: None,
                task_id: None,
            };
            let mentions = if params.remote_environment.is_some() {
                mentions::scan_remote(&params.prompt)
                    .into_iter()
                    .map(|(_, mention)| mention)
                    .collect()
            } else {
                let root = params.initial_wd.clone();
                mentions::scan(&params.prompt, |path| root.join(path).exists())
                    .into_iter()
                    .map(|(_, mention)| mention)
                    .collect()
            };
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
                cwd: SessionCwd::Pinned,
                profile: params.system_prompt_profile.clone(),
                mcp,
                elicitors: None,
                slots: Arc::new(params.prompt_slots),
                settings: LiveSettings::default(),
                effective_model_slot: Arc::new(ArcSwap::new(model_slot.load_full())),
                model_slot,
                mode: Arc::new(ArcSwap::from_pointee(input.mode.clone())),
                excluded_tools: params.excluded_tools,
                system_override: None,
                append_system: None,
                local_tools: LocalTools::default(),
                main_prefix: None,
                workflows_available: false,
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
            let code = CodeSession::new(history.as_slice());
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
            drop(agent);
            for envelope in agent_rx.try_iter() {
                forward_print_event(&mut store, envelope, &error_tx);
            }
            if let Some(peer) = peer_session {
                peer.close();
            }

            if let Err(e) = &result {
                error!(error = %e, "agent error");
                let _ = error_tx.send(AgentEvent::Error {
                    message: e.user_message(),
                });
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
    });

    Ok(HeadlessHandle {
        event_rx,
        tool_names,
        session_id: session_ref,
        cwd: working_dir,
        goal,
        task,
    })
}

fn forward_print_event(store: &mut SessionStore, envelope: Envelope, events: &EventSender) {
    if let Err(error) = store.record_event(&envelope) {
        let _ = events.send(AgentEvent::Error {
            message: format!("{PERSIST_FAILED}: {error}"),
        });
    }
    let _ = events.send_envelope(envelope);
}

/// Saves a print run's session row before anything can spill an output into
/// it, so the run is listed and resumable like any other session.
fn open_print_store(
    params: &HeadlessParams,
    state_dir: StateDir,
    session_id: CaudraId,
    working_dir: &str,
) -> Result<SessionStore, InteractiveStartError> {
    let unavailable =
        |error: String| InteractiveStartError(format!("{PERSIST_UNAVAILABLE}: {error}"));
    let workspace_binding = params
        .workspace_session
        .as_ref()
        .map(|workspace| {
            StoredWorkspaceBinding::new_with_cursor(
                workspace.binding().clone(),
                workspace.cursor().clone(),
                None,
            )
        })
        .transpose()
        .map_err(|error| unavailable(error.to_string()))?;
    let lease = SessionLease::acquire(&state_dir, session_id)
        .map_err(|error| unavailable(error.to_string()))?;
    let mut store = SessionStore::open_in_with_lease(
        state_dir,
        session_id,
        working_dir,
        &params.model.spec(),
        Arc::new(lease),
        workspace_binding.as_ref(),
        Duty::Runtime,
    )
    .map_err(|error| unavailable(error.to_string()))?;
    store.set_system_prompt_profile(
        params
            .system_prompt_profile
            .as_deref()
            .map(SystemPromptProfile::name),
    );
    store.goal = params.goal.clone();
    store.autopilot = params.autopilot.clone();
    Ok(store)
}

pub struct InteractiveParams {
    pub model: Model,
    pub config: AgentConfig,
    pub permissions_config: PermissionsConfig,
    pub decisions_config: DecisionsConfig,
    pub snapshots: SnapshotsConfig,
    /// Where a local session records its file changes.
    pub change_stores: ChangeStores,
    pub timeouts: Timeouts,
    pub prompt_slots: Arc<dyn PromptSlotSource>,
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
    /// The session as the front end holds it, prepared for its runtime, which the session
    /// starts from in place of what storage holds. Its workspace comes resumed, so the session
    /// runs in the one these params name as it stands, and its file reverts come reconciled.
    pub prepared_session: Option<HandedSession>,
    pub seed_permission_mode: Option<PermissionMode>,
    pub structured_permission_rules: Vec<PermissionRuleRecord>,
    pub session_permission_mode: Option<PermissionMode>,
    pub system_prompt_override: Option<String>,
    pub append_system_prompt: Option<String>,
    pub model_policy: Arc<ModelPolicy>,
    pub plugin_rules: Arc<PluginRuleStore>,
    /// Host-side overrides that shadow a registered tool's execution while
    /// keeping its advertised schema (e.g. ACP answers `question` via elicitation).
    pub local_tools: LocalTools,
    /// How the front end asks the user what an MCP server wants to know.
    /// `None` declines every such request, for a front end that cannot ask.
    pub mcp_elicitors: Option<Arc<dyn ElicitorFactory>>,
    /// `Some` attaches a workflow runtime to the session, whose agents are
    /// capped by the mode this returns as each of them starts. `None` leaves
    /// the `workflow` tool reporting unavailable.
    pub workflow_mode: Option<ModeResolver>,
    pub workspace_binding: Option<StoredWorkspaceBinding>,
    pub remote_environment: Option<RemoteEnvironment>,
    pub workspace_session: Option<WorkspaceSession>,
    pub remote_project_context: Option<Arc<crate::remote_project_context::RemoteProjectContext>>,
    /// The directory Caudra itself runs in. Set only in a sandbox session,
    /// where `{cwd}` names a path inside the VM and this one does not.
    pub host_cwd: Option<PathBuf>,
    pub local_documents: Option<Arc<LocalDocumentStore>>,
    /// `Some` serves the session's automations while `experimental.automations` is on.
    pub automations: Option<AutomationParams>,
    /// `Some` gives the session an autopilot.
    pub autopilot: Option<AutopilotParams>,
    /// The process's cross-session messaging, which a local session registers with for the
    /// peer tools and peer wakes while `experimental.cross_session_messaging` is on.
    pub peer_host: Option<Arc<PeerHost>>,
    /// What a front end that shows the session in a tab of its own asks of the runtime.
    pub tab: TabRuntime,
}

/// A session its front end hands over, and the state directory the front end keeps it in,
/// where the session runs its storage from in place of the process's.
pub struct HandedSession {
    pub session: Box<StoredSession>,
    pub storage: StateDir,
}

/// What a front end showing the session in a tab of its own asks of the runtime beyond what a
/// headless or ACP session gets. The default is the headless behaviour.
#[derive(Clone, Default)]
pub struct TabRuntime {
    /// The engine every permission check screens with, which the front end shares among its
    /// sessions, in place of one the session builds from its decisions config.
    pub decisions: Option<Decisions>,
    /// The permissions the front end asks the user through, in place of ones the session
    /// builds from its permissions config. They come set up: the front end seeds their mode,
    /// decisions, autopilot, rules and remote policy, and publishes them with the record, so
    /// the session only checks with them and runs under their autopilot.
    pub permissions: Option<Arc<PermissionManager>>,
    /// The model the front end shows and switches, in place of the one the params name. The
    /// session runs on what the slot holds and switches models through it.
    pub model: Option<Arc<ArcSwap<ModelSlot>>>,
    /// The locks the front end's tools write files under, in place of fresh ones, so work it
    /// runs beside the session waits on the same files across the runtimes it outlives.
    pub path_locks: Option<Arc<PathLocks>>,
    /// How many lines of each tool's output the front end shows.
    pub tool_output_lines: ToolOutputLines,
    /// The slot the front end swaps the session's change recorder in whenever the session or
    /// its workspace changes. Each run records with what it holds as the run starts, in place
    /// of the recorder the session opened with.
    pub changes: Option<RecorderSlot>,
    /// Where the front end's readers find the session's history, answers and runtimes, which
    /// the session fills as it starts, in place of a slot of its own.
    pub resources: Option<SessionResourceSlot>,
    /// Where the session announces its run starts, which the front end subscribed to before the
    /// session opened, so it hears of a run the session starts as it opens.
    pub run_starts: RunStarts,
    /// The front end owns the MCP servers the session runs with, also those a local cd moves
    /// it to, so the session never shuts one down.
    pub shares_mcp: bool,
    /// Sends `QueueDrained` once the queue is empty after a run.
    pub announce_drain: bool,
    /// Tells the `code` tool's `render` the session has a host that shows HTML.
    pub render_html: bool,
    /// A history that fails to restore opens the session anyway: its start reports the
    /// failure as an `Error` event, and it never runs a turn over what it could not read.
    pub open_on_restore_error: bool,
    /// Builds the host tasks the session continues outside a turn start from.
    pub task_host: bool,
    /// Every run waits for its saved history before it commits peer messages, also when the
    /// front end registers the session's peer itself.
    pub peer_checkpoint: bool,
    /// Who writes the session's record and ledgers. With [`Duty::Client`], the session
    /// writes neither, and its automations ask the client for a save, which signals `Saved`
    /// once the record is written. Strangler step: RT5-10 deletes it, once the runtime is the
    /// only writer.
    pub persistence: Duty,
    /// The front end leaves the resume of a turn a restart cut off to the session: under `auto`
    /// it resumes the turn even without background tasks, and a main chat that waited on work
    /// none of which restarts.
    pub handed_resume: bool,
    /// Holds back the runs of a session whose client delivers its wakes and stops its work: each
    /// run but a compaction waits for it before it starts and fails as `session_stop` while it
    /// refuses runs, and a settled selection is not adopted meanwhile. Strangler step: RT5-10
    /// deletes it with the tab's delivery fence, once the runtime stops the tab's work.
    pub run_gate: Option<Arc<dyn RunGate>>,
    /// Holds the session's workspace siblings still for a rewind, revert or unrevert, which
    /// refuses as busy while one of them works. A host running several sessions over one
    /// workspace supplies it.
    pub restore_guard: Option<Arc<dyn RestoreGuard>>,
    /// Where each rewind, revert or unrevert the runtime stored reports what it left, before
    /// it answers: a tab follows the conversation there and shows the notice.
    pub restore_reports: Option<Sender<RestoreReport>>,
    /// Where a runtime that writes the tab's record reports what reconciling it at start
    /// left, since such a tab reconciles nothing itself.
    pub reconcile_reports: Option<Sender<ReconcileReport>>,
    /// The plan the session plans in as the client holds it, which a run nobody prompted names
    /// instead of the plan the record binds: the client names the plan in every input it
    /// sends, and sends none for such a run. Strangler step: RT5-10 deletes it with
    /// [`Self::persistence`].
    pub client_plan: Option<Arc<ArcSwapOption<PlanTarget>>>,
    /// The mode the client's goal runs in as it holds it: a goal's kickoff and its check-ins
    /// draft in it, with [`Self::client_plan`], once the client published one. Strangler step:
    /// RT5-10 deletes it with [`Self::client_plan`].
    pub client_mode: Option<Arc<ArcSwapOption<AgentMode>>>,
    /// What the client made of the plan its last run chose to implement, which the runtime
    /// waits for before it implements: the client checks and captures the plan, and leaves plan
    /// mode as the run starts. Strangler step: RT5-10 deletes it with [`Self::client_plan`].
    pub client_implement: Option<Arc<ArcSwapOption<ClientImplement>>>,
    /// The client that observes what the session's automations see itself, and says when a
    /// `next` delivery may take a turn.
    pub client_automations: Option<Arc<ClientAutomations>>,
    /// Why the front end refuses what a person submits now, such as a choice it still waits on
    /// or a network change its sandbox is making. A goal set meanwhile is refused with it.
    pub submission_refusal: Option<SubmissionRefusal>,
    /// Starts the session without background tasks, as a front end that exits once its work
    /// is done asks.
    pub without_background: bool,
    /// Whether a move into plan mode stops the session's background tasks and workflow runs.
    pub plan_entry: PlanEntry,
    /// What only the front end knows of whether the session's peer may take messages and work.
    pub peer_hold: Option<PeerHold>,
    /// The hold a test arms to act between the session picking its next run and arming it.
    #[cfg(any(test, feature = "test-support"))]
    pub pick_hold: Option<Arc<PickHold>>,
}

/// What a client made of the plan run `chosen_by` chose to implement.
pub struct ClientImplement {
    pub chosen_by: u64,
    /// The implement run's opening, `None` when the client leaves the plan to the user.
    pub opening: Option<Message>,
}

/// Why the front end refuses what a person submits now, `None` while it refuses nothing.
pub type SubmissionRefusal = Arc<dyn Fn() -> Option<&'static str> + Send + Sync>;

/// Who does one of a session's duties: the runtime itself, or the client of a tab that still
/// does it for the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Duty {
    #[default]
    Runtime,
    Client,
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

/// What a session's automation runtime needs from its host.
#[derive(Clone)]
pub struct AutomationParams {
    /// The mode an automation run starts in while no prompt has set the session's mode,
    /// thinking and speed. The session's facts name it too.
    pub mode: ModeResolver,
    pub fast: bool,
    pub config: AutomationsConfig,
    pub clock: Arc<dyn Clock>,
    /// Performs `http()`; without one every `http()` fails as unavailable.
    pub http: Option<Arc<dyn HttpClient>>,
    /// Holds the user's `automations/`; `None` reads the real config directory.
    pub user_config_dir: Option<PathBuf>,
    /// Where the session runs, which decides the triggers and capabilities its scripts may use.
    pub frontend: Frontend,
    /// What the host's command line arms at launch, beside what the session's profile arms.
    pub armings: Vec<ProfileArming>,
}

pub struct InteractiveHandle {
    pub event_rx: NativeSubscription,
    pub events: SessionEvents,
    pub run_rx: Receiver<InteractiveRun>,
    /// Every run start for each in-process reader, which `run_rx` hands to one consumer only.
    pub run_starts: RunStarts,
    pub background: Option<BackgroundTasks>,
    /// What the previous process left cut off when this session opened,
    /// open until a run starts.
    pub interrupted: HeldNotice,
    /// The work the session restored cut off and the calls it closed, for the front end that
    /// shows them.
    pub restored: RestoredInterruption,
    /// Where readers find the session's history, answers and runtimes.
    pub resources: SessionResourceSlot,
    pub tool_names: Vec<String>,
    /// Prompts, steers, interrupts and compactions, claimed in order between
    /// runs as the TUI's queue is; steers also reach a run at its boundaries.
    pub queue: SessionQueue,
    /// Keeps the session open: once every clone is gone, the session ends as
    /// soon as nothing it can still claim waits.
    pub open: flume::Sender<()>,
    pub answers: Arc<AnswerBroker>,
    /// The session's runs, each armed under its id before it is announced.
    pub cancels: Arc<RunCancels>,
    task_conversations: Arc<TaskConversations>,
    /// The plan the last run a user prompted carried, which a task it
    /// continues outside a turn reads.
    prompted_plan: Arc<ArcSwapOption<PlanTarget>>,
    choices: SessionChoices,
    /// Tells the session's loop to stop its deferred work, as every cancel
    /// that was not stale does.
    pub cancel_tx: flume::Sender<()>,
    /// The session's subagents by task id, so a host can stop one without
    /// stopping the run that waits on it.
    pub subagent_cancels: Arc<CancelMap<String>>,
    pub model_tx: flume::Sender<Model>,
    pub model_route: Option<InteractiveModelRoute>,
    /// The context gauge's snapshots of the session and its tasks.
    context: ContextStore,
    tools_preview: Arc<ToolsPreviewSource>,
    /// The prefix the session's last request bound, which a `/btw` continues.
    btw_prompt: SharedBtwPrompt,
    shares: SessionShares,
    pub session_id: SessionRef,
    pub session_lease: Arc<SessionLease>,
    /// Where the session's database lives, for the host's own reads of it.
    pub state_dir: StateDir,
    pub permissions: Arc<PermissionManager>,
    /// The last run storage holds, for a host that streams a run to some
    /// clients and replays it from storage to others.
    pub saved_run: SavedRun,
    /// What runs the session's workflows and automations for its whole life.
    work: SessionRuntimes,
    /// The session's goal, the one every run of it pursues.
    pub goal: GoalHandle,
    /// The session's automation runtime, when `automations` asked for one and it started.
    pub automations: Live<AutomationHandle>,
    /// Every automation event since the session's runtimes started, for the client that
    /// observes them through [`TabRuntime::client_automations`]. Without one it holds none.
    pub automation_feed: HeldAutomationEvents,
    /// The session's MCP servers.
    pub mcp: Live<McpHandle>,
    /// The session's events from before it started, apart from `event_rx`, so a test reads
    /// what the automation runtime published while `event_rx` waits on runs.
    #[cfg(test)]
    automation_events: NativeSubscription,
    /// The session's autopilot, when `autopilot` asked for one.
    pub autopilot: Option<AutopilotHandle>,
    /// The session's side conversations.
    aside: Option<SessionAsides>,
    /// Where what the host does itself is announced, such as an engagement
    /// change or guidance it sent a task; see [`announce_host`].
    host_events: flume::WeakSender<Envelope>,
    /// Tells each engagement the host starts what it runs without.
    autopilot_check: Option<AutopilotCheck>,
    /// The session's record, which a goal the host changes reaches through
    /// [`Self::write_goal_log`]. Weak, so the session's task alone keeps it.
    store: Weak<Mutex<Option<SessionStore>>>,
    /// The writer the session's record queues to; see [`Self::written`].
    writer: Weak<SessionWriter>,
    /// Who writes the session's record; see [`TabRuntime::persistence`].
    persistence: Duty,
    /// See [`TabRuntime::run_gate`].
    run_gate: Option<Arc<dyn RunGate>>,
    /// See [`TabRuntime::restore_guard`].
    restore_guard: Option<Arc<dyn RestoreGuard>>,
    /// See [`TabRuntime::submission_refusal`].
    submission_refusal: Option<SubmissionRefusal>,
    mode_route: Arc<InteractiveModeRoute>,
    transition_tx: flume::Sender<TransitionRequest>,
    remote_workspace: Option<Arc<StdMutex<RemoteWorkspaceState>>>,
    /// Wakes the session's loop to weigh the goal's kickoff a busy session owes.
    goal_deferral: Arc<GoalDeferral>,
    #[cfg(test)]
    pick_hold: Arc<PickHold>,
    pub task: smol::Task<()>,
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
    /// What started the run, as the session's automations hear it.
    pub started_by: Option<StartedBy>,
    /// Whether the run closed what the session opened on cut off.
    pub closes_interruption: bool,
    pub task_event_ids: Vec<String>,
    pub workflow_events: Vec<WorkflowEventOrigin>,
    /// The automation deliveries the run starts with.
    pub automation_events: Vec<AutomationEventOrigin>,
}

/// A session's run starts, each sent to every reader from when it subscribed.
#[derive(Clone, Default)]
pub struct RunStarts(Arc<StdMutex<Vec<flume::Sender<InteractiveRun>>>>);

impl RunStarts {
    pub fn subscribe(&self) -> Receiver<InteractiveRun> {
        let (sender, receiver) = flume::unbounded();
        self.readers().push(sender);
        receiver
    }

    fn publish(&self, run: &InteractiveRun) {
        self.readers()
            .retain(|reader| reader.send(run.clone()).is_ok());
    }

    fn readers(&self) -> MutexGuard<'_, Vec<flume::Sender<InteractiveRun>>> {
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
    on_saved: OnceLock<Box<dyn Fn() + Send + Sync>>,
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
        let run = self
            .0
            .settled
            .wait_while(self.lock(), |_| self.storing())
            .unwrap_or_else(PoisonError::into_inner);
        (self.0.revision.load(Ordering::Relaxed), *run)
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
    pub fn on_saved(&self, saved: impl Fn() + Send + Sync + 'static) {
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
            on_saved();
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

#[derive(Default)]
struct InteractiveModeRoute {
    mode: ArcSwapOption<AgentMode>,
    admission: Mutex<()>,
    turn: Mutex<()>,
    /// A mode change a run is still finishing under, adopted once it ends.
    adoption: StdMutex<Option<ModeAdoption>>,
}

struct ModeAdoption {
    permission_mode: Option<PermissionMode>,
    /// Whether the mode last adopted plans, so only a move into plan stops work.
    applied_planning: bool,
}

impl InteractiveModeRoute {
    fn adoption(&self) -> MutexGuard<'_, Option<ModeAdoption>> {
        self.adoption.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Selects `mode` for the next run and leaves its adoption pending. Changes
    /// that pile up before one is adopted keep the mode the session last applied.
    fn select(&self, mode: AgentMode, permission_mode: Option<PermissionMode>) {
        let previous = self.mode.swap(Some(Arc::new(mode)));
        let mut adoption = self.adoption();
        let (applied_planning, permission_mode) = match adoption.take() {
            Some(pending) => (
                pending.applied_planning,
                permission_mode.or(pending.permission_mode),
            ),
            None => (
                previous.is_some_and(|mode| mode.is_planning()),
                permission_mode,
            ),
        };
        *adoption = Some(ModeAdoption {
            permission_mode,
            applied_planning,
        });
    }

    /// Adopts a pending mode change between runs, with both locks held. Only a
    /// move into plan calls off the work build mode admitted, as `work` says;
    /// then the new permission mode takes over, and every controller hears of it.
    async fn adopt(
        &self,
        cancels: &RunCancels,
        permissions: &PermissionManager,
        work: &SessionRuntimes,
        events: &flume::WeakSender<Envelope>,
    ) -> Result<(), String> {
        let Some(adoption) = self.adoption().take() else {
            return Ok(());
        };
        cancels.bump_epoch();
        let planning = self
            .mode
            .load()
            .as_deref()
            .is_some_and(AgentMode::is_planning);
        if planning && !adoption.applied_planning {
            work.enter_plan().await?;
        }
        if let Some(permission_mode) = adoption.permission_mode {
            let before = permissions.mode();
            permissions.set_session_mode(Some(permission_mode));
            let mode = permissions.mode();
            if mode != before {
                announce_host(events, SessionStateChange::PermissionMode { mode });
            }
        }
        Ok(())
    }
}

/// What selecting a mode reaches, so the selection can outlive the call that
/// made it.
struct ModeSelector {
    news: SelectionNews,
    cancels: Arc<RunCancels>,
    permissions: Arc<PermissionManager>,
    work: SessionRuntimes,
}

impl ModeSelector {
    async fn select(
        self,
        mode: AgentMode,
        permission_mode: Option<PermissionMode>,
    ) -> Result<(), String> {
        let route = &self.news.route;
        let _admission = route.admission.lock().await;
        let before = self.news.selection();
        route.select(mode, permission_mode);
        self.news.announce_change(&before);
        if self.cancels.current().is_some() {
            return Ok(());
        }
        let _turn = route.turn.lock().await;
        route
            .adopt(
                &self.cancels,
                &self.permissions,
                &self.work,
                &self.news.events,
            )
            .await
    }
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

/// Holds the loop between picking the next run, prompted or not, and arming it, so a test acts
/// inside that window.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct PickHold(StdMutex<Option<(flume::Sender<()>, flume::Receiver<()>)>>);

#[cfg(any(test, feature = "test-support"))]
impl PickHold {
    /// Holds the next pick: the receiver hears it held, and the sender lets it go.
    pub fn arm(&self) -> (flume::Receiver<()>, flume::Sender<()>) {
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

/// The main run whose goal evaluation last deferred behind session work, as
/// the event stream reports it. Every forwarded event wakes the check-in and
/// the automations' settle watch, since any of them can be that work settling.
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
    documents: Option<Arc<LocalDocumentStore>>,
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
}

impl SessionChoices {
    fn new(params: &InteractiveParams, model: &Model) -> Self {
        Self {
            models: ModelChoice::new(Arc::clone(&params.model_policy), params.timeouts),
            selected: Arc::new(StdMutex::new(Selected {
                reasoning: Reasoning::fitted(params.thinking.clone(), params.fast, model),
                model: model.clone(),
            })),
            cwd: params.initial_wd.clone(),
            documents: params.local_documents.clone(),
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
}

impl SelectionNews {
    fn selection(&self) -> SessionSelection {
        self.choices.selection(self.route.mode.load().as_deref())
    }

    fn announce_change(&self, before: &SessionSelection) {
        let after = self.selection();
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

/// The controls and steering queues of the task conversations running now,
/// as their events announce them, so a retry-now, a live switch or a user's
/// guidance can reach one.
#[derive(Default)]
struct TaskConversations(StdMutex<HashMap<String, LiveTask>>);

#[derive(Default)]
struct LiveTask {
    control: Option<ConversationControl>,
    steer: Option<SteeringQueue>,
}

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
        if task.control.is_none() && task.steer_tx.is_none() {
            return;
        }
        let live = tasks.entry(task.task_id.clone()).or_default();
        if live.control.is_none() {
            live.control.clone_from(&task.control);
        }
        if live.steer.is_none() {
            live.steer.clone_from(&task.steer_tx);
        }
    }

    fn get(&self, task_id: &str) -> Option<ConversationControl> {
        self.lock().get(task_id)?.control.clone()
    }

    fn steer(&self, task_id: &str) -> Option<SteeringQueue> {
        self.lock().get(task_id)?.steer.clone()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, LiveTask>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Moves a task's conversation to other settings, as the TUI's model and thinking pickers do.
#[derive(Clone)]
struct TaskSwitch {
    conversations: Arc<TaskConversations>,
    history: SubagentHistoryStore,
    store: Weak<Mutex<Option<SessionStore>>>,
    persistence: Duty,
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

    /// The spec of a retarget the runtime still has to save, while it writes the record.
    fn unsaved<'a>(&self, switched: &'a TaskSwitched) -> Option<&'a SubagentTaskSpec> {
        match switched {
            TaskSwitched::Retargeted(spec) if self.persistence == Duty::Runtime => Some(spec),
            _ => None,
        }
    }

    /// Stores `spec` as the stopped task `task_id`'s, and resolves once it is saved.
    async fn save(&self, task_id: String, spec: SubagentTaskSpec) -> Result<(), ControlError> {
        let store = self.store.upgrade().ok_or(ControlError::Closed)?;
        let mut store = store.lock().await;
        let store = store
            .as_mut()
            .ok_or_else(|| ControlError::Failed(PERSIST_UNAVAILABLE.into()))?;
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
        if envelope.subagent.is_some() || envelope.task.is_some() || envelope.workflow.is_some() {
            return None;
        }
        match &envelope.event {
            AgentEvent::ToolDone(done) => {
                let written = done.plan_write_result().or_else(|| match &done.output {
                    ToolOutput::Batch { entries, .. } => entries
                        .iter()
                        .rev()
                        .find_map(BatchToolEntry::plan_write_result),
                    _ => None,
                });
                let written = written?;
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
    let header = match written.target() {
        PlanTarget::Local(path) => format!("{IMPLEMENT_PLAN_PREFIX} from `{}`.", path.display()),
        PlanTarget::Remote(_) => format!("{IMPLEMENT_VERB} {}.", plan::SESSION_PLAN_LABEL),
    };
    Message::autopilot_observation(
        format!("{header}\n\n{}", written.content()),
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

/// What a side question, a controller's extraction or the session's title spent, which the
/// goal and an engaged autopilot count as spend outside the agent's turns.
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
            purpose: LedgerPurpose::Btw | LedgerPurpose::Extract,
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
        AgentMode::Plan(_) | AgentMode::RemotePlan(_) => Some(StoredMode::Plan),
        AgentMode::ReadOnly => None,
    }
}

/// The mode and plan the session was last saved in.
async fn stored_selection(
    store: &Mutex<Option<SessionStore>>,
) -> (Option<AgentMode>, Option<PlanTarget>) {
    let store = store.lock().await;
    let meta = store.as_ref().map(|store| &store.session.meta);
    let plan = meta.and_then(record_plan);
    let mode = meta.and_then(|meta| match (&meta.mode, &plan) {
        (Some(StoredMode::Plan), Some(PlanTarget::Local(path))) => {
            Some(AgentMode::Plan(path.clone()))
        }
        (Some(StoredMode::Plan), Some(PlanTarget::Remote(reference))) => {
            Some(AgentMode::RemotePlan(reference.clone()))
        }
        _ => None,
    });
    (mode, plan)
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
#[cfg(any(test, feature = "test-support"))]
fn detached_queue() -> (SessionQueue, QueueReceiver) {
    let (sender, receiver) = queue();
    (
        SessionQueue::new(sender, Arc::default(), Arc::new(|| None)),
        receiver,
    )
}

/// A prompt a host drafted, in the settings a run takes when it claims it.
fn drafted_input(message: QueuedMessage) -> AgentInput {
    AgentInput {
        message: message.text,
        mode: AgentMode::Build,
        plan: None,
        thinking: ThinkingConfig::Off,
        fast: false,
        images: message.images,
        documents: Vec::new(),
        mentions: message.mentions,
        commits: message.commits,
        preamble: Vec::new(),
        prompt: None,
        resume: false,
        message_id: None,
    }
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
struct TaskRestarter {
    background: BackgroundTasks,
    host: WorkflowHostContext,
    events: EventSender,
    state_dir: StateDir,
}

impl TaskRestarter {
    /// Admits the restart as a task of its own: awaited inside the session's
    /// start, the admission future overflows the executor thread's stack.
    fn restart(&self, job: &InterruptedJob, prompt: String) {
        let (background, host, events, job) = (
            self.background.clone(),
            self.host.clone(),
            self.events.clone(),
            job.clone(),
        );
        smol::spawn(async move {
            let call_id = CaudraId::generate().to_string();
            let resumed = async {
                let mut ctx = host
                    .tool_context(CancelToken::none(), events, &call_id)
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
                }
            }
        })
        .detach();
    }

    /// Picks a `code` run a crash cut off back up from its journal, its result mailed to the main
    /// chat as a report.
    fn resume_code(&self, code_resume: CodeResume) {
        let (host, events, state_dir, session) = (
            self.host.clone(),
            self.events.clone(),
            self.state_dir.clone(),
            self.background.session_id(),
        );
        smol::spawn(async move {
            match host
                .tool_context(CancelToken::none(), events, &code_resume.call_id)
                .await
            {
                Ok(ctx) => interrupted_code::resume(&ctx, state_dir, session, code_resume).await,
                Err(error) => {
                    warn!(run_id = %code_resume.run_id, %error, "interrupted code run did not resume");
                    interrupted_code::abandon(state_dir, vec![code_resume.run_id]).await;
                }
            }
        })
        .detach();
    }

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
    restarter: Option<TaskRestarter>,
    wakes_suppressed: bool,
    handed_resume: bool,
) -> (Option<HeldResume>, InterruptedNotice) {
    let choice = interruption.choice(
        config.resume_interrupted,
        config.resume_max_age_hours,
        now_epoch(),
        wakes_suppressed,
    );
    let auto = choice == ResumeInterrupted::Auto;
    if let Some(restarter) = &restarter {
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
    let restarter = restarter.filter(|_| auto);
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
    if let Some(restarter) = &restarter {
        for job in interruption.work.resumable() {
            restarter.restart(job, interruption.task_nudge(job));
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
    });
    (held, InterruptedNotice::new(interruption, resuming))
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
        | AgentEvent::GoalEvaluation { cost, billing, .. }
        | AgentEvent::GoalEvaluationFailed { cost, billing, .. }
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

/// The session as automation events show it. Headless sessions have no `@name`, no groups and
/// no question tool, so they never wait on input, nor on an item autopilot left to them.
#[allow(clippy::too_many_arguments)]
fn session_view(
    session_id: CaudraId,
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

/// What serves a session now, such as its automation runtime or its MCP servers. A local cd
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

/// A session's automation runtime as the SDK serves it: the session's tally, and what its facts
/// and its automation runs read.
struct SdkAutomations {
    shared: Arc<SessionAutomations>,
    /// The mode an automation run starts in while no prompt has set the session's continuation.
    mode: ModeResolver,
    fast: bool,
    /// The session's autopilot, when its host gave it one.
    autopilot: Option<AutopilotHandle>,
}

impl SdkAutomations {
    fn handle(&self) -> &AutomationHandle {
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
        self.shared.observe(ObservedSession {
            facts,
            goal: goal.snapshot(),
            wait: None,
            blockers,
        });
    }

    /// A main run started, so the session is busy until the forwarder hands over its end.
    fn run_started(&self, run_id: u64, started_by: StartedBy, title: &str, goal: &GoalHandle) {
        self.shared
            .run_started(run_id, started_by, self.shared.cost());
        self.observe(title, goal, vec![SettleBlocker::Busy]);
    }

    /// The mode, thinking and speed of an automation run no prompt has set them for.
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
            self.shared.announce(AutomationEvent::Notice {
                automation: claim.automation.clone(),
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
            let Some(barrier) = store.lock().await.as_mut().map(SessionStore::barrier) else {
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
    events: Receiver<AutomationEvent>,
    host: flume::WeakSender<Envelope>,
    wake: flume::Sender<()>,
) {
    while let Ok(event) = events.recv_async().await {
        match event {
            AutomationEvent::Outbox(_) | AutomationEvent::Session(_) => {
                let _ = wake.try_send(());
            }
            AutomationEvent::Firing { .. } | AutomationEvent::Notice { .. } => {
                announce_host(&host, AgentEvent::Automation(Box::new(event)));
            }
            AutomationEvent::Automation(_) | AutomationEvent::SaveSession => {}
        }
    }
}

/// What every automation runtime of a session starts from, whichever directory it serves.
#[derive(Clone)]
struct AutomationLaunch {
    params: AutomationParams,
    features: FeatureFlags,
    /// The session's profile, whose automations every start arms.
    profile: Option<Arc<SystemPromptProfile>>,
    remote: bool,
}

impl AutomationLaunch {
    fn new(automation: AutomationParams, params: &InteractiveParams) -> Self {
        Self {
            params: automation,
            features: params.config.features,
            profile: params.system_prompt_profile.clone(),
            remote: params.workspace_session.is_some()
                || params
                    .workspace_binding
                    .as_ref()
                    .is_some_and(|binding| binding.sandbox_record().is_some()),
        }
    }

    /// The launch of the session's first start, which alone takes the host's command-line
    /// armings: every later start arms only the profile's.
    fn take_first(&mut self) -> Self {
        let armings = mem::take(&mut self.params.armings);
        let mut first = self.clone();
        first.params.armings = armings;
        first
    }
}

/// A session's automation runtime, ready to start beside its workflow runtime.
struct PendingAutomations {
    deps: AutomationDeps,
    mode: ModeResolver,
    fast: bool,
}

impl PendingAutomations {
    /// What the runtime starts from: the session as its record has it, working in `cwd`,
    /// having spent `cost`.
    fn new(
        launch: AutomationLaunch,
        cwd: PathBuf,
        store: &SessionStore,
        mode_route: &Arc<InteractiveModeRoute>,
        cost: Option<f64>,
        autopilot: Option<&AutopilotHandle>,
    ) -> Self {
        let AutomationLaunch {
            params: automation,
            features,
            profile,
            remote,
        } = launch;
        let session_id = store.session.id;
        let mode = routed_mode(mode_route, automation.mode);
        let facts = session_view(
            session_id,
            &store.session.title,
            &mode(),
            &store.goal,
            autopilot,
            cost,
            SessionStatus::Idle,
            automation.clock.now_ms() / MILLIS_PER_SECOND,
        );
        let deps = AutomationDeps {
            state_dir: store.dir.clone(),
            session_id,
            cwd,
            user_config_dir: automation.user_config_dir,
            bundled: None,
            remote,
            features,
            frontend: automation.frontend,
            config: automation.config,
            controls: store.session.meta.automations.clone(),
            launch: launch_armings(profile.as_deref(), automation.armings),
            facts,
            clock: automation.clock,
            http: automation.http,
            workflows: None,
        };
        Self {
            deps,
            mode,
            fast: automation.fast,
        }
    }

    /// Starts the runtime on `work`'s workflow runtime, and has every save of `store` keep its
    /// controls. Holding `store` keeps a save the runtime asks for until then. One that cannot
    /// start leaves the session without automations.
    async fn start(
        self,
        work: &SessionRuntimes,
        store: &mut SessionStore,
        autopilot: Option<AutopilotHandle>,
    ) -> Option<SdkAutomations> {
        let Self { deps, mode, fast } = self;
        let shared = work.start_automations(deps).await?;
        store.automations = Some(shared.handle().clone());
        Some(SdkAutomations {
            shared,
            mode,
            fast,
            autopilot,
        })
    }
}

struct RemoteWorkspaceState {
    session: WorkspaceSession,
    binding: StoredWorkspaceBinding,
    cwd: String,
    features: FeatureFlags,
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
    UnknownPrompt(CaudraId),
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
}

/// What the session's loop applies between its runs, through
/// [`LiveSession::transition`].
enum TransitionRequest {
    Rewind {
        message: Option<CaudraId>,
        response: flume::Sender<Result<BeforePrompt, RewindError>>,
    },
    Revert {
        action: RevertAction,
        response: flume::Sender<Result<RestoreOutcome, RewindError>>,
    },
    Apply {
        transition: Transition,
        reply: ControlReply<TransitionReceipt>,
    },
    /// What a client that runs the session's transitions itself hands over, as
    /// [`SessionSwaps::send`] maps it.
    Swap(Box<BoundarySwap>),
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
    pub task_host: Option<Arc<WorkflowHostContext>>,
    pub swaps: SessionSwaps,
    /// The session's registration with its peers, which follows it as it moves.
    pub peer: PeerSlot,
    /// Settings the next run adopts.
    settings: LiveSettings,
    /// Stopped by a model change, which leaves the warmed prefix behind.
    cache_warmer: WarmerRef,
    /// The session's side conversations, for a front end's tests to read.
    #[cfg(any(test, feature = "test-support"))]
    pub asides: Option<SessionAsides>,
}

impl SessionShares {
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
        item_id: CaudraId,
        mode: RestoreMode,
    },
    Unrevert,
}

/// Where a session's file reverts run: its remote workspace, if it has one,
/// under the session's recording settings.
struct FileScope<'a> {
    workspace: Option<&'a WorkspaceSession>,
    config: &'a SnapshotsConfig,
}

/// What a restored conversation is saved under: the session's model and
/// the permissions its record keeps.
struct Saving<'a> {
    model_spec: String,
    permissions: &'a PermissionManager,
}

type LiveModel = (Arc<dyn Provider>, Arc<Model>);

#[derive(Clone)]
pub struct InteractiveModelRoute {
    model: Arc<ArcSwap<LiveModel>>,
    timeouts: Timeouts,
}

impl InteractiveModelRoute {
    fn install(&self, provider: Arc<dyn Provider>, model: Model) {
        self.model.store(Arc::new((provider, Arc::new(model))));
    }

    async fn set(&self, mut model: Model) -> Result<Model, AgentError> {
        let provider = provider::from_model_async(&mut model, self.timeouts).await?;
        self.install(Arc::from(provider), model.clone());
        Ok(model)
    }
}

impl RunControl for InteractiveHandle {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        let capability = command.capability();
        self.require_control(&capability)?;
        match command {
            AgentCommand::Cancel { run_id } => {
                self.cancel_run(CancelTarget::Run(run_id));
            }
            AgentCommand::RetryNow => self.cancels.control().retry_now.notify(),
            AgentCommand::CancelAll => {
                self.cancels.cancel_all();
                self.stop_work()?;
                self.subagent_cancels.cancel_all();
            }
            AgentCommand::CancelSubagent { tool_use_id } => {
                self.subagent_cancels.cancel_or_precancel(tool_use_id);
            }
            AgentCommand::PrefixChanged => self.shares.cache_warmer.stop(WarmStop::PrefixChanged),
            AgentCommand::CacheWarming(mode) => self.shares.cache_warmer.set_mode(mode),
        }
        Ok(())
    }
}

impl TaskControl for InteractiveHandle {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        let Some(tasks) = &self.background else {
            return Box::pin(async { Err(ControlError::Failed(TASK_UNAVAILABLE.into())) });
        };
        tasks.task_control(target, operation)
    }
}

impl WorkflowControl for InteractiveHandle {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        let route = Arc::clone(&self.mode_route);
        let cancels = Arc::clone(&self.cancels);
        let epoch = cancels.epoch();
        let background = self.background.clone();
        let workflow = self.workflow();
        Box::pin(async move {
            let workflow = workflow.ok_or(WorkflowError::Unavailable)?;
            if !matches!(
                &request,
                WorkflowRequest::Start(_) | WorkflowRequest::Resume { .. }
            ) {
                return workflow.request(request).await;
            }
            loop {
                let admission = route.admission.lock().await;
                if cancels.epoch() != epoch {
                    return Err(WorkflowError::Internal(STALE_WORKFLOW_CONTROL.into()));
                }
                if let Some(_turn) = route.turn.try_lock() {
                    if let Some(background) = &background {
                        background.rearm();
                    }
                    return workflow.request(request).await;
                }
                drop(admission);
                drop(route.turn.lock().await);
            }
        })
    }
}

impl AutomationControl for InteractiveHandle {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        let Some(handle) = self.automations.current() else {
            return Box::pin(async { Err(AutomationError::Unavailable) });
        };
        handle.automation_control(request)
    }

    fn automation_signal(&self, signal: SessionSignal) {
        if let Some(handle) = self.automations.current() {
            handle.automation_signal(signal);
        }
    }
}

impl SessionControl for InteractiveHandle {
    fn capabilities(&self) -> ControlCapabilities {
        ControlCapabilities::matching(|capability| self.require_control(capability).is_ok())
    }

    fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
        if let Err(error) = self.require_control(&request.capability()) {
            request.reject(error);
            return Ok(());
        }
        match request {
            SessionRequest::Command(command) => self.apply_session_command(command),
            SessionRequest::Task {
                target,
                operation,
                reply,
            } => {
                let future = self.task_control(target, operation);
                smol::spawn(async move {
                    reply.send(future.await);
                })
                .detach();
            }
            SessionRequest::Workflow { request, reply } => {
                let future = self.workflow_control(request);
                smol::spawn(async move {
                    reply.send(future.await.map_err(Into::into));
                })
                .detach();
            }
            SessionRequest::Automation { request, reply } => {
                let future = self.automation_control(request);
                smol::spawn(async move {
                    reply.send(future.await.map_err(Into::into));
                })
                .detach();
            }
        }
        Ok(())
    }
}

impl InteractiveHandle {
    fn apply_session_command(&self, command: SessionCommand) {
        let capability = command.capability();
        match command {
            SessionCommand::Rewind { message, reply } => {
                let future = self.rewind(message);
                smol::spawn(async move {
                    reply.send(restored(
                        future
                            .await
                            .map(|prompt| RestoreOutcome::Rewound(Box::new(prompt))),
                    ));
                })
                .detach();
            }
            SessionCommand::Transition { transition, reply } => {
                if let Err(SendError(request)) = self
                    .transition_tx
                    .send(TransitionRequest::Apply { transition, reply })
                    && let TransitionRequest::Apply { reply, .. } = request
                {
                    reply.send(Err(ControlError::Closed));
                }
            }
            SessionCommand::Goal(request) => match request {
                GoalRequest::Set { condition, reply } => {
                    reply.send(Ok(self.admit_goal(condition.trim())));
                }
                GoalRequest::Clear { reply } => {
                    if let Some(autopilot) = &self.autopilot {
                        autopilot.drop_goal_ownership();
                    }
                    let cleared = self.goal.clear().map(|goal| goal.condition.to_string());
                    if cleared.is_some() {
                        announce_goal(&self.host_events, None);
                    }
                    self.write_goal_log();
                    reply.send(Ok(cleared));
                }
                GoalRequest::SetContinuationLimit { limit, reply } => {
                    self.goal.set_continuation_limit(limit);
                    if self.persistence == Duty::Runtime && self.store.strong_count() > 0 {
                        let saved = self.save_with(|_| {});
                        smol::spawn(async move { reply.send(saved.await) }).detach();
                    } else {
                        reply.send(Ok(()));
                    }
                }
            },
            SessionCommand::Autopilot { request, reply } => {
                let Some(autopilot) = &self.autopilot else {
                    reply.send(Err(ControlError::Unsupported(capability)));
                    return;
                };
                let goal = match request {
                    AutopilotRequest::Engage {
                        goal: Some(condition),
                    } => {
                        let condition = condition.trim();
                        let admission = self.admit_goal(condition);
                        self.engage_autopilot(goal_admission::autopilot_owns(
                            &self.goal, condition,
                        ));
                        Some(admission)
                    }
                    AutopilotRequest::Engage { goal: None } => {
                        self.engage_autopilot(false);
                        None
                    }
                    AutopilotRequest::EngageOwningGoal => {
                        self.engage_autopilot(true);
                        None
                    }
                    AutopilotRequest::Stop { by } => {
                        self.end_autopilot(by);
                        None
                    }
                    AutopilotRequest::Settle { seq, outcome } => {
                        announce_host(&self.host_events, autopilot.settle(seq, outcome));
                        None
                    }
                };
                reply.send(Ok(AutopilotReceipt {
                    engaged: autopilot.is_engaged(),
                    goal,
                }));
            }
            SessionCommand::GuideTask {
                task_id,
                message,
                interrupt,
                reply,
            } => match self.start_guide(task_id, message, interrupt) {
                Guided::Answered(result) => reply.send(result.map_err(ControlError::Guide)),
                Guided::Stored(lookup) => smol::spawn(async move {
                    reply.send(lookup.await.map_err(ControlError::Guide));
                })
                .detach(),
            },
            SessionCommand::AutomationSignal { signal, reply } => {
                self.automation_signal(signal);
                reply.send(Ok(()));
            }
            SessionCommand::SendInput { input, reply } => {
                reply.send(self.queue.prompt(*input).map(drop));
            }
            SessionCommand::ReloadSettings { settings, reply } => {
                self.mcp.fill(settings.mcp.as_ref());
                self.shares.publish_settings(*settings);
                reply.send(Ok(()));
            }
            SessionCommand::CommitSelection { selection, reply } => {
                self.commit_selection(*selection);
                reply.send(Ok(()));
            }
            SessionCommand::RunLearner { reply } => {
                reply.send(Ok(self
                    .shares
                    .learner
                    .load_full()
                    .is_some_and(|learner| learner.run_now())));
            }
            SessionCommand::Compact { reply } => {
                reply.send(self.queue.compact(None, None).map(drop));
            }
            SessionCommand::Queue(request) => self.apply_queue_request(request),
            SessionCommand::Run { command, reply } => reply.send(self.run_command(command)),
            SessionCommand::CancelRun { target, reply } => reply.send(Ok(self.cancel_run(target))),
            SessionCommand::Conversation {
                task_id: Some(task_id),
                command: LiveCommand::Switch(change),
                reply,
            } => self.switch_task(task_id, *change, reply, drop),
            SessionCommand::SwitchTask {
                task_id,
                change,
                reply,
            } => self.switch_task(task_id, *change, reply, identity),
            SessionCommand::Conversation {
                task_id,
                command,
                reply,
            } => reply.send(
                self.conversation(task_id)
                    .map(|control| control.live_command(command)),
            ),
            SessionCommand::SwitchConversation {
                task_id,
                model,
                thinking,
                reply,
            } => {
                let main = self.cancels.control().clone();
                let switch = self.task_switch();
                let models = self.choices.models.clone();
                smol::spawn(async move {
                    let switched = async {
                        let change = models
                            .change(model, thinking)
                            .await
                            .map_err(ControlError::Failed)?;
                        match task_id {
                            Some(task_id) => switch.switch(task_id, change).await.map(drop),
                            None => {
                                main.live.request(change);
                                Ok(())
                            }
                        }
                    };
                    reply.send(switched.await);
                })
                .detach();
            }
            SessionCommand::SetTitle { title, reply } if self.persistence == Duty::Client => {
                reply.send(self.name_for_client(&title).map_err(ControlError::Title));
            }
            SessionCommand::SetTitle { title, reply } => {
                let future = self.set_title(title);
                smol::spawn(async move {
                    reply.send(future.await.map_err(ControlError::Title));
                })
                .detach();
            }
            SessionCommand::Answer {
                request_id,
                payload,
                by,
                reply,
            } => {
                reply.send(Ok(self.answers.answer_as(&request_id, payload, by)));
            }
            SessionCommand::SetModel { spec, reply } => {
                let selecting = self.select_model(&spec);
                smol::spawn(async move {
                    reply.send(selecting.await.map_err(ControlError::Failed));
                })
                .detach();
            }
            SessionCommand::SetMode { mode, reply } => {
                let selecting = self.select_mode(mode, None);
                smol::spawn(async move {
                    reply.send(selecting.await.map_err(ControlError::Failed));
                })
                .detach();
            }
            SessionCommand::SetThinking { thinking, reply } => {
                reply.send(
                    self.select_thinking(&thinking)
                        .map_err(ControlError::Failed),
                );
            }
            SessionCommand::SetFast { fast, reply } => {
                reply.send(self.select_fast(fast).map_err(ControlError::Failed));
            }
            SessionCommand::Revert {
                item_id,
                mode,
                reply,
            } => {
                let future = self.restore(RevertAction::Revert { item_id, mode });
                smol::spawn(async move {
                    reply.send(restored(future.await));
                })
                .detach();
            }
            SessionCommand::Unrevert { reply } => {
                let future = self.restore(RevertAction::Unrevert);
                smol::spawn(async move {
                    reply.send(restored(future.await));
                })
                .detach();
            }
            SessionCommand::Vacate { leave, reply, .. } => self.vacate(leave, reply),
            SessionCommand::Mcp { command, reply } => {
                if let Some(mcp) = self.mcp.current() {
                    mcp.send(command);
                }
                reply.send(Ok(()));
            }
            SessionCommand::Fork {
                item_id,
                into,
                reply,
            } => {
                let forking = self.fork(item_id, into);
                smol::spawn(async move { reply.send(forking.await) }).detach();
            }
            SessionCommand::Aside(request) => match &self.aside {
                Some(aside) => aside.apply(request),
                None => request.reject(ControlError::Unsupported(capability)),
            },
            SessionCommand::SaveClientState { state, reply } => {
                let saving = self.save_client_state(*state);
                smol::spawn(async move {
                    reply.send(saving.await);
                })
                .detach();
            }
            SessionCommand::ClientSpend(spend) => {
                announce_host(&self.host_events, AgentEvent::from(*spend));
            }
        }
    }

    /// Fences the queue and holds the runs the session starts on its own account before
    /// judging the session, so neither slips in between, then answers once everything the
    /// session queued to its writer is stored. Told to go, it stays fenced for the host to
    /// close it; told to stay, it takes prompts again and starts what it held.
    fn vacate(&self, leave: Leave, reply: ControlReply<()>) {
        if !self.queue.fence() {
            reply.send(Err(ControlError::BeingRemoved));
            return;
        }
        let dispatch = self.queue.sender().lock_dispatch();
        let busy = self.queue.begin_vacate_locked()
            || self.cancels.current().is_some()
            || !self.queue.sender().is_empty()
            || self
                .background
                .as_ref()
                .is_some_and(|background| background.has_pending());
        drop(dispatch);
        if busy {
            self.queue.lift_fence();
            self.queue.end_vacate();
            reply.send(Err(ControlError::Busy {
                session_id: self.session_id.id(),
            }));
            return;
        }
        let written = self.written();
        let queue = self.queue.clone();
        smol::spawn(async move {
            written.await;
            reply.send(Ok(()));
            match leave.decided().await {
                Some(gone) => gone.send(Ok(Departed::Closed)),
                None => {
                    queue.lift_fence();
                    queue.end_vacate();
                }
            }
        })
        .detach();
    }

    /// The session's workflow runtime, when `workflow_mode` asked for one: the
    /// one serving where the session is now, after any `cd`.
    pub fn workflow(&self) -> Option<WorkflowHandle> {
        self.work.workflow()
    }

    /// The session's workflow and automation runtimes and the binding of its background tasks,
    /// which the session alone starts.
    pub fn runtimes(&self) -> SessionRuntimes {
        self.work.clone()
    }

    fn require_control(&self, capability: &UnsupportedControl) -> Result<(), ControlError> {
        let supported = match capability {
            UnsupportedControl::AsideThreads => self.aside.is_some(),
            UnsupportedControl::Autopilot => self.autopilot.is_some(),
            UnsupportedControl::LocalWorkspace => self.remote_workspace.is_none(),
            UnsupportedControl::RemoteWorkspace => self.remote_workspace.is_some(),
            UnsupportedControl::Workflow => self.workflow().is_some(),
            UnsupportedControl::Automation => self.automations.current().is_some(),
            UnsupportedControl::Queue
            | UnsupportedControl::ReloadSettings
            | UnsupportedControl::Input
            | UnsupportedControl::Compact
            | UnsupportedControl::Title
            | UnsupportedControl::Answer
            | UnsupportedControl::Rewind
            | UnsupportedControl::ResetHistory
            | UnsupportedControl::SwitchProfile
            | UnsupportedControl::Revert
            | UnsupportedControl::Unrevert
            | UnsupportedControl::CancelRun
            | UnsupportedControl::RetryNow
            | UnsupportedControl::LiveSwitch
            | UnsupportedControl::CancelAll
            | UnsupportedControl::CancelSubagent
            | UnsupportedControl::CacheWarming
            | UnsupportedControl::Learner
            | UnsupportedControl::TaskGuidance
            | UnsupportedControl::GoalState
            | UnsupportedControl::GoalAdmission
            | UnsupportedControl::SelectSettings
            | UnsupportedControl::Tasks
            | UnsupportedControl::TaskAttachments
            | UnsupportedControl::Mcp
            | UnsupportedControl::Fork
            | UnsupportedControl::Vacate
            | UnsupportedControl::ClientState => true,
        };
        if supported {
            Ok(())
        } else {
            Err(ControlError::Unsupported(capability.clone()))
        }
    }

    /// Serves a host's queue request as the TUI does: an edit naming a stale
    /// revision, or an item a host is still editing, is refused.
    fn apply_queue_request(&self, request: QueueRequest) {
        let queue = &self.queue;
        let sender = queue.sender();
        let _dispatch = (request.expected_revision().is_some()
            || matches!(
                &request,
                QueueRequest::List { .. } | QueueRequest::WithdrawController { .. }
            ))
        .then(|| sender.lock_dispatch());
        if let Some(expected) = request.expected_revision() {
            let actual = sender.revision().get();
            if expected != actual {
                request.reject(ControlError::StaleQueue { expected, actual });
                return;
            }
            if let QueueRequest::Edit { id, .. }
            | QueueRequest::Move { id, .. }
            | QueueRequest::Remove { id, .. }
            | QueueRequest::SetAdmission { id, .. }
            | QueueRequest::Hold { id, .. } = &request
                && queue
                    .entries()
                    .iter()
                    .any(|entry| entry.id == *id && entry.editing)
            {
                let id = *id;
                request.reject(ControlError::QueueEditing { id });
                return;
            }
        }
        match request {
            QueueRequest::List { reply } => reply.send(Ok(queue.listing())),
            QueueRequest::WithdrawController { controller, reply } => {
                reply.send(Ok(queue.withdraw_controller(controller)));
            }
            QueueRequest::Compact {
                message_id,
                controller,
                reply,
            } => {
                let queued = queue
                    .compact(Some(message_id), Some(controller))
                    .map(|id| QueueOutcome::Queued(self.receipt(id)));
                self.reply_queue_admission(reply, queued);
            }
            QueueRequest::Submit {
                prompt,
                admission,
                controller,
                reply,
            } => {
                let input = match prompt {
                    QueuePrompt::Draft(message) => drafted_input(message),
                    QueuePrompt::Prepared(input) => *input,
                };
                let refusal = if input.is_blank() && !input.resume {
                    Some(EMPTY_PROMPT_ERR)
                } else {
                    queue.misses_plan_target(&input).then_some(PLAN_TARGET_ERR)
                };
                if let Some(refusal) = refusal {
                    let refused = QueueRefusal::AdmissionBlocked(refusal.into());
                    self.reply_queue_admission(reply, Ok(QueueOutcome::Refused(refused)));
                    return;
                }
                let next_run = self
                    .cancels
                    .current()
                    .map_or_else(|| self.cancels.min_run_id(), |run_id| run_id + 1);
                let outcome = match admission {
                    PromptAdmission::Queue => queue
                        .submit(input, admission, controller)
                        .map(|id| QueueOutcome::Queued(self.receipt(id))),
                    PromptAdmission::Steer => queue
                        .submit(input, admission, controller)
                        .map(|id| QueueOutcome::Steered(self.receipt(id))),
                    PromptAdmission::Interrupt => queue.interrupt(input, controller).map(|id| {
                        self.cancels.cancel(CancelTarget::Current);
                        QueueOutcome::Replaced {
                            id,
                            run_id: next_run,
                        }
                    }),
                };
                let outcome = match outcome {
                    Err(ControlError::Closed) => Ok(QueueOutcome::Refused(QueueRefusal::Closed)),
                    outcome => outcome,
                };
                self.reply_queue_admission(reply, outcome);
            }
            QueueRequest::Edit {
                id, input, reply, ..
            } => reply.send(Ok(queue.edit_prepared(id, *input))),
            QueueRequest::BeginEdit { id, reply, .. } => reply.send(Ok(queue.begin_edit(id))),
            QueueRequest::FinishEdit {
                id, message, reply, ..
            } => reply.send(Ok(queue.finish_edit(id, message))),
            QueueRequest::CancelEdit { id, reply, .. } => reply.send(Ok(queue.cancel_edit(id))),
            QueueRequest::Move { id, up, reply, .. } => reply.send(Ok(if up {
                sender.move_up(id)
            } else {
                sender.move_down(id)
            })),
            QueueRequest::Remove { id, reply, .. } => reply.send(Ok(queue.remove(id))),
            QueueRequest::SetAdmission {
                id,
                admission,
                reply,
                ..
            } => reply.send(Ok(sender.set_admission(id, admission))),
            QueueRequest::Pause { paused, reply } => {
                sender.set_paused(paused);
                reply.send(Ok(()));
            }
            QueueRequest::SetDelivery {
                delivery, reply, ..
            } => {
                sender.set_delivery(delivery);
                sender.wake_dispatch();
                reply.send(Ok(()));
            }
            QueueRequest::Hold { id, reply, .. } => reply.send(Ok(queue.hold(id))),
        }
    }

    fn receipt(&self, id: QueueItemId) -> QueueReceipt {
        QueueReceipt {
            id,
            position: self.queue.position(id),
        }
    }

    fn reply_queue_admission(
        &self,
        reply: ControlReply<QueueAdmission>,
        outcome: Result<QueueOutcome, ControlError>,
    ) {
        self.events.with_sequence(|sequence| {
            reply.send(outcome.map(|outcome| QueueAdmission { outcome, sequence }));
        });
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        state_dir: StateDir,
        session_lease: Arc<SessionLease>,
        permissions: Arc<PermissionManager>,
        answers: Arc<AnswerBroker>,
    ) -> Self {
        let work = SessionRuntimes::new(
            session_lease.id(),
            PlanEntry::Drain,
            SaveResponder::Subscribers,
        );
        let transition_tx = flume::unbounded().0;
        let mcp = Live::default();
        let model_slot = Arc::new(ArcSwap::from_pointee(ModelSlot {
            model: Model::from_spec(TEST_SUPPORT_MODEL).expect("the test model resolves"),
            provider: Arc::new(Unbound),
            home: None,
        }));
        let shares = SessionShares {
            history: SharedHistory::default(),
            effective_model_slot: Arc::new(ArcSwap::new(model_slot.load_full())),
            model_slot,
            execution_mode: Arc::default(),
            subagent_history: SubagentHistoryStore::default(),
            path_locks: PathLocks::fresh(),
            mailbox: None,
            learner: Arc::default(),
            task_host: None,
            swaps: SessionSwaps::new(transition_tx.clone(), mcp.clone()),
            peer: PeerSlot::default(),
            settings: LiveSettings::default(),
            cache_warmer: WarmerRef::default(),
            asides: None,
        };
        let resources = SessionResourceSlot::new(SessionReadResources {
            history: Arc::clone(&shares.history),
            answers: Arc::clone(&answers),
            background: None,
            workflow: None,
        });
        Self {
            event_rx: NativeSubscription::closed(),
            events: SessionEvents::new(SessionSnapshot::default()),
            run_rx: flume::unbounded().1,
            run_starts: RunStarts::default(),
            background: None,
            interrupted: HeldNotice::default(),
            restored: RestoredInterruption::default(),
            resources,
            tool_names: Vec::new(),
            queue: detached_queue().0,
            open: flume::unbounded().0,
            answers,
            cancels: Arc::default(),
            task_conversations: Arc::default(),
            prompted_plan: Arc::default(),
            choices: SessionChoices {
                models: ModelChoice::default(),
                selected: Arc::new(StdMutex::new(Selected {
                    model: Model::from_spec(TEST_SUPPORT_MODEL).expect("the test model resolves"),
                    reasoning: Reasoning {
                        thinking: ThinkingConfig::Off,
                        fast: false,
                    },
                })),
                cwd: PathBuf::new(),
                documents: None,
            },
            cancel_tx: flume::unbounded().0,
            subagent_cancels: Arc::default(),
            model_tx: flume::unbounded().0,
            model_route: None,
            context: ContextStore::new(),
            tools_preview: Arc::new(ToolsPreviewSource::detached(
                Arc::default(),
                AgentConfig::default(),
                Default::default(),
            )),
            btw_prompt: Arc::new(ArcSwap::from_pointee(BtwPrompt {
                provider: Arc::new(Unbound),
                model: Model::from_spec(TEST_SUPPORT_MODEL).expect("the test model resolves"),
                system: String::new(),
                tools: Value::Null,
                opts: RequestOptions::default(),
                profile: None,
            })),
            shares,
            session_id: SessionRef::from(session_lease.id()),
            session_lease,
            state_dir,
            permissions,
            saved_run: SavedRun::default(),
            work,
            goal: GoalHandle::default(),
            automations: Live::default(),
            automation_feed: HeldAutomationEvents::default(),
            mcp,
            #[cfg(test)]
            automation_events: NativeSubscription::closed(),
            autopilot: None,
            aside: None,
            host_events: flume::unbounded().0.downgrade(),
            autopilot_check: None,
            store: Weak::new(),
            writer: Weak::new(),
            persistence: Duty::default(),
            run_gate: None,
            restore_guard: None,
            submission_refusal: None,
            mode_route: Arc::default(),
            transition_tx,
            remote_workspace: None,
            goal_deferral: Arc::default(),
            #[cfg(test)]
            pick_hold: Arc::default(),
            task: smol::spawn(async {}),
        }
    }

    /// Splits off what only the host that spawned the session keeps, so the handle can be shared
    /// with every controller of the session. The shared handle keeps inert stand-ins: a closed
    /// subscription, an open signal nothing waits on, and a finished task.
    pub fn share(mut self) -> SharedSession {
        let events = mem::replace(&mut self.event_rx, NativeSubscription::closed());
        let run = SessionRun {
            open: mem::replace(&mut self.open, flume::bounded(0).0),
            task: mem::replace(&mut self.task, smol::spawn(async {})),
        };
        SharedSession {
            handle: Arc::new(self),
            events,
            run,
        }
    }

    /// Gives the session a queue the caller claims from in place of its task.
    #[cfg(any(test, feature = "test-support"))]
    pub fn take_queue(&mut self) -> QueueReceiver {
        let (queue, receiver) = detached_queue();
        self.queue = queue;
        receiver
    }

    /// The session's learner, while one runs.
    pub fn learner(&self) -> Option<Arc<LearnerHandle>> {
        self.shares.learner.load_full()
    }

    /// Where the session's learner is swapped in as the session moves.
    pub fn learner_handle(&self) -> Arc<ArcSwapOption<LearnerHandle>> {
        Arc::clone(&self.shares.learner)
    }

    pub fn cache_warmer(&self) -> WarmerRef {
        self.shares.cache_warmer.clone()
    }

    pub fn btw_prompt(&self) -> SharedBtwPrompt {
        Arc::clone(&self.btw_prompt)
    }

    pub fn task_host(&self) -> Option<&Arc<WorkflowHostContext>> {
        self.shares.task_host.as_ref()
    }

    pub fn shares(&self) -> SessionShares {
        self.shares.clone()
    }

    /// The session's registration with its peers, which follows it as it moves.
    pub fn peer(&self) -> &PeerSlot {
        &self.shares.peer
    }

    /// Where the session's context snapshots are published, its own under
    /// [`ContextKey::Main`].
    pub fn context_store(&self) -> &ContextStore {
        &self.context
    }

    pub fn tools_preview(&self) -> &Arc<ToolsPreviewSource> {
        &self.tools_preview
    }

    pub fn remote_cwd(&self) -> Option<String> {
        self.remote_workspace
            .as_ref()
            .and_then(|state| state.lock().ok().map(|state| state.cwd.clone()))
    }
    pub fn remote_workspace_session(&self) -> Option<WorkspaceSession> {
        self.remote_workspace
            .as_ref()
            .and_then(|state| state.lock().ok().map(|state| state.session.clone()))
    }

    /// Moves the session onto `model` and fits its reasoning to it. The pick joins the recent
    /// models, and a prompted run on the model it replaces takes it at its next request.
    pub fn set_model(
        &self,
        model: Model,
    ) -> impl Future<Output = Result<SessionModel, AgentError>> + Send + 'static + use<> {
        let route = self.model_route.clone();
        let model_tx = self.model_tx.clone();
        let cache_warmer = self.shares.cache_warmer.clone();
        let news = self.selection_news();
        let state_dir = self.state_dir.clone();
        let main = self.main_switch();
        async move {
            let model = match &route {
                Some(route) => route.set(model).await?,
                None => model,
            };
            model_tx
                .send(model.clone())
                .map_err(|_| AgentError::Channel)?;
            cache_warmer.stop(WarmStop::PrefixChanged);
            let spec = model.spec();
            let recent = spec.clone();
            smol::spawn(smol::unblock(move || {
                caudra_storage::model::push_recent(&state_dir, &recent);
            }))
            .detach();
            let before = news.selection();
            let (selected, replaced, thinking) = {
                let mut selected = news.choices.selected();
                let replaced = selected.model.spec();
                let thinking = selected.reasoning.thinking.clone();
                selected.reasoning.fit(&model);
                selected.model = model;
                let refitted = selected.reasoning.thinking != thinking;
                (
                    selected.session_model(),
                    replaced,
                    refitted.then(|| selected.reasoning.thinking.clone()),
                )
            };
            news.announce_change(&before);
            if main.takes(&replaced) {
                match news.choices.models.change(Some(spec), None).await {
                    Ok(change) => main.request(SettingsChange { thinking, ..change }),
                    Err(error) => warn!(%error, "the running prompt keeps its model"),
                }
            }
            Ok(selected)
        }
    }

    fn main_switch(&self) -> MainSwitch {
        MainSwitch {
            cancels: Arc::clone(&self.cancels),
            effective: Arc::clone(&self.shares.effective_model_slot),
            mode_route: Arc::clone(&self.mode_route),
        }
    }

    fn selection_news(&self) -> SelectionNews {
        SelectionNews {
            events: self.host_events.clone(),
            choices: self.choices.clone(),
            route: Arc::clone(&self.mode_route),
        }
    }

    /// Moves the session onto the model `spec` names, as its policy allows.
    pub fn select_model(
        &self,
        spec: &str,
    ) -> impl Future<Output = Result<SessionModel, String>> + Send + 'static + use<> {
        let setting = self
            .choices
            .models
            .resolve(spec)
            .map(|model| self.set_model(model));
        async move { setting?.await.map_err(|error| error.user_message()) }
    }

    pub fn select_thinking(&self, input: &str) -> Result<ThinkingConfig, String> {
        let news = self.selection_news();
        let before = news.selection();
        let thinking = {
            let mut selected = self.choices.selected();
            let Selected { model, reasoning } = &mut *selected;
            reasoning.select_thinking(model, input)?;
            reasoning.thinking.clone()
        };
        news.announce_change(&before);
        Ok(thinking)
    }

    pub fn select_fast(&self, fast: bool) -> Result<(), String> {
        let news = self.selection_news();
        let before = news.selection();
        {
            let mut selected = self.choices.selected();
            let Selected { model, reasoning } = &mut *selected;
            reasoning.select_fast(model, fast)?;
        }
        news.announce_change(&before);
        Ok(())
    }

    pub fn session_model(&self) -> SessionModel {
        self.choices.selected().session_model()
    }

    /// Puts what a client that holds the model slot picked in force as it stands: the client
    /// already fitted it, and the slot already routes it.
    pub fn commit_selection(
        &self,
        SessionModel {
            model,
            thinking,
            fast,
        }: SessionModel,
    ) {
        let news = self.selection_news();
        let before = news.selection();
        *self.choices.selected() = Selected {
            model,
            reasoning: Reasoning { thinking, fast },
        };
        news.announce_change(&before);
    }

    /// The agent mode `mode` runs in, planning in the plan the session has or
    /// a new one, selected as [`Self::set_mode`] selects it. Without
    /// `permission_mode`, the session keeps the one it has.
    pub fn select_mode(
        &self,
        mode: StoredMode,
        permission_mode: Option<PermissionMode>,
    ) -> impl Future<Output = Result<AgentMode, String>> + Send + 'static + use<> {
        let route = Arc::clone(&self.mode_route);
        let store = self.store.clone();
        let choices = self.choices.clone();
        let state_dir = self.state_dir.clone();
        let workspace = self.remote_workspace_session();
        let session_id = self.session_id.to_string();
        let selecting = self.mode_selector();
        async move {
            let plan = match route
                .mode
                .load()
                .as_deref()
                .and_then(AgentMode::plan_target)
            {
                Some(plan) => Some(plan),
                None => stored_plan(&store).await,
            };
            let place = PlanPlace {
                cwd: &choices.cwd,
                state_dir: &state_dir,
                remote: workspace.as_ref().zip(choices.documents.as_deref()),
                session_id: &session_id,
            };
            let agent_mode = place.mode(mode, plan.as_ref())?;
            selecting
                .select(agent_mode.clone(), permission_mode)
                .await?;
            Ok(agent_mode)
        }
    }

    /// Selects the mode the next run starts in. It never cancels a run: one
    /// running finishes in the mode it started in, and the change is adopted
    /// once it ends. Idle, it is adopted before this returns.
    pub async fn set_mode(
        &self,
        mode: AgentMode,
        permission_mode: PermissionMode,
    ) -> Result<(), String> {
        self.mode_selector()
            .select(mode, Some(permission_mode))
            .await
    }

    fn mode_selector(&self) -> ModeSelector {
        ModeSelector {
            news: self.selection_news(),
            cancels: Arc::clone(&self.cancels),
            permissions: Arc::clone(&self.permissions),
            work: self.work.clone(),
        }
    }

    /// The host's only explicit stop: it holds every automation of the session until the next
    /// prompt, idle or not, before it stops the session's work.
    pub async fn interrupt(&self) -> Result<(), String> {
        if let Some(automations) = self.automations.current() {
            automations.signal(SessionSignal::Pause {
                by: PauseSource::Sdk,
            });
        }
        self.end_autopilot(AutopilotStopper::Interrupt);
        self.cancels.bump_epoch();
        let _admission = self.mode_route.admission.lock().await;
        if self.cancels.current().is_some() {
            self.queue.call_off();
        }
        self.cancels.cancel_running();
        let _turn = self.mode_route.turn.lock().await;
        drain_work(self.background.as_ref(), self.workflow().as_ref()).await
    }

    /// Cancels the run `target` names, or one not started yet; either stops
    /// the session's deferred work once it ends. Idle, it stops that work now.
    /// A run that already ended is left alone. What was queued behind the run
    /// waits on for the next one.
    pub fn cancel_run(&self, target: CancelTarget) -> CancelOutcome {
        let outcome =
            cancel_session_run(&self.cancels, self.shares.peer.current().as_ref(), target);
        if outcome == CancelOutcome::Idle {
            let _ = self.stop_work();
        }
        outcome
    }

    /// Answers at once, unless the runtime still has to save the retarget.
    fn switch_task<T: Send + 'static>(
        &self,
        task_id: String,
        change: SettingsChange,
        reply: ControlReply<T>,
        answer: fn(TaskSwitched) -> T,
    ) {
        let switch = self.task_switch();
        let switched = match switch.apply(&task_id, change) {
            Ok(switched) => switched,
            Err(error) => return reply.send(Err(error)),
        };
        match switch.unsaved(&switched).cloned() {
            Some(spec) => smol::spawn(async move {
                let saved = switch.save(task_id, spec).await;
                reply.send(saved.map(|()| answer(switched)));
            })
            .detach(),
            None => reply.send(Ok(answer(switched))),
        }
    }

    fn task_switch(&self) -> TaskSwitch {
        TaskSwitch {
            conversations: Arc::clone(&self.task_conversations),
            history: self.shares.subagent_history.clone(),
            store: self.store.clone(),
            persistence: self.persistence,
        }
    }

    /// The main conversation, or the running task `task_id` names.
    fn conversation(&self, task_id: Option<String>) -> Result<ConversationControl, ControlError> {
        match task_id {
            None => Ok(self.cancels.control().clone()),
            Some(task_id) => self
                .task_conversations
                .get(&task_id)
                .ok_or_else(|| ControlError::Failed(format!("{TASK_NOT_RUNNING}: {task_id}"))),
        }
    }

    /// A stop already waiting covers this one.
    fn stop_work(&self) -> Result<(), ControlError> {
        match self.cancel_tx.try_send(()) {
            Err(TrySendError::Disconnected(())) => Err(ControlError::Closed),
            Ok(()) | Err(TrySendError::Full(())) => Ok(()),
        }
    }

    /// Admits a goal as the TUI does. Idle, its kickoff is the prompt the session starts next.
    /// Busy, the goal is set at once and its kickoff waits, unqueued, for the work in hand to
    /// settle. Admissions take turns under the queue's dispatch lock, so of two at once the
    /// later replaces the earlier and waits behind its run. It is refused, as the TUI refuses
    /// it, while the front end refuses submissions or runs, and while a Plan goal would follow
    /// work running outside Plan, which the TUI asks a person about.
    fn admit_goal(&self, condition: &str) -> GoalAdmission {
        let sender = self.queue.sender();
        let dispatch = sender.lock_dispatch();
        if sender.controller_paused() {
            return GoalAdmission::Refused(QueueRefusal::Held);
        }
        if let Some(refusal) = self
            .submission_refusal
            .as_ref()
            .and_then(|refusal| refusal())
            .or_else(|| self.run_gate.as_deref().and_then(RunGate::admission_error))
        {
            return GoalAdmission::Refused(QueueRefusal::AdmissionBlocked(refusal.into()));
        }
        let workflow = self.workflow();
        let busy = self.cancels.current().is_some()
            || sender.is_processing()
            || SessionWork::capture(
                self.background.as_ref(),
                workflow.as_ref(),
                self.subagent_cancels.active_count(),
            )
            .pending();
        if busy && self.plans_after_other_work() {
            return GoalAdmission::Refused(QueueRefusal::PlanChoice);
        }
        let deferred = busy || !sender.is_empty();
        // Idle under the dispatch lock, the loop's next run takes this id: an ended run retires
        // below its successor before the queue lets go of it, and the queue claims under this lock.
        let next_run = self.cancels.min_run_id();
        // The TUI's refusal while a cancel has yet to land: the kickoff would start cancelled.
        if !deferred && self.cancels.cancel_waits(next_run) {
            return GoalAdmission::Refused(QueueRefusal::Busy);
        }
        let Ok(admitted) =
            goal_admission::admit(&self.goal, self.autopilot.as_ref(), condition, deferred)
        else {
            return GoalAdmission::Refused(QueueRefusal::AdmissionBlocked(
                GOAL_SUBMISSION_ERR.into(),
            ));
        };
        announce_goal(&self.host_events, Some(&admitted));
        let admission = if deferred {
            self.goal_deferral.wake();
            GoalAdmission::Pending
        } else {
            match self.queue.prompt(goal_kickoff_input(condition)) {
                Ok(_) => GoalAdmission::Started { run_id: next_run },
                Err(_) => GoalAdmission::Refused(QueueRefusal::Closed),
            }
        };
        drop(dispatch);
        self.write_goal_log();
        admission
    }

    /// Whether the session's next prompted run plans while the run in hand does not.
    fn plans_after_other_work(&self) -> bool {
        self.mode_route
            .mode
            .load()
            .as_deref()
            .is_some_and(AgentMode::is_planning)
            && !self.shares.execution_mode.load().is_planning()
    }

    /// Engages the session's autopilot, owning the active goal when the caller set it.
    /// Already engaged, it only takes such a goal on, and announces nothing.
    pub fn engage_autopilot(&self, owns_goal: bool) {
        let goal = self.goal.snapshot().map(|goal| goal.condition.to_string());
        if let Some(engaged) = self
            .autopilot
            .as_ref()
            .and_then(|autopilot| autopilot.engage(owns_goal, goal))
        {
            announce_host(&self.host_events, engaged);
            if let Some(check) = &self.autopilot_check {
                check.spawn();
            }
        }
    }

    /// Queues the goal log rows a goal the host set or cleared owes, so they land without
    /// waiting for the session's next event or save. It never waits: while another holds the
    /// record, the rows wait in the goal for [`Self::written`] or the next save, and a client
    /// that writes the record takes them itself. A read of the log awaits [`Self::written`].
    pub fn write_goal_log(&self) {
        if let Some(store) = self.unlogged_goal_store().and_then(|store| store.upgrade())
            && let Some(mut store) = store.try_lock()
            && let Some(store) = &mut *store
        {
            store.write_goal_log();
        }
    }

    /// The record the goal owes log rows to, unless its client writes them.
    fn unlogged_goal_store(&self) -> Option<Weak<Mutex<Option<SessionStore>>>> {
        (self.persistence == Duty::Runtime && self.goal.has_unlogged()).then(|| self.store.clone())
    }

    /// Answers once every row the session queued so far is written, the goal's own included, so
    /// a read of its logs that follows sees what its events recorded.
    pub fn written(&self) -> impl Future<Output = ()> + Send + 'static + use<> {
        let store = self.unlogged_goal_store();
        let writer = self.writer.clone();
        async move {
            if let Some(store) = store.and_then(|store| store.upgrade())
                && let Some(store) = &mut *store.lock().await
            {
                store.write_goal_log();
            }
            if let Some(writer) = writer.upgrade()
                && let Err(error) = acknowledged(writer.flushed()).await
            {
                warn!(%error, "session rows may not be written");
            }
        }
    }

    /// Names the session `title`, its whitespace collapsed, as its user does, so a title the
    /// model proposes later never replaces it, and saves it at once.
    pub fn set_title(
        &self,
        title: String,
    ) -> impl Future<Output = Result<(), TitleError>> + Send + 'static + use<> {
        let titled = user_title(&title);
        let store = self.store.clone();
        let events = self.host_events.clone();
        async move {
            let title = titled?;
            let store = store.upgrade().ok_or(TitleError::Ended)?;
            let mut store = store.lock().await;
            let store = store.as_mut().ok_or(TitleError::Unstored)?;
            store.session.set_title(title);
            store.barrier().acked().await?;
            let title = store.session.title.clone();
            announce_host(&events, SessionStateChange::Title { title });
            Ok(())
        }
    }

    /// [`Self::set_title`] for a session whose client writes its record, and so stores the
    /// title itself: answers and announces at once, never waiting on the record or a save.
    fn name_for_client(&self, title: &str) -> Result<(), TitleError> {
        let title = user_title(title)?;
        if self.store.strong_count() == 0 {
            return Err(TitleError::Ended);
        }
        announce_host(&self.host_events, SessionStateChange::Title { title });
        Ok(())
    }

    /// Keeps `state` in every save of the session's record from now on, and resolves once a
    /// save holding it is stored.
    pub fn save_client_state(
        &self,
        state: ClientState,
    ) -> impl Future<Output = Result<(), ControlError>> + Send + 'static + use<> {
        let swapped = self.shares.swaps.ledger.caught_up();
        let saving = self.save_with(move |store| store.client = Some(state));
        async move {
            swapped.await;
            saving.await
        }
    }

    /// Applies `change` to the session's record and resolves once a save holding it, and what
    /// the runtime keeps in its meta, is stored.
    fn save_with<Change: FnOnce(&mut SessionStore) + Send + 'static>(
        &self,
        change: Change,
    ) -> impl Future<Output = Result<(), ControlError>> + Send + 'static + use<Change> {
        let store = self.store.clone();
        async move {
            let store = store.upgrade().ok_or(ControlError::Closed)?;
            let mut store = store.lock().await;
            let store = store.as_mut().ok_or(ControlError::Closed)?;
            change(store);
            store
                .barrier()
                .acked()
                .await
                .map_err(|error| ControlError::Failed(format!("{PERSIST_FAILED}: {error}")))
        }
    }

    /// Forks the conversation as the session holds it, whole or as far as
    /// the prompt committed as `before`, into the session `into` names, else
    /// a new one under a lease of its own, as the TUI forks. A fork while a run
    /// goes leaves that run behind and drafts the prompt that started it. What
    /// the session queued to storage is stored first, unless its client stores
    /// the record. The fork keeps the session's mode, profile, plan and
    /// permission mode, and its directory and workspace unless `into` places
    /// it elsewhere.
    pub fn fork(
        &self,
        before: Option<CaudraId>,
        into: Option<Box<ForkInto>>,
    ) -> impl Future<Output = Result<ForkedSession, ControlError>> + Send + 'static + use<> {
        let store = self.store.clone();
        let persistence = self.persistence;
        let fork = ForkRequest {
            before,
            into,
            permission_mode: self.permissions.mode(),
            running: self
                .cancels
                .current()
                .and_then(|_| running_prompt(&self.shares.history.load().messages)),
            mode: self.mode_route.mode.load_full(),
            documents: self
                .choices
                .documents
                .clone()
                .zip(self.remote_workspace_session()),
        };
        async move {
            let store = store.upgrade().ok_or(ControlError::Closed)?;
            let (dir, source, saved) = {
                let mut store = store.lock().await;
                let store = store
                    .as_mut()
                    .ok_or_else(|| ControlError::Failed(PERSIST_UNAVAILABLE.into()))?;
                let saved = (persistence == Duty::Runtime).then(|| store.barrier());
                (store.dir.clone(), store.session.clone(), saved)
            };
            if let Some(saved) = saved {
                saved
                    .acked()
                    .await
                    .map_err(|error| ControlError::Failed(error.to_string()))?;
            }
            smol::unblock(move || fork_session(&dir, &source, fork)).await
        }
    }

    /// Sends a user's `message` to the task `task_id`, which reads it as its
    /// user's: a running task at its next step, or with `interrupt` its
    /// current turn stops and the next runs on it. A failed task the main
    /// chat started in the background continues on it instead. The
    /// session's observers see it waiting, as they see the model's.
    pub fn guide_task(
        &self,
        task_id: String,
        message: QueuedMessage,
        interrupt: bool,
    ) -> impl Future<Output = Result<TaskGuideReceipt, GuideError>> + Send + 'static + use<> {
        let guided = self.start_guide(task_id, message, interrupt);
        async move {
            match guided {
                Guided::Answered(result) => result,
                Guided::Stored(lookup) => lookup.await,
            }
        }
    }

    /// Answers at once from what the session holds in memory, without a
    /// lock held across an await or a read of storage; only a task the
    /// session no longer holds is looked up in storage.
    fn start_guide(&self, task_id: String, message: QueuedMessage, interrupt: bool) -> Guided {
        if let Err(error) = message.check_guidance() {
            return Guided::Answered(Err(error));
        }
        let QueuedMessage {
            text,
            images,
            mentions,
            commits,
            ..
        } = message;
        let attachments = GuidanceAttachments {
            images,
            mentions,
            commits,
        };
        let hand_back = self.persistence == Duty::Runtime;
        if let Some(tasks) = &self.background
            && let Some(steered) =
                tasks.steer(&task_id, &text, attachments.clone(), interrupt, hand_back)
        {
            return Guided::Answered(
                steered
                    .map(|(card, queued)| {
                        self.announce_guidance(&card.task_id, queued, &text, interrupt);
                        TaskGuideReceipt::from(card)
                    })
                    .map_err(GuideError::Refused),
            );
        }
        let settled = self.background.as_ref().and_then(|tasks| {
            tasks
                .continuable(&task_id)
                .or_else(|| tasks.resident_status(&task_id))
        });
        if let Some(card) = &settled {
            if !interrupt
                && attachments.is_empty()
                && let Some(tasks) = &self.background
                && let Some(host) = &self.shares.task_host
                && tasks.can_resume_failed(card)
            {
                return Guided::Answered(Ok(self.continue_task(tasks, host, card.clone(), text)));
            }
        } else if let Some(steer) = self.task_conversations.steer(&task_id) {
            let input = self.live_guidance(text.clone(), attachments);
            let queued = match interrupt {
                true => steer.replace(input),
                false => Replacement {
                    id: steer.push(input),
                    superseded: None,
                },
            };
            self.announce_guidance(&task_id, queued, &text, interrupt);
            return Guided::Answered(Ok(TaskGuideReceipt {
                task_id,
                state: TaskGuideState::LiveSubagent,
            }));
        }
        // A client that writes the record holds no more of its tasks than the session does.
        if self.persistence == Duty::Client {
            return Guided::Answered(Err(match settled {
                Some(_) => GuideError::Refused(TASK_NOT_RUNNING.into()),
                None => GuideError::UnknownTask(task_id),
            }));
        }
        let background = self.background.clone();
        let events = self.host_events.clone();
        Guided::Stored(Box::pin(async move {
            let tasks = background.ok_or_else(|| GuideError::UnknownTask(task_id.clone()))?;
            tasks
                .status_async(&task_id)
                .await
                .map_err(|_| GuideError::UnknownTask(task_id.clone()))?;
            let (card, queued) = tasks
                .guide(
                    &task_id,
                    &text,
                    attachments,
                    interrupt,
                    GuidanceOrigin::User,
                )
                .await
                .map_err(GuideError::Refused)?;
            announce_host(
                &events,
                guidance_queued(
                    card.task_id.clone(),
                    queued,
                    &text,
                    interrupt,
                    GuidanceOrigin::User,
                ),
            );
            Ok(TaskGuideReceipt::from(card))
        }))
    }

    fn announce_guidance(&self, task_id: &str, queued: Replacement, text: &str, interrupt: bool) {
        announce_host(
            &self.host_events,
            guidance_queued(
                task_id.to_owned(),
                queued,
                text,
                interrupt,
                GuidanceOrigin::User,
            ),
        );
    }

    /// What a live subagent the session holds no task record of reads for a
    /// user's guidance: the turn the session's own selection would run.
    fn live_guidance(&self, message: String, attachments: GuidanceAttachments) -> AgentInput {
        let selected = lock_selected(&self.choices.selected);
        AgentInput {
            message,
            mode: AgentMode::Build,
            plan: self.prompted_plan.load_full().map(|plan| (*plan).clone()),
            images: attachments.images,
            documents: Vec::new(),
            mentions: attachments.mentions,
            commits: attachments.commits,
            preamble: Vec::new(),
            thinking: selected.reasoning.thinking.clone(),
            fast: selected.reasoning.fast,
            prompt: None,
            resume: false,
            message_id: None,
        }
    }

    /// Admits `prompt` as the failed task's next turn off the caller's
    /// thread, answering at once with the call the continued run starts
    /// under and the outcome of its admission.
    fn continue_task(
        &self,
        tasks: &BackgroundTasks,
        host: &Arc<WorkflowHostContext>,
        expected: TaskCard,
        prompt: String,
    ) -> TaskGuideReceipt {
        let call_id = CaudraId::generate().to_string();
        let (sender, outcome) = ContinuationOutcome::channel();
        let options = {
            let selected = lock_selected(&self.choices.selected);
            RequestOptions {
                thinking: selected.reasoning.thinking.clone(),
                fast: selected.reasoning.fast,
                ..RequestOptions::default()
            }
        };
        let plan = self.prompted_plan.load_full().map(|plan| (*plan).clone());
        let (tasks, host, workflow) = (tasks.clone(), Arc::clone(host), self.workflow());
        let events = self.host_events.upgrade();
        let task_id = expected.task_id.clone();
        let request_id = call_id.clone();
        smol::spawn(async move {
            let continued = async {
                let events = events.ok_or(TASK_UNAVAILABLE)?;
                let (_trigger, cancel) = CancelToken::new();
                let events = EventSender::new(events, BACKGROUND_EVENT_RUN_ID);
                let mut ctx =
                    task_context(&host, workflow.as_ref(), cancel, events, &request_id).await?;
                ctx.plan = plan;
                ctx.opts = options;
                ctx.jobs = Some(tasks.main_scope());
                tasks
                    .resume_failed(&ctx, &expected, request_id, prompt)
                    .await
            };
            let _ = sender.send(continued.await);
        })
        .detach();
        TaskGuideReceipt {
            task_id,
            state: TaskGuideState::Continuing { call_id, outcome },
        }
    }

    /// Whether there was an engagement to end.
    pub fn end_autopilot(&self, by: AutopilotStopper) -> bool {
        let ended = self
            .autopilot
            .as_ref()
            .and_then(|autopilot| autopilot.end(AutopilotEnd::Stopped { by }));
        let was_engaged = ended.is_some();
        if let Some(ended) = ended {
            announce_host(&self.host_events, ended);
        }
        was_engaged
    }

    pub async fn change_remote_directory(&self, path: &str) -> Result<String, String> {
        let state = self
            .remote_workspace
            .as_ref()
            .ok_or_else(|| "cd: remote workspace is unavailable".to_owned())?;
        let (workspace, stored_binding, features) = {
            let state = state
                .lock()
                .map_err(|_| "cd: remote workspace state is unavailable".to_owned())?;
            (state.session.clone(), state.binding.clone(), state.features)
        };
        let path = DirectoryNavigation::new(path)
            .map_err(|_| "cd: invalid remote workspace path".to_owned())?;
        let service = workspace
            .workspace()
            .services()
            .read
            .as_ref()
            .ok_or_else(|| "cd: remote directory resolution is unavailable".to_owned())?;
        let resolved = service
            .navigate_directory(workspace.binding(), workspace.cursor(), &path)
            .await
            .map_err(|_| "cd: remote directory could not be resolved".to_owned())?;
        let cwd = resolved
            .resource
            .path
            .as_ref()
            .map(ToString::to_string)
            .ok_or_else(|| "cd: remote directory response is invalid".to_owned())?;
        let workspace = workspace
            .with_cursor(resolved)
            .map_err(|_| "cd: remote directory response is invalid or stale".to_owned())?;
        let binding = stored_binding
            .with_cursor(workspace.cursor().clone())
            .map_err(|_| "cd: remote workspace identity changed".to_owned())?;
        let context =
            match crate::remote_project_context::load_remote_project_context(&workspace, features)
                .await
            {
                Ok(context) => context,
                Err(_) => {
                    return Err("cd: remote project context could not be refreshed".to_owned());
                }
            };
        let (reply, response) = ControlReply::channel();
        self.request(
            SessionCommand::Transition {
                transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Remote {
                    previous: stored_binding
                        .cursor()
                        .ok_or("cd: remote cursor is unavailable")?
                        .clone(),
                    change: Box::new(RemoteDirectoryChange {
                        workspace,
                        binding,
                        context,
                        display_path: cwd.clone(),
                    }),
                })),
                reply,
            }
            .into(),
        )
        .map_err(|error| error.to_string())?;
        response
            .recv_async()
            .await
            .map_err(|_| "cd: session is no longer running".to_owned())?
            .map_err(|error| error.to_string())?;
        Ok(cwd)
    }

    /// Takes the conversation back to before the prompt committed as
    /// `message`, or the last one the user wrote when it is `None`, handing
    /// that prompt back. Refused as busy while a run is going, and while
    /// prompts wait to run. One asked between runs that a prompt overtakes is
    /// answered once that run ends.
    pub fn rewind(
        &self,
        message: Option<CaudraId>,
    ) -> impl Future<Output = Result<BeforePrompt, RewindError>> + Send + 'static + use<> {
        let transitions = self.transition_tx.clone();
        let busy = self.cancels.current().is_some();
        let guard = self.restore_guard.clone();
        async move {
            if busy {
                return Err(RewindError::Busy);
            }
            let _siblings = hold_siblings(guard.as_deref()).await?;
            let (response, received) = flume::bounded(1);
            transitions
                .send_async(TransitionRequest::Rewind { message, response })
                .await
                .map_err(|_| RewindError::Ended)?;
            received
                .recv_async()
                .await
                .map_err(|_| RewindError::Ended)?
        }
    }

    /// Reverts the session to an item, or undoes its pending revert, refused as
    /// [`Self::rewind`] is.
    fn restore(
        &self,
        action: RevertAction,
    ) -> impl Future<Output = Result<RestoreOutcome, RewindError>> + Send + 'static + use<> {
        let transitions = self.transition_tx.clone();
        let busy = self.cancels.current().is_some();
        let guard = self.restore_guard.clone();
        async move {
            if busy {
                return Err(RewindError::Busy);
            }
            let _siblings = hold_siblings(guard.as_deref()).await?;
            let (response, received) = flume::bounded(1);
            transitions
                .send_async(TransitionRequest::Revert { action, response })
                .await
                .map_err(|_| RewindError::Ended)?;
            received
                .recv_async()
                .await
                .map_err(|_| RewindError::Ended)?
        }
    }

    /// Holds the session still while a session sharing its workspace restores: no queued turn
    /// and no run nobody prompted starts until the hold drops. `None` while the session works
    /// or has prompts waiting, as the TUI refuses a restore beside a tab that is not quiet.
    pub fn hold_for_sibling_restore(&self) -> Option<TurnHold> {
        let hold = TurnHold::new(&self.queue);
        let sender = self.queue.sender();
        let workflow = self.workflow();
        let works = self.cancels.current().is_some()
            || sender.is_processing()
            || !sender.is_empty()
            || SessionWork::capture(
                self.background.as_ref(),
                workflow.as_ref(),
                self.subagent_cancels.active_count(),
            )
            .pending();
        (!works).then_some(hold)
    }

    pub async fn remote_control(&self, args: &str) -> Result<String, String> {
        let workspace = self
            .remote_workspace_session()
            .ok_or_else(|| "Remote workspace control is unavailable".to_owned())?;
        caudra_workspace::execute_workspace_control(&workspace, args).await
    }
}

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

/// Hands the tab that asked for a restore what it left, before the restore answers.
fn report_restore(reports: Option<&Sender<RestoreReport>>, report: RestoreReport) {
    if let Some(reports) = reports {
        let _ = reports.send(report);
    }
}

/// A revert, unrevert or rewind as a control answers it: refused as busy, as the TUI refuses one
/// while a run goes.
fn restored(result: Result<RestoreOutcome, RewindError>) -> Result<RestoreOutcome, ControlError> {
    match result {
        Err(RewindError::Busy) => Ok(RestoreOutcome::Refused(RestoreRefusal::Busy)),
        result => result.map_err(ControlError::Rewind),
    }
}

/// The prompt that started the run going on `items`, the session's live conversation, as
/// the TUI finds it.
fn running_prompt(items: &[HistoryItem]) -> Option<BeforePrompt> {
    let started = items.iter().rev().find(|item| {
        matches!(
            item.kind,
            HistoryItemKind::User {
                origin: UserOrigin::Turn | UserOrigin::Observation,
                ..
            }
        )
    })?;
    before_prompt(items, started.group_id)
}

/// What [`InteractiveHandle::fork`] read of the session for [`fork_session`].
struct ForkRequest {
    before: Option<CaudraId>,
    into: Option<Box<ForkInto>>,
    permission_mode: PermissionMode,
    /// The prompt of the run going when the fork was asked.
    running: Option<BeforePrompt>,
    /// The mode the session's next prompted run starts in.
    mode: Option<Arc<AgentMode>>,
    /// Where the session's remote plan lives.
    documents: Option<(Arc<LocalDocumentStore>, WorkspaceSession)>,
}

/// Writes the fork [`InteractiveHandle::fork`] describes and reads it back.
fn fork_session(
    dir: &StateDir,
    source: &StoredSession,
    request: ForkRequest,
) -> Result<ForkedSession, ControlError> {
    let failed = |error: &dyn Display| ControlError::Failed(error.to_string());
    let unknown = |error| match error {
        SessionForkError::UnknownPrompt(message) => {
            ControlError::Rewind(RewindError::UnknownPrompt(message))
        }
        error => failed(&error),
    };
    let ForkRequest {
        before,
        into,
        permission_mode,
        running,
        mode,
        documents,
    } = request;
    let (before, prompt) = match (before, running) {
        (Some(message), _) => (
            Some(message),
            Some(stored_prompt(source, message).map_err(unknown)?),
        ),
        (None, Some(running)) => (
            stored_prompt(source, running.message)
                .is_ok()
                .then_some(running.message),
            Some(running),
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
        Some(copy) => match copy_plan(dir, source, fork.id(), copy, documents) {
            Ok(plan) => (Some(plan), None),
            Err(error) => (None, Some(format!("{PLAN_COPY_FAILED}: {error}"))),
        },
        None => (None, None),
    };
    let draft = prompt.map(|prompt| ForkDraft {
        text: prompt.text,
        images: prompt.images,
    });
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
        },
        ..ForkTarget::placed(&fork, source, place.as_ref(), Some(permission_mode))
    };
    match before {
        Some(message) => fork_stored_session_before(dir, source, target, message),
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
/// and sets up from its params and its record.
fn session_permissions(
    params: &mut InteractiveParams,
    store: &mut SessionStore,
    autopilot: Option<&AutopilotHandle>,
) -> Result<Arc<PermissionManager>, InteractiveStartError> {
    if let Some(permissions) = &params.tab.permissions {
        return Ok(Arc::clone(permissions));
    }
    let decisions = match params.tab.decisions.clone() {
        Some(decisions) => Some(decisions),
        None => initialize_decisions(&params.decisions_config, &store.dir)?,
    };
    let permissions = Arc::new(PermissionManager::new_persistent_in(
        params.permissions_config.clone(),
        params.initial_wd.clone(),
        Arc::clone(&params.plugin_rules),
        store.dir.clone(),
    ));
    if let Some(mode) = params.seed_permission_mode.take() {
        permissions.set_seed_mode(mode);
    }
    permissions.set_decisions(decisions.map(|service| service.for_session(store.session.id)));
    permissions.set_autopilot(autopilot.cloned());
    permissions
        .replace_remote_permission_asset(
            params
                .remote_project_context
                .as_ref()
                .and_then(|context| context.permissions()),
        )
        .map_err(|error| {
            InteractiveStartError(format!("Remote permission policy unavailable: {error}"))
        })?;
    permissions.load_structured_conversation_rules(std::mem::take(
        &mut params.structured_permission_rules,
    ));
    permissions.set_session_mode(params.session_permission_mode.take());
    // A client that keeps the record publishes the conversation's permissions too.
    if params.tab.persistence == Duty::Runtime {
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
    }
    Ok(permissions)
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
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_provider(&mut self, provider: Arc<dyn Provider>) {
        self.provider = provider;
    }
}

/// The process's cross-session messaging for the sessions it runs here: `None` while the
/// experiment is off, or where messaging cannot start, which the log says.
pub fn messaging_host(
    features: FeatureFlags,
    messaging: &MessagingConfig,
) -> Option<Arc<PeerHost>> {
    PeerHost::start(features, messaging)
        .inspect_err(|error| warn!(%error, "cross-session messaging unavailable"))
        .ok()
        .flatten()
        .map(Arc::new)
}

/// Whether the session takes part in cross-session messaging: the experiment is on, the
/// process messages, and the session works here, as only a local main run reaches its peers.
fn messaging_eligible(params: &InteractiveParams) -> bool {
    params
        .config
        .features
        .enabled(Feature::CrossSessionMessaging)
        && params
            .peer_host
            .as_ref()
            .is_some_and(|host| host.messaging())
        && params.workspace_session.is_none()
        && params.host_cwd.is_none()
}

pub async fn prepare_interactive(
    mut params: InteractiveParams,
) -> Result<PreparedInteractive, InteractiveStartError> {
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
    if params.remote_environment.is_some() != params.workspace_session.is_some() {
        return Err(InteractiveStartError(
            "remote workspace and environment must be supplied together".into(),
        ));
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
    let reconciles = params.prepared_session.is_none() || params.tab.persistence == Duty::Runtime;
    let mut store = if let Some(handed) = params.prepared_session.take() {
        prepared_store(&params, handed)?
    } else if let Some(workspace) = params.workspace_session.clone() {
        let dir = StateDir::resolve().map_err(|error| InteractiveStartError(error.to_string()))?;
        params
            .session_lease
            .validate(&dir, session_id)
            .map_err(|error| InteractiveStartError(error.to_string()))?;
        let (mut session, cursor) = match crate::load_stored_session_with_cursor(session_id, &dir) {
            Ok((session, cursor)) => (session, Some(cursor)),
            Err(caudra_storage::sessions::SessionError::Storage(
                caudra_storage::StorageError::NotFound(_),
            )) => {
                let binding = params.workspace_binding.clone().ok_or_else(|| {
                    InteractiveStartError("remote workspace binding missing".into())
                })?;
                let mut session =
                    StoredSession::new_with_workspace(&model.spec(), &working_dir, binding);
                session.id = session_id;
                (session, None)
            }
            Err(error) => return Err(InteractiveStartError(error.to_string())),
        };
        StoredWorkspaceBinding::validate_resume_identity(
            session.workspace_binding(),
            params.workspace_binding.as_ref(),
        )
        .map_err(|error| InteractiveStartError(error.to_string()))?;
        let workspace = crate::resume_workspace_session(&mut session, &workspace)
            .await
            .map_err(InteractiveStartError)?;
        params.initial_wd = session.cwd.clone().into();
        if let Some(environment) = &mut params.remote_environment {
            environment.cwd = session.cwd.clone();
        }
        params.remote_project_context = Some(
            crate::remote_project_context::load_remote_project_context(
                &workspace,
                params.config.features,
            )
            .await
            .map_err(|error| InteractiveStartError(error.to_string()))?,
        );
        params.workspace_session = Some(workspace);
        params.workspace_binding = session.workspace_binding().cloned();
        let created = session.persisted_write_version().is_none();
        let store = SessionStore::from_session(
            dir,
            session,
            created,
            Arc::clone(&params.session_lease),
            params.tab.persistence,
        );
        if let Some(cursor) = cursor {
            store.writer.adopt_cursor(cursor);
        }
        store
    } else {
        SessionStore::open(
            session_id,
            &working_dir,
            &model.spec(),
            Arc::clone(&params.session_lease),
            params.workspace_binding.as_ref(),
            params.tab.persistence,
        )
        .map_err(|error| InteractiveStartError(format!("{PERSIST_UNAVAILABLE}: {error}")))?
    };
    store
        .verify_start_version(params.expected_write_version)
        .map_err(|error| {
            InteractiveStartError(format!("Session changed before startup: {error}"))
        })?;
    store.set_system_prompt_profile(params.system_prompt_profile_name.as_deref());
    let open = if reconciles {
        SessionChanges::open
    } else {
        SessionChanges::attach
    };
    let changes = open(
        &mut store.session,
        params.workspace_session.as_ref(),
        &params.change_stores,
        &params.snapshots,
    );
    if reconciles {
        let reconciled = changes
            .reconcile(
                &mut store.session,
                params.workspace_session.as_ref(),
                changes.first,
                &params.snapshots,
            )
            .await;
        for notice in &reconciled.notices {
            warn!(%session_id, notice, "file revert reconciled at start");
        }
        if let Some(reports) = &params.tab.reconcile_reports {
            let meta = &store.session.meta;
            let _ = reports.send(ReconcileReport {
                notices: reconciled.notices,
                pending_revert: meta.pending_revert.clone(),
                unrecorded: meta.unrecorded.clone(),
            });
        }
    }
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

/// The store of the session its front end prepared, under the lease the params hold. Storage
/// is not read, and the workspace is not resumed again.
fn prepared_store(
    params: &InteractiveParams,
    HandedSession { session, storage }: HandedSession,
) -> Result<SessionStore, InteractiveStartError> {
    params
        .session_lease
        .validate(&storage, session.id)
        .map_err(|error| InteractiveStartError(error.to_string()))?;
    let created = session.persisted_write_version().is_none();
    Ok(SessionStore::from_session(
        storage,
        *session,
        created,
        Arc::clone(&params.session_lease),
        params.tab.persistence,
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

/// What the session loop handles next.
enum NextInput {
    Prompt(QueuedPrompts),
    Compact {
        id: QueueItemId,
        message_id: Option<CaudraId>,
        /// The run its client queued it under.
        queued_run: u64,
    },
    /// Every host let go of the session, and nothing it can claim waits.
    Closed,
    Transition(TransitionRequest),
    Stop,
    /// A controller lifted its pause or its turn hold, so what waits on it is weighed again.
    PauseLifted,
    /// A save that failed after a delivery is due another try.
    RetrySave,
    Background,
    Workflow,
    /// A notification asked the session to wake.
    Mailbox,
    /// A peer message or consumer-group work waits for a turn.
    Peer,
    /// The turn a restart cut off, picked back up.
    Resume,
    /// The first run of a goal set while the session was busy, which the queue starts as the
    /// prompt it would have been had the session been idle.
    GoalKickoff,
    GoalCheckin,
    Implement,
    Automation,
    /// A settled session's selection, put in force without a turn.
    Adopt(Box<AgentInput>),
}

impl NextInput {
    /// Whether the session starts this run on its own, with no prompt behind it.
    fn is_automatic(&self) -> bool {
        matches!(
            self,
            Self::Background
                | Self::Workflow
                | Self::Mailbox
                | Self::Peer
                | Self::Resume
                | Self::GoalCheckin
                | Self::Implement
                | Self::Automation
        )
    }

    /// Whether the run stays on the route already in force. Implementing a
    /// plan leaves the planning route behind for a freshly selected one, and
    /// a front end's resume carries on in the cut-off turn's route as the
    /// session's own does.
    fn keeps_route(&self) -> bool {
        match self {
            Self::Prompt(prompts) => prompts.resume_cut_off_work(),
            Self::Implement => false,
            _ => self.is_automatic(),
        }
    }

    /// Whether this may become a run, under the next run id.
    fn starts_run(&self) -> bool {
        !matches!(
            self,
            Self::Stop
                | Self::Closed
                | Self::Transition(_)
                | Self::RetrySave
                | Self::PauseLifted
                | Self::GoalKickoff
                | Self::Adopt(_)
        )
    }

    /// The run id the client queued what the session claimed under: the last prompt's, when
    /// one run takes several.
    fn queued_run(&self) -> Option<u64> {
        match self {
            Self::Prompt(prompts) => Some(prompts.queued_run),
            Self::Compact { queued_run, .. } => Some(*queued_run),
            _ => None,
        }
    }

    /// What the queue let the session take: a compaction alone, or prompts
    /// one run takes in order. A prompt its client already shows runs unannounced when claimed
    /// alone, and never joins a batch.
    fn claimed(claimed: Vec<(QueueItemId, QueueItem)>) -> Self {
        let alone = claimed.len() == 1;
        let mut prompts = QueuedPrompts::default();
        for (id, item) in claimed {
            match item {
                QueueItem::Compact {
                    message_id, run_id, ..
                } => {
                    return Self::Compact {
                        id,
                        message_id,
                        queued_run: run_id,
                    };
                }
                QueueItem::Message {
                    text,
                    input,
                    admission,
                    run_id,
                    displayed,
                    ..
                } => {
                    prompts.queued_run = run_id;
                    prompts.interrupting |= admission == PromptAdmission::Interrupt;
                    if displayed && !alone {
                        continue;
                    }
                    if !displayed {
                        prompts.consumed.push(QueueConsumedItem {
                            id,
                            message_id: input.message_id,
                            text,
                            images: input.images.clone(),
                        });
                    }
                    prompts.inputs.push(*input);
                }
            }
        }
        Self::Prompt(prompts)
    }
}

/// Prompts claimed together, which one run takes in order.
#[derive(Default)]
struct QueuedPrompts {
    inputs: Vec<AgentInput>,
    consumed: Vec<QueueConsumedItem>,
    /// An interrupt took the place of the run before it.
    interrupting: bool,
    queued_run: u64,
}

impl QueuedPrompts {
    /// Whether every prompt carries the reminder of what a restart cut off, as a front end's
    /// resume does.
    fn resume_cut_off_work(&self) -> bool {
        !self.inputs.is_empty()
            && self.inputs.iter().all(|input| {
                input
                    .preamble
                    .iter()
                    .any(|message| message.first_text_content().is_some_and(is_resume_nudge))
            })
    }

    /// Tells the session's hosts the run took these prompts.
    fn announce(self, event_tx: &EventSender) -> Vec<AgentInput> {
        if self.consumed.is_empty() {
            return self.inputs;
        }
        let event = match <[QueueConsumedItem; 1]>::try_from(self.consumed) {
            Ok(
                [
                    QueueConsumedItem {
                        id,
                        message_id,
                        text,
                        images,
                    },
                ],
            ) => AgentEvent::QueueItemConsumed {
                id,
                message_id,
                text,
                images,
            },
            Err(items) => AgentEvent::QueueBatchConsumed { items },
        };
        let _ = event_tx.send(event);
        self.inputs
    }
}

/// A run as the queue sees it, from its start until it ends, whatever ends it.
struct QueuedRun<'a> {
    queue: &'a QueueReceiver,
    generation: u64,
    /// The tag its prompts waited under, which the interrupts its client queues behind it
    /// count from; [`Self::generation`] when no prompt started it.
    queued_as: u64,
    /// Whether the run failed while a controller gated the session's turns, which pauses the
    /// queue as the run ends.
    failed: bool,
}

impl<'a> QueuedRun<'a> {
    /// `next` started under `generation`.
    fn start(queue: &'a QueueReceiver, next: &NextInput, generation: u64) -> Self {
        Self {
            queue,
            generation,
            queued_as: next.queued_run().unwrap_or(generation),
            failed: false,
        }
    }

    /// Steers queued in `mode` reach the run at its boundaries from now on.
    fn steer_in(&self, mode: AgentMode) {
        self.queue.begin_run(self.generation, mode);
    }

    /// Only a controller that gates the session's turns lifts the pause a failure leaves, by
    /// clearing the queue once it saw the error, so the queue pauses only while one does.
    fn fail(&mut self, session_queue: &SessionQueue) {
        self.failed = session_queue.turn_gated();
    }
}

impl Drop for QueuedRun<'_> {
    /// Pauses the queue after a failure that paused it, unless an interrupt queued after the
    /// run waits.
    fn drop(&mut self) {
        self.queue.finish_run(self.queued_as, self.failed);
    }
}

/// Waits for what the queue lets the session start next, for a controller to lift its pause,
/// its turn hold or its hold on runs nobody prompted, for a removal to begin or end its hold,
/// or for every host to let go of the session while nothing it can claim waits. It claims
/// nothing queued below `floor`, and calls `unclaimed` when a `floor` it got found nothing.
async fn next_claim(
    queue: &QueueReceiver,
    session_queue: &SessionQueue,
    closed: &flume::Receiver<()>,
    paused: impl Fn() -> bool,
    automatic_held: impl Fn() -> bool,
    floor: impl Fn() -> Option<u64>,
    unclaimed: impl Fn(),
) -> NextInput {
    let held = || paused() || session_queue.turn_held();
    let held_before = (held(), automatic_held());
    let vacate_steps = session_queue.vacate_steps();
    loop {
        if let Some(input) = queue.claim_adoption() {
            return NextInput::Adopt(Box::new(input));
        }
        if let Some(floor) = floor() {
            let claimed = queue.claim_idle(floor);
            if !claimed.is_empty() {
                session_queue.hold_gated_turn(queue);
                return NextInput::claimed(claimed);
            }
            unclaimed();
        }
        if closed.is_disconnected() {
            return NextInput::Closed;
        }
        if (held_before.0 && !held())
            || (held_before.1 && !automatic_held())
            || session_queue.vacate_steps() != vacate_steps
        {
            return NextInput::PauseLifted;
        }
        futures_lite::future::or(
            async {
                if queue.recv_notify().await.is_err() {
                    futures_lite::future::pending::<()>().await;
                }
            },
            async {
                let _ = closed.recv_async().await;
            },
        )
        .await;
    }
}

async fn spawn_prepared_session(
    prepared: PreparedInteractive,
    background_enabled: bool,
) -> Result<InteractiveHandle, InteractiveStartError> {
    let PreparedInteractive {
        mut params,
        mut items,
        model,
        provider,
        mut store,
        mut changes,
    } = prepared;
    let background_enabled = background_enabled && !params.tab.without_background;
    let session_ref = params.session_id.clone();
    let session_id = session_ref.id();
    let state_dir = store.dir.clone();
    let background = if background_enabled {
        start_background(state_dir.clone(), session_id).await
    } else {
        None
    };
    let mut restored = match &background {
        Some(background) => {
            background
                .take_restored_recovering(&items, &store.subagent_history.snapshot())
                .await
        }
        None => RestoredWork::default(),
    };
    let mut held_wakes = WakeSuppression::restored(&store.session.meta);
    if !restored.recovered.is_empty() && held_wakes.resume_unexplained() {
        info!(%session_id, recovered = ?restored.recovered, "{RECOVERED_WAKES}");
        held_wakes.save(&mut store.session.meta);
    }
    let code_reports = std::mem::take(&mut restored.code_reports);
    let dangling = restart::close_interrupted_items(&mut items, &restored);
    let restored_interruption = RestoredInterruption::new(restored.clone(), dangling.clone());
    let conversation: SharedHistory =
        Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(Vec::new())));
    let (restored_history, mut restore_error) = match History::restored(items) {
        Ok(history) => (history, None),
        Err(error) if params.tab.open_on_restore_error => {
            error!(%error, "failed to restore history");
            (
                History::default(),
                Some(format!("{RESTORE_FAILED}: {error}")),
            )
        }
        Err(error) => return Err(InteractiveStartError(format!("{RESTORE_FAILED}: {error}"))),
    };
    let mut history = restored_history
        .with_archived(store.archived())
        .with_todos(store.todos())
        .with_rewrite_generation(store.session.meta.rewrite_generation)
        .with_mirror(Arc::clone(&conversation));
    let interruption = Interruption::new(
        restored,
        dangling,
        store.session.meta.open_run.as_ref(),
        store.session.updated_at,
    );
    let workflows_available =
        params.workflow_mode.is_some() && params.config.features.enabled(Feature::Workflows);
    let vars = session_vars(&params.initial_wd, params.remote_environment.as_ref());

    let mut code = CodeSession::new(history.as_slice());
    let mcp = params.mcp_handle.clone().map(|h| {
        McpSession::new(h)
            .with_disabled_tools(&params.config.disabled_tools)
            .with_elicitors(params.mcp_elicitors.clone())
            .with_actor_policy(Arc::new(
                params
                    .system_prompt_profile
                    .as_ref()
                    .map(|profile| profile.tools().clone())
                    .unwrap_or_default(),
            ))
    });

    let session_lease = Arc::clone(&params.session_lease);
    let subagent_history = store.subagent_history.clone();
    let goal = store.goal.clone();
    let goal_deferral = Arc::new(GoalDeferral::default());
    let host_goal_deferral = Arc::clone(&goal_deferral);
    #[cfg(any(test, feature = "test-support"))]
    let pick_hold = params.tab.pick_hold.clone().unwrap_or_default();
    #[cfg(test)]
    let host_pick_hold = Arc::clone(&pick_hold);
    let run_end = Arc::new(RunEndHold::default());

    let (run_tx, run_rx) = flume::unbounded();
    let run_starts = params.tab.run_starts.clone();
    let host_run_starts = run_starts.clone();
    let (agent_tx, agent_rx) = flume::unbounded::<Envelope>();
    let host_events = agent_tx.downgrade();
    let (open, closed) = flume::bounded::<()>(0);
    let answers = Arc::new(AnswerBroker::default());
    let answer_rx = Arc::clone(&answers);
    let (cancel_tx, cancel_rx) = flume::bounded::<()>(1);
    let cancels = Arc::new(RunCancels::default());
    let task_conversations = Arc::new(TaskConversations::default());
    let prompted_plan = Arc::new(ArcSwapOption::empty());
    let choices = SessionChoices::new(&params, &model);
    let (model_tx, model_rx) = flume::unbounded::<Model>();
    let (transition_tx, transition_rx) = flume::unbounded::<TransitionRequest>();
    let (workflow_wake_tx, workflow_wake_rx) = flume::bounded::<()>(1);
    let mode_route = Arc::new(InteractiveModeRoute::default());
    let (queue_tx, queue_rx) = queue();
    let generations = Arc::new(QueueGenerations::default());
    let session_queue = SessionQueue::new(queue_tx, Arc::clone(&generations), {
        let route = Arc::clone(&mode_route);
        Arc::new(move || route.mode.load_full().map(|mode| (*mode).clone()))
    });
    session_queue.sender().announce_removals({
        let removals = host_events.clone();
        Arc::new(move |removal: QueueRemoval| {
            announce_host(
                &removals,
                AgentEvent::QueueItemRemoved {
                    id: removal.id,
                    message_id: removal.message_id,
                },
            );
        })
    });
    // A client that writes the session's record saves the queue in it and restores it into its
    // own held lane. Strangler step: RT5-10 deletes the check with [`TabRuntime::persistence`].
    if params.tab.persistence == Duty::Runtime {
        session_queue.restore(&store.session.meta);
    }
    store.queue = Some(session_queue.clone());
    let (limits, autopilot_fallback) = params
        .autopilot
        .take()
        .map(|AutopilotParams { limits, mode, fast }| {
            (limits, (routed_mode(&mode_route, mode), fast))
        })
        .unzip();
    let autopilot = match &params.tab.permissions {
        Some(permissions) => {
            store.autopilot = permissions.autopilot();
            store.autopilot.clone()
        }
        None => limits.map(|limits| store.restore_autopilot(limits)),
    };
    // The mode a goal's check-in starts in once its wait is over, when no
    // prompt set the session's mode since it was resumed.
    let wait_fallback = autopilot_fallback
        .clone()
        .or_else(|| {
            params
                .automations
                .as_ref()
                .filter(|_| params.config.features.enabled(Feature::Automations))
                .map(|automations| {
                    (
                        routed_mode(&mode_route, Arc::clone(&automations.mode)),
                        automations.fast,
                    )
                })
        })
        .or_else(|| {
            params
                .workflow_mode
                .clone()
                .filter(|_| workflows_available)
                .map(|mode| (routed_mode(&mode_route, mode), false))
        });
    let mut automation_launch = params
        .automations
        .take()
        .filter(|_| params.config.features.enabled(Feature::Automations))
        .map(|automation| AutomationLaunch::new(automation, &params));
    let pending_automations = automation_launch.as_mut().map(|launch| {
        PendingAutomations::new(
            launch.take_first(),
            params.initial_wd.clone(),
            &store,
            &mode_route,
            restored_cost(&store.session, &model),
            autopilot.as_ref(),
        )
    });
    let remote_workspace = params
        .workspace_session
        .clone()
        .zip(params.workspace_binding.clone())
        .map(|(session, binding)| {
            Arc::new(StdMutex::new(RemoteWorkspaceState {
                session,
                binding,
                cwd: params.initial_wd.to_string_lossy().into_owned(),
                features: params.config.features,
            }))
        });

    let permissions = session_permissions(&mut params, &mut store, autopilot.as_ref())?;
    // A resumed engagement owes an active goal one check-in, which is autopilot's.
    let mut resumed_checkin =
        autopilot.as_ref().is_some_and(AutopilotHandle::is_engaged) && goal.snapshot().is_some();
    let plan_handoff = Arc::new(PlanHandoff::default());
    let (raw_tx, events, event_rx) = SessionEvents::channel(SessionSnapshot {
        session_id: Some(store.session.id),
        epoch: store.session.meta.rewrite_generation,
        history_revision: store.session.meta.rewrite_generation,
        cwd: Some(params.initial_wd.clone()),
        state: Box::new(SessionState {
            title: Some(store.session.title.clone()).filter(|title| !title.is_empty()),
            selection: choices.selection(None),
            permission_mode: Some(permissions.mode()),
            goal: goal.snapshot().as_ref().map(SessionGoal::from),
            autopilot: autopilot.as_ref().and_then(AutopilotHandle::engagement),
            plan: None,
            pending_asks: Vec::new(),
        }),
        ..SessionSnapshot::default()
    });
    events.list_queue(session_queue.clone());
    events.observe_with({
        let task_conversations = Arc::clone(&task_conversations);
        Arc::new(move |envelope| task_conversations.observe(envelope))
    });
    #[cfg(test)]
    let automation_events = events.subscribe_envelopes();
    // Workflow agents and memory summaries resolve the provider when they
    // start work, so a model switched mid-session reaches work that outlives
    // the turn which switched it.
    let live_model = Arc::new(ArcSwap::from_pointee((
        Arc::clone(&provider),
        Arc::new(model.clone()),
    )));
    // A client that hands over its model slot switches models there, so work follows the
    // slot it names instead.
    let tab_routes = params.tab.model.is_some();
    let live_resolver = {
        let live_model = Arc::clone(&live_model);
        move |slot: &Arc<ArcSwap<ModelSlot>>| -> ModelResolver {
            if tab_routes {
                return slot_resolver(slot);
            }
            let live_model = Arc::clone(&live_model);
            Arc::new(move || {
                let live = live_model.load();
                (Arc::clone(&live.0), Arc::clone(&live.1))
            })
        }
    };
    let store_cwd = store.session.cwd.clone();
    let host_writer = Arc::downgrade(&store.writer);
    let host_persistence = params.tab.persistence;
    let host_run_gate = params.tab.run_gate.clone();
    let host_submission_refusal = params.tab.submission_refusal.clone();
    let store = Arc::new(Mutex::new(Some(store)));
    let host_store = Arc::downgrade(&store);
    let context = ContextStore::new();

    let active_prompt_profile_name: Arc<str> = Arc::from(
        params
            .system_prompt_profile_name
            .as_deref()
            .unwrap_or(BUILTIN_PROFILE_NAME),
    );
    // What every top-level agent of the session shares; a turn swaps in its
    // provider, model, and filter, and gets a cancel map of its own.
    let base = AgentParams {
        provider: Arc::clone(&provider),
        model: model.clone(),
        chat_provider: Arc::clone(&provider),
        chat_model: model.clone(),
        config: params.config.clone(),
        tool_output_lines: params.tab.tool_output_lines,
        tool_output_store: Some(Arc::new(ToolOutputStore::new(state_dir.clone()))),
        permissions: Arc::clone(&permissions),
        session_id: Some(session_ref.clone()),
        secrets: Some(SecretVaults::for_session(&state_dir, session_id)),
        cache_key: Some(CacheKey::session(&session_ref)),
        workspace_session: params.workspace_session.clone(),
        remote_project_context: params.remote_project_context.clone(),
        host_cwd: params.host_cwd.clone(),
        local_documents: params.local_documents.clone(),
        task_environment: vars.clone(),
        root_tool_use_id: None,
        mailbox: Some(SessionMailbox::register(session_id)),
        context_publisher: Some(context.publisher(ContextKey::Main)),
        timeouts: params.timeouts,
        file_tracker: FileReadTracker::fresh(),
        path_locks: params
            .tab
            .path_locks
            .clone()
            .unwrap_or_else(PathLocks::fresh),
        changes: params.tab.changes.as_ref().map_or_else(
            || changes.recorder.clone(),
            |slot| slot.load_full().as_deref().cloned(),
        ),
        prompt_slots: Arc::new(params.prompt_slots.collect(&params.config).await),
        prompt_profiles: Arc::clone(&params.prompt_profiles),
        default_task_prompt_profile_name: Arc::clone(&active_prompt_profile_name),
        active_prompt_profile_name: Some(active_prompt_profile_name),
        subagent_cancels: Arc::new(CancelMap::new()),
        subagent_history,
        registry: Arc::clone(&params.registry),
        audience: ToolAudience::MAIN,
        tool_filter: ToolFilter::All,
        tool_ceiling: ToolFilter::ceiling_from_config(&params.config, &params.excluded_tools),
        profile_tool_policy: Arc::new(
            params
                .system_prompt_profile
                .as_ref()
                .map(|profile| profile.tools().clone())
                .unwrap_or_default(),
        ),
        model_policy: Arc::clone(&params.model_policy),
        workflow: None,
        background: background.clone(),
        jobs: None,
        task_id: None,
    };
    let settings = LiveSettings::default();
    let model_slot = params.tab.model.clone().unwrap_or_else(|| {
        Arc::new(ArcSwap::from_pointee(ModelSlot {
            model: model.clone(),
            provider: Arc::clone(&provider),
            home: None,
        }))
    });
    let prefix = PrefixPublisher::new(&model_slot.load(), base.cache_key.clone());
    let main_prefix = prefix.main();
    let mut assembler = TurnAssembler::new(TurnSession {
        base,
        cwd: SessionCwd::Pinned,
        profile: params.system_prompt_profile.clone(),
        mcp: mcp.clone(),
        elicitors: params.mcp_elicitors.clone(),
        slots: Arc::clone(&params.prompt_slots),
        settings: settings.clone(),
        effective_model_slot: Arc::new(ArcSwap::new(model_slot.load_full())),
        model_slot,
        mode: Arc::new(ArcSwap::from_pointee(AgentMode::Build)),
        excluded_tools: std::mem::take(&mut params.excluded_tools),
        system_override: params.system_prompt_override.take(),
        append_system: params.append_system_prompt.take(),
        local_tools: Arc::clone(&params.local_tools),
        main_prefix: Some(Arc::clone(&main_prefix)),
        workflows_available,
        prefix_hook: Some(prefix.hook()),
    });
    assembler
        .initialize(&mut history)
        .await
        .map_err(|error| InteractiveStartError(error.user_message()))?;
    assembler.prime();
    assembler.base_mut().tool_filter = assembler.effective_tool_filter();
    let tool_names = assembler.tool_names();
    if let Some(mcp) = mcp.clone() {
        smol::spawn(async move {
            mcp.ready().await;
            spawn_mcp_oauth(&mcp);
        })
        .detach();
    }

    let workflow_start_at = {
        let workflow_mode = params.workflow_mode.take();
        let mode_route = Arc::clone(&mode_route);
        let mcp = mcp.clone();
        let answers = Arc::clone(&answer_rx);
        let state_dir = state_dir.clone();
        let events = agent_tx.downgrade();
        let permissions = Arc::clone(&permissions);
        let live_resolver = live_resolver.clone();
        move |assembler: &TurnAssembler, cwd: PathBuf| {
            let features = assembler.base().config.features;
            if !features.enabled(Feature::Workflows) {
                return None;
            }
            #[cfg(any(test, feature = "test-support"))]
            if refused(Refusable::Workflows) {
                return None;
            }
            let (mode, events) = (workflow_mode.clone()?, events.upgrade()?);
            let mode = routed_mode(&mode_route, mode);
            let subagent_cancels = Arc::new(CancelMap::new());
            let host = WorkflowHostContext::from_agent_params(
                assembler.base(),
                HostExtras {
                    mcp: mcp.clone(),
                    loaded_instructions: assembler.loaded_instructions().clone(),
                    answers: Some(Arc::clone(&answers)),
                },
                live_resolver(assembler.effective_model_slot()),
                Arc::clone(&mode),
                Arc::clone(&subagent_cancels),
            );
            // A runtime that fails to open leaves the `workflow` tool reporting
            // unavailable rather than taking the session down.
            Some(WorkflowStart {
                deps: RuntimeDeps {
                    state_dir: state_dir.clone(),
                    session_id,
                    cwd,
                    user_config_dir: None,
                    remote_project_context: assembler.base().remote_project_context.clone(),
                    runner: Arc::new(SubagentTaskRunner::new(Arc::new(host))),
                    events: events.into(),
                    mode,
                    subagent_cancels,
                    features,
                },
                decisions: permissions.decisions(),
            })
        }
    };
    let workflow_start = workflow_start_at(&assembler, params.initial_wd.clone());
    let save = match params.tab.persistence {
        Duty::Client => SaveResponder::Subscribers,
        Duty::Runtime => SaveResponder::Await(session_save(&store, raw_tx.clone())),
    };
    let work = SessionRuntimes::new(session_id, params.tab.plan_entry, save);
    let host_feed = work.subscribe();
    let automation_feed = if params.tab.client_automations.is_some() {
        work.subscribe_held()
    } else {
        HeldAutomationEvents::default()
    };
    if let Err(error) = work
        .start(WorkStart {
            workflow: workflow_start,
            background: background.clone(),
            automations: None,
        })
        .await
    {
        if let Err(error) = work.shutdown(|| ()).await {
            warn!(%error, "background shutdown after workflow binding failure failed");
        }
        return Err(InteractiveStartError(error.to_string()));
    }
    let workflow = work.workflow();
    let automations = match (pending_automations, store.lock().await.as_mut()) {
        (Some(pending), Some(session_store)) => pending
            .start(&work, session_store, autopilot.clone())
            .await
            .map(Arc::new),
        _ => None,
    };
    let host_events_feed = automations.as_ref().map(|_| host_feed);
    let live_automations = Live::from(
        automations
            .as_ref()
            .map(|automations| automations.handle().clone()),
    );
    let messaging = messaging_eligible(&params);
    let peer = match (params.peer_host.take(), store.lock().await.as_ref()) {
        (Some(host), Some(stored))
            if messaging
                && stored
                    .session
                    .workspace_binding()
                    .is_none_or(StoredWorkspaceBinding::is_local) =>
        {
            let (cancels, queue) = (Arc::clone(&cancels), session_queue.clone());
            PeerSlot::start(
                PeerRegistrar {
                    host,
                    messaging: params.config.messaging.clone(),
                    hold: params.tab.peer_hold.clone(),
                    mode: assembler.shared_mode(),
                    permissions: Arc::clone(&permissions),
                    automations: live_automations.clone(),
                    stop: Arc::new(move |peer: &PeerSession| {
                        if cancels
                            .current()
                            .is_some_and(|running| !cancels.automatic(running))
                        {
                            queue.call_off();
                        }
                        cancel_session_run(&cancels, Some(peer), CancelTarget::Current);
                    }),
                },
                PeerDescriptor {
                    session_id,
                    name: peer_name(&stored.session.title),
                    cwd: params.initial_wd.clone(),
                    mode: AgentMode::clone(&assembler.shared_mode().load()),
                    permission_mode: permissions.mode(),
                    inbound: params.config.messaging.inbound.clone(),
                    blocked: held_wakes.suppressed(),
                    busy: false,
                },
                stored.session.meta.peer_controls.clone(),
                held_wakes.suppressed(),
            )
        }
        _ => PeerSlot::default(),
    };
    if let Some(stored) = &mut *store.lock().await {
        stored.live = Some(LiveMeta {
            permissions: Arc::clone(&permissions),
            mode_route: Arc::clone(&mode_route),
            execution_mode: assembler.shared_mode(),
            peer: peer.clone(),
        });
    }
    let live_mcp = Live::from(params.mcp_handle.clone());
    let (automation_wake_tx, automation_wake_rx) = flume::bounded::<()>(1);
    let automation_rewake = automation_wake_tx.clone();
    if background_enabled
        && workflow
            .as_ref()
            .is_some_and(|workflow| workflow.pending_completions() > 0)
    {
        let _ = workflow_wake_tx.try_send(());
    }
    let model_route = workflow.as_ref().map(|_| InteractiveModelRoute {
        model: Arc::clone(&live_model),
        timeouts: params.timeouts,
    });
    assembler.base_mut().workflow = workflow.clone();
    if !code_reports.is_empty() {
        smol::spawn(interrupted_code::redeliver(
            state_dir.clone(),
            session_id,
            code_reports,
        ))
        .detach();
    }
    let (held, interrupted) = match interruption {
        Some(interruption) => {
            let restarter = background.as_ref().map(|background| TaskRestarter {
                background: background.clone(),
                host: WorkflowHostContext::from_agent_params(
                    assembler.base(),
                    HostExtras {
                        mcp: mcp.clone(),
                        loaded_instructions: assembler.loaded_instructions().clone(),
                        answers: Some(Arc::clone(&answer_rx)),
                    },
                    live_resolver(assembler.effective_model_slot()),
                    routed_mode(&mode_route, Arc::new(|| AgentMode::Build)),
                    Arc::clone(&assembler.base().subagent_cancels),
                ),
                events: EventSender::new(agent_tx.clone(), BACKGROUND_EVENT_RUN_ID),
                state_dir: state_dir.clone(),
            });
            let (held, notice) = start_interrupted(
                &interruption,
                &params.config,
                restarter,
                held_wakes.suppressed(),
                params.tab.handed_resume,
            );
            (held, HeldNotice::new(notice))
        }
        None => (None, HeldNotice::default()),
    };
    restored_interruption.hold(held);
    let aside_source = AsideSource::new(
        Arc::new(WorkflowHostContext::from_agent_params(
            assembler.base(),
            HostExtras {
                mcp: mcp.clone(),
                loaded_instructions: assembler.loaded_instructions().clone(),
                answers: None,
            },
            live_resolver(assembler.effective_model_slot()),
            routed_mode(&mode_route, Arc::new(|| AgentMode::Build)),
            Arc::new(CancelMap::new()),
        )),
        Arc::clone(&conversation),
        Arc::clone(&main_prefix),
        host_events.clone(),
        Ledger {
            state: state_dir.clone(),
            cwd: store_cwd,
        },
    );
    let aside = SessionAsides::new(
        aside_source,
        context.clone(),
        assembler.base().subagent_history.clone(),
    );
    let subagent_cancels = Arc::clone(&assembler.base().subagent_cancels);
    let mut sidecars = SessionSidecars::new(
        SidecarDeps {
            events: agent_tx.clone().into(),
            chat: live_resolver(assembler.model_slot()),
            tasks: live_resolver(assembler.effective_model_slot()),
            prefix,
            context: context.clone(),
        },
        &assembler,
    );
    sidecars.on_relocated(&assembler).await;
    sidecars.publish_at_start(
        &assembler,
        &history,
        &assembler.effective_model_slot().load_full(),
    );
    let learner = sidecars.learner_handle();
    let tools_preview = sidecars.tools_preview();
    let btw_prompt = sidecars.prompt();
    let task_host = if params.tab.task_host {
        task_host(
            &assembler,
            Some(Arc::clone(&answer_rx)),
            live_resolver(assembler.effective_model_slot()),
        )
        .await
        .map(Arc::new)
        .inspect_err(|error| warn!(%error, "task continuation host unavailable"))
        .ok()
    } else {
        None
    };
    let read_resources = SessionReadResources {
        history: Arc::clone(&conversation),
        answers: Arc::clone(&answers),
        background: background.clone(),
        workflow: workflow.clone(),
    };
    let resources = match params.tab.resources.clone() {
        Some(slot) => {
            slot.replace(Arc::new(read_resources));
            slot
        }
        None => SessionResourceSlot::new(read_resources),
    };
    let shares = SessionShares {
        history: conversation,
        model_slot: Arc::clone(assembler.model_slot()),
        effective_model_slot: Arc::clone(assembler.effective_model_slot()),
        execution_mode: assembler.shared_mode(),
        subagent_history: assembler.base().subagent_history.clone(),
        path_locks: Arc::clone(&assembler.base().path_locks),
        mailbox: assembler.base().mailbox.clone(),
        learner,
        task_host,
        swaps: SessionSwaps::new(transition_tx.clone(), live_mcp.clone()),
        peer: peer.clone(),
        settings,
        cache_warmer: sidecars.warmer_ref(),
        #[cfg(any(test, feature = "test-support"))]
        asides: Some(aside.clone()),
    };
    let owed = OwedRuntimes {
        background_enabled,
        state_dir: state_dir.clone(),
        session_id,
        work: work.clone(),
        resources: resources.clone(),
        workflow_start_at,
        automation_launch,
        store: Arc::clone(&store),
        mode_route: Arc::clone(&mode_route),
        autopilot: autopilot.clone(),
        live_automations: live_automations.clone(),
    };
    let render_host = params
        .tab
        .render_html
        .then(|| RenderHost::new(session_id, || true));

    let saved_run = SavedRun::default();
    let autopilot_check = autopilot.clone().map(|autopilot| AutopilotCheck {
        autopilot,
        permissions: Arc::clone(&permissions),
        live_model: Arc::clone(&live_model),
        model_policy: Arc::clone(&params.model_policy),
        events: host_events.clone(),
    });
    if let Some(check) = autopilot_check
        .as_ref()
        .filter(|check| check.autopilot.is_engaged())
    {
        check.spawn();
    }
    let task = smol::spawn({
        let mode_route = Arc::clone(&mode_route);
        let queue_tx = session_queue.sender().clone();
        let session_queue = session_queue.clone();
        let mailbox = assembler.base().mailbox.clone();
        let selected = Arc::clone(&choices.selected);
        let prompted_plan = Arc::clone(&prompted_plan);
        let selection_news = SelectionNews {
            events: host_events.clone(),
            choices: choices.clone(),
            route: Arc::clone(&mode_route),
        };
        let cancels = Arc::clone(&cancels);
        let subagent_cancels = Arc::clone(&subagent_cancels);
        let events = events.clone();
        let permissions = Arc::clone(&permissions);
        let saved_run = saved_run.clone();
        let mut workflow = workflow.clone();
        let work = work.clone();
        let mut background = background.clone();
        let live_model = Arc::clone(&live_model);
        let remote_workspace = remote_workspace.clone();
        let goal = goal.clone();
        let mut automations = automations.clone();
        let live_mcp = live_mcp.clone();
        let autopilot = autopilot.clone();
        let host_events = host_events.clone();
        let run_notice = interrupted.clone();
        let held_resume = restored_interruption.clone();
        let swap_ledger = Arc::clone(&shares.swaps.ledger);
        async move {
            let _answers = CloseAnswers(Arc::clone(&answer_rx));
            let _swaps_ended = SwapsEnded(Arc::clone(&swap_ledger));
            let _render_host = render_host;
            let queue_rx = Arc::new(queue_rx);
            let event_forwarder = smol::spawn({
                let store = Arc::clone(&store);
                let raw_tx = raw_tx.clone();
                let resources = owed.resources.clone();
                let workflow_wake_tx = workflow_wake_tx.clone();
                let goal = goal.clone();
                let goal_deferral = Arc::clone(&goal_deferral);
                let run_end = Arc::clone(&run_end);
                let work = work.clone();
                // A client that observes the automations takes the work reports to them itself.
                let reporting_peer = params
                    .tab
                    .client_automations
                    .is_none()
                    .then(|| peer.clone());
                let autopilot = autopilot.clone();
                let host_events = host_events.clone();
                let plan_handoff = Arc::clone(&plan_handoff);
                async move {
                    while let Ok(mut envelope) = agent_rx.recv_async().await {
                        if (envelope.task.is_some() || envelope.run_id == BACKGROUND_EVENT_RUN_ID)
                            && !resources
                                .load()
                                .background
                                .as_ref()
                                .is_some_and(|tasks| tasks.owns_event(&envelope))
                        {
                            continue;
                        }
                        record_subagent_goal_usage(&goal, &envelope);
                        if let Some(autopilot) = &autopilot {
                            record_subagent_autopilot_spend(autopilot, &envelope, &host_events);
                        }
                        record_aside_spend(&goal, autopilot.as_ref(), &envelope, &host_events);
                        // Before the deferral wakes the implement watch, so it sees the choice.
                        if let Some(plan) = plan_handoff.observe(&envelope) {
                            announce_host(&host_events, SessionStateChange::Plan { plan });
                        }
                        // Before the deferral wakes the settle watch, so it sees the run's end.
                        if let Some(automations) = work.automations() {
                            // What became of the run's group work lands in its busy period.
                            if let Some(peer) = reporting_peer.as_ref().and_then(PeerSlot::current)
                                && envelope.subagent.is_none()
                                && envelope.task.is_none()
                                && run_outcome(&envelope.event).is_some()
                            {
                                for report in peer.take_work_reports() {
                                    automations.work_reported(report);
                                }
                            }
                            automations.forwarded(&envelope, &goal);
                        }
                        goal_deferral.observe(&envelope);
                        let persistence_error = if let Some(store) = &mut *store.lock().await {
                            let error = store.record_event(&envelope).err();
                            store.withhold_untaken_title(&mut envelope.event);
                            error
                        } else {
                            None
                        };
                        let run_id = envelope.run_id;
                        if background_enabled
                            && matches!(&envelope.event, AgentEvent::Workflow(event) if matches!(event.as_ref(), WorkflowEvent::Snapshot(snapshot) if snapshot.outbox_pending))
                        {
                            let _ = workflow_wake_tx.try_send(());
                        }
                        if persistence_error.is_some()
                            && let Some(background) = resources.load().background.clone()
                            && let Err(error) = background.stop().await
                        {
                            warn!(%error, "background stop after persistence failure failed");
                        }
                        if let Some(envelope) = run_end.hold(envelope) {
                            let _ = raw_tx.send_async(envelope).await;
                        }
                        if let Some(error) = persistence_error {
                            let _ = raw_tx
                                .send_async(Envelope {
                                    event: AgentEvent::Error {
                                        message: format!("{PERSIST_FAILED}: {error}"),
                                    },
                                    subagent: None,
                                    run_id,
                                    task: None,
                                    workflow: None,
                                })
                                .await;
                        }
                    }
                }
            });
            let host_relay = host_events_feed.map(|events| {
                smol::spawn(serve_host_events(
                    events,
                    host_events.clone(),
                    automation_wake_tx,
                ))
            });
            let persistence = params.tab.persistence;
            let stop_latch = StopLatch::default();
            let run_gate = params.tab.run_gate.clone();
            let client_plan = params.tab.client_plan.clone();
            let client_mode = params.tab.client_mode.clone();
            let client_implement = params.tab.client_implement.clone();
            let client_automations = params.tab.client_automations.clone();
            let client_goal_mode = || {
                client_mode
                    .as_ref()
                    .and_then(|mode| mode.load_full())
                    .map(|mode| (*mode).clone())
            };
            // A client that names the mode its goal runs draft in holds them until it did.
            let goal_mode_ready = || {
                client_mode
                    .as_ref()
                    .is_none_or(|mode| mode.load().is_some())
            };
            let run_refusal = || match run_gate.as_deref() {
                Some(gate) => gate.admission_error(),
                None => stop_latch.refusal(),
            };
            let mut run_id: u64 = 0;
            let mut continuation: Option<(AgentMode, ThinkingConfig, bool)> = None;
            // The control epoch the last run started under: a stop, an
            // interrupt or a mode change since then calls its check-in off,
            // as stopping work does in the TUI.
            let mut run_epoch = 0;
            let mut retry = DeliveryRetry::default();
            // The run whose save failed after it took deliveries, and the workflow
            // completions it took, acknowledged once a save goes through.
            let mut owed_save: Option<(u64, Vec<Message>)> = None;
            // The run id the loop last started from, and the last run that ended since the
            // queue was last seen empty.
            let mut drain_mark = run_id;
            let mut owed_drain: Option<u64> = None;

            loop {
                if let Some(message) = restore_error.take() {
                    let _ = EventSender::new(agent_tx.clone(), cancels.min_run_id())
                        .send(AgentEvent::Error { message });
                    break;
                }
                if run_id > drain_mark {
                    owed_drain = Some(run_id - 1);
                }
                run_id = run_id.max(cancels.min_run_id());
                drain_mark = run_id;
                if params.tab.announce_drain
                    && let Some(drained) = owed_drain
                    && queue_rx.publish_if_empty(|| {
                        EventSender::new(agent_tx.clone(), drained)
                            .try_send(AgentEvent::QueueDrained);
                    })
                {
                    owed_drain = None;
                }
                cancels.retire_below(run_id);
                if mode_route.adoption().is_some() {
                    let _admission = mode_route.admission.lock().await;
                    let _turn = mode_route.turn.lock().await;
                    adopt_mode(&mode_route, &cancels, &permissions, &work, &host_events).await;
                }
                if background_enabled && closed.is_disconnected() {
                    break;
                }
                // What the scheduler weighs between runs: none is running, and
                // none waits on a person.
                let admitted = |input: AutomaticInput| {
                    let work = SessionWork::capture(
                        background.as_ref(),
                        workflow.as_ref(),
                        subagent_cancels.active_count(),
                    );
                    let facts = SessionFacts {
                        // A prompt that waits for its controller to let the turn go starts after
                        // the wakes that settle what holds it.
                        prompt_waiting: queue_rx.has_priority_input()
                            || (!queue_rx.is_empty() && !session_queue.turn_held()),
                        quiescent: !work.pending(),
                        admission_blocked: session_queue.automatic_held()
                            || run_refusal().is_some(),
                        paused: queue_tx.controller_paused(),
                        suppressed: held_wakes.suppressed(),
                        retry_pending: owed_save.is_some(),
                        tasks_running: background
                            .as_ref()
                            .is_some_and(|tasks| tasks.active_count() > 0),
                        ..SessionFacts::default()
                    };
                    // A removal deciding whether the session leaves holds it, never refuses it.
                    !session_queue.vacating() && input.admits(&facts) == Verdict::Start
                };
                // The TUI's check-in rule: the last run deferred its goal
                // evaluation, a resumed engagement owes one, or the goal's
                // wait on an outside change is over, the goal is still active,
                // nothing stopped the session since, and the scheduler admits it.
                let checkin_due = || {
                    (resumed_checkin
                        || goal.wait_over()
                        || run_id
                            .checked_sub(1)
                            .is_some_and(|last| goal_deferral.deferred(last)))
                        && cancels.epoch() == run_epoch
                        && goal_mode_ready()
                        && (client_mode.is_some()
                            || continuation.is_some()
                            || resumed_checkin
                            || (goal.wait_over() && wait_fallback.is_some()))
                        && goal.snapshot().is_some()
                        && admitted(AutomaticInput::GoalCheckin)
                };
                // The first run a goal set while the session was busy owes, gated as its
                // check-in is.
                let kickoff_due = || {
                    goal.kickoff_pending()
                        && goal_mode_ready()
                        && admitted(AutomaticInput::GoalCheckin)
                };
                let goal_waits = || {
                    goal.wait_left().is_some_and(|left| !left.is_zero())
                        && cancels.epoch() == run_epoch
                };
                // The plan the last run's review chose to implement, while
                // autopilot is still engaged, nothing stopped the session
                // since, and the scheduler admits it.
                let implement_due = || {
                    autopilot.as_ref().is_some_and(AutopilotHandle::is_engaged)
                        && run_id
                            .checked_sub(1)
                            .is_some_and(|last| plan_handoff.chosen_by(last))
                        && client_implement.as_ref().is_none_or(|decided| {
                            decided.load().as_ref().map(|decided| decided.chosen_by)
                                == run_id.checked_sub(1)
                        })
                        && cancels.epoch() == run_epoch
                        && continuation.is_some()
                        && admitted(AutomaticInput::Implement)
                };
                let wake_due = || admitted(AutomaticInput::Wake);
                let mailbox_due = || {
                    mailbox.as_ref().is_some_and(SessionMailbox::wake_pending)
                        && admitted(AutomaticInput::Wake)
                };
                let resume_due = || held_resume.resume_owed() && admitted(AutomaticInput::Resume);
                let peer_pending = || peer.current().is_some_and(|peer| peer.has_pending());
                let peer_due = || {
                    peer.steward().is_some_and(|steward| {
                        steward.peer().has_pending() && steward.takes_turns()
                    }) && admitted(AutomaticInput::Peer)
                };
                // What keeps the session from settling, as its automations see it. Completions
                // keep the session busy and wait ahead of them while a wake may deliver them, and
                // while wakes are suppressed the next run carries them, whoever starts it.
                let settle_blockers = |automations: &SessionAutomations| {
                    let work = SessionWork::capture(
                        background.as_ref(),
                        workflow.as_ref(),
                        subagent_cancels.active_count(),
                    );
                    let completions = background
                        .as_ref()
                        .is_some_and(BackgroundTasks::has_pending)
                        || workflow
                            .as_ref()
                            .is_some_and(|workflow| workflow.pending_completions() > 0);
                    let wakes_deliver = background_enabled && !held_wakes.suppressed();
                    automations.blockers(
                        work.running
                            || work.unavailable
                            || (work.settling && (wakes_deliver || !completions)),
                        [
                            (!queue_rx.is_empty()).then_some(SettleBlocker::PromptQueued),
                            peer_pending().then_some(SettleBlocker::PeerMessages),
                            ((wakes_deliver && completions)
                                || mailbox.as_ref().is_some_and(SessionMailbox::wake_pending))
                            .then_some(SettleBlocker::MailboxWake),
                            (kickoff_due()
                                || ((background_enabled || resumed_checkin) && checkin_due()))
                            .then_some(SettleBlocker::GoalCheckin),
                            (background_enabled && goal_waits())
                                .then_some(SettleBlocker::GoalWaiting),
                        ]
                        .into_iter()
                        .flatten()
                        .collect(),
                    )
                };
                // A removal's hold keeps owed starts from counting as blockers, so the
                // automations hear nothing new until the session stays.
                if let Some(automations) = &automations
                    && client_automations.is_none()
                    && !session_queue.vacating()
                {
                    let title = session_title(&store).await;
                    automations.observe(&title, &goal, settle_blockers(&automations.shared));
                }
                // Each resolves once the scheduler admits its input, earlier ones first.
                let retry_save = async {
                    match retry.retry_at().filter(|_| owed_save.is_some()) {
                        Some(at) => {
                            Timer::at(at).await;
                            NextInput::RetrySave
                        }
                        None => futures_lite::future::pending().await,
                    }
                };
                let background_wake = async {
                    match &background {
                        Some(tasks) => {
                            until_due(
                                || tasks.has_pending() && wake_due(),
                                &goal_deferral,
                                &goal,
                                Some(tasks),
                                &subagent_cancels,
                            )
                            .await;
                            NextInput::Background
                        }
                        _ => futures_lite::future::pending().await,
                    }
                };
                let workflow_wake = async {
                    if !background_enabled || workflow_wake_rx.recv_async().await.is_err() {
                        futures_lite::future::pending::<()>().await;
                    }
                    until_due(
                        wake_due,
                        &goal_deferral,
                        &goal,
                        background.as_ref(),
                        &subagent_cancels,
                    )
                    .await;
                    NextInput::Workflow
                };
                let mailbox_wake = async {
                    let Some(mailbox) = &mailbox else {
                        return futures_lite::future::pending().await;
                    };
                    loop {
                        mailbox.woken().await;
                        until_due(
                            || mailbox_due() || !mailbox.wake_pending(),
                            &goal_deferral,
                            &goal,
                            background.as_ref(),
                            &subagent_cancels,
                        )
                        .await;
                        if mailbox_due() {
                            break NextInput::Mailbox;
                        }
                    }
                };
                let peer_wake = async {
                    loop {
                        let moved = peer.changed();
                        let Some(steward) = peer.steward() else {
                            moved.await;
                            continue;
                        };
                        let changed = steward.peer().notified();
                        let held = steward.changed();
                        steward.sync();
                        steward.offer_work(admitted(AutomaticInput::Peer));
                        if peer_due() {
                            break NextInput::Peer;
                        }
                        let polled = async {
                            if steward.peer().in_groups() {
                                Timer::after(WORK_POLL).await;
                            } else {
                                futures_lite::future::pending().await
                            }
                        };
                        futures_lite::future::or(
                            futures_lite::future::or(
                                moved,
                                futures_lite::future::or(changed, held),
                            ),
                            futures_lite::future::or(
                                polled,
                                until_due(
                                    peer_due,
                                    &goal_deferral,
                                    &goal,
                                    background.as_ref(),
                                    &subagent_cancels,
                                ),
                            ),
                        )
                        .await;
                    }
                };
                let resume = async {
                    if !held_resume.resume_owed() {
                        return futures_lite::future::pending().await;
                    }
                    until_due(
                        resume_due,
                        &goal_deferral,
                        &goal,
                        background.as_ref(),
                        &subagent_cancels,
                    )
                    .await;
                    NextInput::Resume
                };
                let goal_turn = async {
                    until_due(
                        || {
                            kickoff_due()
                                || implement_due()
                                || ((background_enabled || resumed_checkin) && checkin_due())
                        },
                        &goal_deferral,
                        &goal,
                        background.as_ref(),
                        &subagent_cancels,
                    )
                    .await;
                    if kickoff_due() {
                        NextInput::GoalKickoff
                    } else if implement_due() {
                        NextInput::Implement
                    } else {
                        NextInput::GoalCheckin
                    }
                };
                let automation = async {
                    let Some(automations) = automations.as_ref() else {
                        return futures_lite::future::pending().await;
                    };
                    if let Some(client) = &client_automations {
                        // The client observes the session, so its word and runtime news say
                        // when an item may take its turn.
                        loop {
                            let changed = client.listen();
                            if client.ready()
                                && !session_queue.vacating()
                                && queue_rx.is_empty()
                                && automations.shared.due()
                            {
                                return NextInput::Automation;
                            }
                            futures_lite::future::or(changed, async {
                                if automation_wake_rx.recv_async().await.is_err() {
                                    futures_lite::future::pending::<()>().await;
                                }
                            })
                            .await;
                        }
                    }
                    // Runtime news, or blockers the runtime has not heard. While a removal holds
                    // the session, the news waits for the run after it stays.
                    futures_lite::future::or(
                        async {
                            if automation_wake_rx.recv_async().await.is_err() {
                                futures_lite::future::pending::<()>().await;
                            }
                            if session_queue.vacating() {
                                let _ = automation_rewake.try_send(());
                                futures_lite::future::pending::<()>().await;
                            }
                        },
                        until_due(
                            || {
                                !session_queue.vacating()
                                    && automations
                                        .shared
                                        .changes(&settle_blockers(&automations.shared))
                            },
                            &goal_deferral,
                            &goal,
                            background.as_ref(),
                            &subagent_cancels,
                        ),
                    )
                    .await;
                    NextInput::Automation
                };
                let scheduled = futures_lite::future::or(
                    futures_lite::future::or(
                        background_wake,
                        futures_lite::future::or(
                            workflow_wake,
                            futures_lite::future::or(mailbox_wake, peer_wake),
                        ),
                    ),
                    futures_lite::future::or(
                        resume,
                        futures_lite::future::or(goal_turn, automation),
                    ),
                );
                // The id the run picked next takes, held as it is picked and let go when
                // nothing is.
                let reserved = AtomicU64::new(run_id);
                let reserve = || {
                    cancels
                        .reserve_claim(run_id, events.first_run_id())
                        .inspect(|claimed| reserved.store(*claimed, Ordering::Relaxed))
                        .is_some()
                };
                let release = || {
                    cancels.release_claim();
                    reserved.store(run_id, Ordering::Relaxed);
                };
                // Picked and armed under the queue's dispatch lock, so a goal admitted
                // meanwhile finds the picked run current instead of naming the id it takes.
                let automatic_run = async {
                    let mut retry_save = pin!(retry_save);
                    let mut scheduled = pin!(scheduled);
                    futures_lite::future::poll_fn(|cx| {
                        let _dispatch = queue_tx.lock_dispatch();
                        let polled = match retry_save.as_mut().poll(cx) {
                            // The swap behind the boundary opened last is taken up first, and a
                            // boundary opened before the picked run is armed comes after it.
                            Poll::Pending if reserve() => scheduled.as_mut().poll(cx),
                            polled => polled,
                        };
                        match polled {
                            Poll::Ready(next) if next.starts_run() => {
                                queue_rx.mark_picked_run_locked();
                                #[cfg(any(test, feature = "test-support"))]
                                pick_hold.hold();
                                let armed = cancels
                                    .arm_as(reserved.load(Ordering::Relaxed), next.is_automatic());
                                Poll::Ready((next, Some(armed)))
                            }
                            polled => {
                                release();
                                polled.map(|next| (next, None))
                            }
                        }
                    })
                    .await
                };
                let (next, armed) = futures_lite::future::or(
                    async {
                        if cancel_rx.recv_async().await.is_err() {
                            futures_lite::future::pending::<()>().await;
                        }
                        (NextInput::Stop, None)
                    },
                    async {
                        // What follows a run reaches the runtime after the run's end does.
                        if let Some(automations) = &automations {
                            until_due(
                                || !automations.shared.running(),
                                &goal_deferral,
                                &goal,
                                background.as_ref(),
                                &subagent_cancels,
                            )
                            .await;
                        }
                        futures_lite::future::or(
                            async {
                                let claimed = next_claim(
                                    &queue_rx,
                                    &session_queue,
                                    &closed,
                                    || queue_tx.controller_paused(),
                                    // A goal's run also waits for the client to name its mode.
                                    || session_queue.automatic_held() || !goal_mode_ready(),
                                    // Until the swap behind the boundary the client opened last
                                    // is taken up, no run starts, and a boundary opened before
                                    // the claimed run is armed comes after it.
                                    || reserve().then(|| generations.current()),
                                    release,
                                )
                                .await;
                                (claimed, None)
                            },
                            futures_lite::future::or(
                                async {
                                    match transition_rx.recv_async().await {
                                        Ok(request) => (NextInput::Transition(request), None),
                                        Err(_) => futures_lite::future::pending().await,
                                    }
                                },
                                automatic_run,
                            ),
                        )
                        .await
                    },
                )
                .await;
                // A wake for a settled workflow waited on its signal, which a pick that starts no
                // run takes with it, so it is sent again.
                if !next.starts_run()
                    && background_enabled
                    && workflow
                        .as_ref()
                        .is_some_and(|workflow| workflow.pending_completions() > 0)
                {
                    let _ = workflow_wake_tx.try_send(());
                }
                // The run takes the id held for it as it was picked, which a boundary opened
                // meanwhile comes after.
                if next.starts_run() {
                    run_id = reserved.into_inner();
                } else {
                    cancels.release_claim();
                }
                // Armed before anything awaits: a cancel naming the run that
                // just ended stays stale, and one for the current run reaches
                // this one even before it is announced.
                let armed = armed.or_else(|| {
                    next.starts_run().then(|| {
                        #[cfg(any(test, feature = "test-support"))]
                        pick_hold.hold();
                        cancels.arm_as(run_id, next.is_automatic())
                    })
                });
                let mut queued_run = next
                    .starts_run()
                    .then(|| QueuedRun::start(&queue_rx, &next, generations.run_started()));
                let _pass = match &run_gate {
                    Some(gate)
                        if next.starts_run() && !matches!(next, NextInput::Compact { .. }) =>
                    {
                        Some(gate.enter().await)
                    }
                    _ => None,
                };
                let admission = mode_route.admission.lock().await;
                let _turn = mode_route.turn.lock().await;
                adopt_mode(&mode_route, &cancels, &permissions, &work, &host_events).await;
                let automatic = next.is_automatic();
                let keeps_route = next.keeps_route();
                let autopilots_run = match next {
                    NextInput::GoalCheckin => resumed_checkin,
                    NextInput::Implement => true,
                    _ => false,
                };
                let origin = match &next {
                    NextInput::Prompt(_) => Some(StartedBy::User),
                    _ if autopilots_run => Some(StartedBy::Autopilot),
                    NextInput::GoalCheckin => Some(StartedBy::Goal),
                    NextInput::Resume => Some(StartedBy::Resume),
                    NextInput::Peer => Some(StartedBy::Mailbox),
                    _ => None,
                };
                let woken = matches!(next, NextInput::Mailbox);
                let resumes = matches!(next, NextInput::Resume);
                // The run claims the peer messages itself, so it starts with nothing in hand.
                let peer_woken = matches!(next, NextInput::Peer);
                let delivering = matches!(next, NextInput::Automation);
                let run_kind = match &next {
                    NextInput::Prompt(prompts) if prompts.interrupting => RunKind::Initial,
                    NextInput::Peer => RunKind::PeerWake,
                    _ => RunKind::Queued,
                };
                let mut batched = Vec::new();
                let mut input = match next {
                    NextInput::Prompt(prompts) => {
                        let mut inputs = prompts
                            .announce(&EventSender::new(agent_tx.clone(), run_id))
                            .into_iter();
                        let Some(input) = inputs.next() else {
                            continue;
                        };
                        batched.extend(inputs);
                        if let Some(automations) = &automations {
                            automations.handle().signal(SessionSignal::HumanInput);
                        }
                        if let Some(background) = &background
                            && !iter::once(&input).chain(&batched).all(is_automatic_input)
                        {
                            background.rearm();
                        }
                        held_wakes.clear();
                        input
                    }
                    NextInput::Adopt(_) if run_refusal().is_some() => {
                        queue_rx.finish_adoption();
                        continue;
                    }
                    NextInput::Adopt(input) => {
                        let input = *input;
                        let adopted = async {
                            if let Some(selected) = model_rx.try_iter().last() {
                                select_model(
                                    &assembler,
                                    &live_model,
                                    selected,
                                    (&params.model_policy, params.timeouts),
                                )
                                .await?;
                            }
                            assembler.adopt_selection(&input).await
                        }
                        .await;
                        match adopted {
                            Ok(slot) => {
                                sidecars.publish(&assembler, &history, &slot);
                                queue_rx.set_execution_mode(input.mode);
                            }
                            Err(error) => warn!(
                                %error,
                                planning = input.mode.is_planning(),
                                model = %assembler.model_slot().load().model.spec(),
                                "failed to adopt the settled selection"
                            ),
                        }
                        queue_rx.finish_adoption();
                        continue;
                    }
                    NextInput::Closed => break,
                    NextInput::PauseLifted => continue,
                    NextInput::GoalKickoff => {
                        let _dispatch = queue_tx.lock_dispatch();
                        if let Some(active) =
                            goal.snapshot().filter(|active| active.kickoff_pending)
                        {
                            let mut kickoff = goal_kickoff_input(&active.condition);
                            if let Some(mode) = client_goal_mode() {
                                kickoff.mode = mode;
                                kickoff.plan = client_plan
                                    .as_ref()
                                    .and_then(|plan| plan.load_full())
                                    .map(|plan| (*plan).clone());
                            }
                            // A removal that fenced the queue since leaves the kickoff owed for
                            // when the session stays.
                            if !matches!(
                                session_queue.prompt(kickoff),
                                Err(ControlError::BeingRemoved)
                            ) {
                                goal.take_kickoff();
                            }
                        }
                        continue;
                    }
                    NextInput::Stop => {
                        cancels.bump_epoch();
                        goal.end_wait();
                        held_wakes.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
                        let barrier = store.lock().await.as_mut().map(|store| {
                            held_wakes.save(&mut store.session.meta);
                            store.barrier()
                        });
                        if let Some(barrier) = barrier
                            && let Err(error) = barrier.acked().await
                        {
                            let _ =
                                EventSender::new(raw_tx.clone(), run_id).send(AgentEvent::Error {
                                    message: format!("{PERSIST_FAILED}: {error}"),
                                });
                        }
                        stop_latch
                            .stop(background.as_ref(), workflow.as_ref())
                            .await;
                        if let Some(steward) = peer.steward() {
                            steward.rest(&session_title(&store).await, true);
                        }
                        continue;
                    }
                    NextInput::RetrySave => {
                        let Some((owed_run, owed_workflow)) = owed_save.take() else {
                            continue;
                        };
                        let staged = store.lock().await.as_mut().map(|store| {
                            store.stage_run(
                                &saved_run,
                                &history,
                                assembler.model_slot().load().model.spec(),
                                &permissions,
                            )
                        });
                        let saved = match staged {
                            Some(staged) => store_run(staged, owed_run)
                                .await
                                .map_err(|error| error.to_string()),
                            None => Err(SESSION_DATABASE_UNAVAILABLE.to_owned()),
                        };
                        match saved {
                            Ok(()) => {
                                settle_saved_delivery(
                                    background.as_ref(),
                                    workflow.as_ref(),
                                    peer.current().as_ref(),
                                    &history,
                                    &owed_workflow,
                                    &mut retry,
                                    &EventSender::new(raw_tx.clone(), owed_run),
                                    &stop_latch,
                                )
                                .await;
                            }
                            Err(error) => {
                                owe_save(&mut retry, &error);
                                owed_save = Some((owed_run, owed_workflow));
                            }
                        }
                        continue;
                    }
                    NextInput::Compact { id, message_id, .. } => {
                        let compaction_run = run_id;
                        let event_tx = EventSender::new(agent_tx.clone(), run_id);
                        run_id += 1;
                        assembler.adopt_settings();
                        if let Some(selected) = model_rx.try_iter().last()
                            && let Err(error) = select_model(
                                &assembler,
                                &live_model,
                                selected,
                                (&params.model_policy, params.timeouts),
                            )
                            .await
                        {
                            let _ = event_tx.send(AgentEvent::Error {
                                message: error.user_message(),
                            });
                            continue;
                        }
                        let (stored_mode, stored_plan) = stored_selection(&store).await;
                        let mode = mode_route
                            .mode
                            .load_full()
                            .map(|mode| (*mode).clone())
                            .or_else(|| continuation.as_ref().map(|(mode, _, _)| mode.clone()))
                            .or_else(|| wait_fallback.as_ref().map(|(mode, _)| mode()))
                            .or(stored_mode)
                            .unwrap_or(AgentMode::Build);
                        let (thinking, fast) = match &continuation {
                            Some((_, thinking, fast)) => (thinking.clone(), *fast),
                            None => {
                                let selected = lock_selected(&selected);
                                (selected.reasoning.thinking.clone(), selected.reasoning.fast)
                            }
                        };
                        let options = RequestOptions {
                            thinking,
                            fast,
                            ..Default::default()
                        };
                        let plan = mode.plan_target().or(stored_plan);
                        // A client that hands over its model slot holds its pick there until a
                        // run of its own takes it up, so a compaction stays on the route in force.
                        let route = if params.tab.model.is_some() {
                            Ok(Selection::settled(&assembler).route)
                        } else {
                            assembler.route(&mode, false).await
                        };
                        let route = match route {
                            Ok(route) => route,
                            Err(error) => {
                                let _ = event_tx.send(AgentEvent::Error {
                                    message: error.user_message(),
                                });
                                continue;
                            }
                        };
                        let Some(compaction) = armed else {
                            continue;
                        };
                        if let Some(message_id) = message_id {
                            let _ =
                                event_tx.send(AgentEvent::QueueCompactStarted { id, message_id });
                        }
                        let stop = cancel_on_stop(&cancels, &compaction, &cancel_rx);
                        let cache_warmer = sidecars.cache_warmer();
                        let compacted = compact_between_runs(
                            &mut assembler,
                            &mut history,
                            Compaction {
                                event_tx: &event_tx,
                                goal: &goal,
                                retry_now: &cancels.control().retry_now,
                                cache_warmer: &cache_warmer,
                                selection: Selection {
                                    route,
                                    mode,
                                    plan,
                                    options,
                                },
                            },
                            compaction.token(),
                        )
                        .await;
                        stop.cancel().await;
                        compaction.finish();
                        let (usage, compacted) = match compacted {
                            Ok(usage) => (usage, Ok(())),
                            Err(error) => (TokenUsage::default(), Err(error)),
                        };
                        if let Some(message_id) = message_id {
                            let _ = event_tx.send(AgentEvent::QueueCompactFinished {
                                id,
                                message_id,
                                outcome: CompactOutcome::of(&compacted),
                            });
                        }
                        if let Err(error) = compacted {
                            if matches!(error, AgentError::Cancelled) {
                                let _ = event_tx.send(AgentEvent::Done {
                                    usage,
                                    num_turns: 1,
                                    reason: DoneReason::Cancelled,
                                });
                            } else {
                                queued_run
                                    .iter_mut()
                                    .for_each(|run| run.fail(&session_queue));
                                error!(%error, "compaction failed");
                                let _ = event_tx.send(AgentEvent::Error {
                                    message: error.user_message(),
                                });
                            }
                            cancel_rx.drain();
                            stop_latch
                                .stop(background.as_ref(), workflow.as_ref())
                                .await;
                            continue;
                        }
                        sidecars.after_compaction(&assembler, &history);
                        let staged = store.lock().await.as_mut().map(|store| {
                            store.stage_run(
                                &saved_run,
                                &history,
                                assembler.model_slot().load().model.spec(),
                                &permissions,
                            )
                        });
                        if let Some(staged) = staged
                            && let Err(error) = store_run(staged, compaction_run).await
                        {
                            let _ = event_tx.send(AgentEvent::Error {
                                message: format!("{PERSIST_FAILED}: {error}"),
                            });
                            continue;
                        }
                        let _ = event_tx.send(AgentEvent::Done {
                            usage,
                            num_turns: 1,
                            reason: DoneReason::EndTurn,
                        });
                        continue;
                    }
                    NextInput::Background | NextInput::Workflow => {
                        let continuation = match &continuation {
                            Some(continuation) => continuation.clone(),
                            None => resting_continuation(&store, &selected).await,
                        };
                        let Some(background) = &background else {
                            continue;
                        };
                        match background.workflow_admission().await {
                            Ok(permit) => drop(permit),
                            Err(_) => continue,
                        }
                        automatic_input(&continuation, Vec::new())
                    }
                    NextInput::Mailbox | NextInput::Resume => {
                        let continuation = match &continuation {
                            Some(continuation) => continuation.clone(),
                            None => resting_continuation(&store, &selected).await,
                        };
                        let woken = mailbox
                            .as_ref()
                            .map(SessionMailbox::claim_wake)
                            .unwrap_or_default();
                        automatic_input(&continuation, woken)
                    }
                    NextInput::Peer => {
                        let continuation = match &continuation {
                            Some(continuation) => continuation.clone(),
                            None => resting_continuation(&store, &selected).await,
                        };
                        automatic_input(&continuation, Vec::new())
                    }
                    NextInput::GoalCheckin => {
                        let deferred = run_id
                            .checked_sub(1)
                            .is_some_and(|last| goal_deferral.deferred(last));
                        let waited = goal.wait_over() && !deferred;
                        let resumed = autopilot_fallback
                            .as_ref()
                            .filter(|_| autopilots_run)
                            .or(wait_fallback.as_ref().filter(|_| waited))
                            .map(|(mode, fast)| (mode(), params.thinking.clone(), *fast));
                        let drafted = client_goal_mode()
                            .map(|mode| (mode, params.thinking.clone(), false))
                            .or_else(|| continuation.clone())
                            .or(resumed);
                        let (Some(continuation), Some(active)) = (drafted, goal.snapshot()) else {
                            continue;
                        };
                        let checkin = if waited {
                            agent::goal_wait_message(&active.condition)
                        } else {
                            agent::goal_checkin_message(&active.condition)
                        };
                        automatic_input(&continuation, vec![Message::synthetic(checkin)])
                    }
                    NextInput::Implement => {
                        let chosen = run_id
                            .checked_sub(1)
                            .and_then(|last| plan_handoff.take(last));
                        // The client leaves plan mode as the run starts, so the session's mode stays its own.
                        if let Some(decided) = &client_implement {
                            let opening = decided
                                .swap(None)
                                .and_then(|decided| decided.opening.clone());
                            let (Some(continuation), Some(opening)) = (&continuation, opening)
                            else {
                                continue;
                            };
                            let mut input = automatic_input(continuation, vec![opening]);
                            input.mode = AgentMode::Build;
                            input
                        } else {
                            let (Some(continuation), Some((seq, plan))) = (&continuation, chosen)
                            else {
                                continue;
                            };
                            let before = selection_news.selection();
                            mode_route.mode.store(Some(Arc::new(AgentMode::Build)));
                            selection_news.announce_change(&before);
                            automatic_input(continuation, vec![implement_message(seq, &plan)])
                        }
                    }
                    NextInput::Automation => {
                        let Some(automations) = &automations else {
                            continue;
                        };
                        if !queue_rx.is_empty()
                            || !automations.shared.due()
                            || client_automations
                                .as_ref()
                                .is_some_and(|client| !client.ready())
                        {
                            continue;
                        }
                        match &continuation {
                            Some(continuation) => automatic_input(continuation, Vec::new()),
                            None => {
                                automatic_input(&automations.fallback(&params.thinking), Vec::new())
                            }
                        }
                    }
                    NextInput::Transition(request) => {
                        let handed = match &request {
                            TransitionRequest::Swap(handed) => Some(match &handed.swap {
                                Swap::Local { cwd, .. } => (true, Some(cwd.clone())),
                                Swap::Profile(_) => (false, None),
                                Swap::History { .. } | Swap::Remote(_) => (true, None),
                            }),
                            _ => None,
                        };
                        if let Some((moves_on, moved_to)) = handed {
                            // A client's swap moves on from the conversation or the workspace a
                            // revert was previewed in, as the runtime's own transitions do.
                            if moves_on {
                                changes.release_preview().await;
                            }
                            // A client that moved the session itself leaves its record to the
                            // runtime.
                            if let Some(cwd) = moved_to {
                                let moved = match &mut *store.lock().await {
                                    Some(store) => Some(
                                        store
                                            .move_local(
                                                &cwd,
                                                &params.change_stores,
                                                &params.snapshots,
                                            )
                                            .await,
                                    ),
                                    None => None,
                                };
                                match moved {
                                    Some(Ok(moved)) => changes = moved,
                                    Some(Err(error)) => {
                                        let _ = EventSender::new(agent_tx.clone(), run_id).send(
                                            AgentEvent::Error {
                                                message: format!("{PERSIST_FAILED}: {error}"),
                                            },
                                        );
                                    }
                                    None => {}
                                }
                            }
                        }
                        let owed_at = match &request {
                            TransitionRequest::Swap(handed) => {
                                let relocated = match &handed.swap {
                                    Swap::Local { cwd, .. } => {
                                        params.initial_wd.clone_from(cwd);
                                        // What the boundary starts works where the session moves.
                                        assembler.rebind_local(cwd, None);
                                        peer.relocate(cwd);
                                        true
                                    }
                                    Swap::Remote(_) => {
                                        peer.close();
                                        false
                                    }
                                    _ => false,
                                };
                                handed.runtimes.is_none().then_some(relocated)
                            }
                            _ => Some(false),
                        };
                        if let Some(relocated) = owed_at {
                            owed.start(
                                &mut assembler,
                                &mut background,
                                &mut workflow,
                                params.initial_wd.clone(),
                                relocated,
                            )
                            .await;
                            owed.restart_automations(
                                &mut automations,
                                peer.current().as_ref(),
                                params.initial_wd.clone(),
                            )
                            .await;
                        }
                        let mut live = LiveSession {
                            session_id: Some(params.session_id.id()),
                            assembler: &mut assembler,
                            sidecars: &mut sidecars,
                            history: &mut history,
                            code: &mut code,
                            cancels: &cancels,
                            events: &events,
                            errors: agent_tx.clone().into(),
                        };
                        let (transition, reply) = match request {
                            TransitionRequest::Rewind { message, response } => {
                                let saving = Saving {
                                    model_spec: live.assembler.model_slot().load().model.spec(),
                                    permissions: &permissions,
                                };
                                let rewound = if !queue_rx.is_empty() {
                                    Err(RewindError::PromptsWaiting)
                                } else if let Some(store) = &mut *store.lock().await {
                                    changes.release_preview().await;
                                    store.rewind_before(live.history, message, saving).await
                                } else {
                                    Err(RewindError::Unstored)
                                };
                                let rewound = match rewound {
                                    Ok((before, history, report)) => {
                                        live.transition(Swap::History {
                                            history,
                                            model: None,
                                        })
                                        .await;
                                        report_restore(params.tab.restore_reports.as_ref(), report);
                                        Ok(before)
                                    }
                                    Err(error) => Err(error),
                                };
                                let _ = response.send(rewound);
                                continue;
                            }
                            TransitionRequest::Revert { action, response } => {
                                let restored = if !queue_rx.is_empty() {
                                    Err(RewindError::PromptsWaiting)
                                } else if let Some(store) = &mut *store.lock().await {
                                    let files = FileScope {
                                        workspace: live.assembler.base().workspace_session.as_ref(),
                                        config: &params.snapshots,
                                    };
                                    let saving = Saving {
                                        model_spec: live.assembler.model_slot().load().model.spec(),
                                        permissions: &permissions,
                                    };
                                    match action {
                                        RevertAction::Revert { item_id, mode } => {
                                            store
                                                .revert(&mut changes, files, item_id, mode, saving)
                                                .await
                                        }
                                        RevertAction::Unrevert => {
                                            store.unrevert(&mut changes, files, saving).await
                                        }
                                    }
                                } else {
                                    Err(RewindError::Unstored)
                                };
                                let restored = match restored {
                                    Ok((outcome, history, report)) => {
                                        if let Some(history) = history {
                                            live.transition(Swap::History {
                                                history,
                                                model: None,
                                            })
                                            .await;
                                        }
                                        report_restore(params.tab.restore_reports.as_ref(), report);
                                        Ok(outcome)
                                    }
                                    Err(error) => Err(error),
                                };
                                let _ = response.send(restored);
                                continue;
                            }
                            TransitionRequest::Apply { transition, reply } => (transition, reply),
                            TransitionRequest::Swap(swap) => {
                                Box::pin(live.take_up(*swap)).await;
                                swap_ledger.took_up();
                                continue;
                            }
                        };
                        match transition {
                            Transition::Restore {
                                history: items,
                                rewrite_generation,
                                model,
                            } => {
                                let model_spec = model.as_ref().map_or_else(
                                    || live.assembler.model_slot().load().model.spec(),
                                    |slot| slot.model.spec(),
                                );
                                changes.release_preview().await;
                                let restored = match History::restored(items) {
                                    Ok(restored) => match &mut *store.lock().await {
                                        Some(store) => store
                                            .restore(
                                                restored,
                                                rewrite_generation,
                                                None,
                                                Saving {
                                                    model_spec,
                                                    permissions: &permissions,
                                                },
                                            )
                                            .await
                                            .map_err(|error| {
                                                ControlError::Failed(format!(
                                                    "{PERSIST_FAILED}: {error}"
                                                ))
                                            }),
                                        None => Err(ControlError::Failed(
                                            SESSION_DATABASE_UNAVAILABLE.to_owned(),
                                        )),
                                    },
                                    Err(error) => Err(ControlError::Failed(error.to_string())),
                                };
                                let receipt = match restored {
                                    Ok(history) => {
                                        if let Some(slot) = &model {
                                            live_model.store(Arc::new((
                                                Arc::clone(&slot.provider),
                                                Arc::new(slot.model.clone()),
                                            )));
                                        }
                                        Ok(live.transition(Swap::History { history, model }).await)
                                    }
                                    Err(error) => Err(error),
                                };
                                reply.send(receipt);
                            }
                            Transition::Profile { name, profile } => {
                                let saved = match &mut *store.lock().await {
                                    Some(store) => {
                                        store.save_profile(&name).await.map_err(|error| {
                                            ControlError::Failed(format!(
                                                "{PERSIST_FAILED}: {error}"
                                            ))
                                        })
                                    }
                                    None => Err(ControlError::Failed(
                                        SESSION_DATABASE_UNAVAILABLE.to_owned(),
                                    )),
                                };
                                let receipt = match saved {
                                    Ok(()) => Ok(live.transition(Swap::Profile(profile)).await),
                                    Err(error) => Err(error),
                                };
                                reply.send(receipt);
                            }
                            Transition::Rebind(target) => {
                                let (previous, change) = match *target {
                                    WorkspaceRebindTarget::Remote { previous, change } => {
                                        (previous, change)
                                    }
                                    WorkspaceRebindTarget::Local {
                                        cwd,
                                        permissions: config,
                                    } => {
                                        if live.assembler.base().workspace_session.is_some()
                                            || params.host_cwd.is_some()
                                        {
                                            reply.send(Err(ControlError::Unsupported(
                                                UnsupportedControl::LocalWorkspace,
                                            )));
                                            continue;
                                        }
                                        if !queue_rx.is_empty()
                                            || subagent_cancels.active_count() > 0
                                            || workflow
                                                .as_ref()
                                                .is_some_and(|workflow| workflow.active_count() > 0)
                                        {
                                            reply.send(Err(ControlError::Failed(
                                                LOCAL_CD_BUSY.into(),
                                            )));
                                            continue;
                                        }
                                        // Boxed: inline, these futures grow the session loop's future
                                        // past an ACP session thread's stack.
                                        let moved = Box::pin(async {
                                            let _background =
                                                prepare_background_transition(background.as_ref())
                                                    .await
                                                    .map_err(ControlError::Failed)?;
                                            let moved = match &mut *store.lock().await {
                                                Some(store)
                                                    if store
                                                        .session
                                                        .meta
                                                        .pending_revert
                                                        .is_some() =>
                                                {
                                                    Err(LOCAL_CD_REVERT_PENDING.to_owned())
                                                }
                                                Some(store) => store
                                                    .move_local(
                                                        &cwd,
                                                        &params.change_stores,
                                                        &params.snapshots,
                                                    )
                                                    .await
                                                    .map_err(|error| {
                                                        format!("{PERSIST_FAILED}: {error}")
                                                    }),
                                                None => {
                                                    Err(SESSION_DATABASE_UNAVAILABLE.to_owned())
                                                }
                                            }
                                            .map_err(ControlError::Failed)?;
                                            changes.release_preview().await;
                                            changes = moved;
                                            permissions.set_project_with_config(&cwd, config);
                                            params.initial_wd.clone_from(&cwd);
                                            peer.relocate(&cwd);
                                            live.assembler.base_mut().changes =
                                                changes.recorder.clone();
                                            let mcp = match &params.mcp_start {
                                                Some(start) => Some(start(cwd.clone()).await),
                                                None => None,
                                            };
                                            let receipt = live
                                                .transition(Swap::Local {
                                                    cwd: cwd.clone(),
                                                    mcp: mcp.clone(),
                                                })
                                                .await;
                                            if let Some(mcp) = mcp {
                                                live_mcp.replace(mcp.clone());
                                                if let Some(previous) =
                                                    std::mem::replace(&mut params.mcp_handle, mcp)
                                                    && !params.tab.shares_mcp
                                                {
                                                    previous.shutdown().await;
                                                }
                                            }
                                            owed.start(
                                                live.assembler,
                                                &mut background,
                                                &mut workflow,
                                                cwd.clone(),
                                                true,
                                            )
                                            .await;
                                            owed.restart_automations(
                                                &mut automations,
                                                peer.current().as_ref(),
                                                cwd,
                                            )
                                            .await;
                                            Ok(receipt)
                                        })
                                        .await;
                                        reply.send(moved);
                                        continue;
                                    }
                                };
                                let RemoteDirectoryChange {
                                    workspace,
                                    binding,
                                    context,
                                    display_path: cwd,
                                } = *change;
                                if !queue_rx.is_empty()
                                    || background.as_ref().is_some_and(|tasks| {
                                        tasks.active_count() > 0 || tasks.has_pending()
                                    })
                                    || live
                                        .assembler
                                        .base()
                                        .workspace_session
                                        .as_ref()
                                        .is_none_or(|current| current.cursor() != &previous)
                                {
                                    reply.send(Err(ControlError::Failed(
                                        "cd: session has queued work or its cursor changed".into(),
                                    )));
                                    continue;
                                }
                                let rebind = || WorkspaceRebind {
                                    workspace: workspace.clone(),
                                    context: Arc::clone(&context),
                                    cwd: cwd.clone(),
                                };
                                let reservation = match WorkspaceReservation::hold(
                                    background.as_ref(),
                                    workflow.as_ref(),
                                    subagent_cancels.active_count(),
                                    rebind(),
                                )
                                .await
                                {
                                    Ok(reservation) => reservation,
                                    Err(error) => {
                                        reply.send(Err(ControlError::Failed(error)));
                                        continue;
                                    }
                                };
                                let persisted = if permissions
                                    .replace_remote_permission_asset(context.permissions())
                                    .is_err()
                                {
                                    Err("cd: remote permission policy could not be refreshed"
                                        .to_owned())
                                } else if let Some(store) = &mut *store.lock().await {
                                    let previous = store.session.clone();
                                    let result = match store
                                        .session
                                        .replace_workspace_cursor(binding.clone())
                                    {
                                        Ok(()) => {
                                            store.session.set_cwd(cwd.clone());
                                            store.record_kept().await
                                        }
                                        Err(error) => Err(error),
                                    };
                                    if result.is_err() {
                                        store.session = previous;
                                    }
                                    result.map_err(|_| {
                                        "cd: remote workspace cursor could not be persisted"
                                            .to_owned()
                                    })
                                } else {
                                    Err("cd: session persistence is unavailable".to_owned())
                                };
                                let fatal = persisted.is_ok();
                                let receipt = match persisted {
                                    Ok(()) => {
                                        changes.release_preview().await;
                                        if let Some(environment) = &mut params.remote_environment {
                                            environment.cwd = cwd.clone();
                                        }
                                        let receipt = live.transition(Swap::Remote(rebind())).await;
                                        reservation.commit().await.map(|()| receipt)
                                    }
                                    Err(error) => Err(error),
                                };
                                if receipt.is_ok() {
                                    if let Some(state) = &remote_workspace {
                                        let Ok(mut state) = state.lock() else {
                                            permissions.invalidate_remote_permission_asset();
                                            reply.send(Err(ControlError::Failed(
                                                "remote workspace state is unavailable".into(),
                                            )));
                                            break;
                                        };
                                        state.session = workspace;
                                        state.binding = binding;
                                        state.cwd = cwd;
                                    }
                                } else {
                                    permissions.invalidate_remote_permission_asset();
                                }
                                let fatal = fatal && receipt.is_err();
                                reply.send(receipt.map_err(ControlError::Failed));
                                if fatal {
                                    break;
                                }
                            }
                        }
                        continue;
                    }
                };
                if let Some(mode) = mode_route.mode.load_full() {
                    input.mode = (*mode).clone();
                }
                {
                    let selected = lock_selected(&selected);
                    input.thinking.clone_from(&selected.reasoning.thinking);
                    input.fast = selected.reasoning.fast;
                }
                // A client that holds the plan names it in every input it sends, and publishes
                // it for the runs it sends none for.
                if input.plan.is_none() {
                    match &client_plan {
                        Some(plan) if automatic => {
                            input.plan = plan.load_full().map(|plan| (*plan).clone());
                        }
                        Some(_) => {}
                        None => {
                            if let Some(store) = &*store.lock().await {
                                input.plan = store
                                    .session
                                    .meta
                                    .plan_target
                                    .as_ref()
                                    .map(PlanTarget::from);
                            }
                        }
                    }
                }
                if !automatic {
                    continuation = Some((input.mode.clone(), input.thinking.clone(), input.fast));
                    prompted_plan.store(input.plan.clone().map(Arc::new));
                }
                for queued in &mut batched {
                    queued.mode.clone_from(&input.mode);
                    queued.thinking.clone_from(&input.thinking);
                    queued.fast = input.fast;
                }
                if let Some(queued_run) = &queued_run {
                    queued_run.steer_in(input.mode.clone());
                }
                let started = Instant::now();
                let workflow_delivery = match &workflow {
                    Some(workflow) => match completion_messages(workflow).await {
                        Ok(messages) => messages,
                        Err(message) => {
                            let _ = EventSender::new(agent_tx.clone(), run_id)
                                .send(AgentEvent::Error { message });
                            stop_latch.stop(background.as_ref(), Some(workflow)).await;
                            if let Some(run) = armed {
                                run.finish();
                            }
                            run_id += 1;
                            continue;
                        }
                    },
                    None => Vec::new(),
                };
                let mut delivery = match &background {
                    Some(tasks) => match tasks.claim_messages() {
                        Ok(messages) => Some(BackgroundDelivery {
                            tasks: tasks.clone(),
                            messages,
                        }),
                        Err(message) => {
                            let _ = EventSender::new(agent_tx.clone(), run_id)
                                .send(AgentEvent::Error { message });
                            if let Err(error) = tasks.stop().await {
                                warn!(%error, "background stop failed");
                            }
                            if let Some(run) = armed {
                                run.finish();
                            }
                            run_id += 1;
                            continue;
                        }
                    },
                    None => None,
                };
                // The runtime records an item delivered as it hands it over, so the claim comes
                // after everything that could still call this turn off.
                let claim = match &automations {
                    Some(automations) if delivering && queue_rx.is_empty() => {
                        automations.shared.claim().await
                    }
                    _ => None,
                };
                if let (Some(automations), Some(claim)) = (&automations, &claim) {
                    let before = goal.snapshot().as_ref().map(SessionGoal::from);
                    automations.set_goal(&goal, claim);
                    let after = goal.snapshot();
                    if after.as_ref().map(SessionGoal::from) != before {
                        announce_goal(&host_events, after.as_ref());
                    }
                    if let Some(store) = &mut *store.lock().await {
                        store.write_goal_log();
                    }
                    input.preamble.push(claim_message(claim));
                }
                if automatic
                    && !resumes
                    && !peer_woken
                    && input.preamble.is_empty()
                    && workflow_delivery.is_empty()
                    && delivery
                        .as_ref()
                        .is_none_or(|delivery| delivery.messages.is_empty())
                {
                    continue;
                }
                resumed_checkin = false;
                if autopilots_run && let Some(autopilot) = &autopilot {
                    count_autopilot_continuation(autopilot, &host_events);
                }
                continuation.get_or_insert_with(|| {
                    (input.mode.clone(), input.thinking.clone(), input.fast)
                });
                run_epoch = cancels.epoch();
                let background_messages = delivery
                    .as_ref()
                    .map_or(0, |delivery| delivery.messages.len());
                if let Some(delivery) = &delivery {
                    input
                        .preamble
                        .splice(0..0, delivery.messages.iter().cloned());
                }
                input.preamble.extend(workflow_delivery.iter().cloned());
                let closes_interruption = run_notice.close();
                let resumed = held_resume.take_reminder().is_some_and(|(nudge, resume)| {
                    input.preamble.insert(0, nudge);
                    input.resume |= resume;
                    resume
                });
                let opened = match &mut *store.lock().await {
                    Some(store) => {
                        if let Err(error) = changes
                            .run_started(
                                &store.session,
                                assembler.base().workspace_session.as_ref(),
                            )
                            .await
                        {
                            warn!(%error, "reverted files not settled");
                        }
                        Some(store.open_run(resumed))
                    }
                    None => None,
                };
                if let Some(opened) = opened
                    && let Err(error) = opened.acked().await
                {
                    warn!(%error, "open run not recorded");
                }
                let started_by = match claim {
                    Some(OutboxClaim {
                        automation,
                        fire_id,
                        ..
                    }) => StartedBy::Automation {
                        automation,
                        fire_id,
                    },
                    None => origin.unwrap_or_else(|| {
                        wake_origin(woken, workflow_delivery.len(), background_messages)
                    }),
                };
                let started_run = InteractiveRun {
                    run_id,
                    started,
                    automatic,
                    started_by: Some(started_by.clone()),
                    closes_interruption,
                    task_event_ids: input
                        .preamble
                        .iter()
                        .filter_map(|message| {
                            message
                                .task_event
                                .as_ref()
                                .map(|origin| origin.event_id.clone())
                        })
                        .collect(),
                    workflow_events: workflow_delivery
                        .iter()
                        .filter_map(|message| message.workflow_event.clone())
                        .collect(),
                    automation_events: input
                        .preamble
                        .iter()
                        .filter_map(|message| message.automation_event.clone())
                        .collect(),
                };
                session_queue.hold_automatic_runs(run_id);
                run_starts.publish(&started_run);
                if let Some(steward) = peer.steward() {
                    steward.started(run_kind == RunKind::PeerWake, held_wakes.suppressed());
                }
                if background_enabled {
                    let _ = run_tx.send(started_run);
                }
                match (&automations, &client_automations) {
                    (Some(automations), Some(_)) => {
                        automations.shared.run_started(
                            run_id,
                            started_by,
                            automations.shared.cost(),
                        );
                    }
                    (Some(automations), None) => {
                        let title = session_title(&store).await;
                        automations.run_started(run_id, started_by, &title, &goal);
                    }
                    (None, _) => {}
                }
                let input_mode = input.mode.clone();
                let input_reasoning = (input.thinking.clone(), input.fast);
                let session_plan = input.session_plan();
                let Some(run) = armed else {
                    continue;
                };
                let stop = cancel_on_stop(&cancels, &run, &cancel_rx);
                let cancel = run.token().clone();
                drop(admission);

                assembler.mcp_ready(&cancel).await;

                let event_tx = EventSender::new(agent_tx.clone(), run_id);
                let error_tx = event_tx.clone();
                assembler.adopt_settings();
                let prepared = async {
                    if let Some(message) = run_refusal() {
                        return Err(AgentError::Tool {
                            tool: SESSION_STOP.into(),
                            message: message.into(),
                        });
                    }
                    if let Some(selected) = model_rx.try_iter().last() {
                        select_model(
                            &assembler,
                            &live_model,
                            selected,
                            (&params.model_policy, params.timeouts),
                        )
                        .await?;
                    }
                    let route = assembler.route(&input_mode, keeps_route).await?;
                    batched.insert(0, input);
                    assembler.prepare(&history, &mut batched, route).await
                }
                .await;
                let turn = match prepared {
                    Ok(turn) => turn,
                    Err(error) => {
                        error!(%error, "failed to prepare turn");
                        let _ = error_tx.send(AgentEvent::Error {
                            message: error.user_message(),
                        });
                        queued_run
                            .iter_mut()
                            .for_each(|run| run.fail(&session_queue));
                        stop.cancel().await;
                        run.finish();
                        cancel_rx.drain();
                        stop_latch
                            .stop(background.as_ref(), workflow.as_ref())
                            .await;
                        run_id += 1;
                        continue;
                    }
                };
                // A client that hands over its model slot records every pick there, so a switch
                // still pending as a run starts was meant for one that ended.
                if params.tab.model.is_some() {
                    drop(cancels.control().live.take_pending());
                }
                let wiring = TurnWiring {
                    event_tx,
                    answers: Some(Arc::clone(&answer_rx)),
                    interrupts: Some(Arc::clone(&queue_rx) as Arc<dyn InterruptSource>),
                    cancel: cancel.clone(),
                    goal: goal.clone(),
                    code: code.clone(),
                    cache_warmer: sidecars.cache_warmer(),
                    autopilot: autopilot.clone(),
                    retry_now: Some(cancels.control().retry_now.clone()),
                    live: Some(cancels.control().live.clone()),
                    peer_checkpoint: params.tab.peer_checkpoint || peer.current().is_some(),
                };

                sidecars.before_turn(&assembler, &turn).await;
                if let Some(slot) = &params.tab.changes {
                    changes.share(slot);
                    assembler.base_mut().changes = changes.recorder.clone();
                }
                let mut agent = assembler.build_agent(&mut history, turn, wiring);
                run_end.arm(run_id);
                let result = run_inputs(&mut agent, batched, run_kind).await;
                let route = agent.conversation_route();
                drop(agent);
                // A client that hands over its model slot picks there, also while a run streams,
                // so the route the run ended on never overwrites its pick.
                if params.tab.model.is_none() {
                    adopt_conversation_route(&assembler, &live_model, route);
                }
                assembler.finish_turn();
                // A stop that lands as the run ends is still a stop.
                let stopped = stop.cancel().await.unwrap_or_default();
                let cancelled = stopped || cancel.is_cancelled();
                run.finish();
                sidecars.after_turn(&assembler);

                if cancelled || !matches!(result, Ok(DoneReason::EndTurn)) {
                    cancels.bump_epoch();
                    cancel_rx.drain();
                    stop_latch
                        .stop(background.as_ref(), workflow.as_ref())
                        .await;
                }

                if let Err(ref e) = result {
                    error!(error = %e, "agent error");
                    let _ = error_tx.send(AgentEvent::Error {
                        message: e.user_message(),
                    });
                    queued_run
                        .iter_mut()
                        .for_each(|run| run.fail(&session_queue));
                }

                let ended_badly = match &result {
                    _ if cancelled => Some(WAKES_SUPPRESSED_STOP_REQUESTED),
                    Ok(reason) => suppression_after_done(*reason),
                    Err(_) => Some(WAKES_SUPPRESSED_RUN_ERROR),
                };
                if let Some(reason) = ended_badly {
                    held_wakes.suppress(reason);
                }

                let staged = if let Some(store) = &mut *store.lock().await {
                    store.set_mode(&input_mode);
                    store.set_reasoning(&input_reasoning.0, input_reasoning.1);
                    if let Some(plan) = session_plan {
                        store.bind_plan(plan);
                    }
                    if matches!(result, Ok(DoneReason::Cancelled)) {
                        store.kill_unfinished_subagents();
                    }
                    store.settle_open_run(
                        background
                            .as_ref()
                            .is_some_and(BackgroundTasks::interrupting),
                    );
                    held_wakes.save(&mut store.session.meta);
                    Some(store.stage_run(
                        &saved_run,
                        &history,
                        assembler.model_slot().load().model.spec(),
                        &permissions,
                    ))
                } else {
                    None
                };
                // `None` without a store to save to, else whether the save went through.
                let mut saved = None;
                if let Some(staged) = staged {
                    let stored = store_run(staged, run_id).await;
                    if let Err(error) = &stored {
                        let _ = EventSender::new(raw_tx.clone(), run_id).send(AgentEvent::Error {
                            message: format!("{PERSIST_FAILED}: {error}"),
                        });
                        owe_save(&mut retry, &error.to_string());
                    }
                    saved = Some(stored.is_ok());
                }
                for done in run_end.release() {
                    let _ = raw_tx.send_async(done).await;
                }
                match saved {
                    // The client accepts what a run delivered once its own save holds it.
                    _ if persistence == Duty::Client => {}
                    Some(true) => {
                        let mut claimed =
                            owed_save.take().map(|(_, owed)| owed).unwrap_or_default();
                        claimed.extend(workflow_delivery);
                        settle_saved_delivery(
                            background.as_ref(),
                            workflow.as_ref(),
                            peer.current().as_ref(),
                            &history,
                            &claimed,
                            &mut retry,
                            &error_tx,
                            &stop_latch,
                        )
                        .await;
                    }
                    // What the run took stays claimed for the save's retry.
                    Some(false) => {
                        if let Some(delivery) = &mut delivery {
                            delivery.messages.clear();
                        }
                        let mut owed = owed_save.take().map(|(_, owed)| owed).unwrap_or_default();
                        owed.extend(workflow_delivery);
                        owed_save = Some((run_id, owed));
                    }
                    None => {
                        if let Some(tasks) = &background {
                            if let Err(error) = tasks.finalize_messages(&[]).await {
                                warn!(%error, "background claim reconciliation after failed save failed");
                            }
                            let _ = error_tx.send(AgentEvent::Error {
                                message: SESSION_DATABASE_UNAVAILABLE.to_owned(),
                            });
                            stop_latch
                                .stop(background.as_ref(), workflow.as_ref())
                                .await;
                        }
                        if let Some(workflow) = &workflow
                            && let Err(message) =
                                acknowledge_workflow_messages(workflow, &workflow_delivery).await
                        {
                            let _ = error_tx.send(AgentEvent::Error { message });
                            stop_latch.stop(background.as_ref(), Some(workflow)).await;
                        }
                    }
                }
                if background_enabled
                    && workflow
                        .as_ref()
                        .is_some_and(|workflow| workflow.pending_completions() > 0)
                {
                    let _ = workflow_wake_tx.try_send(());
                }
                if let Some(steward) = peer.steward() {
                    steward.rest(&session_title(&store).await, held_wakes.suppressed());
                }
                run_id += 1;
            }

            // Automations stop first, so no firing outlives the work it may have started, and
            // the final save keeps the stopped runtime's last controls. Active runs are
            // interrupted and their agents drained before the session is saved, so nothing
            // writes to it afterwards.
            let stopped = work.shutdown(|| subagent_cancels.cancel_all()).await;
            changes.release_preview().await;
            if let Some(relay) = host_relay {
                relay.await;
            }
            if let Err(message) = stopped {
                let _ =
                    EventSender::new(agent_tx.clone(), run_id).send(AgentEvent::Error { message });
            }
            drop(assembler);
            // Its warmer holds a sender for its last episode, which it emits
            // on drop.
            drop(sidecars);
            drop(agent_tx);
            event_forwarder.await;
            if let Some(store) = &mut *store.lock().await {
                store.sync_permissions(&permissions);
                // A stop sent as the session closed still holds wakes on the next load.
                if cancel_rx.drain().count() > 0 {
                    held_wakes.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
                    held_wakes.save(&mut store.session.meta);
                }
                if let Some(controls) = peer.controls() {
                    store.session.meta.peer_controls = Some(controls);
                }
                if let Err(error) = store.barrier().acked().await {
                    let _ = EventSender::new(raw_tx.clone(), run_id).send(AgentEvent::Error {
                        message: format!("{PERSIST_FAILED}: {error}"),
                    });
                }
            }

            peer.shut();
            if let Some(handle) = params.mcp_handle.filter(|_| !params.tab.shares_mcp) {
                handle.shutdown().await;
            }
        }
    });

    Ok(InteractiveHandle {
        event_rx,
        events,
        run_rx,
        run_starts: host_run_starts,
        background,
        interrupted,
        restored: restored_interruption,
        resources,
        tool_names,
        queue: session_queue,
        open,
        answers,
        cancels,
        task_conversations,
        prompted_plan,
        choices,
        cancel_tx,
        subagent_cancels,
        model_tx,
        model_route,
        context,
        tools_preview,
        btw_prompt,
        shares,
        session_id: session_ref,
        session_lease,
        state_dir,
        permissions,
        saved_run,
        goal,
        automations: live_automations,
        automation_feed,
        mcp: live_mcp,
        #[cfg(test)]
        automation_events,
        work,
        autopilot,
        aside: Some(aside),
        host_events,
        autopilot_check,
        store: host_store,
        writer: host_writer,
        persistence: host_persistence,
        run_gate: host_run_gate,
        restore_guard: params.tab.restore_guard.clone(),
        submission_refusal: host_submission_refusal,
        mode_route,
        transition_tx,
        remote_workspace,
        goal_deferral: host_goal_deferral,
        #[cfg(test)]
        pick_hold: host_pick_hold,
        task,
    })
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

async fn session_title(store: &Mutex<Option<SessionStore>>) -> String {
    store
        .lock()
        .await
        .as_ref()
        .map(|store| store.session.title.clone())
        .unwrap_or_default()
}

/// The loop's side of [`InteractiveModeRoute::adopt`]: nobody waits on the
/// outcome, so a failure is logged.
async fn adopt_mode(
    route: &InteractiveModeRoute,
    cancels: &RunCancels,
    permissions: &PermissionManager,
    work: &SessionRuntimes,
    events: &flume::WeakSender<Envelope>,
) {
    if let Err(error) = route.adopt(cancels, permissions, work, events).await {
        warn!(%error, "mode change could not be adopted");
    }
}

/// Puts the session's stop signal on `run` until the returned task is
/// cancelled. It names the run, so a stop meant for it never reaches a later one.
fn cancel_on_stop(
    cancels: &Arc<RunCancels>,
    run: &ArmedRun,
    stops: &flume::Receiver<()>,
) -> smol::Task<bool> {
    let cancels = Arc::clone(cancels);
    let stops = stops.clone();
    let run_id = run.run_id();
    smol::spawn(async move {
        let stopped = stops.recv_async().await.is_ok();
        if stopped {
            cancels.cancel(CancelTarget::Run(run_id));
        }
        stopped
    })
}

/// A runtime a session starts that a test can refuse it.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy)]
pub enum Refusable {
    Background,
    Workflows,
}

#[cfg(any(test, feature = "test-support"))]
static REFUSED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Refuses its runtime to the next session that starts one, until dropped.
#[cfg(any(test, feature = "test-support"))]
pub struct Refuse(Refusable);

#[cfg(any(test, feature = "test-support"))]
impl Refuse {
    pub fn next(runtime: Refusable) -> Self {
        REFUSED[runtime as usize].store(true, Ordering::SeqCst);
        Self(runtime)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for Refuse {
    fn drop(&mut self) {
        REFUSED[self.0 as usize].store(false, Ordering::SeqCst);
    }
}

#[cfg(any(test, feature = "test-support"))]
fn refused(runtime: Refusable) -> bool {
    REFUSED[runtime as usize].swap(false, Ordering::SeqCst)
}

/// The session's background tasks, or none when they cannot start: the session then runs
/// without them until a boundary starts them.
async fn start_background(state_dir: StateDir, session_id: CaudraId) -> Option<BackgroundTasks> {
    #[cfg(any(test, feature = "test-support"))]
    if refused(Refusable::Background) {
        return None;
    }
    BackgroundTasks::spawn(state_dir, session_id)
        .await
        .map_err(|error| warn!(%error, %session_id, "{BACKGROUND_UNAVAILABLE}"))
        .ok()
}

/// Starts what a boundary owes the session when no owner handed it runtimes: the background
/// tasks that never started, a workflow runtime the config now enables or, once the session
/// relocated, one restarted where it now is, and the automations that start stopped.
struct OwedRuntimes<StartAt> {
    background_enabled: bool,
    state_dir: StateDir,
    session_id: CaudraId,
    work: SessionRuntimes,
    resources: SessionResourceSlot,
    workflow_start_at: StartAt,
    automation_launch: Option<AutomationLaunch>,
    store: Arc<Mutex<Option<SessionStore>>>,
    mode_route: Arc<InteractiveModeRoute>,
    autopilot: Option<AutopilotHandle>,
    live_automations: Live<AutomationHandle>,
}

impl<StartAt: Fn(&TurnAssembler, PathBuf) -> Option<WorkflowStart>> OwedRuntimes<StartAt> {
    /// Brings `background` and `workflow` up to date at `cwd`, and the turns and readers with
    /// them once anything started.
    async fn start(
        &self,
        assembler: &mut TurnAssembler,
        background: &mut Option<BackgroundTasks>,
        workflow: &mut Option<WorkflowHandle>,
        cwd: PathBuf,
        relocated: bool,
    ) {
        assembler.adopt_settings();
        let recovered = self.background_enabled && background.is_none();
        if recovered {
            *background = start_background(self.state_dir.clone(), self.session_id).await;
        }
        let retired = relocated && self.work.workflow().is_some();
        if retired {
            self.work.retire_workflow().await;
        }
        let owed_workflow = self
            .work
            .workflow()
            .is_none()
            .then(|| (self.workflow_start_at)(assembler, cwd))
            .flatten();
        if !(recovered || retired || owed_workflow.is_some()) {
            return;
        }
        if let Err(error) = self
            .work
            .start(WorkStart {
                workflow: owed_workflow,
                background: background.clone(),
                automations: None,
            })
            .await
        {
            warn!(%error, session_id = %self.session_id, "session runs without workflows");
        }
        *workflow = self.work.workflow();
        assembler.set_workflow(workflow.clone());
        assembler.base_mut().background = background.clone();
        let readers = SessionReadResources {
            background: background.clone(),
            workflow: workflow.clone(),
            ..SessionReadResources::clone(&self.resources.load())
        };
        self.resources.replace(Arc::new(readers));
    }

    /// Restarts at `cwd`, on the workflow runtime [`Self::start`] started, the automations it
    /// stopped, with the controls they had.
    async fn restart_automations(
        &self,
        automations: &mut Option<Arc<SdkAutomations>>,
        peer: Option<&PeerSession>,
        cwd: PathBuf,
    ) {
        if self.work.automations().is_some() {
            return;
        }
        let Some(previous) = automations.take() else {
            return;
        };
        *automations = match (&self.automation_launch, &mut *self.store.lock().await) {
            (Some(launch), Some(store)) => {
                if previous.handle().is_booted() {
                    store.session.meta.automations = Some(saved_controls(previous.handle()));
                }
                PendingAutomations::new(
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
        if let (Some(peer), Some(automations)) = (peer, &*automations) {
            automations.attach_peer(peer);
        }
        self.live_automations.replace(
            automations
                .as_ref()
                .map(|automations| automations.handle().clone()),
        );
    }
}

/// Stops the session's work, and says whether it stopped.
pub(crate) async fn stop_session_work(
    background: Option<&BackgroundTasks>,
    workflow: Option<&WorkflowHandle>,
) -> bool {
    drain_work(background, workflow)
        .await
        .inspect_err(|error| warn!(%error, "session work stop failed"))
        .is_ok()
}

/// Refuses the session's runs once its work failed to stop, until a later stop goes through,
/// as the TUI's delivery fence does.
#[derive(Default)]
struct StopLatch(AtomicBool);

impl StopLatch {
    async fn stop(&self, background: Option<&BackgroundTasks>, workflow: Option<&WorkflowHandle>) {
        let stopped = stop_session_work(background, workflow).await;
        self.0.store(!stopped, Ordering::Release);
    }

    fn refusal(&self) -> Option<&'static str> {
        self.0
            .load(Ordering::Acquire)
            .then_some(STOP_FAILED_REFUSAL)
    }
}

pub(crate) async fn prepare_background_transition(
    background: Option<&BackgroundTasks>,
) -> Result<Option<BackgroundTransition>, String> {
    let Some(background) = background else {
        return Ok(None);
    };
    if background.active_count() > 0 || background.has_pending() {
        return Err("Workspace changes require quiescent background tasks".into());
    }
    let transition = background.suspend()?;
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
/// reports and peer messages `history` carries are accepted, the workflow completions
/// `claimed` names are acknowledged, and a retrying delivery recovers. Work whose state
/// cannot be settled stops through `stop_latch`.
#[allow(clippy::too_many_arguments)]
async fn settle_saved_delivery(
    background: Option<&BackgroundTasks>,
    workflow: Option<&WorkflowHandle>,
    peer: Option<&PeerSession>,
    history: &History,
    claimed: &[Message],
    retry: &mut DeliveryRetry,
    events: &EventSender,
    stop_latch: &StopLatch,
) {
    if let Some(recovered) = retry.recover() {
        info!(
            attempts = recovered.attempts,
            "session save recovered; deliveries resume"
        );
    }
    if let Some(peer) = peer {
        peer.checkpoint(history.active_items());
    }
    if let Some(tasks) = background
        && let Err(message) = finalize_background_history(tasks, history.as_slice()).await
    {
        let _ = events.send(AgentEvent::Error { message });
        stop_latch.stop(background, workflow).await;
    }
    if let Some(runs) = workflow
        && let Err(message) = acknowledge_workflow_messages(runs, claimed).await
    {
        let _ = events.send(AgentEvent::Error { message });
        stop_latch.stop(background, workflow).await;
    }
}

/// Backs delivery off after a failed save, leaving running work alone: what the save
/// held stays claimed until a later one goes through.
fn owe_save(retry: &mut DeliveryRetry, error: &str) {
    let scheduled = retry.fail(Instant::now());
    warn!(
        attempt = scheduled.attempt,
        retry_in_ms = scheduled.delay.as_millis(),
        %error,
        "session save failed; delivery retrying"
    );
}

pub async fn spawn_interactive(
    params: InteractiveParams,
) -> Result<InteractiveHandle, InteractiveStartError> {
    let prepared = prepare_interactive(params).await?;
    spawn_prepared_interactive(prepared).await
}

async fn completion_messages(workflow: &WorkflowHandle) -> Result<Vec<Message>, String> {
    if workflow.pending_completions() == 0 {
        return Ok(Vec::new());
    }
    let runs = match workflow
        .request(WorkflowRequest::Status { run_id: None })
        .await
    {
        Ok(WorkflowResponse::Runs(runs)) => runs,
        Ok(_) => return Err("Workflow status unavailable while claiming completions".into()),
        Err(error) => return Err(error.to_string()),
    };
    let mut messages = Vec::new();
    for run in runs.into_iter().filter(|run| run.outbox_pending) {
        let origin = WorkflowEventOrigin {
            run_id: run.run_id.clone(),
            revision: run.revision,
        };
        if workflow
            .received_completion(origin.clone())
            .await
            .map_err(|error| error.to_string())?
        {
            workflow
                .request(WorkflowRequest::AckCompletion {
                    run_id: origin.run_id,
                    revision: origin.revision,
                })
                .await
                .map_err(|error| error.to_string())?;
        } else {
            messages.push(Message::workflow_observation(
                completion_block(&run),
                origin,
            ));
        }
    }
    Ok(messages)
}

async fn acknowledge_workflow_messages(
    workflow: &WorkflowHandle,
    claimed: &[Message],
) -> Result<(), String> {
    for origin in claimed
        .iter()
        .filter_map(|message| message.workflow_event.as_ref())
    {
        if workflow
            .received_completion(origin.clone())
            .await
            .map_err(|error| error.to_string())?
        {
            workflow
                .request(WorkflowRequest::AckCompletion {
                    run_id: origin.run_id.clone(),
                    revision: origin.revision,
                })
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn completion_block(run: &RunSnapshot) -> String {
    let mut block = format!(
        "Workflow {} ({}) finished with status {}.",
        run.display_name, run.workflow_name, run.status
    );
    if let Some(result) = &run.result {
        match result.get("report").and_then(Value::as_str) {
            Some(report) => block.push_str(&format!("\nReport: {}", bounded(report))),
            None => block.push_str(&format!("\nResult: {}", bounded(&result.to_string()))),
        }
        if let Some(path) = result.get("path").and_then(Value::as_str) {
            block.push_str(&format!("\nScratch file: {path}"));
        }
    }
    if let Some(message) = &run.pause_message {
        block.push_str(&format!("\nPaused: {message}"));
    }
    if let Some(error) = &run.error {
        block.push_str(&format!("\nError: {error}"));
    }
    block
}

fn bounded(text: &str) -> Cow<'_, str> {
    if text.len() <= COMPLETION_TEXT_LIMIT {
        return Cow::Borrowed(text);
    }
    let end = text.floor_char_boundary(COMPLETION_TEXT_LIMIT);
    Cow::Owned(format!("{}{TRUNCATED_SUFFIX}", &text[..end]))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::pin::Pin;
    use std::sync::Barrier as ThreadBarrier;
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    use crate::restart::StopCause;
    use async_lock::MutexGuard as AsyncMutexGuard;
    use caudra_automation::event::{
        ArmedReason, Event as FiredEvent, EventDetail, GoalVerdict as FinishedVerdict,
    };
    use caudra_automation::limits::ROLLING_WINDOW_MS;
    use caudra_automation::request::{AutomationRequest, AutomationResponse, GoalClaim};
    use caudra_automation::snapshot::{ArmOrigin, FiringStatus, FiringSummary, WaitReason};
    #[cfg(unix)]
    use caudra_config::CODE_TOOL_NAME;
    use caudra_config::CacheWarmingMode;
    use caudra_config::decisions::FeatureMode;
    #[cfg(unix)]
    use caudra_providers::PeerAudience;
    use caudra_providers::{
        AgentError, HistoryItemKind, ModelPricing, ProviderEvent, RequestOptions,
        StandingReminderKind, StopReason, StreamResponse, TaskEventOrigin, expand_message,
    };
    use caudra_storage::autopilot::{AutopilotBudget, StoredAutopilot};
    use caudra_storage::background::{
        JobKind, JobOwner, StoredTranscript, TaskRecord, TranscriptWrite,
    };
    use caudra_storage::engine_decisions::StoredDecisionAnchor;
    use caudra_storage::goal_log::{GoalEnd, GoalEvaluationOutcome};
    #[cfg(unix)]
    use caudra_storage::messages::{GroupPolicy, MessageLog};
    use caudra_storage::permission_state::PermissionRuleRecord;
    use caudra_storage::permission_state::mutation::{
        PermissionMutation, PermissionRecordIdentity, prepare_mutation,
    };
    use caudra_storage::plans::PlanFile;
    use caudra_storage::sessions::{
        RecordCoverage, RuntimeRetry, StoredPasteRange, StoredPeerControls, StoredPromptAdmission,
        StoredQueuedDraft, StoredQueuedPrompt, generate_title,
    };
    use caudra_storage::usage_ledger::UsageLedger;
    use caudra_storage::workflow::WorkflowRunStatus;
    use caudra_workflow::{RunStatus, WorkflowError, WorkflowEvent};
    use caudra_workspace::{PlanRef, UNREVEALED_ROOT, WorkspaceChangeService};
    use futures_lite::future;
    #[cfg(unix)]
    use jiff::Timestamp;
    #[cfg(unix)]
    use serde_json::Map;
    use smol::Timer;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::aside::{
        AsideChange, AsideEnd, AsideEvent, AsideOutcome, AsideQuestion, AsideReply, AsideStep,
        AsideStepKind, ConversationMark,
    };
    use crate::agent::change_recording::ChangeRecorder;
    use crate::agent::change_recording::fixture::FakeChanges;
    use crate::agent::subagent::TaskIdentity;
    use crate::agent::task_runner::TaskRequest;
    use crate::automation::clock::FakeClock;
    use crate::automation::frontend::stop_runtime;
    use crate::automation::manager::{
        AutomationRuntime, GOAL_ACTIVE, GOAL_OWNED_BY_AUTOPILOT, PAUSED_BY_SDK,
    };
    use crate::automation::testing::AutomationFixture;
    use crate::autopilot::{ActionName, AutopilotDecision, DecisionKind, StoodDown};
    use crate::background::TaskDelivery;
    #[cfg(unix)]
    use crate::code::names::WORKFLOW_MODULE;
    #[cfg(unix)]
    use crate::code::runner::{
        RunFuture, ScriptCall, ScriptInvocation, ScriptOutcome, ScriptReply, ScriptRun,
        ScriptRunner, install,
    };
    use crate::context::ContextReadiness;
    use crate::decisions::{DecisionFeature, NoteAnchor, NoteOutcome};
    use crate::learning::LearnerStep;
    use crate::mcp::config::{McpConfig, RawServerConfig, RawStdioFields, RawTransport};
    use crate::mcp::start_with_config;
    #[cfg(unix)]
    use crate::peers::{WorkAction, history_retention};
    use crate::permissions::{
        PermissionAnswer, PermissionError, PermissionLifetime, PermissionRequest, RevokedRuleScope,
    };
    use crate::prompt::profile::PROFILE_DIR;
    use crate::prompt::{PromptId, Slot, SlotEntry};
    use crate::remote_project_context::tests::AssetService;
    use crate::session::SessionEvent;
    use crate::session::changes::ChangeServiceFactory;
    use crate::session::choice::{FAST_UNSUPPORTED, INVALID_MODEL};
    use crate::session::control::{
        AsideAdmission, AsideAsk, AsidePrompt, AsideRefusal, AsideRequest, CancelTarget,
        ControlReply, LeaveOrder, LiveCommand, QueueLane, QueueRequest, QueuedMessage, RestoreMode,
        TaskGuideState,
    };
    use crate::session::control::{Controller, RecoveredQueue, SessionSettings};
    use crate::session::scheduler::RunPass;
    use crate::session::transition::SwapRuntimes;
    use crate::session::turn::refreshed_environment;
    use crate::session_fork::last_prompt;
    #[cfg(unix)]
    use crate::tools::WORKFLOW_TOOL_NAME;
    use crate::tools::native::plan::{self, PlanTarget, PlanWriteResult};
    use crate::tools::registry::BoxFuture;
    use crate::tools::test_support::stub_ctx_with;
    #[cfg(unix)]
    use crate::tools::test_support::{MOCK_TOOL_OUTPUT, NamedMock};
    use crate::tools::{PermissionScopes, TODOWRITE_TOOL_NAME};
    #[cfg(unix)]
    use crate::types::ToolDoneEvent;
    use crate::types::{Answerer, QuestionEvent, SubagentInfo, TodoPriority, TodoStatus};
    use crate::workflow::store::WorkflowStore;
    use crate::worktree::CLOSING_WITHIN;
    use crate::worktree::git::fixture::{Repository, git};
    use crate::{
        GoalResult, GoalVerdict, McpCommand, McpServerStatus, QueueDelivery, SettingsChange,
        TurnCompleteEvent, open_stored_session, steering_queue,
    };
    use caudra_config::mcp::DEFAULT_TIMEOUT_MS;
    use caudra_providers::ImageMediaType;
    use caudra_providers::model::ThinkingSupport;

    const SESSION_ID: &str = "CNK1hV6GWoysH3KQMm5wu";
    const CWD: &str = "/project";
    const MODEL_SPEC: &str = "anthropic/claude-test";
    const PERMISSION_REQUEST_ID: &str = "headless-permission";
    const PERMISSION_COMMAND: &str = "headless-permission-command";
    const PERMISSION_TOOL: &str = "bash";
    const PERMISSION_OPTION: &str = "allow_exact";
    const LOST_PERMISSION_ACK: &str = "permission committed but acknowledgment lost";
    const EVENT_WRITE_FAILED: &str = "event write failed";
    const FIRST_COST: f64 = 1.0;
    const SECOND_COST: f64 = 2.0;
    const AT_SOURCE_COST: f64 = 4.0;
    const FENCED_RUN: u64 = 7;
    const QUEUED_PROMPT: &str = "queued while a controller held it";
    const CONTROLLER_LABEL: &str = "remote controller";
    const PLANNING_PROMPT: &str = "plan the migration";
    const COMPACTION_SUMMARY: &str = "the migration was planned";
    const FIRST_TODO_CALL: &str = "todo-1";
    const REVISED_TODO_CALL: &str = "todo-2";
    const FIRST_TODO: &str = "draft the schema";
    const REVISED_TODO: &str = "backfill the rows";
    const CHANGE_PROMPT: &str = "change the files";
    const QUEUE_UNANSWERED: &str = "the session answers a queue request at once";
    const BLANK_PROMPT: &str = "   ";
    const PROMPT_IMAGE: &str = "aGVsbG8=";
    const OTHER_PLAN_FILE_NAME: &str = "other-plan.md";
    const VACATE_UNANSWERED: &str = "the session answers a removal once its writer stored";
    const VACATED_ROOT: &str = "/projects/removed";
    const STALE_CHANGE_APPLIED: &str =
        "a change against a stale revision leaves the queue as it was";
    const CONTROL_RUN_ID: u64 = 42;
    const FAR_RUN_ID: u64 = 1000;
    const FIRST_RUN: u64 = 0;
    const THINKING_OFF: &str = "off";
    const UNKNOWN_THINKING: &str = "ludicrous";
    const RATE_LIMITED: u16 = 429;
    const RATE_LIMIT_BODY: &str =
        r#"{"error":{"type":"rate_limit_error","message":"input tokens per minute exceeded"}}"#;
    const LONG_BACKOFF: Duration = Duration::from_secs(13 * 60 * 60);
    const PLAN_FILE_NAME: &str = "plan.md";
    const MODE_WAITS_FOR_THE_RUN: &str = "a mode change must wait for the running turn to end";
    const ONLY_PLAN_STOPS_WORK: &str = "only a move into plan mode stops session work";
    const CONTROL_TASK_ID: &str = "control-task";
    const OTHER_CONTROL_TASK_ID: &str = "other-control-task";
    const CONTROL_ANSWER: &str = "controller answer";
    const CONTROL_LABEL: &str = "test controller";
    const CONTROL_GOAL_LIMIT: u32 = 3;
    const CONTROL_DEADLINE: Duration = Duration::from_secs(5);
    const NO_CONTROL_REPLY: &str = "session control did not reply";
    const GUIDE_NOT_ANSWERED_AT_ONCE: &str = "a guide must answer before the caller's next step";
    const NO_GUIDANCE_ANNOUNCED: &str = "the session never announced the queued guidance";
    const FAILED_STATE: &str = "failed";
    const FAILED_TASK_ID: &str = "failed-task";
    const NO_CONTINUED_ADMISSION: &str = "the session never announced the continued task";
    const MCP_SERVER: &str = "control-server";
    /// What the server loop publishes for two toggles and its own stop.
    const COMMANDS_AND_SHUTDOWN: u64 = 3;
    const CHOICE_PENDING: &str = "Finish the pending Plan submission choice first";
    const REFUSED_AS_THE_TUI_DOES: &str =
        "a goal the TUI refuses is refused by the runtime too, and the active one stays";

    fn control_handle() -> (TempDir, InteractiveHandle, Receiver<()>) {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let lease = Arc::new(SessionLease::acquire(&state_dir, session_id()).unwrap());
        let mut handle = InteractiveHandle::for_test(
            state_dir,
            lease,
            Arc::new(permission_manager()),
            Arc::default(),
        );
        let (sender, receiver) = flume::unbounded();
        handle.cancel_tx = sender;
        (temp, handle, receiver)
    }

    fn await_control<T>(response: Receiver<Result<T, ControlError>>) -> Result<T, ControlError> {
        smol::block_on(future::race(
            async { response.recv_async().await.unwrap() },
            async {
                Timer::after(CONTROL_DEADLINE).await;
                panic!("{NO_CONTROL_REPLY}");
            },
        ))
    }

    #[test_case(false; "without_autopilot")]
    #[test_case(true; "with_autopilot")]
    fn headless_capabilities_follow_the_typed_refusal_gate(autopilot: bool) {
        let (_temp, mut handle, cancel) = control_handle();
        handle.autopilot = autopilot.then(AutopilotHandle::default);
        let capabilities = handle.capabilities();
        assert_eq!(
            capabilities.supports(&UnsupportedControl::Autopilot),
            autopilot
        );
        for capability in [
            UnsupportedControl::Workflow,
            UnsupportedControl::Automation,
            UnsupportedControl::RemoteWorkspace,
        ] {
            assert!(!capabilities.supports(&capability));
        }
        for capability in [
            UnsupportedControl::CancelAll,
            UnsupportedControl::Title,
            UnsupportedControl::Tasks,
            UnsupportedControl::TaskAttachments,
            UnsupportedControl::Mcp,
        ] {
            assert!(capabilities.supports(&capability));
        }
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Autopilot {
                    request: AutopilotRequest::Engage { goal: None },
                    reply,
                }
                .into(),
            )
            .unwrap();
        match await_control(response) {
            Ok(receipt) => assert!(autopilot && receipt.engaged),
            Err(ControlError::Unsupported(capability)) => {
                assert!(!autopilot);
                assert!(!capabilities.supports(&capability));
                assert_eq!(capability, UnsupportedControl::Autopilot);
            }
            Err(error) => panic!("autopilot control returned an unexpected error: {error}"),
        }
        assert!(cancel.is_empty());
    }

    #[test_case(false; "ended")]
    #[test_case(true; "too_long")]
    fn session_control_preserves_title_error_kinds(too_long: bool) {
        let (_temp, handle, _cancel) = control_handle();
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::SetTitle {
                    title: if too_long {
                        CONTROL_LABEL.repeat(MAX_TITLE_BYTES + 1)
                    } else {
                        CONTROL_LABEL.into()
                    },
                    reply,
                }
                .into(),
            )
            .unwrap();
        let error = await_control(response);
        if too_long {
            assert!(matches!(
                error,
                Err(ControlError::Title(TitleError::TooLong))
            ));
        } else {
            assert!(matches!(error, Err(ControlError::Title(TitleError::Ended))));
        }
    }

    #[test]
    fn session_control_preserves_rewind_error_kinds() {
        let (_temp, handle, _cancel) = control_handle();
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Rewind {
                    message: None,
                    reply,
                }
                .into(),
            )
            .unwrap();
        assert!(matches!(
            await_control(response),
            Err(ControlError::Rewind(RewindError::Ended))
        ));
    }

    #[test_case(false; "set_goal")]
    #[test_case(true; "engage_with_goal")]
    fn an_idle_session_admits_a_goal_and_queues_its_kickoff(autopilot: bool) {
        let (_temp, mut handle, cancel) = control_handle();
        let _claims = handle.take_queue();
        handle.autopilot = Some(AutopilotHandle::default());
        handle.goal.set(CONTROL_LABEL).unwrap();
        let admission = if autopilot {
            let (reply, response) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::Autopilot {
                        request: AutopilotRequest::Engage {
                            goal: Some(CONTROL_ANSWER.into()),
                        },
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            let receipt = response.try_recv().unwrap().unwrap();
            assert!(receipt.engaged);
            receipt.goal.unwrap()
        } else {
            set_goal(&handle, CONTROL_ANSWER)
        };
        assert!(matches!(admission, GoalAdmission::Started { .. }));
        assert_eq!(
            handle.goal.active_condition().as_deref(),
            Some(CONTROL_ANSWER)
        );
        assert!(!handle.goal.kickoff_pending());
        assert_eq!(
            handle.queue.sender().text_messages(),
            [CONTROL_ANSWER.to_owned()]
        );
        let autopilot_state = handle.autopilot.as_ref().unwrap();
        assert_eq!(autopilot_state.is_engaged(), autopilot);
        assert_eq!(autopilot_state.owns_goal(), autopilot);
        assert!(cancel.is_empty());
    }

    fn set_goal(handle: &InteractiveHandle, condition: &str) -> GoalAdmission {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Goal(GoalRequest::Set {
                    condition: condition.into(),
                    reply,
                })
                .into(),
            )
            .unwrap();
        await_control(response).unwrap()
    }

    #[test]
    fn a_busy_session_sets_the_goal_at_once_and_owes_its_kickoff_unqueued() {
        let (_temp, mut handle, _cancel) = control_handle();
        let _claims = handle.take_queue();
        handle.goal.set(CONTROL_LABEL).unwrap();
        handle
            .queue
            .prompt(drafted_input(QueuedMessage {
                text: CONTROL_LABEL.into(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            }))
            .unwrap();

        assert_eq!(set_goal(&handle, CONTROL_ANSWER), GoalAdmission::Pending);

        assert_eq!(
            handle.goal.active_condition().as_deref(),
            Some(CONTROL_ANSWER)
        );
        assert!(handle.goal.kickoff_pending());
        assert_eq!(
            handle.queue.sender().text_messages(),
            [CONTROL_LABEL.to_owned()]
        );
    }

    #[test_case(false, " ", QueueRefusal::AdmissionBlocked(GOAL_SUBMISSION_ERR.into()); "empty_condition")]
    #[test_case(true, CONTROL_ANSWER, QueueRefusal::Held; "held_queue")]
    fn a_refused_goal_keeps_the_active_one(paused: bool, condition: &str, refusal: QueueRefusal) {
        let (_temp, mut handle, _cancel) = control_handle();
        let _claims = handle.take_queue();
        handle.goal.set(CONTROL_LABEL).unwrap();
        handle.queue.sender().set_paused(paused);

        assert_eq!(
            set_goal(&handle, condition),
            GoalAdmission::Refused(refusal)
        );

        assert_eq!(
            handle.goal.active_condition().as_deref(),
            Some(CONTROL_LABEL)
        );
        assert!(handle.queue.sender().text_messages().is_empty());
    }

    /// The TUI asks a person how a Plan goal set over Build work starts, so it refuses a
    /// controller's.
    #[test]
    fn a_plan_goal_over_build_work_is_refused_for_a_choice() {
        let (_temp, mut handle, _cancel) = control_handle();
        let claims = handle.take_queue();
        handle.goal.set(CONTROL_LABEL).unwrap();
        handle
            .mode_route
            .mode
            .store(Some(Arc::new(AgentMode::Plan(PLAN_FILE_NAME.into()))));
        handle.queue.prompt(prompt(PROMPT)).unwrap();
        assert!(!claims.claim_idle(FIRST_RUN).is_empty());

        assert_eq!(
            set_goal(&handle, CONTROL_ANSWER),
            GoalAdmission::Refused(QueueRefusal::PlanChoice),
            "{REFUSED_AS_THE_TUI_DOES}"
        );

        assert_eq!(
            handle.goal.active_condition().as_deref(),
            Some(CONTROL_LABEL),
            "{REFUSED_AS_THE_TUI_DOES}"
        );
        assert!(!handle.goal.kickoff_pending(), "{REFUSED_AS_THE_TUI_DOES}");
        assert!(
            handle.queue.sender().text_messages().is_empty(),
            "{REFUSED_AS_THE_TUI_DOES}"
        );
    }

    #[test]
    fn headless_goal_and_autopilot_controls_delegate_existing_state_changes() {
        let (_temp, mut handle, cancel) = control_handle();
        handle.autopilot = Some(AutopilotHandle::default());
        handle.goal.set(CONTROL_LABEL).unwrap();
        handle.engage_autopilot(true);
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::Goal(GoalRequest::Clear { reply }).into())
            .unwrap();
        assert_eq!(
            response.try_recv().unwrap().unwrap(),
            Some(CONTROL_LABEL.into())
        );
        assert!(!handle.autopilot.as_ref().unwrap().owns_goal());
        for (request, engaged) in [
            (
                AutopilotRequest::Stop {
                    by: AutopilotStopper::Command,
                },
                false,
            ),
            (AutopilotRequest::Engage { goal: None }, true),
        ] {
            let (reply, response) = ControlReply::channel();
            handle
                .request(SessionCommand::Autopilot { request, reply }.into())
                .unwrap();
            assert_eq!(
                response.try_recv().unwrap().unwrap(),
                AutopilotReceipt {
                    engaged,
                    goal: None
                }
            );
        }
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Goal(GoalRequest::SetContinuationLimit {
                    limit: CONTROL_GOAL_LIMIT,
                    reply,
                })
                .into(),
            )
            .unwrap();
        assert!(matches!(response.try_recv(), Ok(Ok(()))));
        assert_eq!(handle.goal.continuation_limit(), CONTROL_GOAL_LIMIT);
        assert!(cancel.is_empty());
    }

    #[test_case(TaskOperation::Kill; "kill")]
    #[test_case(TaskOperation::Promote; "promote")]
    fn task_control_without_background_runtime_fails_as_the_tui_does(operation: TaskOperation) {
        let (_temp, handle, cancel) = control_handle();
        let target = TaskTarget {
            task_id: CONTROL_TASK_ID.into(),
            invocation_id: CONTROL_TASK_ID.into(),
            generation: CONTROL_RUN_ID,
        };
        assert!(matches!(
            smol::block_on(handle.task_control(target, operation)),
            Err(ControlError::Failed(message)) if message == TASK_UNAVAILABLE
        ));
        assert!(cancel.is_empty());
    }

    #[test_case(false; "empty_guidance_delegates_validation")]
    #[test_case(true; "an_image_alone_is_guidance")]
    fn task_guidance_control_reports_the_headless_capability(attachments: bool) {
        let (_temp, handle, cancel) = control_handle();
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::GuideTask {
                    task_id: CONTROL_TASK_ID.into(),
                    message: QueuedMessage {
                        text: String::new(),
                        images: if attachments {
                            vec![ImageSource::new(
                                ImageMediaType::Png,
                                Arc::from(CONTROL_LABEL),
                            )]
                        } else {
                            Vec::new()
                        },
                        mentions: Vec::new(),
                        commits: Vec::new(),
                        paste_ranges: Vec::new(),
                    },
                    interrupt: false,
                    reply,
                }
                .into(),
            )
            .unwrap();
        let result = await_control(response);
        if attachments {
            assert!(matches!(
                result,
                Err(ControlError::Guide(GuideError::UnknownTask(task_id))) if task_id == CONTROL_TASK_ID
            ));
        } else {
            assert!(matches!(
                result,
                Err(ControlError::Guide(GuideError::Empty))
            ));
        }
        assert!(cancel.is_empty());
    }

    #[test_case(None, CancelTarget::Current, CancelOutcome::Idle; "current_while_idle")]
    #[test_case(Some(CONTROL_RUN_ID), CancelTarget::Current, CancelOutcome::Cancelled { run_id: CONTROL_RUN_ID }; "current_while_running")]
    #[test_case(Some(CONTROL_RUN_ID), CancelTarget::Run(CONTROL_RUN_ID), CancelOutcome::Cancelled { run_id: CONTROL_RUN_ID }; "the_running_run")]
    #[test_case(Some(CONTROL_RUN_ID), CancelTarget::Run(CONTROL_RUN_ID - 1), CancelOutcome::Stale { current: Some(CONTROL_RUN_ID) }; "an_ended_run")]
    #[test_case(Some(CONTROL_RUN_ID), CancelTarget::Run(FAR_RUN_ID), CancelOutcome::NotIssued; "an_id_not_issued_yet")]
    fn headless_cancel_receipts_name_the_run_they_reached(
        running: Option<u64>,
        target: CancelTarget,
        outcome: CancelOutcome,
    ) {
        let (_temp, handle, cancel) = control_handle();
        let run = running.map(|run_id| handle.cancels.arm(run_id));
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::CancelRun { target, reply }.into())
            .unwrap();

        let reply = response.try_recv().unwrap().unwrap();
        assert_eq!(
            run.is_some_and(|run| run.token().is_cancelled()),
            matches!(reply, CancelOutcome::Cancelled { .. })
        );
        assert_eq!(
            cancel.try_recv().is_ok(),
            reply == CancelOutcome::Idle,
            "only an idle cancel stops the session's work at once"
        );
        assert_eq!(reply, outcome);
    }

    /// A cancel for a run not started yet waits for it, and one for a run
    /// that ended leaves the session's work alone.
    #[test]
    fn cancel_by_run_id_reaches_a_later_run_and_spares_an_ended_one() {
        let (_temp, handle, cancel) = control_handle();
        let control: &dyn RunControl = &handle;
        handle.cancels.arm(CONTROL_RUN_ID - 1).finish();
        let epoch = handle.cancels.epoch();

        control
            .run_command(AgentCommand::Cancel {
                run_id: CONTROL_RUN_ID - 1,
            })
            .unwrap();
        assert_eq!(handle.cancels.epoch(), epoch, "an ended run stops nothing");

        control
            .run_command(AgentCommand::Cancel {
                run_id: CONTROL_RUN_ID,
            })
            .unwrap();
        assert!(handle.cancels.arm(CONTROL_RUN_ID).token().is_cancelled());
        assert!(
            cancel.is_empty(),
            "the run stops the session's work when it ends"
        );
    }

    /// A retry-now or a live switch reaches the conversation it names, and
    /// cancels nothing.
    #[test_case(None, true; "main_switch")]
    #[test_case(None, false; "main_retry_now")]
    #[test_case(Some(CHILD_TASK), true; "task_switch")]
    #[test_case(Some(CHILD_TASK), false; "task_retry_now")]
    fn conversation_control_reaches_the_conversation_it_names(task: Option<&str>, switch: bool) {
        let (_temp, handle, cancel) = control_handle();
        let running = handle.cancels.arm(CONTROL_RUN_ID);
        let task_control = ConversationControl::default();
        handle.task_conversations.observe(&Envelope {
            event: AgentEvent::TextDelta {
                text: ANSWER.into(),
            },
            subagent: Some(SubagentInfo {
                control: Some(task_control.clone()),
                ..child()
            }),
            run_id: CONTROL_RUN_ID,
            task: None,
            workflow: None,
        });
        let (reached, spared) = match task {
            Some(_) => (&task_control, handle.cancels.control()),
            None => (handle.cancels.control(), &task_control),
        };
        let retried = reached.retry_now.listen();
        let command = if switch {
            LiveCommand::Switch(Box::new(SettingsChange::thinking(ThinkingConfig::Off)))
        } else {
            LiveCommand::RetryNow
        };
        let (reply, response) = ControlReply::channel();

        handle
            .request(
                SessionCommand::Conversation {
                    task_id: task.map(Into::into),
                    command,
                    reply,
                }
                .into(),
            )
            .unwrap();

        response.try_recv().unwrap().unwrap();
        if switch {
            assert!(reached.live.is_pending());
        } else {
            assert!(smol::block_on(future::poll_once(retried)).is_some());
        }
        assert!(!spared.live.is_pending());
        assert!(!running.token().is_cancelled());
        assert!(cancel.is_empty());
    }

    /// A switch named by spec and setting is resolved before the conversation
    /// sees it; one that does not resolve never reaches it.
    #[test_case(THINKING_OFF, true; "a_known_level")]
    #[test_case(UNKNOWN_THINKING, false; "an_unknown_level")]
    fn a_switch_by_name_reaches_the_main_conversation_once_resolved(
        thinking: &str,
        resolves: bool,
    ) {
        let (_temp, handle, _cancel) = control_handle();
        let (reply, response) = ControlReply::channel();

        handle
            .request(
                SessionCommand::SwitchConversation {
                    task_id: None,
                    model: None,
                    thinking: Some(thinking.into()),
                    reply,
                }
                .into(),
            )
            .unwrap();

        assert_eq!(await_control(response).is_ok(), resolves);
        let pending = handle.cancels.control().live.take_pending();
        assert_eq!(
            pending.and_then(|change| change.thinking),
            resolves.then_some(ThinkingConfig::Off)
        );
    }

    #[test]
    fn conversation_control_refuses_a_task_that_is_not_running() {
        let (_temp, handle, _cancel) = control_handle();
        let (reply, response) = ControlReply::channel();

        handle
            .request(
                SessionCommand::Conversation {
                    task_id: Some(CHILD_TASK.into()),
                    command: LiveCommand::RetryNow,
                    reply,
                }
                .into(),
            )
            .unwrap();

        assert!(matches!(
            response.try_recv().unwrap(),
            Err(ControlError::Failed(message)) if message.starts_with(TASK_NOT_RUNNING)
        ));
    }

    #[test]
    fn run_control_cancels_main_and_subagents() {
        let (_temp, handle, cancel) = control_handle();
        let (trigger, token) = CancelToken::new();
        handle
            .subagent_cancels
            .insert(CONTROL_TASK_ID.into(), trigger);
        let control: &dyn RunControl = &handle;

        control.run_command(AgentCommand::CancelAll).unwrap();

        assert_eq!(cancel.try_recv(), Ok(()));
        assert!(token.is_cancelled());
    }

    /// Sends `command` as a controller does, and waits for the reply.
    fn mcp_command(control: &dyn SessionControl, command: McpCommand) -> Result<(), ControlError> {
        let (reply, response) = ControlReply::channel();
        control
            .request(SessionCommand::Mcp { command, reply }.into())
            .unwrap();
        await_control(response)
    }

    fn enable(server: &str) -> McpCommand {
        McpCommand::Toggle {
            server: server.into(),
            enabled: true,
        }
    }

    /// Where `server` stands once every command sent before stopping `mcp` ran.
    async fn status_after_shutdown(mcp: &McpHandle, server: &str) -> Option<McpServerStatus> {
        mcp.shutdown().await;
        mcp.reader()
            .load()
            .infos
            .iter()
            .find(|info| info.name == server)
            .map(|info| info.status.clone())
    }

    /// A controller's MCP command reaches the servers the session runs, as
    /// the TUI's does. One for a session without servers changes nothing.
    #[test]
    fn session_control_hands_mcp_commands_to_the_session_servers() {
        let (_temp, handle, cancel) = control_handle();
        let control: &dyn SessionControl = &handle;
        assert!(control.capabilities().supports(&UnsupportedControl::Mcp));
        assert!(mcp_command(control, enable(MCP_SERVER)).is_ok());
        let mcp = start_with_config(server_config(Path::new(MCP_SERVER))).unwrap();
        handle.mcp.replace(Some(mcp.clone()));

        assert!(mcp_command(control, enable(MCP_SERVER)).is_ok());

        assert!(matches!(
            smol::block_on(status_after_shutdown(&mcp, MCP_SERVER)),
            Some(McpServerStatus::Failed(_))
        ));
        assert!(cancel.is_empty());
    }

    /// Two controllers turning one server on and off at once are each
    /// answered, and the server takes both, in whichever order they came.
    #[test]
    fn two_controllers_toggling_one_mcp_server_both_reach_it() {
        let (_temp, handle, _cancel) = control_handle();
        let mcp = start_with_config(server_config(Path::new(MCP_SERVER))).unwrap();
        handle.mcp.replace(Some(mcp.clone()));
        let before = mcp.reader().load().generation;
        let start = ThreadBarrier::new(2);

        let replies = thread::scope(|scope| {
            [true, false]
                .map(|enabled| {
                    let (handle, start) = (&handle, &start);
                    scope.spawn(move || {
                        start.wait();
                        mcp_command(
                            handle,
                            McpCommand::Toggle {
                                server: MCP_SERVER.into(),
                                enabled,
                            },
                        )
                    })
                })
                .map(|controller| controller.join().unwrap())
        });

        assert!(replies.iter().all(Result::is_ok));
        smol::block_on(mcp.shutdown());
        assert_eq!(
            mcp.reader().load().generation,
            before + COMMANDS_AND_SHUTDOWN
        );
    }

    /// A session opened without servers takes up the ones its reloaded settings name, as a
    /// TUI tab does, and keeps them through later reloads.
    #[test]
    fn mcp_commands_reach_the_servers_reloaded_settings_first_named() {
        let (_temp, handle, _cancel) = control_handle();
        let settings = |mcp: &McpHandle| SessionSettings {
            config: AgentConfig::default(),
            prompt_profiles: Arc::default(),
            mcp: Some(mcp.clone()),
        };
        let first = start_with_config(server_config(Path::new(MCP_SERVER))).unwrap();
        let later = start_with_config(server_config(Path::new(MCP_SERVER))).unwrap();
        hand_settings(&handle, SettingsPath::Request, settings(&first));
        hand_settings(&handle, SettingsPath::Request, settings(&later));

        assert!(mcp_command(&handle, enable(MCP_SERVER)).is_ok());

        assert!(matches!(
            smol::block_on(status_after_shutdown(&first, MCP_SERVER)),
            Some(McpServerStatus::Failed(_))
        ));
        assert!(!matches!(
            smol::block_on(status_after_shutdown(&later, MCP_SERVER)),
            Some(McpServerStatus::Failed(_))
        ));
    }

    /// A tab that moves its session to another root hands over that root's servers, and
    /// every controller's MCP command reaches them from then on.
    #[test]
    fn mcp_commands_follow_the_servers_a_handed_local_swap_names() {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                shares_mcp: true,
                ..TabRuntime::default()
            });
            let other = session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(true).await;
            let mcp = start_with_config(server_config(Path::new(MCP_SERVER))).unwrap();

            hand_over(
                &handle,
                Swap::Local {
                    cwd: other,
                    mcp: Some(Some(mcp.clone())),
                },
            )
            .await;
            let sent = mcp_command(&handle, enable(MCP_SERVER));
            let status = status_after_shutdown(&mcp, MCP_SERVER).await;
            shutdown_interactive(handle).await;

            assert!(sent.is_ok());
            assert!(matches!(status, Some(McpServerStatus::Failed(_))));
        });
    }

    #[test_case(UnsupportedControl::Revert; "revert")]
    #[test_case(UnsupportedControl::Unrevert; "unrevert")]
    fn session_control_takes_reverts_to_the_session_loop(capability: UnsupportedControl) {
        let (_temp, handle, cancel) = control_handle();
        let (reply, response) = ControlReply::channel();
        let command = if capability == UnsupportedControl::Unrevert {
            SessionCommand::Unrevert { reply }
        } else {
            SessionCommand::Revert {
                item_id: CaudraId::generate(),
                mode: RestoreMode::Both,
                reply,
            }
        };
        let control: &dyn SessionControl = &handle;

        assert!(control.capabilities().supports(&capability));
        control.request(command.into()).unwrap();

        assert!(matches!(
            smol::block_on(response.recv_async()),
            Ok(Err(ControlError::Rewind(RewindError::Ended)))
        ));
        assert!(cancel.is_empty());
    }

    #[test_case(false; "learning_off")]
    #[test_case(true; "learner_running")]
    fn session_control_asks_the_learner_for_a_run(running: bool) {
        let (_temp, handle, _cancel) = control_handle();
        let (learner, probe) = LearnerHandle::detached(CONTROL_LABEL);
        if running {
            handle.shares.learner.store(Some(Arc::new(learner)));
        }
        let (reply, response) = ControlReply::channel();
        let control: &dyn SessionControl = &handle;
        assert!(
            control
                .capabilities()
                .supports(&UnsupportedControl::Learner)
        );
        control
            .request(SessionCommand::RunLearner { reply }.into())
            .unwrap();
        assert!(matches!(response.try_recv(), Ok(Ok(ran)) if ran == running));
        assert_eq!(probe.asked_to_run_now(), running);
    }

    /// How a front end hands a running session its settings.
    #[derive(Clone, Copy)]
    enum SettingsPath {
        Request,
        Shares,
    }

    fn hand_settings(handle: &InteractiveHandle, path: SettingsPath, settings: SessionSettings) {
        match path {
            SettingsPath::Request => {
                let (reply, response) = ControlReply::channel();
                let reload = SessionCommand::ReloadSettings {
                    settings: Box::new(settings),
                    reply,
                };
                handle.request(reload.into()).unwrap();
                await_control(response).unwrap();
            }
            SettingsPath::Shares => handle.shares().publish_settings(settings),
        }
    }

    #[test_case(None; "mode_command")]
    #[test_case(Some(SettingsPath::Request); "reloaded_settings")]
    #[test_case(Some(SettingsPath::Shares); "settings_published_through_the_shares")]
    fn cache_warming_mode_changes_reach_the_session_warmer(settings: Option<SettingsPath>) {
        let (_temp, mut handle, _cancel) = control_handle();
        let warmer = CacheWarmer::new(CacheWarmingMode::Off, WarmerContext::default());
        handle.shares.cache_warmer = warmer.downgrade();
        match settings {
            Some(path) => hand_settings(
                &handle,
                path,
                SessionSettings {
                    config: AgentConfig {
                        cache_warming: CacheWarmingMode::Idle,
                        ..AgentConfig::default()
                    },
                    prompt_profiles: Arc::default(),
                    mcp: None,
                },
            ),
            None => handle
                .run_command(AgentCommand::CacheWarming(CacheWarmingMode::Idle))
                .unwrap(),
        }
        assert!(warmer.sends());
    }

    #[test]
    fn session_control_answers_through_the_broker_once_with_attribution() {
        let (_temp, handle, _cancel) = control_handle();
        let (sender, events) = flume::unbounded();
        let request = smol::block_on(handle.answers.ask(
            &EventSender::new(sender, CONTROL_RUN_ID),
            QuestionEvent::default(),
        ));
        events.try_recv().unwrap();
        let by = Answerer::Controller {
            label: CONTROL_LABEL.into(),
        };
        let control: &dyn SessionControl = &handle;

        for accepted in [true, false] {
            let (reply, response) = ControlReply::channel();
            control
                .request(
                    SessionCommand::Answer {
                        request_id: request.request_id().into(),
                        payload: CONTROL_ANSWER.into(),
                        by: by.clone(),
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            assert_eq!(response.try_recv().unwrap().unwrap(), accepted);
        }

        assert_eq!(request.try_recv().unwrap(), CONTROL_ANSWER);
        let AgentEvent::QuestionResolved {
            request_id,
            by: resolved_by,
        } = events.try_recv().unwrap().event
        else {
            panic!("answer did not publish its resolution");
        };
        assert_eq!(request_id, request.request_id());
        assert_eq!(resolved_by, by);
        assert!(events.is_empty());
    }

    #[test]
    fn session_control_queues_input_and_compaction_in_order() {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::SendInput {
                    input: Box::new(prompt(CHANGE_PROMPT)),
                    reply,
                }
                .into(),
            )
            .unwrap();
        assert!(matches!(response.try_recv(), Ok(Ok(()))));
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::Compact { reply }.into())
            .unwrap();
        assert!(matches!(response.try_recv(), Ok(Ok(()))));

        assert_eq!(
            claimed_texts(&queue),
            [CHANGE_PROMPT],
            "the prompt queued first goes first"
        );
        assert!(matches!(
            queue.claim_idle(0).as_slice(),
            [(_, QueueItem::Compact { .. })]
        ));
    }

    /// What the session answers a removal asking it to leave, with the
    /// order the removal tells it to go with or, dropped, to stay.
    fn vacate(handle: &InteractiveHandle) -> (Result<(), ControlError>, LeaveOrder) {
        smol::block_on(vacate_async(handle))
    }

    async fn vacate_async(handle: &InteractiveHandle) -> (Result<(), ControlError>, LeaveOrder) {
        let (reply, response) = ControlReply::channel();
        let (order, leave) = Leave::pair();
        handle
            .request(
                SessionCommand::Vacate {
                    root: PathBuf::from(VACATED_ROOT),
                    destination: None,
                    deadline: Instant::now() + CLOSING_WITHIN,
                    leave,
                    reply,
                }
                .into(),
            )
            .unwrap();
        let answer = response.recv_async().await.expect(VACATE_UNANSWERED);
        (answer, order)
    }

    fn send_input(handle: &InteractiveHandle) -> Result<(), ControlError> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::SendInput {
                    input: Box::new(prompt(CHANGE_PROMPT)),
                    reply,
                }
                .into(),
            )
            .unwrap();
        response.try_recv().expect(QUEUE_UNANSWERED)
    }

    /// A removal finding queued work answers busy and fences nothing, so
    /// the work stays and new prompts still queue.
    #[test]
    fn a_removal_while_work_waits_is_busy_and_fences_nothing() {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();
        handle.queue.prompt(prompt(CHANGE_PROMPT)).unwrap();

        let (refused, _order) = vacate(&handle);

        assert!(
            matches!(refused, Err(ControlError::Busy { .. })),
            "{refused:?}"
        );
        assert!(send_input(&handle).is_ok());
        assert_eq!(
            claimed_texts(&queue).first().map(String::as_str),
            Some(CHANGE_PROMPT)
        );
    }

    /// Once a session agreed to leave for one removal, a prompt and a
    /// second removal are both refused as being removed, and still are
    /// once it was told to go, until the host closes it.
    #[test]
    fn a_vacated_session_refuses_prompts_and_a_second_removal() {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();

        let (agreed, order) = vacate(&handle);
        let prompted = send_input(&handle);
        let (second, _second_order) = vacate(&handle);
        let gone = smol::block_on(order.go());

        assert!(agreed.is_ok(), "{agreed:?}");
        assert!(matches!(prompted, Err(ControlError::BeingRemoved)));
        assert!(matches!(second, Err(ControlError::BeingRemoved)));
        assert!(gone.is_ok(), "{gone:?}");
        assert!(matches!(
            send_input(&handle),
            Err(ControlError::BeingRemoved)
        ));
        assert!(claimed_texts(&queue).is_empty());
    }

    /// The texts of the prompts one claim hands a run, in order.
    fn claimed_texts(queue: &QueueReceiver) -> Vec<String> {
        queue
            .claim_idle(0)
            .into_iter()
            .filter_map(|(_, item)| match item {
                QueueItem::Message { input, .. } => Some(input.message),
                QueueItem::Compact { .. } => None,
            })
            .collect()
    }

    #[test]
    fn session_control_pauses_and_resumes_the_queue() {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();
        handle.queue.prompt(prompt(CHANGE_PROMPT)).unwrap();
        let control: &dyn SessionControl = &handle;
        assert!(control.capabilities().supports(&UnsupportedControl::Queue));

        for paused in [true, false] {
            let (reply, response) = ControlReply::channel();
            control
                .request(SessionCommand::Queue(QueueRequest::Pause { paused, reply }).into())
                .unwrap();
            assert!(matches!(response.try_recv(), Ok(Ok(()))));
            assert_eq!(claimed_texts(&queue).is_empty(), paused);
        }
    }

    fn queue_request<T>(
        handle: &InteractiveHandle,
        request: impl FnOnce(ControlReply<T>) -> QueueRequest,
    ) -> Result<T, ControlError> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::Queue(request(reply)).into())
            .unwrap();
        response.try_recv().expect(QUEUE_UNANSWERED)
    }

    enum QueueChange {
        Edit,
        Remove,
        Move,
    }

    #[test_case(QueueChange::Edit ; "edit")]
    #[test_case(QueueChange::Remove ; "remove")]
    #[test_case(QueueChange::Move ; "move")]
    fn session_control_refuses_a_queue_change_against_a_stale_revision(change: QueueChange) {
        let (_temp, mut handle, _cancel) = control_handle();
        let queue = handle.take_queue();
        let first = handle.queue.prompt(prompt(CHANGE_PROMPT)).unwrap();
        let stale = handle.queue.listing().revision;
        handle.queue.prompt(prompt(PROMPT)).unwrap();
        let current = handle.queue.listing().revision;
        let expected_revision = Some(stale);

        let refused = match change {
            QueueChange::Edit => queue_request(&handle, |reply| QueueRequest::Edit {
                id: first,
                expected_revision,
                input: Box::new(prompt(SECOND_PROMPT)),
                reply,
            })
            .map(drop),
            QueueChange::Remove => queue_request(&handle, |reply| QueueRequest::Remove {
                id: first,
                expected_revision,
                reply,
            })
            .map(drop),
            QueueChange::Move => queue_request(&handle, |reply| QueueRequest::Move {
                id: first,
                expected_revision,
                up: false,
                reply,
            })
            .map(drop),
        };

        assert!(matches!(
            refused,
            Err(ControlError::StaleQueue { expected, actual })
                if expected == stale && actual == current
        ));
        assert_eq!(
            claimed_texts(&queue),
            [CHANGE_PROMPT],
            "{STALE_CHANGE_APPLIED}"
        );
    }

    #[test_case(false => true ; "a_blank_prompt_is_refused")]
    #[test_case(true => false ; "an_image_without_text_is_queued")]
    fn a_submission_with_nothing_to_send_is_refused(image: bool) -> bool {
        let (_temp, mut handle, _cancel) = control_handle();
        let _queue = handle.take_queue();
        let input = AgentInput {
            images: image
                .then(|| ImageSource::new(ImageMediaType::Png, Arc::from(PROMPT_IMAGE)))
                .into_iter()
                .collect(),
            ..prompt(BLANK_PROMPT)
        };

        let admission = queue_request(&handle, |reply| QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(Box::new(input)),
            admission: PromptAdmission::Queue,
            controller: None,
            reply,
        })
        .unwrap();

        let refused = matches!(
            &admission.outcome,
            QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(detail)) if detail == EMPTY_PROMPT_ERR
        );
        assert_eq!(handle.queue.listing().entries.is_empty(), refused);
        refused
    }

    #[test_case(AgentMode::Plan(OTHER_PLAN_FILE_NAME.into()) => true ; "a_prompt_planning_another_target_is_refused")]
    #[test_case(AgentMode::ReadOnly => true ; "a_read_only_prompt_while_the_session_plans_is_refused")]
    #[test_case(AgentMode::Plan(PLAN_FILE_NAME.into()) => false ; "a_prompt_planning_the_session_target_is_queued")]
    fn a_submission_planning_off_the_session_target_is_refused(mode: AgentMode) -> bool {
        let (_temp, mut handle, _cancel) = control_handle();
        let (sender, _receiver) = queue();
        handle.queue = SessionQueue::new(
            sender,
            Arc::default(),
            Arc::new(|| Some(AgentMode::Plan(PLAN_FILE_NAME.into()))),
        );
        let input = AgentInput {
            mode,
            ..prompt(PLANNING_PROMPT)
        };

        let admission = queue_request(&handle, |reply| QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(Box::new(input)),
            admission: PromptAdmission::Queue,
            controller: None,
            reply,
        })
        .unwrap();

        matches!(
            &admission.outcome,
            QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(detail)) if detail == PLAN_TARGET_ERR
        )
    }

    #[test]
    fn a_restored_held_prompt_takes_an_edit_and_refuses_a_change_while_edited() {
        let (_temp, mut handle, _cancel) = control_handle();
        let _queue = handle.take_queue();
        let meta = SessionMeta {
            held_queued_messages: vec![StoredQueuedPrompt {
                text: CHANGE_PROMPT.into(),
                mode: None,
                images: Vec::new(),
                paste_ranges: Vec::new(),
            }],
            ..SessionMeta::default()
        };
        handle.queue.restore(&meta);
        let id = handle.queue.listing().entries[0].id;

        let edited = queue_request(&handle, |reply| QueueRequest::Edit {
            id,
            expected_revision: None,
            input: Box::new(prompt(SECOND_PROMPT)),
            reply,
        })
        .unwrap();
        let summary = handle.queue.listing().entries[0].summary.clone();
        let draft = queue_request(&handle, |reply| QueueRequest::BeginEdit {
            id,
            expected_revision: None,
            reply,
        })
        .unwrap();
        let revision = handle.queue.listing().revision;
        let removal = queue_request(&handle, |reply| QueueRequest::Remove {
            id,
            expected_revision: Some(revision),
            reply,
        });

        assert!(edited);
        assert_eq!(summary, SECOND_PROMPT);
        assert_eq!(
            draft.map(|draft| draft.text).as_deref(),
            Some(SECOND_PROMPT)
        );
        assert!(matches!(
            removal,
            Err(ControlError::QueueEditing { id: refused }) if refused == id
        ));
    }

    #[test_case(false; "input")]
    #[test_case(true; "compact")]
    fn session_control_reports_closed_input_channels(compact: bool) {
        let (_temp, handle, _cancel) = control_handle();
        let (reply, response) = ControlReply::channel();
        let request = if compact {
            SessionCommand::Compact { reply }
        } else {
            SessionCommand::SendInput {
                input: Box::new(prompt(CHANGE_PROMPT)),
                reply,
            }
        };

        handle.request(request.into()).unwrap();

        assert!(matches!(response.try_recv(), Ok(Err(ControlError::Closed))));
    }

    #[test_case(false; "registered")]
    #[test_case(true; "precancelled")]
    fn run_control_cancels_only_the_target_subagent(precancel: bool) {
        let (_temp, handle, cancel) = control_handle();
        let (other_trigger, other_token) = CancelToken::new();
        handle
            .subagent_cancels
            .insert(OTHER_CONTROL_TASK_ID.into(), other_trigger);
        let (trigger, token) = CancelToken::new();
        if precancel {
            handle
                .run_command(AgentCommand::CancelSubagent {
                    tool_use_id: CONTROL_TASK_ID.into(),
                })
                .unwrap();
        }
        handle
            .subagent_cancels
            .insert(CONTROL_TASK_ID.into(), trigger);
        if !precancel {
            handle
                .run_command(AgentCommand::CancelSubagent {
                    tool_use_id: CONTROL_TASK_ID.into(),
                })
                .unwrap();
        }

        assert!(token.is_cancelled());
        assert!(!other_token.is_cancelled());
        assert!(cancel.is_empty());
    }

    #[test]
    fn print_session_is_saved_before_it_can_hold_outputs() {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let session = session_id();
        let params = HeadlessParams {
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
            system_prompt_profile: None,
            prompt_profiles: Arc::new(PromptProfileCatalog::default()),
            excluded_tools: Vec::new(),
            mcp_handle: None,
            initial_wd: PathBuf::from(CWD),
            fast: false,
            model_policy: Arc::new(ModelPolicy::default()),
            plugin_rules: Arc::default(),
            goal: GoalHandle::default(),
            remote_environment: None,
            workspace_session: None,
            remote_project_context: None,
            host_cwd: None,
            local_documents: None,
            autopilot: None,
        };

        let _store = open_print_store(&params, state_dir.clone(), session, CWD).unwrap();

        assert_eq!(StoredSession::load(session, &state_dir).unwrap().cwd, CWD);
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
        let vars = refreshed_environment(&vars, template::env_vars(), SessionCwd::Pinned, false);
        assert!(
            vars.apply(crate::prompt::CHECKOUT_SLOT)
                .contains(FIRST_BRANCH)
        );
        git(&worktree, &["checkout", "--quiet", "-b", SECOND_BRANCH]);
        let refreshed =
            refreshed_environment(&vars, template::env_vars(), SessionCwd::Pinned, false);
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

    #[test_case(true, false, Some(UNREVEALED_ROOT) ; "a_remote_run_records_on_its_host")]
    #[test_case(false, true, Some(CWD) ; "a_local_run_records_in_its_directory")]
    #[test_case(false, false, None ; "a_local_run_without_a_store_records_nothing")]
    fn a_run_records_where_its_session_lives(remote: bool, store: bool, root: Option<&str>) {
        let (workspace, _) = AssetService::permission_fixture();
        let factory: ChangeServiceFactory = Arc::new(|_: &Path| {
            Some(Arc::new(FakeChanges::default()) as Arc<dyn WorkspaceChangeService>)
        });
        let mut session = StoredSession::new(MODEL_SPEC, CWD);

        let changes = SessionChanges::open(
            &mut session,
            remote.then_some(&workspace),
            &ChangeStores::new(store.then_some(factory)),
            &SnapshotsConfig::default(),
        );

        assert_eq!(
            changes.recorder.as_ref().map(ChangeRecorder::root),
            root.map(Path::new)
        );
    }

    #[test_case(true ; "a_remote_run_keeps_what_its_host_covers")]
    #[test_case(false ; "a_local_run_without_a_store_covers_nothing")]
    fn a_run_covers_only_what_it_records(remote: bool) {
        let (workspace, _) = AssetService::permission_fixture();
        let binding = if remote {
            StoredWorkspaceBinding::new_with_cursor(
                workspace.binding().clone(),
                workspace.cursor().clone(),
                None,
            )
            .unwrap()
        } else {
            StoredWorkspaceBinding::local_from_cwd(CWD)
        };
        let coverage = Some(RecordCoverage {
            store: binding.change_store_key(),
            since: None,
        });
        let mut session = StoredSession::new_with_workspace(MODEL_SPEC, CWD, binding);
        session
            .replace_messages(History::new(vec![Message::user(CHANGE_PROMPT.into())]).into_items());
        session.meta.record_coverage = coverage.clone();

        SessionChanges::open(
            &mut session,
            remote.then_some(&workspace),
            &ChangeStores::default(),
            &SnapshotsConfig::default(),
        );

        assert_eq!(session.meta.record_coverage, coverage.filter(|_| remote));
    }

    #[test_case(false; "passive_config")]
    #[test_case(true; "restricted_without_endpoint")]
    fn decision_startup_preserves_marker_only_config_and_session_isolation(restricted: bool) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let config = DecisionsConfig {
            auto_screening_restricted: restricted,
            ..DecisionsConfig::default()
        };
        let first = initialize_decisions(&config, &state).unwrap().unwrap();
        let second = initialize_decisions(&config, &state).unwrap().unwrap();
        let manager = permission_manager();
        manager.set_decisions(Some(first.clone()));
        assert_eq!(
            manager
                .decisions()
                .unwrap()
                .config()
                .auto_screening_restricted,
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
    fn remote_command_terminal_reports_nonzero_exit_without_duplicate_streams() {
        let mut output = BoundedRemoteOutput::new(20, 1024);
        output.push("streamed\n");
        let result = remote_command_terminal(
            &serde_json::json!({
                "exitCode": 7,
                "signal": null,
                "timedOut": false,
                "outputLimitExceeded": false,
                "stdout": "duplicate stdout",
                "stderr": "duplicate stderr"
            }),
            output,
        )
        .expect_err("nonzero exit must fail");

        assert!(result.contains("streamed"));
        assert!(result.contains("exit code 7"));
        assert!(!result.contains("duplicate"));
    }

    fn session_id() -> CaudraId {
        SESSION_ID.parse().unwrap()
    }

    fn store_in(tmp: &TempDir) -> SessionStore {
        SessionStore::open_in(
            StateDir::from_path(tmp.path().to_path_buf()),
            session_id(),
            CWD,
            MODEL_SPEC,
        )
        .unwrap()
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

    fn load(tmp: &TempDir) -> StoredSession {
        StoredSession::load(session_id(), &StateDir::from_path(tmp.path().to_path_buf())).unwrap()
    }

    fn write_version(tmp: &TempDir) -> i64 {
        SessionDatabase::open(&StateDir::from_path(tmp.path().to_path_buf()))
            .unwrap()
            .load_with_cursor::<HistoryItem, TokenUsage, ToolOutput>(session_id())
            .unwrap()
            .1
            .write_version()
    }

    fn permission_manager() -> PermissionManager {
        PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            PathBuf::from(CWD),
            Arc::default(),
        )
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

    async fn enforce_test_permission(
        permissions: &PermissionManager,
        response: Option<&AnswerBroker>,
        events: &EventSender,
    ) -> Result<(), PermissionError> {
        permissions
            .enforce_with_identity(
                &ToolKey::native(PERMISSION_TOOL),
                &PermissionScopes {
                    scopes: vec![PERMISSION_COMMAND.into()],
                    force_prompt: false,
                    plan_scoped: false,
                },
                &serde_json::json!({"command": PERMISSION_COMMAND}),
                events,
                response,
                PERMISSION_REQUEST_ID,
                &CancelToken::none(),
                None,
                None,
                false,
                None,
            )
            .await
    }

    async fn pending_permission(
        permissions: &Arc<PermissionManager>,
    ) -> smol::Task<Result<(), PermissionError>> {
        let (event_tx, event_rx) = flume::unbounded();
        let permissions = Arc::clone(permissions);
        let task = smol::spawn(async move {
            enforce_test_permission(
                &permissions,
                Some(&AnswerBroker::default()),
                &EventSender::new(event_tx, 0),
            )
            .await
        });
        assert!(matches!(
            event_rx.recv_async().await.unwrap().event,
            AgentEvent::PermissionRequest(request) if request.id == PERMISSION_REQUEST_ID
        ));
        task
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
            operation_id: CaudraId,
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
        let mut store = SessionStore::from_session(dir, session, true, lease, Duty::Runtime);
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
                CaudraId::generate()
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

    #[test_case(true, false)]
    #[test_case(false, true)]
    fn session_store_resume_rejects_cross_authority(stored_remote: bool, expected_remote: bool) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        let local = StoredWorkspaceBinding::local_from_cwd(CWD);
        let remote: StoredWorkspaceBinding = serde_json::from_str(
            &serde_json::to_string(&local)
                .unwrap()
                .replace("caudra:local:v1", "https://remote.example"),
        )
        .unwrap();
        let mut session = StoredSession::new_with_workspace(
            MODEL_SPEC,
            ".",
            if stored_remote { remote.clone() } else { local },
        );
        session.save(&dir).unwrap();
        let lease = Arc::new(SessionLease::acquire(&dir, session.id).unwrap());
        let result = SessionStore::open_in_with_lease(
            dir,
            session.id,
            CWD,
            MODEL_SPEC,
            lease,
            expected_remote.then_some(&remote),
            Duty::Runtime,
        );
        assert!(matches!(
            result,
            Err(caudra_storage::sessions::SessionError::WorkspaceRebindRequired)
        ));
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
        let mut store = SessionStore::from_session(dir, stale, false, lease, Duty::Runtime);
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
                    id: CaudraId::generate(),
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
        let reopened = store_in(&tmp);
        let lease = reopened.subagent_history.continue_task("task-1").unwrap();
        assert_eq!(lease.history().unwrap()[0].user_text(), Some("investigate"));
    }

    #[test_case(false, false, true, true; "direct_rewind")]
    #[test_case(false, true, true, true; "direct_continuation")]
    #[test_case(true, false, true, true; "batch_rewind")]
    #[test_case(true, true, true, true; "batch_continuation")]
    #[test_case(false, false, false, true; "direct_recover_exact")]
    #[test_case(true, false, false, true; "batch_recover_exact")]
    #[test_case(false, false, false, false; "direct_missing_refuses_latest")]
    #[test_case(true, false, false, false; "batch_missing_refuses_latest")]
    fn reload_phrase_task_selects_typed_history_before_continuing(
        batch: bool,
        continued: bool,
        loaded: bool,
        durable: bool,
    ) {
        const TASK: &str = "happy-cute-tick";
        const LAUNCH: &str = "launch-call";
        const CONTINUATION: &str = "continuation-call";
        const NEXT: &str = "next-call";
        const RUNTIME: &str = "runtime-not-history";
        const STALE: &str = "wrong branch";
        const MISSING: &str = "selected task history version is unavailable";
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let mut history = History::default();
        let mut first_head = None;
        let database = SessionDatabase::open(&store.dir).unwrap();
        let tool_result = |call: &str| Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: call.into(),
                content: String::new(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        for call in [LAUNCH, CONTINUATION] {
            let version = if batch {
                format!("{call}-child")
            } else {
                call.into()
            };
            let output: ToolOutput = serde_json::from_value(serde_json::json!({"Tasks": [{
                "task_id": TASK, "call_id": version, "invocation_id": RUNTIME,
                "root_call_id": call, "label": TASK, "state": "succeeded", "mode": "build",
                "background": true, "generation": 1, "created_at": 0, "updated_at": 0
            }]}))
            .unwrap();
            let output = if batch {
                serde_json::from_value(serde_json::json!({"Batch": {
                    "entries": [{"tool": "task", "summary": TASK, "status": "Success", "output": output}],
                    "text": ""
                }})).unwrap()
            } else {
                output
            };
            store.session.insert_tool_output(call.into(), output);
            if loaded || call == CONTINUATION {
                store.session.set_subagent_history(
                    version.clone(),
                    History::new(vec![Message::user(call.into())]).into_items(),
                    Some(crate::SubagentTaskSpec::version()),
                );
            }
            if durable || call == CONTINUATION {
                database
                    .save_background_task_runtime(
                        session_id(),
                        &TaskRecord {
                            payload: Default::default(),
                            owner: Default::default(),
                            created_at: 0,
                            updated_at: 0,
                            sequence: if call == LAUNCH { 1 } else { 2 },
                            task_id: TASK.into(),
                            invocation_id: format!("{RUNTIME}-{call}"),
                            root_call_id: call.into(),
                            generation: 1,
                            state: "succeeded".into(),
                            background: true,
                            receipt_accepted: true,
                            mode: "build".into(),
                            request: serde_json::json!({"call_id": version, "label": TASK}),
                            outcome: None,
                            output_ref: None,
                            spec: serde_json::to_value(crate::SubagentTaskSpec::default()).unwrap(),
                            events: Vec::new(),
                        },
                        &TranscriptWrite::Save(
                            StoredTranscript::new(
                                &serde_json::to_string(&[Message::user(call.into())]).unwrap(),
                            )
                            .unwrap(),
                        ),
                        &RuntimeRetry::new(None, &|| false),
                    )
                    .unwrap();
            }
            history.push(Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    call,
                    if batch { "batch" } else { "task" },
                    serde_json::json!({}),
                )],
                ..Default::default()
            });
            history.push(tool_result(call));
            if call == LAUNCH {
                first_head = history.active_items().last().map(|item| item.id);
            }
        }
        for id in [TASK, RUNTIME] {
            store.session.set_subagent_history(
                id.into(),
                History::new(vec![Message::user(STALE.into())]).into_items(),
                Some(crate::SubagentTaskSpec::default()),
            );
        }
        store
            .session
            .replace_messages(history.active_items().to_vec());
        if !continued {
            store.session.meta.history_head = first_head;
            history = History::restored(
                active_history_items(store.session.messages(), first_head).unwrap(),
            )
            .unwrap();
        }
        store.save().unwrap();
        drop(store);

        let mut reopened = store_in(&tmp);
        let selected = if continued { CONTINUATION } else { LAUNCH };
        let version = if batch {
            format!("{selected}-child")
        } else {
            selected.into()
        };
        assert_eq!(
            reopened.subagent_history.selected_version(TASK).as_deref(),
            Some(version.as_str())
        );
        let provider = WorkflowSession::new(false);
        let mode = AgentMode::Build;
        let mut ctx = stub_ctx_with(&mode, None, Some(NEXT));
        ctx.subagent_history = reopened.subagent_history.clone();
        ctx.provider = provider.provider.clone();
        let tasks =
            smol::block_on(BackgroundTasks::spawn(reopened.dir.clone(), session_id())).unwrap();
        let result = smol::block_on(tasks.execute(
            &ctx,
            TaskRequest {
                task: TaskIdentity::Continue(TASK.into()),
                call_id: NEXT.into(),
                prompt: Some(NEXT.into()),
                label: TASK.into(),
                mode: None,
                profile: None,
                model: Default::default(),
                output_schema: None,
                provenance: None,
            },
            false,
        ));
        smol::block_on(tasks.shutdown()).unwrap();
        if !loaded && !durable {
            assert!(
                matches!(result, Err(error) if error == format!("{MISSING}: {TASK} at {version}"))
            );
            assert!(provider.provider.requests.lock().unwrap().is_empty());
            assert!(
                !reopened
                    .subagent_history
                    .snapshot()
                    .records()
                    .contains_key(TASK)
            );
            return;
        }
        assert!(matches!(result.unwrap(), TaskDelivery::Foreground(outcome, _) if outcome.success));
        let requests = provider.provider.requests.lock().unwrap();
        let observed = &requests[0];
        assert!(
            observed
                .iter()
                .any(|message| message.user_text() == Some(selected))
        );
        assert!(
            observed
                .iter()
                .any(|message| message.user_text() == Some(NEXT))
        );
        assert!(
            !observed
                .iter()
                .any(|message| message.user_text() == Some(STALE))
        );
        if !continued {
            assert!(
                !observed
                    .iter()
                    .any(|message| message.user_text() == Some(CONTINUATION))
            );
        }
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                NEXT,
                "task",
                serde_json::json!({"task_id": TASK}),
            )],
            ..Default::default()
        });
        history.push(tool_result(NEXT));
        reopened
            .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();
        drop(reopened);

        let reopened = store_in(&tmp);
        let lease = reopened
            .subagent_history
            .continue_task_with(TASK, Default::default())
            .unwrap();
        let messages = lease.history().unwrap();
        assert_eq!(messages[0].user_text(), Some(selected));
        assert!(
            messages
                .iter()
                .any(|message| message.user_text() == Some(NEXT))
        );
        assert_eq!(
            reopened.subagent_history.selected_version(TASK).as_deref(),
            Some(NEXT)
        );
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
                workflow: None,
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
                workflow: None,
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
                workflow: None,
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

    #[test]
    fn only_the_stored_remote_plan_marks_the_session_written() {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let expected = PlanRef::new(format!("plan-{}", "a".repeat(32))).expect("plan ref");
        let other = PlanRef::new(format!("plan-{}", "b".repeat(32))).expect("plan ref");
        store.session.meta.plan_target = Some(StoredPlanTarget::PlanRef {
            reference: expected.clone(),
        });

        let record = |store: &mut SessionStore, reference: &PlanRef| {
            let mut done = crate::ToolDoneEvent::error("write".into(), "written");
            done.tool = plan::NAME.into();
            done.is_error = false;
            done.annotation = Some(
                PlanWriteResult::new(
                    PlanTarget::Remote(reference.clone()),
                    PLANNING_PROMPT.into(),
                )
                .annotation()
                .unwrap(),
            );
            store
                .record_event(&Envelope {
                    event: AgentEvent::ToolDone(Box::new(done)),
                    subagent: None,
                    run_id: 0,
                    task: None,
                    workflow: None,
                })
                .unwrap();
        };

        record(&mut store, &other);
        assert!(!store.session.meta.plan_written);
        record(&mut store, &expected);
        assert!(store.session.meta.plan_written);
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
                        spec: Some(crate::SubagentTaskSpec::default()),
                    },
                    subagent: None,
                    run_id: 0,
                    task: None,
                    workflow: None,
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
                workflow: None,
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
                    workflow: None,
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
            .complete_version(
                vec![Message::user("continued".into())],
                "continuation-call".into(),
            );

        store
            .record_turn(
                &History::default(),
                MODEL_SPEC.into(),
                &permission_manager(),
            )
            .unwrap();

        let loaded = load(&tmp);
        assert!(loaded.subagent_messages().contains_key("task-1"));
        assert!(loaded.subagent_messages().contains_key("continuation-call"));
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

    const WORKFLOW_NAME: &str = "echo";
    const WORKFLOW_SOURCE: &str = r#"
export const meta = { name: "echo", description: "A test workflow" };
const first = await agent("hello", { label: "worker" });
return { report: first.output };
"#;
    const PROJECT_WORKFLOWS: &str = ".caudra/workflows";
    const WORKFLOW_EXTENSION: &str = "ts";
    const AUTOMATION_EXTENSION: &str = "ts";
    const ANSWER: &str = "the worker's findings";
    const PROMPT: &str = "what did the workflow find?";
    const SECOND_PROMPT: &str = "and now?";
    const RETRIED_PROMPT: &str = "and instead?";
    const COMPLETION_HEADING: &str = "Workflow echo (echo) finished with status completed.";
    const EVENTS_CLOSED: &str = "the session dropped its event channel";
    const TASK_INJECTION_MISSING: &str = "turn ended without task injection";
    const NO_RUNTIME: &str = "the session must attach a workflow runtime";
    const AGENT_NEVER_STARTED: &str = "the workflow agent never reached the provider";
    const REPORTED_ONCE: &str = "a completion is reported in one prompt only";
    const UPDATED_MODEL_ID: &str = "updated-chat-model";
    const TITLE_STILL_ASKED: &str =
        "the session must stop while its title request is still unanswered";
    const TITLE_TEST_DEADLINE: Duration = Duration::from_secs(30);
    const TURN_NEVER_ENDED: &str = "the turn never ended";
    const TITLE_NEVER_ASKED: &str = "the title was never asked for";
    const TITLE_NEVER_ARRIVED: &str = "the title never arrived";
    const SESSION_NEVER_STOPPED: &str = "the session never stopped";
    const USER_TITLE: &str = "Renaming foo across the tree";
    const LEARNER_MISSING: &str = "a stored local session runs a learner";
    const LEARNER_NEVER_FINISHED: &str = "the learner run never finished";
    const CONTEXT_UNPUBLISHED: &str = "the session published no context snapshot";

    /// Answers every request with `ANSWER`, or parks forever once built to
    /// hang. Each request's messages are kept, and `started` fires per
    /// request so a test can wait for an agent to be in flight.
    struct ScriptedProvider {
        hang: bool,
        /// Bound by each request before it signals `started`, so swapping it
        /// afterwards never reaches a request already out.
        responses: StdMutex<Option<Receiver<StreamResponse>>>,
        started: flume::Sender<()>,
        requests: std::sync::Mutex<Vec<Vec<Message>>>,
        models: std::sync::Mutex<Vec<String>>,
        systems: std::sync::Mutex<Vec<String>>,
        tools: StdMutex<Vec<Value>>,
        thinking: StdMutex<Vec<ThinkingConfig>>,
        /// Answered before any response, last first.
        errors: StdMutex<Vec<AgentError>>,
        /// Taken by the first title request, which sends on it once and then
        /// never answers, so the sender lives exactly as long as the request.
        title_hold: StdMutex<Option<flume::Sender<()>>>,
    }

    impl ScriptedProvider {
        /// The text of the last prompt the caller sent in every request, in
        /// order. Caudra's own injections trail that prompt and carry the same
        /// role, so they have to be skipped rather than mistaken for it.
        fn user_prompts(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|messages| {
                    messages
                        .iter()
                        .rev()
                        .find(|message| {
                            matches!(message.role, Role::User)
                                && !message.is_observation()
                                && !message.is_mention()
                                && message.display_text.as_deref() != Some("")
                        })
                        .and_then(Message::first_text_content)
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect()
        }

        fn models(&self) -> Vec<String> {
            self.models.lock().unwrap().clone()
        }
    }

    impl Provider for ScriptedProvider {
        fn stream_message<'a>(
            &'a self,
            model: &'a Model,
            messages: &'a [Message],
            system: &'a str,
            tools: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            options: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                let title_hold = (system == crate::prompt::TITLE_SYSTEM)
                    .then(|| self.title_hold.lock().unwrap().take())
                    .flatten();
                if let Some(hold) = title_hold {
                    let _ = hold.send_async(()).await;
                    futures_lite::future::pending::<()>().await;
                }
                self.requests.lock().unwrap().push(messages.to_vec());
                self.models.lock().unwrap().push(model.id.clone());
                self.systems.lock().unwrap().push(system.to_owned());
                self.tools.lock().unwrap().push(tools.clone());
                self.thinking.lock().unwrap().push(options.thinking);
                let responses = self.responses.lock().unwrap().clone();
                let _ = self.started.send(());
                if let Some(error) = self.errors.lock().unwrap().pop() {
                    return Err(error);
                }
                if self.hang {
                    futures_lite::future::pending().await
                }
                if let Some(responses) = responses {
                    return Ok(responses.recv_async().await.unwrap());
                }
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
            })
        }

        fn list_models(
            &self,
        ) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
            Box::pin(async { unimplemented!() })
        }
    }

    const REMOTE_PLATFORM: &str = "sandbox-os";

    /// An interactive session over a scripted provider, with one project
    /// workflow on disk and a runtime attached.
    struct WorkflowSession {
        _temp: TempDir,
        state_dir: StateDir,
        project: PathBuf,
        provider: Arc<ScriptedProvider>,
        started: flume::Receiver<()>,
        features: FeatureFlags,
        local_documents: Option<Arc<LocalDocumentStore>>,
        /// The checkout a local session's plan lives in, which is otherwise the test's own
        /// working directory.
        host_cwd: Option<PathBuf>,
        registry: Arc<ToolRegistry>,
        titles: bool,
        slots: Arc<dyn PromptSlotSource>,
        system_override: Option<String>,
        append_system: Option<String>,
        profile: Option<Arc<SystemPromptProfile>>,
        /// The conversation the session resumes.
        history: Vec<Message>,
        model: Model,
        resume_interrupted: ResumeInterrupted,
        messaging: MessagingConfig,
        peer_host: Option<Arc<PeerHost>>,
        mcp_start: Option<McpStart>,
        tab: TabRuntime,
        /// Restores a history whose first item is stored twice, which fails to restore.
        duplicated_history: bool,
        /// Seeds what an earlier process left in the store before the session opens on it.
        seed_store: Option<fn(&mut SessionStore)>,
        /// Resumes the store's active conversation, as a load does, in place of `history`.
        resume_stored: bool,
        /// Hands the session over as a front end prepares it, kept in the harness's storage, so
        /// it starts as an attached one does.
        handed: bool,
    }

    impl WorkflowSession {
        fn new(hang: bool) -> Self {
            let temp = TempDir::new().unwrap();
            let project = temp.path().join("project");
            let workflows = project.join(PROJECT_WORKFLOWS);
            std::fs::create_dir_all(&workflows).unwrap();
            std::fs::write(
                workflows.join(format!("{WORKFLOW_NAME}.{WORKFLOW_EXTENSION}")),
                WORKFLOW_SOURCE,
            )
            .unwrap();
            let (started_tx, started) = flume::unbounded();
            Self {
                state_dir: StateDir::from_path(temp.path().to_path_buf()),
                project: project.canonicalize().unwrap(),
                provider: Arc::new(ScriptedProvider {
                    hang,
                    responses: StdMutex::new(None),
                    started: started_tx,
                    requests: std::sync::Mutex::new(Vec::new()),
                    models: std::sync::Mutex::new(Vec::new()),
                    systems: std::sync::Mutex::new(Vec::new()),
                    tools: StdMutex::default(),
                    thinking: StdMutex::default(),
                    errors: StdMutex::new(Vec::new()),
                    title_hold: StdMutex::new(None),
                }),
                started,
                features: FeatureFlags::all(),
                local_documents: None,
                host_cwd: None,
                registry: Arc::new(ToolRegistry::default()),
                titles: false,
                slots: Arc::new(ResolvedSlots::default()),
                system_override: None,
                append_system: None,
                profile: None,
                history: Vec::new(),
                model: Model::from_spec(MODEL_SPEC).unwrap(),
                resume_interrupted: ResumeInterrupted::Auto,
                messaging: MessagingConfig::default(),
                peer_host: None,
                mcp_start: None,
                tab: TabRuntime::default(),
                duplicated_history: false,
                seed_store: None,
                resume_stored: false,
                handed: false,
                _temp: temp,
            }
        }

        fn config(&self) -> AgentConfig {
            AgentConfig {
                generate_titles: self.titles,
                summarize_memory: false,
                compaction_requirements: false,
                features: self.features,
                resume_interrupted: self.resume_interrupted,
                messaging: self.messaging.clone(),
                ..AgentConfig::default()
            }
        }

        async fn spawn(&self, workflows: bool) -> InteractiveHandle {
            self.spawn_in(workflows, None).await
        }

        async fn spawn_in(
            &self,
            workflows: bool,
            workspace: Option<WorkspaceSession>,
        ) -> InteractiveHandle {
            self.spawn_session(workflows, workspace, false).await
        }

        async fn spawn_session(
            &self,
            workflows: bool,
            workspace: Option<WorkspaceSession>,
            background: bool,
        ) -> InteractiveHandle {
            self.spawn_with(workflows, workspace, background, None, None)
                .await
        }

        async fn spawn_with(
            &self,
            workflows: bool,
            workspace: Option<WorkspaceSession>,
            background: bool,
            automations: Option<AutomationParams>,
            autopilot: Option<AutopilotParams>,
        ) -> InteractiveHandle {
            self.try_spawn_with(workflows, workspace, background, automations, autopilot)
                .await
                .unwrap()
        }

        async fn try_spawn_with(
            &self,
            workflows: bool,
            workspace: Option<WorkspaceSession>,
            background: bool,
            automations: Option<AutomationParams>,
            autopilot: Option<AutopilotParams>,
        ) -> Result<InteractiveHandle, InteractiveStartError> {
            let binding = workspace.as_ref().map(|workspace| {
                StoredWorkspaceBinding::new_with_cursor(
                    workspace.binding().clone(),
                    workspace.cursor().clone(),
                    None,
                )
                .unwrap()
            });
            let cwd = if workspace.is_some() {
                PathBuf::from(".")
            } else {
                self.project.clone()
            };
            let context = match &workspace {
                Some(workspace) => Some(
                    crate::remote_project_context::load_remote_project_context(
                        workspace,
                        FeatureFlags::all(),
                    )
                    .await
                    .unwrap(),
                ),
                None => None,
            };
            let lease = Arc::new(SessionLease::acquire(&self.state_dir, session_id()).unwrap());
            let mut store = SessionStore::open_in_with_lease(
                self.state_dir.clone(),
                session_id(),
                &cwd.to_string_lossy(),
                MODEL_SPEC,
                Arc::clone(&lease),
                binding.as_ref(),
                // A front end hands its session over before it ever wrote it.
                if self.handed {
                    Duty::Client
                } else {
                    self.tab.persistence
                },
            )
            .unwrap();
            if let Some(seed) = self.seed_store {
                seed(&mut store);
            }
            let mut params = InteractiveParams {
                model: self.model.clone(),
                config: self.config(),
                permissions_config: PermissionsConfig::default(),
                decisions_config: DecisionsConfig::default(),
                snapshots: SnapshotsConfig::default(),
                change_stores: ChangeStores::default(),
                timeouts: Timeouts::default(),
                prompt_slots: Arc::clone(&self.slots),
                thinking: crate::ThinkingConfig::default(),
                fast: false,
                system_prompt_profile: self.profile.clone(),
                system_prompt_profile_name: None,
                prompt_profiles: Arc::new(PromptProfileCatalog::default()),
                excluded_tools: Vec::new(),
                registry: Arc::clone(&self.registry),
                mcp_handle: None,
                mcp_start: self.mcp_start.clone(),
                initial_wd: cwd.clone(),
                session_id: SessionRef::from(session_id()),
                session_lease: lease,
                expected_write_version: None,
                initial_history: Vec::new(),
                prepared_session: None,
                seed_permission_mode: Some(PermissionMode::Yolo),
                structured_permission_rules: store.session.meta.structured_permission_rules.clone(),
                session_permission_mode: store.session.meta.permission_mode.clone(),
                system_prompt_override: self.system_override.clone(),
                append_system_prompt: self.append_system.clone(),
                model_policy: Arc::new(ModelPolicy::default()),
                plugin_rules: Arc::default(),
                local_tools: LocalTools::default(),
                mcp_elicitors: None,
                workflow_mode: workflows.then(|| Arc::new(|| AgentMode::Build) as ModeResolver),
                workspace_binding: binding,
                remote_environment: workspace.as_ref().map(|_| RemoteEnvironment {
                    cwd: cwd.to_string_lossy().into_owned(),
                    platform: REMOTE_PLATFORM.into(),
                }),
                workspace_session: workspace,
                remote_project_context: context,
                host_cwd: self.host_cwd.clone(),
                local_documents: self.local_documents.clone(),
                automations,
                autopilot,
                peer_host: self.peer_host.clone(),
                tab: self.tab.clone(),
            };
            let mut items = if self.resume_stored {
                active_history_items(store.session.messages(), store.history_head()).unwrap()
            } else {
                self.history.iter().fold(Vec::new(), |mut items, message| {
                    let parent = items.last().map(|item: &HistoryItem| item.id);
                    items.extend(expand_message(message, parent));
                    items
                })
            };
            if self.duplicated_history {
                items.extend(items.first().cloned());
            }
            if self.handed {
                params.prepared_session = Some(HandedSession {
                    session: Box::new(store.session.clone()),
                    storage: self.state_dir.clone(),
                });
                params.initial_history = items;
                params.tab.model.get_or_insert_with(|| {
                    Arc::new(ArcSwap::from_pointee(ModelSlot {
                        model: self.model.clone(),
                        provider: Arc::clone(&self.provider) as Arc<dyn Provider>,
                        home: None,
                    }))
                });
                drop(store);
                return spawn_prepared_session(prepare_interactive(params).await?, background)
                    .await;
            }
            spawn_prepared_session(
                PreparedInteractive {
                    params,
                    items,
                    model: self.model.clone(),
                    provider: Arc::clone(&self.provider) as Arc<dyn Provider>,
                    store,
                    changes: SessionChanges::default(),
                },
                background,
            )
            .await
        }
    }

    /// Settles `waited`, failing the test as soon as it takes longer than
    /// [`TITLE_TEST_DEADLINE`] rather than hanging until the runner's limit.
    async fn within<T>(failure: &str, waited: impl Future<Output = T>) -> T {
        let deadline = async {
            Timer::after(TITLE_TEST_DEADLINE).await;
            panic!("{failure} within {TITLE_TEST_DEADLINE:?}");
        };
        futures_lite::future::or(waited, deadline).await
    }

    async fn shutdown_interactive(handle: InteractiveHandle) {
        let InteractiveHandle { open, task, .. } = handle;
        drop(open);
        task.await;
    }

    struct ControlledChild {
        responses: Receiver<StreamResponse>,
        started: flume::Sender<()>,
    }

    impl Provider for ControlledChild {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                self.started.send(()).unwrap();
                Ok(self.responses.recv_async().await.unwrap())
            })
        }

        fn list_models(
            &self,
        ) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    async fn background_child(
        tasks: &BackgroundTasks,
        id: &str,
    ) -> (flume::Sender<StreamResponse>, Receiver<()>, String) {
        background_child_in(tasks, id, AgentMode::Build).await
    }

    async fn background_child_in(
        tasks: &BackgroundTasks,
        id: &str,
        mode: AgentMode,
    ) -> (flume::Sender<StreamResponse>, Receiver<()>, String) {
        let (responses, rx) = flume::unbounded();
        let (started, starts) = flume::unbounded();
        let provider = Arc::new(ControlledChild {
            responses: rx,
            started,
        });
        let task_id = admit_background_child(tasks, id, mode, provider).await;
        starts.recv_async().await.unwrap();
        (responses, starts, task_id)
    }

    /// Admits a background task `id` whose requests go to `provider`.
    async fn admit_background_child(
        tasks: &BackgroundTasks,
        id: &str,
        mode: AgentMode,
        provider: Arc<dyn Provider>,
    ) -> String {
        let mut ctx = stub_ctx_with(&mode, None, Some(id));
        ctx.provider = provider;
        let (event_tx, events) = flume::unbounded();
        ctx.event_tx = EventSender::new(event_tx, 0);
        let TaskDelivery::Background(receipt) = tasks
            .execute(
                &ctx,
                TaskRequest {
                    prompt: Some(PROMPT.into()),
                    label: id.into(),
                    task: TaskIdentity::Derive,
                    mode: None,
                    profile: None,
                    model: Default::default(),
                    output_schema: None,
                    call_id: id.into(),
                    provenance: None,
                },
                true,
            )
            .await
            .unwrap()
        else {
            panic!("expected background receipt")
        };
        let admission = events.recv_async().await.unwrap();
        let AgentEvent::TaskAdmitted(card) = admission.event else {
            panic!("expected task admission")
        };
        assert_eq!(card.task_id, receipt.task_id);
        assert_eq!(card.invocation_id, receipt.invocation_id);
        assert_eq!(card.call_id, id);
        assert_eq!(card.task_id, id);
        tasks
            .settle_launches(&[Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.into(),
                    content: "admitted".into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            }])
            .await
            .unwrap();
        card.task_id
    }

    /// Fails every request, as a provider that lost its connection does.
    struct FailingChild;

    impl Provider for FailingChild {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async { Err(AgentError::Channel) })
        }

        fn list_models(
            &self,
        ) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// A background task `id` the main chat started, once it failed.
    async fn failed_background_child(tasks: &BackgroundTasks, id: &str) -> TaskCard {
        let task_id =
            admit_background_child(tasks, id, AgentMode::Build, Arc::new(FailingChild)).await;
        loop {
            let changed = tasks.listen();
            let card = tasks.resident_status(&task_id).unwrap();
            if card.state == FAILED_STATE {
                return card;
            }
            changed.await;
        }
    }

    #[test]
    fn interactive_events_broadcast_to_a_second_native_subscriber() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, false).await;
            let observer = handle.events.subscribe();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, async {
                loop {
                    let event = handle.event_rx.recv_sequenced_async().await.unwrap();
                    if event.sequence <= observer.snapshot.sequence {
                        continue;
                    }
                    let observed = observer.recv_sequenced_async().await.unwrap();
                    assert_eq!(observed.sequence, event.sequence);
                    assert_eq!(observed.epoch, event.epoch);
                    assert!(Arc::ptr_eq(&observed.envelope, &event.envelope));
                    if matches!(event.envelope.event, AgentEvent::Done { .. }) {
                        break;
                    }
                }
            })
            .await;
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn interactive_session_publishes_its_context_at_init_and_after_a_turn() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let latest = || {
                handle
                    .context_store()
                    .latest(&ContextKey::Main)
                    .expect(CONTEXT_UNPUBLISHED)
            };
            within(CONTEXT_UNPUBLISHED, async {
                while handle.context_store().latest(&ContextKey::Main).is_none() {
                    smol::future::yield_now().await;
                }
            })
            .await;
            let initial = latest();
            assert_eq!(initial.readiness, ContextReadiness::PreparedNextRequest);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            assert!(latest().usage.messages > initial.usage.messages);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn interactive_session_previews_its_own_tools() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let preview = handle.tools_preview();
            assert!(Arc::ptr_eq(&preview.registry, &session.registry));
            assert_eq!(
                preview.profile_name(),
                crate::prompt::profile::BUILTIN_PROFILE_NAME
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn run_learner_reaches_a_learner_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            assert!(handle.learner().is_some(), "{LEARNER_MISSING}");
            let (reply, response) = ControlReply::channel();
            handle
                .request(SessionCommand::RunLearner { reply }.into())
                .unwrap();
            assert!(
                within(NO_CONTROL_REPLY, response.recv_async())
                    .await
                    .unwrap()
                    .unwrap()
            );
            within(LEARNER_NEVER_FINISHED, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::LearnerActivity(activity) = &envelope.event
                        && matches!(activity.step, LearnerStep::Finished { .. })
                    {
                        return;
                    }
                }
            })
            .await;
            shutdown_interactive(handle).await;
        });
    }

    #[test_case(false; "guide")]
    #[test_case(true; "interrupt")]
    fn session_control_guidance_receipt_preserves_the_managed_task_state(interrupt: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_responses, _starts, task_id) = background_child(tasks, CONTROL_TASK_ID).await;
            let accepted_state = tasks.status(&task_id).unwrap().state;
            let (reply, response) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::GuideTask {
                        task_id: task_id.clone(),
                        message: QueuedMessage {
                            text: CHANGE_PROMPT.into(),
                            images: Vec::new(),
                            mentions: Vec::new(),
                            commits: Vec::new(),
                            paste_ranges: Vec::new(),
                        },
                        interrupt,
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            let receipt = within(NO_CONTROL_REPLY, response.recv_async())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                receipt,
                TaskGuideReceipt {
                    task_id,
                    state: TaskGuideState::Managed(accepted_state),
                }
            );
            tasks.stop().await.unwrap();
            shutdown_interactive(handle).await;
        });
    }

    /// Asks the session to guide `task_id` with [`CHANGE_PROMPT`].
    fn request_guide(
        handle: &InteractiveHandle,
        task_id: &str,
        interrupt: bool,
    ) -> Receiver<Result<TaskGuideReceipt, ControlError>> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::GuideTask {
                    task_id: task_id.into(),
                    message: QueuedMessage {
                        text: CHANGE_PROMPT.into(),
                        images: Vec::new(),
                        mentions: Vec::new(),
                        commits: Vec::new(),
                        paste_ranges: Vec::new(),
                    },
                    interrupt,
                    reply,
                }
                .into(),
            )
            .unwrap();
        response
    }

    #[test_case(false; "guide")]
    #[test_case(true; "interrupt")]
    fn a_users_guidance_reaches_a_running_task_as_written_while_the_main_run_holds_the_turn(
        interrupt: bool,
    ) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (unanswered, scripted) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(scripted);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_responses, _starts, task_id) = background_child(tasks, CONTROL_TASK_ID).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let receipt = request_guide(&handle, &task_id, interrupt)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();
            assert_eq!(receipt.task_id, task_id);
            let queued = within(NO_GUIDANCE_ANNOUNCED, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::TaskGuidanceQueued { text, .. } = envelope.event {
                        return text;
                    }
                }
            })
            .await;
            assert_eq!(queued, CHANGE_PROMPT);
            unanswered
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
                .unwrap();
            tasks.stop().await.unwrap();
            shutdown_interactive(handle).await;
        });
    }

    #[test_case(false, PromptAdmission::Steer; "guide")]
    #[test_case(true, PromptAdmission::Interrupt; "interrupt")]
    fn a_users_guidance_reaches_a_live_subagent_as_written(
        interrupt: bool,
        admission: PromptAdmission,
    ) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let (queue, _receiver) = steering_queue();
            handle
                .events
                .publish(Envelope {
                    event: AgentEvent::TextDelta {
                        text: ANSWER.into(),
                    },
                    subagent: Some(SubagentInfo {
                        steer_tx: Some(queue.clone()),
                        ..child()
                    }),
                    run_id: 0,
                    task: None,
                    workflow: None,
                })
                .unwrap();
            let receipt = request_guide(&handle, CHILD_TASK, interrupt)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();
            assert_eq!(receipt.state, TaskGuideState::LiveSubagent);
            let entries = queue.entries();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].text, CHANGE_PROMPT);
            assert_eq!(entries[0].admission, admission);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_users_message_continues_a_failed_background_task_for_its_subscribers() {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.tab.task_host = true;
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let failed = failed_background_child(tasks, FAILED_TASK_ID).await;

            let receipt = request_guide(&handle, &failed.task_id, false)
                .try_recv()
                .expect(GUIDE_NOT_ANSWERED_AT_ONCE)
                .unwrap();

            assert_eq!(receipt.task_id, failed.task_id);
            let TaskGuideState::Continuing { call_id, outcome } = receipt.state else {
                panic!("expected a continuation, got {:?}", receipt.state);
            };
            let admitted = within(NO_CONTINUED_ADMISSION, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::TaskAdmitted(card) = envelope.event
                        && card.call_id == call_id
                    {
                        return card;
                    }
                }
            })
            .await;
            assert_eq!(admitted.task_id, failed.task_id);
            let continued = outcome.recv().await.unwrap().unwrap();
            assert_eq!(continued.task_id, failed.task_id);
            assert_eq!(continued.call_id, call_id);
            assert_ne!(continued.invocation_id, failed.invocation_id);
            tasks.stop().await.unwrap();
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn background_reminders_do_not_repeat_by_default_or_wake_idle_parent() {
        const CHILD: &str = "reminder-child";
        const RESPONSE_GROUPS: u32 = 16;
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_child, _, task_id) = background_child(tasks, CHILD).await;
            for index in 0..=RESPONSE_GROUPS {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                wait_for_turn(&handle.event_rx).await;
                let run = handle.run_rx.recv_async().await.unwrap();
                assert!(!run.automatic);
                assert!(run.task_event_ids.is_empty());
                let requests = session.provider.requests.lock().unwrap();
                assert_eq!(requests.len(), index as usize + 1);
                let snapshots: Vec<_> = requests
                    .last()
                    .unwrap()
                    .iter()
                    .filter(|message| {
                        message.standing_reminder == Some(StandingReminderKind::BackgroundWork)
                    })
                    .collect();
                assert_eq!(snapshots.len(), 1);
                assert!(
                    snapshots
                        .last()
                        .unwrap()
                        .first_text_content()
                        .unwrap()
                        .contains(&task_id)
                );
                assert!(handle.run_rx.is_empty());
            }
            shutdown_interactive(handle).await;
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            let records = database.background_tasks(session_id()).unwrap();
            assert!(
                records
                    .iter()
                    .all(|record| record.events.iter().all(|event| !event.accepted))
            );
        });
    }

    #[test_case(false; "terminal_after_final_answer")]
    #[test_case(true; "report_while_sibling_active")]
    fn background_delivery_starts_another_parent_run_without_user_input(report: bool) {
        const CHILD: &str = "detached-child";
        const SIBLING: &str = "detached-sibling";
        const REPORT_CALL: &str = "report-call";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let first = handle.run_rx.recv_async().await.unwrap();
            assert!(!first.automatic);
            let (child, starts, task_id) = background_child(tasks, CHILD).await;
            let sibling = if report {
                Some(background_child(tasks, SIBLING).await)
            } else {
                None
            };
            child
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![if report {
                            ContentBlock::tool_use(
                                REPORT_CALL,
                                "report_to_parent",
                                serde_json::json!({"message": ANSWER}),
                            )
                        } else {
                            ContentBlock::Text {
                                text: ANSWER.into(),
                            }
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(if report {
                        StopReason::ToolUse
                    } else {
                        StopReason::EndTurn
                    }),
                    ..Default::default()
                })
                .unwrap();
            if report {
                starts.recv_async().await.unwrap();
            }
            let (text, origin) = wait_for_task_injection(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            let second = handle.run_rx.recv_async().await.unwrap();
            assert!(second.automatic);
            assert!(second.run_id > first.run_id);
            assert_eq!(second.task_event_ids.len(), 1);
            assert_eq!(session.provider.user_prompts(), vec![PROMPT, PROMPT]);
            {
                let requests = session.provider.requests.lock().unwrap();
                let message = requests
                    .last()
                    .unwrap()
                    .iter()
                    .find(|message| message.task_event.as_ref() == Some(&origin))
                    .unwrap();
                assert_eq!(message.user_text(), Some(text.as_str()));
            }
            assert_eq!(origin.task_id, task_id);
            assert_eq!(origin.event_id, second.task_event_ids[0]);
            assert_eq!(
                origin.invocation_id,
                tasks.status(&task_id).unwrap().invocation_id
            );
            assert!(text.contains(ANSWER));
            assert!(!text.contains(&origin.invocation_id));
            assert!(!text.contains(&origin.event_id));
            assert!(!text.contains("tool_output"));
            if report {
                assert_eq!(tasks.active_count(), 2);
            }
            shutdown_interactive(handle).await;
            drop(sibling);
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &second.task_event_ids[0])
                    .unwrap()
            );
        });
    }

    /// A background task that fails reports back as one that finishes does, so its idle parent
    /// wakes on the failure without a prompt and the report is accepted once.
    #[test]
    fn a_failed_background_task_wakes_its_idle_parent() {
        const CHILD: &str = "failing-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let first = handle.run_rx.recv_async().await.unwrap();
            let task_id =
                admit_background_child(tasks, CHILD, AgentMode::Build, Arc::new(FailingChild))
                    .await;
            let (_, origin) = wait_for_task_injection(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            let woken = handle.run_rx.recv_async().await.unwrap();
            assert!(woken.automatic);
            assert_eq!(woken.started_by, Some(StartedBy::Background));
            assert!(woken.run_id > first.run_id);
            assert_eq!(woken.task_event_ids, [origin.event_id.as_str()]);
            assert_eq!(origin.task_id, task_id);
            assert_eq!(tasks.resident_status(&task_id).unwrap().state, FAILED_STATE);
            assert_eq!(session.provider.user_prompts(), vec![PROMPT, PROMPT]);
            shutdown_interactive(handle).await;
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &origin.event_id)
                    .unwrap()
            );
        });
    }

    /// A background task that finishes before anyone prompted the session wakes it all the same,
    /// and its report is accepted once.
    #[test]
    fn a_background_task_wakes_a_session_nobody_prompted() {
        const CHILD: &str = "unprompted-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let task_id =
                admit_background_child(tasks, CHILD, AgentMode::Build, Arc::new(FailingChild))
                    .await;
            let (_, origin) = within(
                UNPROMPTED_WAKE_MISSED,
                wait_for_task_injection(&handle.event_rx),
            )
            .await;
            within(UNPROMPTED_WAKE_MISSED, wait_for_turn(&handle.event_rx)).await;
            let woken = handle.run_rx.recv_async().await.unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(
                woken.started_by,
                Some(StartedBy::Background),
                "{UNPROMPTED_WAKE_MISSED}"
            );
            assert_eq!(origin.task_id, task_id, "{UNPROMPTED_WAKE_MISSED}");
            assert_eq!(
                woken.task_event_ids,
                [origin.event_id.as_str()],
                "{UNPROMPTED_WAKE_MISSED}"
            );
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &origin.event_id)
                    .unwrap(),
                "{UNPROMPTED_WAKE_MISSED}"
            );
        });
    }

    /// A session records what a turn spent and said whether or not anyone
    /// reads its events: a client stream that drops mid-turn still leaves
    /// the turn's spend in the ledger once and its answer saved.
    #[test]
    fn a_turn_whose_client_stream_drops_is_ledgered_once_and_saved() {
        const INPUT_TOKENS: u32 = 120;
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, scripted) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(scripted);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            drop(handle.event_rx);
            responses
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER.into(),
                        }],
                        ..Default::default()
                    },
                    usage: TokenUsage {
                        input: INPUT_TOKENS,
                        ..TokenUsage::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
                .unwrap();
            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;

            let chat = UsageLedger::open(&session.state_dir)
                .unwrap()
                .lifetime()
                .unwrap()
                .by_purpose
                .into_iter()
                .find(|slice| slice.label == LedgerPurpose::Chat.storage_name())
                .unwrap();
            assert_eq!((chat.turns, chat.input), (1, u64::from(INPUT_TOKENS)));
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert!(stored.messages().iter().any(|item| matches!(
                &item.kind,
                HistoryItemKind::AssistantText { text, .. } if text == ANSWER
            )));
        });
    }

    #[test_case(false; "acp_opt_out")]
    #[test_case(true; "sdk_opt_in")]
    fn background_capability_requires_explicit_session_opt_in(enabled: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, enabled).await;
            assert_eq!(handle.background.is_some(), enabled);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_session_stops_without_waiting_for_its_title() {
        smol::block_on(async {
            let session = WorkflowSession {
                titles: true,
                ..WorkflowSession::new(false)
            };
            let (hold, held) = flume::bounded(0);
            *session.provider.title_hold.lock().unwrap() = Some(hold);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            within(TITLE_NEVER_ASKED, held.recv_async()).await.unwrap();

            within(SESSION_NEVER_STOPPED, shutdown_interactive(handle)).await;

            assert!(!held.is_disconnected(), "{TITLE_STILL_ASKED}");
        });
    }

    #[test]
    fn a_title_answered_before_the_session_stops_is_stored() {
        smol::block_on(async {
            let session = WorkflowSession {
                titles: true,
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let titled = within(TITLE_NEVER_ARRIVED, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::SessionTitle {
                        title: Some(title), ..
                    } = envelope.event
                    {
                        break title;
                    }
                }
            })
            .await;

            within(SESSION_NEVER_STOPPED, shutdown_interactive(handle)).await;

            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.title, titled);
        });
    }

    /// A title the user gave holds against the one the model proposes for
    /// the opening prompt, which reaches no client.
    #[test]
    fn a_title_the_user_gave_holds_against_the_models() {
        smol::block_on(async {
            let session = WorkflowSession {
                titles: true,
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn(false).await;

            handle.set_title(USER_TITLE.into()).await.unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let proposed = within(TITLE_NEVER_ARRIVED, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::SessionTitle { title, .. } = envelope.event {
                        break title;
                    }
                }
            })
            .await;
            within(SESSION_NEVER_STOPPED, shutdown_interactive(handle)).await;

            assert_eq!(proposed, None);
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.title, USER_TITLE);
        });
    }

    #[test]
    fn busy_report_is_acknowledged_from_saved_history_without_an_idle_claim() {
        const CHILD: &str = "busy-child";
        const REPORT_CALL: &str = "busy-report";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let tasks = handle.background.as_ref().unwrap();
            let (child, starts, task_id) = background_child(tasks, CHILD).await;
            child
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            REPORT_CALL,
                            "report_to_parent",
                            serde_json::json!({"message": ANSWER}),
                        )],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                })
                .unwrap();
            starts.recv_async().await.unwrap();
            assert!(tasks.has_pending());
            let answer = || StreamResponse {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: ANSWER.into(),
                    }],
                    ..Default::default()
                },
                stop_reason: Some(StopReason::EndTurn),
                ..Default::default()
            };
            responses.send(answer()).unwrap();
            session.started.recv_async().await.unwrap();
            assert!(!tasks.has_pending());
            let origin = {
                let requests = session.provider.requests.lock().unwrap();
                requests
                    .last()
                    .unwrap()
                    .iter()
                    .find_map(|message| message.task_event.as_ref().cloned())
                    .unwrap()
            };
            let (text, injected_origin) = wait_for_task_injection(&handle.event_rx).await;
            assert_eq!(injected_origin, origin);
            assert_eq!(origin.task_id, task_id);
            assert!(text.contains(ANSWER));
            responses.send(answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().collect();
            assert_eq!(runs.len(), 1);
            assert!(runs[0].task_event_ids.is_empty());
            shutdown_interactive(handle).await;
            let database = SessionDatabase::open(&session.state_dir).unwrap();
            assert!(
                database
                    .background_event_accepted(session_id(), &origin.event_id)
                    .unwrap()
            );
            let record = database
                .background_tasks(session_id())
                .unwrap()
                .into_iter()
                .find(|record| record.task_id == task_id)
                .unwrap();
            assert!(
                record
                    .events
                    .iter()
                    .any(|event| event.event_id == origin.event_id && event.accepted)
            );
        });
    }

    #[test]
    fn stopping_background_work_suppresses_late_wakes_and_next_user_turn_is_not_cancelled() {
        const CHILD: &str = "stopped-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let tasks = handle.background.as_ref().unwrap();
            let _child = background_child(tasks, CHILD).await;
            tasks.stop().await.unwrap();
            assert_eq!(tasks.active_count(), 0);
            assert!(!tasks.has_pending());
            handle.cancel_tx.send(()).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            assert_eq!(session.provider.user_prompts(), vec![PROMPT, SECOND_PROMPT]);
            assert!(handle.run_rx.try_iter().all(|run| !run.automatic));
            shutdown_interactive(handle).await;
        });
    }

    const MAILED: &str = "the nightly build failed";
    const MAILED_AGAIN: &str = "the deploy is waiting on review";
    const WOKEN_ONCE: &str = "a mailbox wake must start one run and reach the model once";
    const PROMPT_BEFORE_WAKE: &str = "a queued prompt must start before a wake that has not";
    const HELD_UNTIL_PROMPT: &str = "a suppressed session must hold wakes until a prompt";
    const RESUMED_ONCE: &str = "a cut-off turn must resume on its own, once";
    const UNPROMPTED_WAKE_MISSED: &str =
        "a background task that finishes before any prompt must wake the session";
    const SHELL_TASK: &str = "cut-off-shell";
    const WAKES_ONLY_HANDED: &str = "a main chat waiting on nothing that restarts wakes only for a tab that hands its resume over";
    const LEFT_FOR_A_PROMPT: &str =
        "without automatic resuming, what was cut off waits for a client's prompt";
    const STOP_HOLDS_WAKES: &str = "a stop must hold wakes and save why, at rest or mid-run";

    fn mentions(messages: &[Message], text: &str) -> usize {
        messages
            .iter()
            .flat_map(|message| &message.content)
            .filter(
                |block| matches!(block, ContentBlock::Text { text: said } if said.contains(text)),
            )
            .count()
    }

    fn stored_mentions(items: &[HistoryItem], text: &str) -> usize {
        items
            .iter()
            .filter(|item| matches!(&item.kind, HistoryItemKind::User { text: said, .. } if said.contains(text)))
            .count()
    }

    #[test]
    fn a_mailbox_wake_starts_one_run_and_is_never_delivered_twice() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true, false], "{WOKEN_ONCE}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(
                requests
                    .iter()
                    .map(|request| mentions(request, MAILED))
                    .collect::<Vec<_>>(),
                [1, 1],
                "{WOKEN_ONCE}"
            );
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(
                stored_mentions(stored.messages(), MAILED),
                1,
                "{WOKEN_ONCE}"
            );
        });
    }

    #[test]
    fn a_wake_that_arrives_with_a_queued_prompt_rides_with_the_prompt() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            responses.send(text_answer()).unwrap();
            session.started.recv_async().await.unwrap();
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            responses.send(text_answer()).unwrap();
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, false, false], "{PROMPT_BEFORE_WAKE}");
            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, SECOND_PROMPT, RETRIED_PROMPT],
                "{PROMPT_BEFORE_WAKE}"
            );
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[1], MAILED), 1, "{PROMPT_BEFORE_WAKE}");
        });
    }

    #[test]
    fn a_background_completion_during_a_run_never_starts_ahead_of_a_queued_prompt() {
        const CHILD: &str = "queued-behind-child";
        const REPORTED: &str = "the flaky test is fixed";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let (child, _, _) = background_child(tasks, CHILD).await;
            child
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: REPORTED.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
                .unwrap();
            tasks.notified().await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            responses.send(text_answer()).unwrap();
            session.started.recv_async().await.unwrap();
            responses.send(text_answer()).unwrap();
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, false], "{PROMPT_BEFORE_WAKE}");
            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, PROMPT, SECOND_PROMPT],
                "{PROMPT_BEFORE_WAKE}"
            );
            let requests = session.provider.requests.lock().unwrap();
            let reported: Vec<_> = requests
                .iter()
                .map(|request| mentions(request, REPORTED))
                .collect();
            assert_eq!(reported, [0, 1, 1], "{PROMPT_BEFORE_WAKE}");
        });
    }

    #[test]
    fn a_suppressed_session_holds_wakes_until_a_prompt_clears_it() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let mut stored = SessionStore::open_in(
                session.state_dir.clone(),
                session_id(),
                &session.project.to_string_lossy(),
                MODEL_SPEC,
            )
            .unwrap();
            let mut held = WakeSuppression::default();
            held.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
            held.save(&mut stored.session.meta);
            stored.save().unwrap();
            drop(stored);
            let handle = session.spawn_session(false, None, true).await;
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            SessionMailbox::notify(session_id(), MAILED_AGAIN.into(), true).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, true], "{HELD_UNTIL_PROMPT}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[0], MAILED), 1, "{HELD_UNTIL_PROMPT}");
            assert_eq!(
                mentions(&requests[1], MAILED_AGAIN),
                1,
                "{HELD_UNTIL_PROMPT}"
            );
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert!(!meta.automatic_wakes_suppressed, "{HELD_UNTIL_PROMPT}");
        });
    }

    #[test]
    fn a_stop_suppresses_wakes_and_saves_the_suppression() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.cancel_tx.send(()).unwrap();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.cancel_tx.send(()).unwrap();
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, false], "{STOP_HOLDS_WAKES}");
            assert_eq!(session.provider.user_prompts(), [PROMPT, SECOND_PROMPT]);
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[1], MAILED), 1, "{STOP_HOLDS_WAKES}");
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert!(meta.automatic_wakes_suppressed, "{STOP_HOLDS_WAKES}");
            assert_eq!(
                meta.wakes_suppressed_reason.as_deref(),
                Some(WAKES_SUPPRESSED_STOP_REQUESTED),
                "{STOP_HOLDS_WAKES}"
            );
        });
    }

    /// A session reopened on a turn a stop cut off, as the store keeps it.
    fn store_interrupted(session: &WorkflowSession) {
        let mut stored = SessionStore::open_in(
            session.state_dir.clone(),
            session_id(),
            &session.project.to_string_lossy(),
            MODEL_SPEC,
        )
        .unwrap();
        stored.session.meta.open_run = Some(StoredOpenRun {
            started_at: 0,
            resume_attempts: 0,
            shut_down_at: Some(0),
        });
        stored.save().unwrap();
    }

    #[test]
    fn an_interrupted_turn_resumes_on_load_once() {
        smol::block_on(async {
            let session = WorkflowSession {
                history: vec![Message::user(PROMPT.into())],
                ..WorkflowSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(false, None, true).await;
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let (open, _) = handle.interrupted.read(false);
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true, false], "{RESUMED_ONCE}");
            assert!(!open, "{RESUMED_ONCE}");
            assert_eq!(
                session.provider.requests.lock().unwrap().len(),
                2,
                "{RESUMED_ONCE}"
            );
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert_eq!(meta.open_run, None, "{RESUMED_ONCE}");
        });
    }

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
        let owed = [false, true].map(|handed| {
            let (held, _) = start_interrupted(&interruption, &config, None, false, handed);
            let restored = RestoredInterruption::default();
            restored.hold(held);
            let owed = restored.resume_owed();
            (owed, restored.take_reminder().map(|(_, resume)| resume))
        });

        assert_eq!(
            owed,
            [(false, Some(false)), (true, Some(false))],
            "{WAKES_ONLY_HANDED}"
        );
    }

    /// With no person to ask, `ask` and `off` leave what was cut off open
    /// until a client's prompt starts a run.
    #[test_case(ResumeInterrupted::Ask ; "ask")]
    #[test_case(ResumeInterrupted::Off ; "off")]
    fn an_interrupted_turn_waits_for_a_prompt_unless_resuming_is_automatic(
        resume_interrupted: ResumeInterrupted,
    ) {
        smol::block_on(async {
            let session = WorkflowSession {
                history: vec![Message::user(PROMPT.into())],
                resume_interrupted,
                ..WorkflowSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(false, None, true).await;
            let (open_before, _) = handle.interrupted.read(false);
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let (open_after, _) = handle.interrupted.read(false);
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false], "{LEFT_FOR_A_PROMPT}");
            assert_eq!(
                session.provider.user_prompts(),
                [SECOND_PROMPT],
                "{LEFT_FOR_A_PROMPT}"
            );
            assert!(open_before && !open_after, "{LEFT_FOR_A_PROMPT}");
        });
    }

    #[cfg(unix)]
    const PEERED: &str = "the schema migration landed";
    #[cfg(unix)]
    const PEER_REQUEST: &str = "peer-wake";
    #[cfg(unix)]
    const PEER_DIRECTORY_MODE: u32 = 0o700;
    #[cfg(unix)]
    const PEER_QUEUED: &str = "queued";
    #[cfg(unix)]
    const PEER_WOKEN_ONCE: &str = "a peer message must wake an idle session once";
    const CANCELLED_ALONE: &str =
        "cancelling an automatic run must leave a prompt another controller queued";
    const PAUSE_HOLDS: &str =
        "a controller's pause must hold every automatic start until it is lifted";

    /// A peer message to an idle session starts one run, which reaches the model once, and
    /// the next prompt's run carries it as history alone.
    #[cfg(unix)]
    #[test]
    fn a_peer_message_wakes_an_idle_session_once() {
        smol::block_on(async {
            let directory = tempfile::Builder::new()
                .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let cwd = directory.path().canonicalize().unwrap();
            let host = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
            let session = WorkflowSession {
                peer_host: Some(Arc::clone(&host)),
                messaging: MessagingConfig {
                    inbound: caudra_config::InboundPolicy::Accept,
                    ..MessagingConfig::default()
                },
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn_session(false, None, true).await;
            let sender = host
                .register(PeerDescriptor {
                    session_id: CaudraId::generate(),
                    name: PEER_REQUEST.into(),
                    cwd,
                    mode: AgentMode::Build,
                    permission_mode: PermissionMode::Ask,
                    inbound: caudra_config::InboundPolicy::Auto,
                    blocked: false,
                    busy: false,
                })
                .unwrap();
            let target = sender
                .list_named()
                .await
                .unwrap()
                .into_iter()
                .find(|peer| peer.cwd == session.project)
                .expect(PEER_WOKEN_ONCE)
                .target;
            let receipt = sender
                .send_named(&target, PEERED, None, PEER_REQUEST)
                .await
                .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(receipt.status, PEER_QUEUED, "{PEER_WOKEN_ONCE}");
            assert_eq!(runs, [true, false], "{PEER_WOKEN_ONCE}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(
                requests
                    .iter()
                    .map(|request| mentions(request, PEERED))
                    .collect::<Vec<_>>(),
                [1, 1],
                "{PEER_WOKEN_ONCE}"
            );
        });
    }

    const MOVED_PEER: &str = "a local cd must register the session's peer again where it moved";
    const SWAP_MESSAGE: &str =
        "a message sent across a move must be refused with its reason or reach the session";
    const LEFT_PEER: &str = "a move onto a remote workspace must leave no registration";
    const BACK_PEER: &str = "a move back to this machine must register the session's peer again";
    const BEFORE_MOVE: &str = "before-move";
    const AFTER_MOVE: &str = "after-move";

    /// A messaging host in a private directory, with the directory.
    #[cfg(unix)]
    fn messaging_host() -> (tempfile::TempDir, Arc<PeerHost>, PathBuf) {
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
            .tempdir()
            .unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let host = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
        (directory, host, cwd)
    }

    /// A peer of the session's on `host`, working in `cwd`.
    #[cfg(unix)]
    fn sender(host: &PeerHost, cwd: PathBuf) -> PeerSession {
        host.register(PeerDescriptor {
            session_id: CaudraId::generate(),
            name: PEER_REQUEST.into(),
            cwd,
            mode: AgentMode::Build,
            permission_mode: PermissionMode::Ask,
            inbound: caudra_config::InboundPolicy::Auto,
            blocked: false,
            busy: false,
        })
        .unwrap()
    }

    /// The address `sender` reaches `handle`'s session at, as discovery lists it now.
    #[cfg(unix)]
    async fn session_target(sender: &PeerSession, handle: &InteractiveHandle) -> String {
        let session = handle.peer().current().unwrap().session_id();
        sender
            .list()
            .await
            .unwrap()
            .into_iter()
            .find(|peer| peer.session_id == session)
            .unwrap()
            .target
    }

    #[cfg(unix)]
    #[test]
    fn a_local_cd_moves_the_sessions_peer_entry() {
        smol::block_on(async {
            let (_directory, host, cwd) = messaging_host();
            let session = WorkflowSession {
                peer_host: Some(Arc::clone(&host)),
                ..WorkflowSession::new(false)
            };
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(false).await;
            let sender = sender(&host, cwd);

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let listed: Vec<_> = sender
                .list_named()
                .await
                .unwrap()
                .into_iter()
                .map(|peer| peer.cwd)
                .filter(|listed| *listed == other || *listed == session.project)
                .collect();
            shutdown_interactive(handle).await;

            assert_eq!(listed, [other]);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_local_cd_registers_the_sessions_peer_again_where_it_moved() {
        smol::block_on(async {
            let (_directory, host, cwd) = messaging_host();
            let session = WorkflowSession {
                peer_host: Some(Arc::clone(&host)),
                ..WorkflowSession::new(false)
            };
            let other = session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(false).await;
            let sender = sender(&host, cwd);
            let before = session_target(&sender, &handle).await;

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let moved = handle.peer().current().map(|peer| peer.descriptor().cwd);
            let stale = sender
                .send(&before, PEER_REQUEST, None, BEFORE_MOVE)
                .await
                .unwrap();
            let after = session_target(&sender, &handle).await;
            let reached = sender
                .send(&after, PEER_REQUEST, None, AFTER_MOVE)
                .await
                .unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(moved, Some(other), "{MOVED_PEER}");
            assert_eq!(
                (stale.status.as_str(), stale.reason.as_deref()),
                (
                    crate::peers::STATUS_REFUSED,
                    Some(crate::peers::STALE_TARGET)
                ),
                "{SWAP_MESSAGE}"
            );
            assert_ne!(
                reached.status,
                crate::peers::STATUS_REFUSED,
                "{SWAP_MESSAGE}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_move_onto_a_remote_workspace_closes_the_sessions_peer_until_it_moves_back() {
        smol::block_on(async {
            let (_directory, host, _cwd) = messaging_host();
            let session = WorkflowSession {
                peer_host: Some(Arc::clone(&host)),
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn(false).await;
            let id = handle.peer().current().unwrap().session_id();
            let (workspace, _) = crate::stored_session::tests::remote_workspace(NESTED, "");

            hand_over(&handle, nested(workspace).await).await;
            let left = handle.peer().current().is_none() && PeerSession::lookup(id).is_none();
            hand_over(
                &handle,
                Swap::Local {
                    cwd: session.project.clone(),
                    mcp: None,
                },
            )
            .await;
            let back = handle.peer().current().map(|peer| peer.descriptor().cwd);
            shutdown_interactive(handle).await;

            assert!(left, "{LEFT_PEER}");
            assert_eq!(back, Some(session.project.clone()), "{BACK_PEER}");
        });
    }

    const UNMESSAGED_PEER: &str = "a session that cannot message must register no peer";

    #[derive(Clone, Copy)]
    enum Unmessaged {
        Off,
        Sandboxed,
    }

    #[cfg(unix)]
    #[test_case(Unmessaged::Off ; "with_the_experiment_off")]
    #[test_case(Unmessaged::Sandboxed ; "in_a_sandbox")]
    fn a_session_that_cannot_message_registers_no_peer(unmessaged: Unmessaged) {
        smol::block_on(async {
            let (_directory, host, _cwd) = messaging_host();
            let mut session = WorkflowSession {
                peer_host: Some(Arc::clone(&host)),
                ..WorkflowSession::new(false)
            };
            match unmessaged {
                Unmessaged::Off => {
                    session.features = session.features.without(Feature::CrossSessionMessaging);
                }
                Unmessaged::Sandboxed => session.host_cwd = Some(session.project.clone()),
            }
            let handle = session.spawn(false).await;
            let registered = handle.peer().current().is_some();
            shutdown_interactive(handle).await;

            assert!(!registered, "{UNMESSAGED_PEER}");
        });
    }

    /// The servers a session moved to: the ones its host starts for the new directory.
    #[test]
    fn a_local_cd_starts_the_mcp_servers_of_the_new_directory() {
        smol::block_on(async {
            let (started_tx, started) = flume::unbounded();
            let session = WorkflowSession {
                mcp_start: Some(Arc::new(move |cwd: PathBuf| {
                    started_tx.send(cwd.clone()).unwrap();
                    Box::pin(async move { start_with_config(server_config(&cwd)) })
                })),
                ..WorkflowSession::new(false)
            };
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(false).await;

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let servers: Vec<String> = handle
                .mcp
                .current()
                .expect(NO_MCP)
                .reader()
                .load()
                .infos
                .iter()
                .map(|info| info.name.clone())
                .collect();
            shutdown_interactive(handle).await;

            assert_eq!(started.try_iter().collect::<Vec<_>>(), vec![other.clone()]);
            assert_eq!(servers, [server_name(&other)]);
        });
    }

    /// After a cd, a controller's MCP command reaches the servers of the
    /// directory the session moved to.
    #[test]
    fn a_controllers_mcp_command_follows_the_session_to_its_new_root() {
        smol::block_on(async {
            let session = WorkflowSession {
                mcp_start: Some(Arc::new(|cwd: PathBuf| {
                    Box::pin(async move { start_with_config(server_config(&cwd)) })
                })),
                ..WorkflowSession::new(false)
            };
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(false).await;
            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let server = server_name(&other);

            let (reply, response) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::Mcp {
                        command: enable(&server),
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            let replied = response.recv_async().await.unwrap();
            let mcp = handle.mcp.current().expect(NO_MCP);
            let status = status_after_shutdown(&mcp, &server).await;
            shutdown_interactive(handle).await;

            assert!(replied.is_ok());
            assert!(matches!(status, Some(McpServerStatus::Failed(_))));
        });
    }

    /// The boundary a cd opens names where the session works now, so a
    /// host showing it follows the move.
    #[test]
    fn a_local_cd_publishes_where_the_session_moved_at_its_boundary() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(false).await;
            let watcher = handle.events.subscribe();

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let boundary = loop {
                if let SessionEvent::Boundary(snapshot) = watcher.try_recv_event().unwrap() {
                    break snapshot;
                }
            };
            shutdown_interactive(handle).await;

            assert_eq!(boundary.cwd, Some(other));
        });
    }

    /// One disabled server named after `cwd`, so nothing spawns.
    fn server_config(cwd: &Path) -> McpConfig {
        let server = RawServerConfig {
            enabled: false,
            timeout: DEFAULT_TIMEOUT_MS,
            transport: RawTransport::Stdio(RawStdioFields {
                command: Vec::new(),
                environment: HashMap::new(),
            }),
        };
        McpConfig {
            mcp: HashMap::from([(server_name(cwd), server)]),
            ..McpConfig::default()
        }
    }

    fn server_name(cwd: &Path) -> String {
        cwd.file_name().unwrap().to_string_lossy().into_owned()
    }

    /// One controller cancels the run a mailbox wake started while another's prompt waits
    /// behind it: the wake's run ends, and the prompt runs next.
    #[test]
    fn a_cancel_during_an_automatic_run_drops_only_that_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(false, None, true).await;
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            session.started.recv_async().await.unwrap();
            let woken = handle.run_rx.recv_async().await.unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();

            let outcome = handle.cancel_run(CancelTarget::Run(woken.run_id));
            wait_for_turn(&handle.event_rx).await;
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert!(woken.automatic, "{CANCELLED_ALONE}");
            assert_eq!(
                outcome,
                CancelOutcome::Cancelled {
                    run_id: woken.run_id
                },
                "{CANCELLED_ALONE}"
            );
            assert_eq!(runs, [false], "{CANCELLED_ALONE}");
            assert_eq!(
                session.provider.user_prompts().last().map(String::as_str),
                Some(PROMPT),
                "{CANCELLED_ALONE}"
            );
        });
    }

    /// While one controller holds the queue paused, a wake starts nothing for anyone; two
    /// rewinds the loop answers in turn show it weighed the wake meanwhile. Lifting the pause
    /// starts it.
    #[test]
    fn a_pause_from_one_controller_holds_every_automatic_start_until_lifted() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let control: &dyn SessionControl = &handle;
            let pause = |paused| {
                let (reply, response) = ControlReply::channel();
                control
                    .request(SessionCommand::Queue(QueueRequest::Pause { paused, reply }).into())
                    .unwrap();
                assert!(matches!(response.try_recv(), Ok(Ok(()))), "{PAUSE_HOLDS}");
            };
            pause(true);
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            for _ in 0..2 {
                let _ = handle.rewind(None).await;
            }
            let held: Vec<_> = handle.run_rx.try_iter().collect();
            pause(false);
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert!(held.is_empty(), "{PAUSE_HOLDS}");
            assert_eq!(runs, [true], "{PAUSE_HOLDS}");
            let requests = session.provider.requests.lock().unwrap();
            assert_eq!(mentions(&requests[0], MAILED), 1, "{PAUSE_HOLDS}");
        });
    }

    const GOAL: &str = "the findings are summarized";
    const OTHER_GOAL: &str = "the findings are filed";
    const GOAL_REASON: &str = "the summary is in the transcript";
    const GOAL_LIMIT: u32 = 3;
    const PROMPT_FIRST: &str = "a prompt sent during a goal run must start before the goal goes on";
    const EVALUATED_AFTER_PROMPT: &str =
        "the goal must be evaluated at the end of the prompt's run";
    const FIRST_GOAL: u32 = 1;
    const FIRST_EVALUATION_SEQ: u64 = 1;
    const GOAL_SET_LOGGED: &str =
        "a goal's start and end must reach the goal log without waiting for a save";
    const GOAL_CHECK_LOGGED: &str = "a run's goal check must reach the goal log under its goal";

    fn text_answer() -> StreamResponse {
        StreamResponse {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: ANSWER.into(),
                }],
                ..Default::default()
            },
            stop_reason: Some(StopReason::EndTurn),
            ..Default::default()
        }
    }

    fn goal_met() -> StreamResponse {
        let mut response = text_answer();
        response.message.content = vec![ContentBlock::Text {
            text: serde_json::json!({"ok": true, "reason": GOAL_REASON, "impossible": false})
                .to_string(),
        }];
        response
    }

    async fn turn_events(events: &NativeSubscription) -> Vec<AgentEvent> {
        run_turn(events).await.1
    }

    /// One turn's events, with the run id it ended under.
    async fn run_turn(events: &NativeSubscription) -> (u64, Vec<AgentEvent>) {
        let mut seen = Vec::new();
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            match envelope.event {
                AgentEvent::Done { .. } if envelope.subagent.is_none() => {
                    return (envelope.run_id, seen);
                }
                AgentEvent::Error { message } => panic!("turn failed: {message}"),
                event => seen.push(event),
            }
        }
    }

    #[test]
    fn a_restored_goal_drives_the_next_run_and_is_saved_after_it_and_at_shutdown() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let mut stored = SessionStore::open_in(
                session.state_dir.clone(),
                session_id(),
                &session.project.to_string_lossy(),
                MODEL_SPEC,
            )
            .unwrap();
            stored.goal.set(GOAL).unwrap();
            stored.goal.set_continuation_limit(GOAL_LIMIT);
            stored.save().unwrap();
            drop(stored);
            let handle = session.spawn(false).await;
            assert_eq!(handle.goal.active_condition().as_deref(), Some(GOAL));
            assert_eq!(handle.goal.continuation_limit(), GOAL_LIMIT);

            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let events = turn_events(&handle.event_rx).await;
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalFinished { .. }))
            );
            handle.interrupt().await.unwrap();
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert!(meta.active_goal.is_none());
            let result = meta.goal_result.unwrap();
            assert_eq!(result.condition, GOAL);
            assert_eq!(result.reason, GOAL_REASON);
            assert_eq!(meta.goal_continuation_limit, Some(GOAL_LIMIT));

            handle.goal.set(OTHER_GOAL).unwrap();
            shutdown_interactive(handle).await;
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert_eq!(meta.active_goal.unwrap().condition, OTHER_GOAL);
            assert!(meta.goal_result.is_none());
            assert_eq!(meta.goal_continuation_limit, Some(GOAL_LIMIT));
        });
    }

    fn logged_goals(state_dir: &StateDir) -> Vec<(u32, String, Option<GoalEnd>)> {
        SessionDatabase::open(state_dir)
            .unwrap()
            .load_goals(session_id())
            .unwrap()
            .into_iter()
            .map(|goal| (goal.goal, goal.condition, goal.end))
            .collect()
    }

    /// What a goal run journals reaches the session's goal log as it happens: a goal the
    /// host sets or clears outside any run, and a run's check and the end it led to.
    #[test]
    fn the_goal_log_keeps_what_a_goal_run_writes() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;

            handle.goal.set(GOAL).unwrap();
            handle.write_goal_log();
            handle.written().await;
            assert_eq!(
                logged_goals(&session.state_dir),
                [(FIRST_GOAL, GOAL.to_owned(), None)],
                "{GOAL_SET_LOGGED}"
            );

            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            turn_events(&handle.event_rx).await;
            handle.goal.set(OTHER_GOAL).unwrap();
            handle.write_goal_log();
            handle.goal.clear();
            handle.write_goal_log();
            handle.written().await;

            assert_eq!(
                logged_goals(&session.state_dir),
                [
                    (FIRST_GOAL, GOAL.to_owned(), Some(GoalEnd::Met)),
                    (
                        FIRST_GOAL + 1,
                        OTHER_GOAL.to_owned(),
                        Some(GoalEnd::Cleared)
                    ),
                ],
                "{GOAL_SET_LOGGED}"
            );
            let [evaluation] = SessionDatabase::open(&session.state_dir)
                .unwrap()
                .load_goal_evaluations(session_id())
                .unwrap()
                .try_into()
                .unwrap();
            assert_eq!(
                (
                    evaluation.seq,
                    evaluation.goal,
                    evaluation.verdict.as_deref(),
                    evaluation.reason.as_str(),
                    evaluation.outcome,
                ),
                (
                    FIRST_EVALUATION_SEQ,
                    FIRST_GOAL,
                    Some(GoalVerdict::Met.to_string().as_str()),
                    GOAL_REASON,
                    GoalEvaluationOutcome::Applied,
                ),
                "{GOAL_CHECK_LOGGED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_deferred_goal_checks_in_once_its_work_settles() {
        const CHILD: &str = "goal-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            handle.goal.set(GOAL).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let _child = background_child(tasks, CHILD).await;
            responses.send(text_answer()).unwrap();
            let deferred = turn_events(&handle.event_rx).await;
            assert!(
                deferred
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalDeferred { .. }))
            );

            tasks.stop().await.unwrap();
            session.started.recv_async().await.unwrap();
            let checkin = agent::goal_checkin_message(GOAL);
            assert!(
                session
                    .provider
                    .requests
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .iter()
                    .any(|message| message.first_text_content() == Some(checkin.as_str()))
            );
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let checked = turn_events(&handle.event_rx).await;
            assert!(
                checked
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalFinished { .. }))
            );

            responses.send(text_answer()).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            assert_eq!(runs, [false, true, false]);
            shutdown_interactive(handle).await;
        });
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
            workflow: None,
        });

        assert!(deferral.deferred(DEFERRED_RUN));
        assert!(!deferral.deferred(DEFERRED_RUN + 1));
    }

    #[test]
    fn a_prompt_sent_during_a_goal_run_starts_first_and_its_run_evaluates_the_goal() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(false, None, true).await;
            handle.goal.set(GOAL).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();

            responses.send(text_answer()).unwrap();
            session.started.recv_async().await.unwrap();
            let next = session.provider.requests.lock().unwrap()[1].clone();
            assert!(
                next.iter()
                    .any(|message| message.first_text_content() == Some(SECOND_PROMPT)),
                "{PROMPT_FIRST}"
            );
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let goal_run = turn_events(&handle.event_rx).await;
            let prompt_run = turn_events(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert!(
                goal_run
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalDeferred { .. }))
                    && !goal_run
                        .iter()
                        .any(|event| matches!(event, AgentEvent::GoalEvaluating { .. })),
                "{PROMPT_FIRST}"
            );
            assert_eq!(runs, [false, false], "{PROMPT_FIRST}");
            assert!(
                prompt_run
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalFinished { .. })),
                "{EVALUATED_AFTER_PROMPT}"
            );
        });
    }

    const LATER_GOAL_WINS: &str =
        "of two goals set at once the later must replace the earlier and kick off after its run";
    const ENGAGED_GOAL_RUNS: &str = "autopilot engaged with a goal must run the goal's first turn";
    const STARTED_NAMES_ITS_RUN: &str =
        "a goal admitted as started must name the run its kickoff takes";
    const PICKED_RUN_FIRST: &str =
        "a goal set once an automatic run is picked must wait for that run and kick off after it";
    const GOALS_ANNOUNCED: &str = "each controller must see each goal set, once and in order";
    const CANCEL_LANDING_REFUSES: &str =
        "a goal set while a cancel waits for the next run must be refused as busy";

    fn kicks_off(request: &[Message], condition: &str) -> bool {
        let kickoff = agent::goal_kickoff_message(condition);
        request
            .iter()
            .any(|message| message.first_text_content() == Some(kickoff.as_str()))
            && user_texts(request).contains(&condition)
    }

    fn consumed(events: &[AgentEvent], condition: &str) -> bool {
        events.iter().any(
            |event| matches!(event, AgentEvent::QueueItemConsumed { text, .. } if text == condition),
        )
    }

    /// The goals the events announced set, in order.
    fn goals_set(events: &[AgentEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::SessionState(change) => match &**change {
                    SessionStateChange::Goal { goal: Some(goal) } => Some(goal.condition.as_str()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    fn finished(events: &[AgentEvent], condition: &str) -> bool {
        events.iter().any(|event| {
            matches!(event, AgentEvent::GoalFinished { result, .. } if &*result.condition == condition)
        })
    }

    #[test]
    fn of_two_goals_set_at_once_the_later_replaces_the_earlier_and_kicks_off_after_its_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            let controllers = [handle.events.subscribe(), handle.events.subscribe()];
            let barrier = std::sync::Barrier::new(controllers.len());

            let admissions = std::thread::scope(|scope| {
                [GOAL, OTHER_GOAL]
                    .map(|condition| {
                        let (handle, barrier) = (&handle, &barrier);
                        scope.spawn(move || {
                            barrier.wait();
                            (condition, set_goal(handle, condition))
                        })
                    })
                    .map(|thread| thread.join().unwrap())
            });
            let [(earlier, kickoff_run)] = admissions
                .iter()
                .filter_map(|(condition, admission)| match admission {
                    GoalAdmission::Started { run_id } => Some((*condition, *run_id)),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .try_into()
                .expect(LATER_GOAL_WINS);
            let [later] = admissions
                .iter()
                .filter(|(_, admission)| *admission == GoalAdmission::Pending)
                .map(|(condition, _)| *condition)
                .collect::<Vec<_>>()
                .try_into()
                .expect(LATER_GOAL_WINS);
            assert_eq!(handle.goal.active_condition().as_deref(), Some(later));

            session.started.recv_async().await.unwrap();
            responses.send(text_answer()).unwrap();
            session.started.recv_async().await.unwrap();
            let kickoff = session.provider.requests.lock().unwrap()[1].clone();
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let mut seen = Vec::new();
            for controller in &controllers {
                seen.push((run_turn(controller).await, turn_events(controller).await));
            }
            shutdown_interactive(handle).await;

            assert!(kicks_off(&kickoff, later), "{LATER_GOAL_WINS}");
            for ((_, first), _) in &seen {
                assert_eq!(goals_set(first), [earlier, later], "{GOALS_ANNOUNCED}");
            }
            for ((first_run, first), second) in &seen {
                assert_eq!(*first_run, kickoff_run, "{STARTED_NAMES_ITS_RUN}");
                assert!(consumed(first, earlier), "{LATER_GOAL_WINS}");
                assert!(
                    !first
                        .iter()
                        .any(|event| matches!(event, AgentEvent::GoalEvaluating { .. })),
                    "{LATER_GOAL_WINS}"
                );
                assert!(consumed(second, later), "{LATER_GOAL_WINS}");
                assert!(finished(second, later), "{LATER_GOAL_WINS}");
            }
            assert_eq!(
                logged_goals(&session.state_dir),
                [
                    (FIRST_GOAL, earlier.to_owned(), Some(GoalEnd::Replaced)),
                    (FIRST_GOAL + 1, later.to_owned(), Some(GoalEnd::Met)),
                ],
                "{LATER_GOAL_WINS}"
            );
        });
    }

    #[test]
    fn engaging_autopilot_with_a_goal_runs_the_goals_first_turn() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session
                .spawn_with(false, None, false, None, Some(autopilot_params()))
                .await;
            let (reply, response) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::Autopilot {
                        request: AutopilotRequest::Engage {
                            goal: Some(GOAL.into()),
                        },
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            let receipt = await_control(response).unwrap();
            let owned = handle
                .autopilot
                .as_ref()
                .is_some_and(AutopilotHandle::owns_goal);

            session.started.recv_async().await.unwrap();
            let kickoff = session.provider.requests.lock().unwrap()[0].clone();
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let (run_id, run) = run_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert!(receipt.engaged, "{ENGAGED_GOAL_RUNS}");
            assert_eq!(
                receipt.goal,
                Some(GoalAdmission::Started { run_id }),
                "{STARTED_NAMES_ITS_RUN}"
            );
            assert!(owned, "{ENGAGED_GOAL_RUNS}");
            assert!(kicks_off(&kickoff, GOAL), "{ENGAGED_GOAL_RUNS}");
            assert!(
                run.iter().any(|event| matches!(
                    event,
                    AgentEvent::GoalFinished { result, autopilot_owned: true } if &*result.condition == GOAL
                )),
                "{ENGAGED_GOAL_RUNS}"
            );
        });
    }

    #[test]
    fn a_goal_set_while_an_automatic_run_is_picked_waits_for_that_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_session(false, None, true).await;
            let (held, release) = handle.pick_hold.arm();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            held.recv_async().await.unwrap();
            let gated = handle.queue.sender().dispatch_locked();

            let admission = std::thread::scope(|scope| {
                let (admitting_tx, admitting) = flume::bounded(1);
                let handle = &handle;
                let admitted = scope.spawn(move || {
                    admitting_tx.send(()).unwrap();
                    set_goal(handle, GOAL)
                });
                admitting.recv().unwrap();
                release.send(()).unwrap();
                admitted.join().unwrap()
            });
            for response in [text_answer(), text_answer(), goal_met()] {
                responses.send(response).unwrap();
            }
            turn_events(&handle.event_rx).await;
            let kickoff_turn = turn_events(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            let kickoff = session.provider.requests.lock().unwrap()[1].clone();
            shutdown_interactive(handle).await;

            assert!(gated, "{PICKED_RUN_FIRST}");
            assert_eq!(admission, GoalAdmission::Pending, "{PICKED_RUN_FIRST}");
            assert_eq!(runs, [true, false], "{PICKED_RUN_FIRST}");
            assert!(kicks_off(&kickoff, GOAL), "{PICKED_RUN_FIRST}");
            assert!(finished(&kickoff_turn, GOAL), "{PICKED_RUN_FIRST}");
        });
    }

    const PICKED_SHOWS_PROCESSING: &str =
        "a run the session picked shows as processing from its pick, before it begins";

    #[test]
    fn a_run_the_session_picks_shows_as_processing_from_its_pick() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let (held, release) = handle.pick_hold.arm();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            held.recv_async().await.unwrap();
            let processing = handle.queue.sender().is_processing();
            release.send(()).unwrap();
            turn_events(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert!(processing, "{PICKED_SHOWS_PROCESSING}");
        });
    }

    #[test]
    fn a_goal_set_while_a_cancel_waits_for_the_next_run_is_refused_as_busy() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let next_run = handle.cancels.min_run_id();
            let cancelled = handle.cancel_run(CancelTarget::Run(next_run));

            let admission = set_goal(&handle, GOAL);
            let goal = handle.goal.active_condition();
            let queued = !handle.queue.sender().is_empty();
            shutdown_interactive(handle).await;

            assert_eq!(
                cancelled,
                CancelOutcome::Cancelled { run_id: next_run },
                "{CANCEL_LANDING_REFUSES}"
            );
            assert_eq!(
                admission,
                GoalAdmission::Refused(QueueRefusal::Busy),
                "{CANCEL_LANDING_REFUSES}"
            );
            assert_eq!(goal, None, "{CANCEL_LANDING_REFUSES}");
            assert!(!queued, "{CANCEL_LANDING_REFUSES}");
        });
    }

    fn user_texts(messages: &[Message]) -> Vec<&str> {
        messages
            .iter()
            .filter(|message| matches!(message.role, Role::User))
            .filter_map(Message::first_text_content)
            .collect()
    }

    #[test]
    fn prompts_queued_during_a_run_start_after_it_in_order() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();

            for _ in 0..3 {
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, SECOND_PROMPT, RETRIED_PROMPT]
            );
        });
    }

    #[test]
    fn together_next_turn_hands_the_waiting_prompts_to_one_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();
            queue_request(&handle, |reply| QueueRequest::SetDelivery {
                delivery: QueueDelivery::TogetherNextTurn,
                expected_revision: None,
                reply,
            })
            .unwrap();

            for _ in 0..2 {
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            shutdown_interactive(handle).await;

            let requests = session.provider.requests.lock().unwrap();
            let [_, batched] = requests.as_slice() else {
                panic!("expected two requests, got {}", requests.len());
            };
            let texts = user_texts(batched);
            let [second, retried] = [SECOND_PROMPT, RETRIED_PROMPT]
                .map(|prompt| texts.iter().position(|text| text.contains(prompt)));
            assert!(
                second.is_some() && second < retried,
                "one run takes both prompts in order: {texts:?}"
            );
        });
    }

    #[test]
    fn an_interrupt_replaces_the_running_turn_and_keeps_the_queue() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();

            let admission = queue_request(&handle, |reply| QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(Box::new(prompt(RETRIED_PROMPT))),
                admission: PromptAdmission::Interrupt,
                controller: None,
                reply,
            })
            .unwrap();
            assert!(matches!(admission.outcome, QueueOutcome::Replaced { .. }));
            wait_for_turn(&handle.event_rx).await;
            for _ in 0..2 {
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, RETRIED_PROMPT, SECOND_PROMPT]
            );
        });
    }

    #[test]
    fn a_steer_reaches_the_running_turn_only_in_its_mode() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.steer(prompt(SECOND_PROMPT)).unwrap();
            handle
                .queue
                .steer(AgentInput {
                    mode: AgentMode::ReadOnly,
                    ..prompt(RETRIED_PROMPT)
                })
                .unwrap();

            for _ in 0..2 {
                responses.send(text_answer()).unwrap();
            }
            wait_for_turn(&handle.event_rx).await;
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let prompts = session.provider.user_prompts();
            let [first, steered, own_run] = prompts.as_slice() else {
                panic!("expected three requests, got {prompts:?}");
            };
            assert_eq!(first, PROMPT);
            assert!(steered.contains(SECOND_PROMPT), "{steered}");
            assert_eq!(
                own_run, RETRIED_PROMPT,
                "a steer in another mode opens its own run"
            );
        });
    }

    #[test]
    fn a_compaction_queued_between_two_prompts_runs_between_them() {
        const COMPACTED: &str = "/compact";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.sender().set_paused(true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let compaction = CaudraId::generate();
            handle.queue.compact(Some(compaction), None).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle.queue.sender().set_paused(false);

            let mut order = Vec::new();
            while order.last() != Some(&SECOND_PROMPT.to_owned()) {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                match envelope.event {
                    AgentEvent::QueueItemConsumed { text, .. } => order.push(text),
                    AgentEvent::QueueCompactStarted { message_id, .. } => {
                        assert_eq!(message_id, compaction);
                        order.push(COMPACTED.to_owned());
                    }
                    _ => {}
                }
            }
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert_eq!(order, [PROMPT, COMPACTED, SECOND_PROMPT]);
        });
    }

    #[test]
    fn a_cancel_keeps_what_was_queued_behind_the_cancelled_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();

            assert!(matches!(
                handle.cancel_run(CancelTarget::Current),
                CancelOutcome::Cancelled { .. }
            ));
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();
            for _ in 0..2 {
                responses.send(text_answer()).unwrap();
                within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            }
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, SECOND_PROMPT, RETRIED_PROMPT]
            );
        });
    }

    #[test]
    fn a_cancel_keeps_what_another_controller_queued_behind_the_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            let [first, second] = [CONTROLLER_LABEL, CONTROL_LABEL].map(|label| Controller {
                id: CaudraId::generate(),
                label: label.into(),
            });
            let submit = |text: &str, controller: Controller| {
                queue_request(&handle, |reply| QueueRequest::Submit {
                    prompt: QueuePrompt::Prepared(Box::new(prompt(text))),
                    admission: PromptAdmission::Queue,
                    controller: Some(controller),
                    reply,
                })
                .unwrap()
            };
            submit(PROMPT, first);
            session.started.recv_async().await.unwrap();
            submit(SECOND_PROMPT, second);

            let (reply, cancelled) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::CancelRun {
                        target: CancelTarget::Current,
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            assert!(matches!(
                cancelled.try_recv(),
                Ok(Ok(CancelOutcome::Cancelled { .. }))
            ));
            wait_for_turn(&handle.event_rx).await;
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(session.provider.user_prompts(), [PROMPT, SECOND_PROMPT]);
        });
    }

    #[test]
    fn queued_prompts_survive_a_save_and_come_back_held() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.sender().set_paused(true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle
                .queue
                .sender()
                .set_delivery(QueueDelivery::TogetherNextTurn);
            shutdown_interactive(handle).await;
            let saved = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert_eq!(
                saved
                    .queued_messages
                    .iter()
                    .map(|prompt| prompt.text.as_str())
                    .collect::<Vec<_>>(),
                [PROMPT, SECOND_PROMPT]
            );
            assert!(saved.queued_messages_together);

            let handle = session.spawn(false).await;
            let listing = handle.queue.listing();
            shutdown_interactive(handle).await;

            assert_eq!(listing.delivery, QueueDelivery::TogetherNextTurn);
            assert_eq!(
                listing
                    .entries
                    .iter()
                    .map(|entry| (
                        matches!(entry.lane, QueueLane::Held),
                        entry.summary.as_str()
                    ))
                    .collect::<Vec<_>>(),
                [(true, PROMPT), (true, SECOND_PROMPT)]
            );
            let resaved = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert!(resaved.queued_messages.is_empty());
            assert_eq!(
                resaved
                    .held_queued_messages
                    .iter()
                    .map(|prompt| prompt.text.as_str())
                    .collect::<Vec<_>>(),
                [PROMPT, SECOND_PROMPT]
            );
        });
    }

    /// A client that writes the session's record restores the saved queue itself, so the session
    /// holds none of it.
    #[test_case(Duty::Runtime, &[PROMPT] ; "the_runtime_writer_holds_it")]
    #[test_case(Duty::Client, &[] ; "a_client_writer_restores_it_itself")]
    fn a_saved_queue_comes_back_only_while_the_runtime_writes_the_record(
        persistence: Duty,
        expected: &[&str],
    ) {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.sender().set_paused(true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            shutdown_interactive(handle).await;

            session.tab.persistence = persistence;
            let handle = session.spawn(false).await;
            let listing = handle.queue.listing();
            shutdown_interactive(handle).await;

            assert_eq!(
                listing
                    .entries
                    .iter()
                    .map(|entry| entry.summary.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        });
    }

    #[test_case(false, PermissionMode::Ask; "idle_build_parent")]
    #[test_case(true, PermissionMode::Ask; "active_build_parent")]
    #[test_case(false, PermissionMode::Auto; "auto_idle_build_parent")]
    #[test_case(true, PermissionMode::Auto; "auto_active_build_parent")]
    fn acknowledged_plan_transition_drains_build_work_and_clamps_later_reports(
        active: bool,
        permission_mode: PermissionMode,
    ) {
        const CHILD: &str = "downgraded-build-child";
        const PLAN_CHILD: &str = "new-plan-child";
        const PLAN_FILE: &str = "plan.md";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            if active {
                *session.provider.responses.lock().unwrap() = Some(rx);
            }
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            if active {
                session.started.recv_async().await.unwrap();
            } else {
                wait_for_turn(&handle.event_rx).await;
            }
            let tasks = handle.background.as_ref().unwrap();
            let (child, _, _) = background_child(tasks, CHILD).await;
            assert_eq!(tasks.active_count(), 1);
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            handle
                .set_mode(plan.clone(), permission_mode.clone())
                .await
                .unwrap();
            if active {
                assert_eq!(tasks.active_count(), 1, "{MODE_WAITS_FOR_THE_RUN}");
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
                adopted(&handle).await;
            }
            assert_eq!(handle.permissions.mode(), permission_mode);
            assert_eq!(tasks.active_count(), 0);
            assert!(!tasks.has_pending());
            assert!(child.send(text_answer()).is_err());
            *session.provider.responses.lock().unwrap() = None;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let (child, _, _) = background_child_in(tasks, PLAN_CHILD, plan).await;
            child.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            {
                let requests = session.provider.requests.lock().unwrap();
                let latest_mode = requests
                    .last()
                    .unwrap()
                    .iter()
                    .rev()
                    .filter_map(Message::first_text_content)
                    .find(|text| {
                        text.contains(crate::prompt::PLAN_MODE_MARKER)
                            || text.contains(crate::prompt::BUILD_MODE_MARKER)
                    })
                    .unwrap();
                assert!(latest_mode.contains(crate::prompt::PLAN_MODE_MARKER));
            }
            assert!(handle.run_rx.try_iter().last().unwrap().automatic);
            shutdown_interactive(handle).await;
        });
    }

    #[test_case(false; "build_to_build")]
    #[test_case(true; "plan_to_build")]
    fn a_mode_change_out_of_plan_leaves_session_work_running(planned: bool) {
        const CHILD: &str = "surviving-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let start = if planned {
                AgentMode::Plan(session.project.join(PLAN_FILE_NAME))
            } else {
                AgentMode::Build
            };
            handle
                .set_mode(start.clone(), PermissionMode::Ask)
                .await
                .unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let tasks = handle.background.as_ref().unwrap();
            let (child, _, _) = background_child_in(tasks, CHILD, start).await;
            handle
                .set_mode(AgentMode::Build, PermissionMode::Yolo)
                .await
                .unwrap();
            assert_eq!(handle.permissions.mode(), PermissionMode::Yolo);
            assert_eq!(tasks.active_count(), 1, "{ONLY_PLAN_STOPS_WORK}");
            child.send(text_answer()).unwrap();
            shutdown_interactive(handle).await;
        });
    }

    const KEPT_LIVE: &str =
        "every save keeps what the runtime holds live, not only the next run or the end";

    /// A mode and permission mode set between runs reach the record with the next save, beside
    /// the mode the session runs in until its next run adopts the new one.
    #[test]
    fn a_save_keeps_the_modes_the_session_was_set_to() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE_NAME));
            handle.set_mode(plan, PermissionMode::Yolo).await.unwrap();

            handle
                .save_client_state(ClientState::default())
                .await
                .unwrap();

            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            assert_eq!(
                (meta.mode, meta.execution_mode, meta.permission_mode),
                (
                    Some(StoredMode::Plan),
                    Some(StoredMode::Build),
                    Some(PermissionMode::Yolo)
                ),
                "{KEPT_LIVE}"
            );
            shutdown_interactive(handle).await;
        });
    }

    /// The controls a session's peer took while it runs reach the record with the next save.
    #[cfg(unix)]
    #[test]
    fn a_save_keeps_the_controls_the_sessions_peer_took() {
        smol::block_on(async {
            let directory = tempfile::Builder::new()
                .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let cwd = directory.path().canonicalize().unwrap();
            let host = Arc::new(PeerHost::start_in(cwd, Arc::default()).unwrap());
            let inbound = caudra_config::InboundPolicy::Accept;
            let session = WorkflowSession {
                peer_host: Some(host),
                messaging: MessagingConfig {
                    inbound: inbound.clone(),
                    ..MessagingConfig::default()
                },
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let peer = handle.peer().current().unwrap();
            peer.set_inbound(inbound).unwrap();

            handle
                .save_client_state(ClientState::default())
                .await
                .unwrap();

            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(
                stored.meta.peer_controls,
                Some(peer.controls()),
                "{KEPT_LIVE}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn acknowledged_plan_transition_drains_active_workflows() {
        const PLAN_FILE: &str = "plan.md";
        smol::block_on(async {
            let session = WorkflowSession::new(true);
            let handle = session.spawn_session(true, None, true).await;
            let workflow = &handle.workflow().unwrap();
            trust_and_start(workflow).await;
            session.started.recv_async().await.unwrap();
            assert_eq!(workflow.active_count(), 1);
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            assert_eq!(workflow.active_count(), 0);
            assert_eq!(workflow.state().runs[0].status, RunStatus::Cancelled);
            shutdown_interactive(handle).await;
        });
    }

    #[cfg(unix)]
    #[test_case(true; "after_a_plan_run")]
    #[test_case(false; "without_a_plan")]
    fn build_runs_receive_the_plan_the_session_stored(planned: bool) {
        const WORKSPACE: &str = "stored-plan";
        const PLAN_CONTENT: &str = "# Stored plan";
        const PLAN_CALL: &str = "plan-read";
        const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            crate::tools::native::register(&session.registry, FeatureFlags::all()).unwrap();
            std::fs::set_permissions(
                session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            let (workspace, _) = crate::stored_session::tests::remote_workspace(WORKSPACE, "");
            let store = Arc::new(LocalDocumentStore::remote(
                session.state_dir.clone(),
                workspace.binding(),
            ));
            let reference = store
                .create_plan_with_content(
                    store.project_key(),
                    &session_id().to_string(),
                    PLAN_CONTENT,
                )
                .unwrap();
            session.local_documents = Some(store);
            let handle = session.spawn_in(false, Some(workspace)).await;
            if planned {
                handle
                    .set_mode(
                        AgentMode::RemotePlan(reference.clone()),
                        PermissionMode::Yolo,
                    )
                    .await
                    .unwrap();
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                wait_for_turn(&handle.event_rx).await;
                handle
                    .set_mode(AgentMode::Build, PermissionMode::Yolo)
                    .await
                    .unwrap();
            }
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            for (content, stop_reason) in [
                (
                    ContentBlock::tool_use(
                        PLAN_CALL,
                        plan::NAME,
                        serde_json::json!({"action": "read"}),
                    ),
                    StopReason::ToolUse,
                ),
                (
                    ContentBlock::Text {
                        text: ANSWER.into(),
                    },
                    StopReason::EndTurn,
                ),
            ] {
                responses
                    .send(StreamResponse {
                        message: Message {
                            role: Role::Assistant,
                            content: vec![content],
                            ..Default::default()
                        },
                        stop_reason: Some(stop_reason),
                        ..Default::default()
                    })
                    .unwrap();
            }
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            let done = tool_done(&handle.event_rx, PLAN_CALL).await;
            assert_eq!(done.is_error, !planned, "{:?}", done.output);
            if planned {
                assert!(
                    done.output.as_text().contains(PLAN_CONTENT),
                    "{:?}",
                    done.output
                );
            }
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            let stored = open_stored_session(session_id(), &session.state_dir).unwrap();
            assert_eq!(
                stored.meta.plan_target,
                planned.then_some(StoredPlanTarget::PlanRef { reference })
            );
        });
    }

    #[cfg(unix)]
    #[test_case(true; "its_own_registry_runs_the_tool")]
    #[test_case(false; "another_registry_is_never_consulted")]
    fn a_session_dispatches_only_to_its_own_registry(own: bool) {
        const SESSION_TOOL: &str = "session_scoped";
        const SESSION_CALL: &str = "session-call";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let other = Arc::new(ToolRegistry::default());
            let holder = if own { &session.registry } else { &other };
            holder
                .register(
                    Arc::new(NamedMock::new(SESSION_TOOL, ToolAudience::MAIN)),
                    NamedMock::source(),
                )
                .unwrap();
            let handle = session.spawn(false).await;
            assert_eq!(
                handle.tool_names.iter().any(|name| name == SESSION_TOOL),
                own
            );
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            for (content, stop_reason) in [
                (
                    ContentBlock::tool_use(SESSION_CALL, SESSION_TOOL, serde_json::json!({})),
                    StopReason::ToolUse,
                ),
                (
                    ContentBlock::Text {
                        text: ANSWER.into(),
                    },
                    StopReason::EndTurn,
                ),
            ] {
                responses
                    .send(StreamResponse {
                        message: Message {
                            role: Role::Assistant,
                            content: vec![content],
                            ..Default::default()
                        },
                        stop_reason: Some(stop_reason),
                        ..Default::default()
                    })
                    .unwrap();
            }
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let done = tool_done(&handle.event_rx, SESSION_CALL).await;
            assert_eq!(done.is_error, !own, "{:?}", done.output);
            assert_eq!(
                done.output.as_text().contains(MOCK_TOOL_OUTPUT),
                own,
                "{:?}",
                done.output
            );
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            assert!(!ToolRegistry::global().has(SESSION_TOOL));
        });
    }

    fn rewind_request() -> TransitionRequest {
        TransitionRequest::Rewind {
            message: None,
            response: flume::unbounded().0,
        }
    }

    #[test_case(NextInput::Background, true, true ; "background_work_keeps_the_route")]
    #[test_case(NextInput::Workflow, true, true ; "a_workflow_keeps_the_route")]
    #[test_case(NextInput::Mailbox, true, true ; "a_mailbox_wake_keeps_the_route")]
    #[test_case(NextInput::Peer, true, true ; "a_peer_wake_keeps_the_route")]
    #[test_case(NextInput::Resume, true, true ; "a_resume_keeps_the_route")]
    #[test_case(NextInput::RetrySave, false, false ; "a_save_retry_is_not_a_continuation")]
    #[test_case(NextInput::GoalCheckin, true, true ; "a_goal_checkin_keeps_the_route")]
    #[test_case(NextInput::Automation, true, true ; "an_automation_keeps_the_route")]
    #[test_case(NextInput::Implement, true, false ; "implementing_a_plan_picks_a_fresh_route")]
    #[test_case(NextInput::Prompt(QueuedPrompts::default()), false, false ; "a_prompt_picks_a_fresh_route")]
    #[test_case(NextInput::Compact { id: QueueItemId::new(), message_id: None, queued_run: 0 }, false, false ; "a_compaction_is_not_a_continuation")]
    #[test_case(NextInput::Transition(rewind_request()), false, false ; "a_rewind_is_not_a_continuation")]
    #[test_case(NextInput::Transition(TransitionRequest::Apply { transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Local { cwd: PathBuf::new(), permissions: PermissionsConfig::default() })), reply: ControlReply::ignored() }), false, false ; "a_workspace_change_is_not_a_continuation")]
    #[test_case(NextInput::Stop, false, false ; "a_stop_is_not_a_continuation")]
    #[test_case(NextInput::PauseLifted, false, false ; "a_lifted_pause_is_not_a_continuation")]
    fn only_automatic_continuations_keep_the_route_in_force(
        next: NextInput,
        automatic: bool,
        keeps_route: bool,
    ) {
        assert_eq!(next.is_automatic(), automatic);
        assert_eq!(next.keeps_route(), keeps_route);
    }

    /// Prompt slots whose conventions name how many times they were collected.
    #[derive(Default)]
    struct CountingSlots(AtomicUsize);

    impl CountingSlots {
        const PLUGIN: &str = "counting";

        fn text(collected: usize) -> String {
            format!("slot collection #{collected}.")
        }

        fn latest(&self) -> String {
            Self::text(self.0.load(Ordering::SeqCst))
        }
    }

    impl PromptSlotSource for CountingSlots {
        fn collect<'a>(
            &'a self,
            _: &'a AgentConfig,
        ) -> Pin<Box<dyn Future<Output = ResolvedSlots> + Send + 'a>> {
            let collected = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move {
                let mut slots = ResolvedSlots::default();
                slots.insert(
                    PromptId::System,
                    Slot::Conventions,
                    SlotEntry {
                        plugin: Arc::from(Self::PLUGIN),
                        content: Self::text(collected),
                    },
                );
                slots
            })
        }
    }

    #[test]
    fn collected_slots_reach_the_system_prompt_only_on_a_rebuild() {
        const RECOLLECTED: &str = "every turn collects the slots again";
        const PREFIX_KEPT: &str = "a turn that keeps the prefix keeps its system prompt";
        const REBUILT: &str = "a rebuild takes the slots collected for it";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            let slots = Arc::new(CountingSlots::default());
            session.slots = Arc::clone(&slots) as Arc<dyn PromptSlotSource>;
            let handle = session.spawn(false).await;
            let mut turns = Vec::new();
            for mode in [AgentMode::Build, AgentMode::Build, AgentMode::ReadOnly] {
                let mut input = prompt(PROMPT);
                input.mode = mode;
                handle.queue.prompt(input).unwrap();
                wait_for_turn(&handle.event_rx).await;
                let system = session.provider.systems.lock().unwrap().last().cloned();
                turns.push((system.unwrap(), slots.latest()));
            }
            shutdown_interactive(handle).await;

            let [
                (first, first_slots),
                (kept, kept_slots),
                (rebuilt, rebuilt_slots),
            ] = &turns[..]
            else {
                panic!("{RECOLLECTED}: {turns:?}");
            };
            assert!(first.contains(first_slots.as_str()), "{REBUILT}");
            assert_ne!(kept_slots, first_slots, "{RECOLLECTED}");
            assert_eq!(kept, first, "{PREFIX_KEPT}");
            assert!(rebuilt.contains(rebuilt_slots.as_str()), "{REBUILT}");
        });
    }

    /// Runs every snippet as one `workflow.list()`, asking again when the first call raises with
    /// the module's reference, and hands the test what the call answered.
    #[cfg(unix)]
    struct WorkflowListRunner(flume::Sender<Result<Value, String>>);

    #[cfg(unix)]
    impl WorkflowListRunner {
        const ACTION: &str = "list";

        async fn list(run: &ScriptRun) -> ScriptReply {
            let call = run.host.call(ScriptCall {
                namespace: Some(WORKFLOW_MODULE.to_owned()),
                name: Self::ACTION.to_owned(),
                args: Vec::new(),
                kwargs: Map::new(),
            });
            match call {
                ScriptInvocation::Ready(reply) => reply,
                ScriptInvocation::Deferred(reply) => reply.await,
            }
        }
    }

    #[cfg(unix)]
    impl ScriptRunner for WorkflowListRunner {
        fn run(&self, run: ScriptRun) -> RunFuture {
            let replies = self.0.clone();
            Box::pin(async move {
                let reply = match Self::list(&run).await {
                    Ok(listed) => Ok(listed),
                    Err(_) => Self::list(&run).await,
                };
                let _ = replies.send(reply.map_err(|error| error.message));
                ScriptOutcome::default()
            })
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_code_hosted_tool_stays_callable_without_a_declaration() {
        const CODE_CALL: &str = "code-call";
        const SNIPPET: &str = "await workflow.list()";
        const HOSTED_REFUSED: &str = "the turn's filter refused the hosted tool";
        smol::block_on(async {
            let (replies, listed) = flume::unbounded();
            install(Arc::new(WorkflowListRunner(replies)));
            let session = WorkflowSession::new(false);
            crate::tools::native::register(&session.registry, FeatureFlags::all()).unwrap();
            let handle = session.spawn(true).await;
            assert!(handle.tool_names.iter().any(|name| name == CODE_TOOL_NAME));
            assert!(
                !handle
                    .tool_names
                    .iter()
                    .any(|name| name == WORKFLOW_TOOL_NAME)
            );
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            responses
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            CODE_CALL,
                            CODE_TOOL_NAME,
                            serde_json::json!({ "code": SNIPPET }),
                        )],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                })
                .unwrap();
            responses.send(text_answer()).unwrap();

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            tool_done(&handle.event_rx, CODE_CALL).await;
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            let reply = listed.recv_async().await.unwrap();
            assert!(reply.is_ok(), "{HOSTED_REFUSED}: {reply:?}");
        });
    }

    #[cfg(unix)]
    #[test_case(None; "the_tool_runs_without_a_reload")]
    #[test_case(Some(SettingsPath::Request); "a_reloaded_setting_applies_at_the_next_turn")]
    #[test_case(Some(SettingsPath::Shares); "a_setting_published_through_the_shares_applies_at_the_next_turn")]
    fn reloaded_settings_apply_from_the_next_turn(reload: Option<SettingsPath>) {
        const SESSION_TOOL: &str = "session_scoped";
        const SESSION_CALL: &str = "session-call";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            session
                .registry
                .register(
                    Arc::new(NamedMock::new(SESSION_TOOL, ToolAudience::MAIN)),
                    NamedMock::source(),
                )
                .unwrap();
            let handle = session.spawn(false).await;
            if let Some(path) = reload {
                let settings = SessionSettings {
                    config: AgentConfig {
                        disabled_tools: vec![SESSION_TOOL.into()],
                        ..session.config()
                    },
                    prompt_profiles: Arc::new(PromptProfileCatalog::default()),
                    mcp: None,
                };
                hand_settings(&handle, path, settings);
            }
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            responses
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            SESSION_CALL,
                            SESSION_TOOL,
                            serde_json::json!({}),
                        )],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                })
                .unwrap();
            responses.send(text_answer()).unwrap();

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let done = tool_done(&handle.event_rx, SESSION_CALL).await;
            assert_eq!(done.is_error, reload.is_some(), "{:?}", done.output);
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_compaction_keeps_the_system_override_and_its_notices() {
        const SYSTEM_OVERRIDE: &str = "You answer in haiku.";
        const SYSTEM_APPEND: &str = "Sign every answer.";
        const STALE_NOTICE: &str = "announced before the session took a custom prompt";
        const FRAMING_KEPT: &str = "the refreshed prefix must keep the session's own system prompt";
        const NOTICE_MISSING: &str = "the refresh must withdraw notices the custom prompt replaced";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.system_override = Some(SYSTEM_OVERRIDE.into());
            session.append_system = Some(SYSTEM_APPEND.into());
            session.history = vec![
                Message::user(PROMPT.into()),
                Message::observation(format!(
                    "{}\n{STALE_NOTICE}",
                    crate::prompt::INSTRUCTIONS_CHANGED_MARKER
                )),
                Message::observation(format!(
                    "{}\n{STALE_NOTICE}",
                    crate::prompt::MEMORY_UPDATED_MARKER
                )),
            ];
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.compact(None, None).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let framed = format!("{SYSTEM_OVERRIDE}\n{SYSTEM_APPEND}");
            let systems = session.provider.systems.lock().unwrap().clone();
            assert_eq!(systems.first(), Some(&framed));
            assert_eq!(systems.last(), Some(&framed), "{FRAMING_KEPT}");
            let last = session.provider.requests.lock().unwrap().last().cloned();
            let texts: Vec<String> = last
                .unwrap()
                .iter()
                .filter_map(Message::first_text_content)
                .map(str::to_owned)
                .collect();
            for notice in [
                crate::prompt::INSTRUCTIONS_CUSTOM_PROMPT,
                crate::prompt::MEMORY_UNAVAILABLE_PROMPT,
            ] {
                assert!(texts.iter().any(|text| text == notice), "{NOTICE_MISSING}");
            }
        });
    }

    #[test]
    fn a_compaction_republishes_the_aside_prefix_and_the_context_snapshot() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let aside = handle.aside.as_ref().unwrap().source();
            let context = || {
                handle
                    .context_store()
                    .latest(&ContextKey::Main)
                    .expect(CONTEXT_UNPUBLISHED)
            };
            let (prefix_before, context_before) = (aside.prefix().unwrap(), context());

            handle.queue.compact(None, None).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (prefix_after, context_after) = (aside.prefix().unwrap(), context());
            shutdown_interactive(handle).await;

            assert!(!Arc::ptr_eq(&prefix_before, &prefix_after));
            assert!(!Arc::ptr_eq(&context_before, &context_after));
            assert_eq!(
                context_after.readiness,
                ContextReadiness::PreparedNextRequest
            );
        });
    }

    const ASIDE_QUESTION: &str = "which file holds the parser?";
    const ASIDE_FOLLOW_UP: &str = "and where are its tests?";
    const ASIDE_EVENT_MISSING: &str = "the side question's event never arrived";
    const ASIDE_NOT_STARTED: &str = "the side question did not start";
    const ASIDE_UNANSWERED: &str = "the side question was not answered";
    const ASIDE_NEVER_ASKED: &str = "the side question never reached the provider";
    const ASIDE_NEVER_ENDED: &str = "the side question never ended";

    fn ask_aside(
        handle: &InteractiveHandle,
        task_id: Option<&str>,
        prompt: AsidePrompt,
        controller: Option<&Controller>,
    ) -> AsideAdmission {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Aside(AsideRequest::Start {
                    task_id: task_id.map(str::to_owned),
                    prompt,
                    controller: controller.cloned(),
                    reply,
                })
                .into(),
            )
            .unwrap();
        response.try_recv().expect(NO_CONTROL_REPLY).unwrap()
    }

    fn stop_aside(handle: &InteractiveHandle, run_id: u64) -> bool {
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::Aside(AsideRequest::Stop { run_id, reply }).into())
            .unwrap();
        response.try_recv().expect(NO_CONTROL_REPLY).unwrap()
    }

    fn aside_started(admission: AsideAdmission) -> (u64, Receiver<AsideReply>) {
        let AsideAdmission::Started { run_id, completion } = admission else {
            panic!("{ASIDE_NOT_STARTED}");
        };
        (run_id, completion)
    }

    /// The next event of run `aside_id` that `wanted` picks, past the session's others.
    async fn aside_event(
        events: &NativeSubscription,
        aside_id: u64,
        wanted: fn(&AsideChange) -> bool,
    ) -> Box<AsideEvent> {
        within(ASIDE_EVENT_MISSING, async {
            loop {
                if let AgentEvent::Aside(event) =
                    events.recv_async().await.expect(EVENTS_CLOSED).event
                    && event.aside_id == aside_id
                    && wanted(&event.change)
                {
                    return event;
                }
            }
        })
        .await
    }

    fn aside_ended(change: &AsideChange) -> bool {
        matches!(change, AsideChange::Ended { .. })
    }

    /// Asks as the session's own front end and waits for the answer.
    async fn answered_aside(
        handle: &InteractiveHandle,
        task_id: Option<&str>,
        prompt: AsidePrompt,
    ) -> Box<AsideEvent> {
        let (run_id, _completion) = aside_started(ask_aside(handle, task_id, prompt, None));
        let ended = aside_event(&handle.event_rx, run_id, aside_ended).await;
        assert!(
            matches!(&ended.change, AsideChange::Ended { end } if end.outcome == AsideOutcome::Answered),
            "{ASIDE_UNANSWERED}"
        );
        ended
    }

    fn last_request(session: &WorkflowSession) -> Vec<Message> {
        session
            .provider
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .clone()
    }

    /// D7 flipped the runtime's refusal: a spawned session answers side
    /// questions itself, keeping one thread for follow-ups until asked for a
    /// new one.
    #[test]
    fn the_runtime_answers_side_questions_in_retained_threads() {
        const FRESH: &str = "start over: what is the entry point?";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            assert!(
                handle
                    .capabilities()
                    .supports(&UnsupportedControl::AsideThreads)
            );
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;

            let first =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_QUESTION.into())).await;
            let follow_up =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_FOLLOW_UP.into())).await;
            let followed_up = last_request(&session);
            let fresh = answered_aside(&handle, None, AsidePrompt::NewThread(FRESH.into())).await;
            let started_fresh = last_request(&session);
            let caught_up =
                answered_aside(&handle, None, AsidePrompt::CatchUp(AsideAsk::catch_up(""))).await;
            let stale_stop = stop_aside(&handle, first.aside_id);
            shutdown_interactive(handle).await;

            assert_eq!(follow_up.thread_id, first.thread_id);
            assert!(mentions(&followed_up, ASIDE_QUESTION) > 0);
            assert!(mentions(&followed_up, PROMPT) > 0);
            assert_ne!(fresh.thread_id, first.thread_id);
            assert_eq!(mentions(&started_fresh, ASIDE_QUESTION), 0);
            assert_eq!(caught_up.thread_id, fresh.thread_id);
            assert!(!stale_stop);
        });
    }

    /// Two controllers share the one side question a session answers at a
    /// time: the second is told the session is busy, may stop the first's
    /// run, and then asks in the same thread. The answer goes out while the
    /// stopped run's request may still be waiting, on a channel it never held.
    #[test]
    fn controllers_racing_for_a_side_question_take_turns() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (_unanswered, stopped_responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(stopped_responses);
            session.started.drain();
            let [first, second] = [CONTROLLER_LABEL, CONTROL_LABEL].map(|label| Controller {
                id: CaudraId::generate(),
                label: label.into(),
            });

            let (stopped_run, stopped) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                Some(&first),
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            let busy = ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                Some(&second),
            );
            let stopped_by_second = stop_aside(&handle, stopped_run);
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            respond.send(text_answer()).unwrap();
            let stopped_reply = within(ASIDE_NEVER_ENDED, stopped.recv_async())
                .await
                .unwrap();
            let (answered_run, answering) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                Some(&second),
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            let answer = within(ASIDE_NEVER_ENDED, answering.recv_async())
                .await
                .unwrap();
            let asked_again = last_request(&session);
            let stopped_started = aside_event(&handle.event_rx, stopped_run, |_| true).await;
            let stopped_ended = aside_event(&handle.event_rx, stopped_run, aside_ended).await;
            let answered_ended = aside_event(&handle.event_rx, answered_run, aside_ended).await;
            shutdown_interactive(handle).await;

            assert!(matches!(busy, AsideAdmission::Busy));
            assert!(stopped_by_second);
            assert_eq!(
                AsideEnd::of(&stopped_reply).outcome,
                AsideOutcome::Cancelled
            );
            assert!(matches!(
                &stopped_ended.change,
                AsideChange::Ended { end } if end.outcome == AsideOutcome::Cancelled
            ));
            assert_eq!(
                stopped_started.controller.map(|controller| controller.id),
                Some(first.id)
            );
            assert_eq!(AsideEnd::of(&answer).outcome, AsideOutcome::Answered);
            assert_eq!(
                answered_ended.controller.map(|controller| controller.id),
                Some(second.id)
            );
            assert_eq!(answered_ended.thread_id, stopped_ended.thread_id);
            assert!(mentions(&asked_again, ASIDE_FOLLOW_UP) > 0);
        });
    }

    /// The session's own front end asking while a controller's side question
    /// runs stops that run, and the controller's completion says so.
    #[test_case(false; "question")]
    #[test_case(true; "catch_up")]
    fn the_front_end_asking_stops_a_controllers_side_question(catch_up: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let _unanswered = hold_requests(&session);
            let controller = Controller {
                id: CaudraId::generate(),
                label: CONTROLLER_LABEL.into(),
            };
            let prompt = match catch_up {
                true => AsidePrompt::CatchUp(AsideAsk::catch_up("")),
                false => AsidePrompt::Question(ASIDE_QUESTION.into()),
            };

            let (controlled_run, controlled) =
                aside_started(ask_aside(&handle, None, prompt, Some(&controller)));
            let unanswered_before = controlled.is_empty();
            let (own_run, _own) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                None,
            ));
            let controlled_reply = within(ASIDE_NEVER_ENDED, controlled.recv_async())
                .await
                .unwrap();
            let stale_stop = stop_aside(&handle, controlled_run);
            let own_stop = stop_aside(&handle, own_run);
            shutdown_interactive(handle).await;

            assert!(unanswered_before);
            assert_eq!(
                AsideEnd::of(&controlled_reply).outcome,
                AsideOutcome::Cancelled
            );
            assert!(!stale_stop);
            assert!(own_stop);
        });
    }

    /// A controller's completion carries the run's answer, or how it failed,
    /// and the thread goes on from the exchange only once it was answered.
    #[test_case(true; "answered")]
    #[test_case(false; "failed")]
    fn a_controllers_completion_carries_its_answer_and_the_thread_keeps_it(answers: bool) {
        const ASIDE_FAILURE: &str = "the side question's provider failed";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            if !answers {
                session
                    .provider
                    .errors
                    .lock()
                    .unwrap()
                    .push(AgentError::Config {
                        message: ASIDE_FAILURE.into(),
                    });
            }
            let controller = Controller {
                id: CaudraId::generate(),
                label: CONTROLLER_LABEL.into(),
            };

            let (_, completion) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                Some(&controller),
            ));
            let (messages, done) = within(ASIDE_NEVER_ENDED, completion.recv_async())
                .await
                .unwrap();
            answered_aside(&handle, None, AsidePrompt::Question(ASIDE_FOLLOW_UP.into())).await;
            let followed_up = last_request(&session);
            shutdown_interactive(handle).await;

            match answers {
                true => {
                    assert_eq!(done, Ok(DoneReason::EndTurn));
                    assert_eq!(
                        messages.last().and_then(Message::first_text_content),
                        Some(ANSWER)
                    );
                }
                false => assert!(done.is_err_and(|error| error.contains(ASIDE_FAILURE))),
            }
            assert_eq!(mentions(&followed_up, ASIDE_QUESTION) > 0, answers);
        });
    }

    /// A run with an approval outstanding stops only by its own id, and only
    /// once, and the controller's completion then says it was cancelled.
    #[test]
    fn a_side_run_stops_once_and_only_by_its_own_id() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let asides = handle.aside.clone().unwrap();
            let _held = hold_requests(&session);
            let controller = Controller {
                id: CaudraId::generate(),
                label: CONTROLLER_LABEL.into(),
            };

            let (run_id, completion) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                Some(&controller),
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            asides.relay().unwrap()(AgentEvent::PermissionRequest(Box::new(
                PermissionRequest::from_legacy(
                    ASIDE_APPROVAL.into(),
                    ToolKey::native(PERMISSION_TOOL),
                    vec![PERMISSION_COMMAND.into()],
                    serde_json::json!({"command": PERMISSION_COMMAND}),
                    Path::new(CWD),
                    false,
                ),
            )));
            let unanswered = completion.is_empty();
            let other_stop = stop_aside(&handle, run_id + 1);
            let own_stop = stop_aside(&handle, run_id);
            let stopped = within(ASIDE_NEVER_ENDED, completion.recv_async())
                .await
                .unwrap();
            let stopped_again = stop_aside(&handle, run_id);
            shutdown_interactive(handle).await;

            assert!(unanswered);
            assert!(!other_stop);
            assert!(own_stop);
            assert_eq!(AsideEnd::of(&stopped).outcome, AsideOutcome::Cancelled);
            assert!(!stopped_again);
        });
    }

    /// What a controller's side question spends counts toward the session's goal and its
    /// engaged autopilot, as spend outside the agent's turns does.
    #[test]
    fn a_controllers_side_question_spends_toward_the_goal_and_autopilot() {
        const COUNTED: &str = "a side question's spend must count toward the goal and autopilot";
        /// USD per million tokens.
        const PRICE: f64 = 3.0;
        const ASIDE_TOKENS: u32 = 2_000;
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.pricing = ModelPricing {
                input: PRICE,
                output: PRICE,
                ..ModelPricing::default()
            };
            let handle = session
                .spawn_with(false, None, false, None, Some(autopilot_params()))
                .await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (goal, autopilot) = (handle.goal.clone(), handle.autopilot.clone().unwrap());
            goal.set(GOAL).unwrap();
            autopilot.engage(false, None);
            let (responses, answers) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(answers);
            let mut answer = text_answer();
            answer.usage = TokenUsage {
                input: ASIDE_TOKENS,
                output: ASIDE_TOKENS,
                ..TokenUsage::default()
            };
            let (usage, billed) = (
                answer.usage,
                session.model.billed_cost(&answer.usage, false),
            );
            responses.send(answer).unwrap();
            let controller = Controller {
                id: CaudraId::generate(),
                label: CONTROLLER_LABEL.into(),
            };

            let (run_id, _completion) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                Some(&controller),
            ));
            aside_event(&handle.event_rx, run_id, aside_ended).await;
            shutdown_interactive(handle).await;

            let counted = goal.snapshot().unwrap();
            assert!(billed.is_some_and(|cost| cost > 0.0));
            assert_eq!(
                (
                    counted.usage,
                    counted.cost,
                    autopilot.stored().map(|stored| stored.cost_usd)
                ),
                (usage, billed, billed),
                "{COUNTED}"
            );
        });
    }

    /// A side question on a task reads the task's conversation, in a thread
    /// of its own, as the TUI's does.
    #[test]
    fn a_side_question_on_a_task_reads_its_conversation() {
        const TASK: &str = "survey-task";
        const TASK_PROMPT: &str = "survey the parser";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            {
                let store = handle.store.upgrade().unwrap();
                let store = store.lock().await;
                store
                    .as_ref()
                    .unwrap()
                    .subagent_history
                    .reserve(TASK)
                    .unwrap()
                    .complete(vec![Message::user(TASK_PROMPT.into())]);
            }

            let main =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_QUESTION.into())).await;
            let task = answered_aside(
                &handle,
                Some(TASK),
                AsidePrompt::Question(ASIDE_QUESTION.into()),
            )
            .await;
            let asked = last_request(&session);
            let unknown = ask_aside(
                &handle,
                Some(OTHER_CONTROL_TASK_ID),
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            );
            shutdown_interactive(handle).await;

            assert_eq!(task.task_id.as_deref(), Some(TASK));
            assert_ne!(task.thread_id, main.thread_id);
            assert!(mentions(&asked, TASK_PROMPT) > 0);
            assert_eq!(mentions(&asked, PROMPT), 0);
            assert!(matches!(
                unknown,
                AsideAdmission::Refused(AsideRefusal::NoConversation)
            ));
        });
    }

    const ASIDE_HEADER: &str = "/explain the parser";
    const ASIDE_IMAGE: &str = "aW1hZ2U=";
    const ASIDE_FORM: &str = "Which parser should the rewrite keep?";
    const ASIDE_LATE: &str = "a stopped run's late text";
    const ASIDE_LIVE: &str = "the live run's text";
    const ASIDE_APPROVAL: &str = "aside-approval";

    fn forget_aside(handle: &InteractiveHandle, task_id: Option<&str>, clarifying: bool) -> bool {
        let (reply, response) = ControlReply::channel();
        handle
            .request(
                SessionCommand::Aside(AsideRequest::Forget {
                    task_id: task_id.map(str::to_owned),
                    clarifying,
                    reply,
                })
                .into(),
            )
            .unwrap();
        response.try_recv().expect(NO_CONTROL_REPLY).unwrap()
    }

    /// Every side question event of both kinds, and the session's spend and
    /// approvals beside them, through the end of run `aside_id`.
    async fn aside_events_through(events: &NativeSubscription, aside_id: u64) -> Vec<AgentEvent> {
        within(ASIDE_EVENT_MISSING, async {
            let mut seen = Vec::new();
            loop {
                let event = events.recv_async().await.expect(EVENTS_CLOSED).event;
                let ended = matches!(
                    &event,
                    AgentEvent::Aside(aside) if aside.aside_id == aside_id && aside_ended(&aside.change)
                );
                if matches!(
                    event,
                    AgentEvent::Aside(_)
                        | AgentEvent::AsideStep(_)
                        | AgentEvent::ModelUsage { .. }
                        | AgentEvent::PermissionRequest(_)
                        | AgentEvent::PermissionRequestResolved { .. }
                ) {
                    seen.push(event);
                }
                if ended {
                    return seen;
                }
            }
        })
        .await
    }

    fn steps_of(events: &[AgentEvent], aside_id: u64) -> Vec<&AsideStep> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::AsideStep(step) if step.aside_id == aside_id => Some(step),
                _ => None,
            })
            .collect()
    }

    fn started_of(events: &[AgentEvent], aside_id: u64) -> &AsideEvent {
        events
            .iter()
            .find_map(|event| match event {
                AgentEvent::Aside(aside)
                    if aside.aside_id == aside_id
                        && matches!(aside.change, AsideChange::Started { .. }) =>
                {
                    Some(&**aside)
                }
                _ => None,
            })
            .expect(ASIDE_EVENT_MISSING)
    }

    fn opened_of(events: &[AgentEvent], aside_id: u64) -> (ConversationMark, String, bool) {
        steps_of(events, aside_id)
            .into_iter()
            .find_map(|step| match &step.step {
                AsideStepKind::Opened {
                    mark,
                    model,
                    rebased,
                } => Some((*mark, model.clone(), *rebased)),
                _ => None,
            })
            .expect(ASIDE_EVENT_MISSING)
    }

    /// Holds every request the provider receives from now on, unanswered.
    fn hold_requests(session: &WorkflowSession) -> flume::Sender<StreamResponse> {
        let (unanswered, held) = flume::unbounded();
        *session.provider.responses.lock().unwrap() = Some(held);
        session.started.drain();
        unanswered
    }

    async fn spawn_after_a_turn(session: &WorkflowSession) -> InteractiveHandle {
        let handle = session.spawn(false).await;
        handle.queue.prompt(prompt(PROMPT)).unwrap();
        within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
        handle
    }

    /// The window's header and what goes to the model differ once a custom
    /// command expands, and what the composer attached goes out with it.
    #[test]
    fn a_side_question_asks_apart_from_its_header_with_its_attachments() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let ask = AsideAsk {
                header: ASIDE_HEADER.into(),
                question: AsideQuestion {
                    images: vec![ImageSource::new(
                        ImageMediaType::Png,
                        Arc::from(ASIDE_IMAGE),
                    )],
                    ..AsideQuestion::text(ASIDE_QUESTION)
                },
            };
            let (run_id, _completion) =
                aside_started(ask_aside(&handle, None, AsidePrompt::Question(ask), None));
            let events = aside_events_through(&handle.event_rx, run_id).await;
            let asked = last_request(&session);
            shutdown_interactive(handle).await;

            assert!(matches!(
                &started_of(&events, run_id).change,
                AsideChange::Started { question } if question == ASIDE_HEADER
            ));
            assert!(mentions(&asked, ASIDE_QUESTION) > 0);
            assert_eq!(mentions(&asked, ASIDE_HEADER), 0);
            assert!(
                asked
                    .iter()
                    .flat_map(|message| &message.content)
                    .any(|block| matches!(block, ContentBlock::Image { .. }))
            );
        });
    }

    /// A question about the waiting form asks in a thread of its own, with
    /// the form, and only the session's own front end asks one.
    #[test]
    fn a_clarification_asks_in_a_thread_of_its_own() {
        const CLARIFY: &str = "what does the second option change?";
        let clarify = || AsidePrompt::Clarify {
            ask: CLARIFY.into(),
            context: ASIDE_FORM.into(),
        };
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let controller = Controller {
                id: CaudraId::generate(),
                label: CONTROLLER_LABEL.into(),
            };

            let main =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_QUESTION.into())).await;
            let remote = ask_aside(&handle, None, clarify(), Some(&controller));
            let (run_id, _completion) = aside_started(ask_aside(&handle, None, clarify(), None));
            let events = aside_events_through(&handle.event_rx, run_id).await;
            let clarified = last_request(&session);
            let back =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_FOLLOW_UP.into())).await;
            shutdown_interactive(handle).await;

            assert!(matches!(
                remote,
                AsideAdmission::Refused(AsideRefusal::FrontEndOnly)
            ));
            let started = started_of(&events, run_id);
            assert!(started.clarifying);
            assert_ne!(started.thread_id, main.thread_id);
            assert!(steps_of(&events, run_id).iter().all(|step| step.clarifying));
            assert!(mentions(&clarified, ASIDE_FORM) > 0);
            assert!(mentions(&clarified, CLARIFY) > 0);
            assert!(!back.clarifying);
            assert_eq!(back.thread_id, main.thread_id);
        });
    }

    #[test]
    fn a_refused_side_question_says_why() {
        const UNREADABLE_TASK: &str = "unreadable-task";
        const SILENT_TASK: &str = "silent-task";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let mut duplicated = expand_message(&Message::user(PROMPT.into()), None);
            duplicated.extend(duplicated.first().cloned());
            let silent = expand_message(
                &Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: ANSWER.into(),
                    }],
                    ..Default::default()
                },
                None,
            );
            let _mirrors =
                [(UNREADABLE_TASK, duplicated), (SILENT_TASK, silent)].map(|(task_id, items)| {
                    handle
                        .context_store()
                        .publisher(ContextKey::task(task_id))
                        .track_history(Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(items))))
                });

            let unreadable = ask_aside(
                &handle,
                Some(UNREADABLE_TASK),
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            );
            let silent = ask_aside(
                &handle,
                Some(SILENT_TASK),
                AsidePrompt::CatchUp(AsideAsk::catch_up("")),
                None,
            );
            shutdown_interactive(handle).await;

            assert!(matches!(
                unreadable,
                AsideAdmission::Refused(AsideRefusal::Unreadable(_))
            ));
            assert!(matches!(
                silent,
                AsideAdmission::Refused(AsideRefusal::NothingToCatchUp)
            ));
        });
    }

    /// The front end draws a thread's fork from where it opened, and redraws
    /// it once the conversation moved on and the thread caught up.
    #[test]
    fn a_side_run_says_where_its_thread_forks() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let ask = |question: &str| {
                ask_aside(&handle, None, AsidePrompt::Question(question.into()), None)
            };

            let (first, _first) = aside_started(ask(ASIDE_QUESTION));
            let first_events = aside_events_through(&handle.event_rx, first).await;
            let (kept, _kept) = aside_started(ask(ASIDE_FOLLOW_UP));
            let kept_events = aside_events_through(&handle.event_rx, kept).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (moved, _moved) = aside_started(ask(ASIDE_FOLLOW_UP));
            let moved_events = aside_events_through(&handle.event_rx, moved).await;
            let model = session.provider.models().pop().unwrap();
            shutdown_interactive(handle).await;

            let (first_mark, first_model, first_rebased) = opened_of(&first_events, first);
            let (kept_mark, _, kept_rebased) = opened_of(&kept_events, kept);
            let (moved_mark, _, moved_rebased) = opened_of(&moved_events, moved);
            assert_eq!(first_model, model);
            assert!(!first_rebased);
            assert!(!kept_rebased);
            assert_eq!(kept_mark, first_mark);
            assert!(moved_rebased);
            assert_ne!(moved_mark, first_mark);
            assert_eq!(
                started_of(&moved_events, moved).thread_id,
                started_of(&first_events, first).thread_id
            );
        });
    }

    /// Only the run answering draws its steps, and what it spends is shown
    /// beside the answer but billed once, by the session's spend event.
    #[test]
    fn only_the_live_side_run_draws_its_steps_and_its_spend_is_billed_once() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let asides = handle.aside.clone().unwrap();
            let _held = hold_requests(&session);

            let (stopped, _stopped) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            let late = asides.relay().unwrap();
            late(AgentEvent::TextDelta {
                text: ASIDE_LIVE.into(),
            });
            assert!(stop_aside(&handle, stopped));
            late(AgentEvent::TextDelta {
                text: ASIDE_LATE.into(),
            });
            *session.provider.responses.lock().unwrap() = None;
            let (answered, _answered) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_FOLLOW_UP.into()),
                None,
            ));
            let events = aside_events_through(&handle.event_rx, answered).await;
            shutdown_interactive(handle).await;

            let drawn = |aside_id| -> Vec<String> {
                steps_of(&events, aside_id)
                    .into_iter()
                    .filter_map(|step| match &step.step {
                        AsideStepKind::Event(event) => match &**event {
                            AgentEvent::TextDelta { text } => Some(text.clone()),
                            _ => None,
                        },
                        _ => None,
                    })
                    .collect()
            };
            let updates: Vec<&AsideChange> = events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::Aside(aside) if aside.aside_id == stopped => Some(&aside.change),
                    _ => None,
                })
                .filter(|change| matches!(change, AsideChange::Update { .. }))
                .collect();
            assert_eq!(drawn(stopped), [ASIDE_LIVE]);
            assert_eq!(updates.len(), 1);
            let spent = steps_of(&events, answered)
                .into_iter()
                .filter(|step| matches!(step.step, AsideStepKind::Spent { .. }))
                .count();
            let billed = events
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        AgentEvent::ModelUsage {
                            purpose: LedgerPurpose::Btw,
                            ..
                        }
                    )
                })
                .count();
            assert_eq!(spent, 1);
            assert_eq!(billed, 1);
            for event in events
                .iter()
                .filter(|event| matches!(event, AgentEvent::AsideStep(_)))
            {
                assert!(turn_usage(event, CWD, MODEL_SPEC).is_none());
                assert!(serde_json::to_value(event).is_err());
            }
        });
    }

    /// Stopping a run takes the approvals it asked for off every client at
    /// once, before its end goes out, and once.
    #[test]
    fn stopping_a_side_run_withdraws_its_approvals_at_once() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;
            let asides = handle.aside.clone().unwrap();
            let _held = hold_requests(&session);

            let (stopped, _completion) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            asides.relay().unwrap()(AgentEvent::PermissionRequest(Box::new(
                PermissionRequest::from_legacy(
                    ASIDE_APPROVAL.into(),
                    ToolKey::native(PERMISSION_TOOL),
                    vec![PERMISSION_COMMAND.into()],
                    serde_json::json!({"command": PERMISSION_COMMAND}),
                    Path::new(CWD),
                    false,
                ),
            )));
            assert!(stop_aside(&handle, stopped));
            let events = aside_events_through(&handle.event_rx, stopped).await;
            shutdown_interactive(handle).await;

            let resolved = |event: &AgentEvent| {
                matches!(
                    event,
                    AgentEvent::PermissionRequestResolved { request_id, by: None, .. }
                        if request_id == ASIDE_APPROVAL
                )
            };
            let bare = events.iter().filter(|event| resolved(event)).count();
            let native: Vec<&AsideStep> = steps_of(&events, stopped)
                .into_iter()
                .filter(|step| matches!(&step.step, AsideStepKind::Event(event) if resolved(event)))
                .collect();
            assert_eq!(bare, 1);
            assert_eq!(native.len(), 1);
            let withdrawn = events.iter().position(resolved);
            let ended = events.iter().position(|event| {
                matches!(event, AgentEvent::Aside(aside) if aside.aside_id == stopped && aside_ended(&aside.change))
            });
            assert!(withdrawn < ended);
            assert!(steps_of(&events, stopped).iter().any(|step| matches!(
                &step.step,
                AsideStepKind::Event(event) if matches!(
                    &**event,
                    AgentEvent::PermissionRequest(request) if request.id == ASIDE_APPROVAL
                )
            )));
        });
    }

    /// Forgetting a thread stops its run, and the next question starts a
    /// thread that never saw the earlier exchanges.
    #[test]
    fn forgetting_a_side_thread_stops_it_and_starts_afresh() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = spawn_after_a_turn(&session).await;

            let first =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_QUESTION.into())).await;
            let no_clarification = forget_aside(&handle, None, true);
            let forgot = forget_aside(&handle, None, false);
            let again =
                answered_aside(&handle, None, AsidePrompt::Question(ASIDE_FOLLOW_UP.into())).await;
            let asked_again = last_request(&session);
            let _held = hold_requests(&session);
            let (_, live) = aside_started(ask_aside(
                &handle,
                None,
                AsidePrompt::Question(ASIDE_QUESTION.into()),
                None,
            ));
            within(ASIDE_NEVER_ASKED, session.started.recv_async())
                .await
                .unwrap();
            let forgot_live = forget_aside(&handle, None, false);
            let stopped = within(ASIDE_NEVER_ENDED, live.recv_async()).await.unwrap();
            let forgot_twice = forget_aside(&handle, None, false);
            shutdown_interactive(handle).await;

            assert!(!no_clarification);
            assert!(forgot);
            assert_ne!(again.thread_id, first.thread_id);
            assert_eq!(mentions(&asked_again, ASIDE_QUESTION), 0);
            assert!(forgot_live);
            assert_eq!(AsideEnd::of(&stopped).outcome, AsideOutcome::Cancelled);
            assert!(!forgot_twice);
        });
    }

    /// D7 flipped the runtime's refusal: a spawned session forks itself,
    /// whole or before a prompt, numbering its title as the TUI does and
    /// keeping its permission mode.
    #[test_case(false; "whole")]
    #[test_case(true; "before_the_last_prompt")]
    fn session_control_forks_the_stored_conversation(before_last: bool) {
        const LATER: &str = "now rename it";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            assert!(handle.capabilities().supports(&UnsupportedControl::Fork));
            handle.set_title(USER_TITLE.into()).await.unwrap();
            for message in [PROMPT, LATER] {
                handle.queue.prompt(prompt(message)).unwrap();
                within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            }
            let later = {
                let _turn = handle.mode_route.turn.lock().await;
                let saved = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
                last_prompt(saved.messages()).unwrap()
            };
            let fork = |item_id| {
                let (reply, response) = ControlReply::channel();
                handle
                    .request(
                        SessionCommand::Fork {
                            item_id,
                            into: None,
                            reply,
                        }
                        .into(),
                    )
                    .unwrap();
                response
            };

            let forked = within(
                NO_CONTROL_REPLY,
                fork(before_last.then_some(later)).recv_async(),
            )
            .await
            .unwrap()
            .unwrap();
            let unknown = CaudraId::generate();
            let refused = within(NO_CONTROL_REPLY, fork(Some(unknown)).recv_async())
                .await
                .unwrap();
            shutdown_interactive(handle).await;

            assert_ne!(forked.session.id, session_id());
            assert_eq!(forked.session.title, format!("{USER_TITLE} (fork #1)"));
            assert_eq!(
                forked.session.meta.permission_mode,
                Some(PermissionMode::Yolo)
            );
            let prompts: Vec<_> = forked
                .session
                .messages()
                .iter()
                .filter_map(|item| match &item.kind {
                    HistoryItemKind::User { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .filter(|text| [PROMPT, LATER].contains(text))
                .collect();
            let expected = if before_last {
                vec![PROMPT]
            } else {
                vec![PROMPT, LATER]
            };
            assert_eq!(prompts, expected);
            assert!(matches!(
                refused,
                Err(ControlError::Rewind(RewindError::UnknownPrompt(id))) if id == unknown
            ));
        });
    }

    const FORK_PLAN: &str = "1. Rename foo to bar";
    const FORK_LIKE_THE_TUI: &str = "a runtime fork starts as a TUI fork does";
    const FORK_ASKED_NO_SAVE: &str = "the fork never asked the writer for a save";
    const RECORD_HELD: &str = "a fork must not hold the record while it waits on the writer";
    const RESTORE_BUSY: &str =
        "a revert, unrevert or rewind sent during a run is refused at once, never applied after it";

    async fn fork_now(
        handle: &InteractiveHandle,
        item_id: Option<CaudraId>,
    ) -> Result<ForkedSession, ControlError> {
        within(
            NO_CONTROL_REPLY,
            command(handle, |reply| SessionCommand::Fork {
                item_id,
                into: None,
                reply,
            }),
        )
        .await
    }

    #[test]
    fn each_runtime_fork_takes_the_next_number_of_its_base_title() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.set_title(USER_TITLE.into()).await.unwrap();

            let first = fork_now(&handle, None).await.unwrap();
            let second = fork_now(&handle, None).await.unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(first.session.title, format!("{USER_TITLE} (fork #1)"));
            assert_eq!(second.session.title, format!("{USER_TITLE} (fork #2)"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_runtime_fork_keeps_the_mode_and_profile_and_copies_the_plan() {
        const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            std::fs::set_permissions(
                session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            let handle = session.spawn(false).await;
            let planned = command(&handle, |reply| SessionCommand::SetMode {
                mode: StoredMode::Plan,
                reply,
            })
            .await
            .unwrap();
            let AgentMode::Plan(plan) = planned else {
                panic!("{FORK_LIKE_THE_TUI}");
            };
            PlanFile::new(plan.clone())
                .unwrap()
                .write(FORK_PLAN)
                .unwrap();

            let forked = fork_now(&handle, None).await.unwrap();
            shutdown_interactive(handle).await;

            let meta = &forked.session.meta;
            assert_eq!(meta.mode, Some(StoredMode::Plan), "{FORK_LIKE_THE_TUI}");
            assert_eq!(
                meta.system_prompt_profile.as_deref(),
                Some(BUILTIN_PROFILE_NAME),
                "{FORK_LIKE_THE_TUI}"
            );
            let copy = PathBuf::from(meta.plan_path.as_deref().unwrap());
            assert_ne!(copy, plan, "{FORK_LIKE_THE_TUI}");
            assert_eq!(
                PlanFile::new(copy).unwrap().read().unwrap(),
                FORK_PLAN,
                "{FORK_LIKE_THE_TUI}"
            );
            assert!(forked.warning.is_none(), "{:?}", forked.warning);
        });
    }

    #[test]
    fn a_fork_during_a_run_leaves_it_behind_and_drafts_its_prompt() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            responses.send(text_answer()).unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            session.started.recv_async().await.unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();

            let forked = fork_now(&handle, None).await.unwrap();
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let draft = forked.draft.as_ref().map(|draft| draft.text.as_str());
            assert_eq!(draft, Some(SECOND_PROMPT), "{FORK_LIKE_THE_TUI}");
            assert_eq!(
                forked.session.meta.input_draft.as_deref(),
                Some(SECOND_PROMPT),
                "{FORK_LIKE_THE_TUI}"
            );
            let prompts: Vec<_> = forked
                .session
                .messages()
                .iter()
                .filter_map(|item| match &item.kind {
                    HistoryItemKind::User { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .filter(|text| [PROMPT, SECOND_PROMPT].contains(text))
                .collect();
            assert_eq!(prompts, [PROMPT], "{FORK_LIKE_THE_TUI}");
        });
    }

    #[test_case(Duty::Runtime ; "while_the_runtime_saves_the_record_first")]
    #[test_case(Duty::Client ; "while_its_client_stores_the_record")]
    fn a_fork_never_holds_the_record_while_the_writer_stalls(persistence: Duty) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                persistence,
                ..TabRuntime::default()
            });
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(false).await;
            let paused = handle.writer.upgrade().unwrap().pause();
            let (reply, forking) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::Fork {
                        item_id: None,
                        into: None,
                        reply,
                    }
                    .into(),
                )
                .unwrap();

            let forked = match persistence {
                Duty::Runtime => {
                    within(FORK_ASKED_NO_SAVE, paused.passes().recv_async())
                        .await
                        .unwrap();
                    drop(within(RECORD_HELD, handle.store.upgrade().unwrap().lock()).await);
                    drop(paused);
                    within(NO_CONTROL_REPLY, forking.recv_async())
                        .await
                        .unwrap()
                }
                Duty::Client => {
                    let moved = transition(
                        &handle,
                        Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                            cwd: other,
                            permissions: PermissionsConfig::default(),
                        })),
                    )
                    .await;
                    assert!(moved.is_ok(), "{RECORD_HELD}: {moved:?}");
                    let forked = within(NO_CONTROL_REPLY, forking.recv_async())
                        .await
                        .unwrap();
                    drop(paused);
                    forked
                }
            };
            shutdown_interactive(handle).await;

            assert!(forked.is_ok(), "{RECORD_HELD}");
        });
    }

    #[test]
    fn a_restore_during_a_run_is_refused_as_busy() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            let message = CaudraId::generate();
            handle
                .queue
                .prompt(AgentInput {
                    message_id: Some(message),
                    ..prompt(PROMPT)
                })
                .unwrap();
            session.started.recv_async().await.unwrap();

            let rewound = within(
                RESTORE_BUSY,
                command(&handle, |reply| SessionCommand::Rewind {
                    message: None,
                    reply,
                }),
            )
            .await;
            let reverted = within(
                RESTORE_BUSY,
                command(&handle, |reply| SessionCommand::Revert {
                    item_id: message,
                    mode: RestoreMode::Conversation,
                    reply,
                }),
            )
            .await;
            let unreverted = within(
                RESTORE_BUSY,
                command(&handle, |reply| SessionCommand::Unrevert { reply }),
            )
            .await;
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            for outcome in [rewound, reverted, unreverted] {
                assert!(
                    matches!(outcome, Ok(RestoreOutcome::Refused(RestoreRefusal::Busy))),
                    "{RESTORE_BUSY}: {outcome:?}"
                );
            }
            let saved = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            assert_eq!(
                last_prompt(saved.messages()),
                Some(message),
                "{RESTORE_BUSY}"
            );
        });
    }

    const RESTORE_BESIDE_WORK: &str =
        "a restore while a session sharing the workspace works is refused as busy, never applied";
    const SIBLINGS_LET_GO_EARLY: &str =
        "a restore holds its workspace siblings still until its conversation is stored";

    #[derive(Clone, Copy)]
    enum RestoreKind {
        Rewind,
        Revert,
        Unrevert,
    }

    async fn restore_now(
        handle: &InteractiveHandle,
        kind: RestoreKind,
        item_id: CaudraId,
    ) -> Result<RestoreOutcome, ControlError> {
        within(
            NO_CONTROL_REPLY,
            command(handle, |reply| match kind {
                RestoreKind::Rewind => SessionCommand::Rewind {
                    message: None,
                    reply,
                },
                RestoreKind::Revert => SessionCommand::Revert {
                    item_id,
                    mode: RestoreMode::Conversation,
                    reply,
                },
                RestoreKind::Unrevert => SessionCommand::Unrevert { reply },
            }),
        )
        .await
    }

    /// The host of a session whose workspace sibling works.
    struct SiblingWorks;

    impl RestoreGuard for SiblingWorks {
        fn hold_siblings(&self) -> Pin<Box<dyn Future<Output = Option<SiblingHold>> + Send + '_>> {
            Box::pin(async { None })
        }
    }

    /// The host of a session whose workspace siblings are quiet. Each hold notes, as it lets
    /// go, the last prompt of the conversation stored then.
    struct SiblingsQuiet {
        state_dir: StateDir,
        stored_at_release: Arc<StdMutex<Vec<Option<CaudraId>>>>,
    }

    struct NotesStoredAtRelease {
        state_dir: StateDir,
        stored_at_release: Arc<StdMutex<Vec<Option<CaudraId>>>>,
    }

    impl Drop for NotesStoredAtRelease {
        fn drop(&mut self) {
            self.stored_at_release
                .lock()
                .unwrap()
                .push(stored_last_prompt(&self.state_dir));
        }
    }

    /// The item that holds the stored prompt `message`.
    fn stored_prompt_item(state_dir: &StateDir, message: CaudraId) -> CaudraId {
        let saved = crate::load_stored_session(session_id(), state_dir).unwrap();
        saved
            .messages()
            .iter()
            .find(|item| {
                item.group_id == message && matches!(item.kind, HistoryItemKind::User { .. })
            })
            .unwrap()
            .id
    }

    /// The last prompt of the conversation stored as a resume would restore it.
    fn stored_last_prompt(state_dir: &StateDir) -> Option<CaudraId> {
        let saved = crate::load_stored_session(session_id(), state_dir).unwrap();
        let head = resolve_history_head(
            saved.messages(),
            saved.meta.history_head,
            saved.meta.pending_revert.is_some(),
        );
        last_prompt(&active_history_items(saved.messages(), head).unwrap())
    }

    impl RestoreGuard for SiblingsQuiet {
        fn hold_siblings(&self) -> Pin<Box<dyn Future<Output = Option<SiblingHold>> + Send + '_>> {
            Box::pin(async {
                Some(Box::new(NotesStoredAtRelease {
                    state_dir: self.state_dir.clone(),
                    stored_at_release: Arc::clone(&self.stored_at_release),
                }) as SiblingHold)
            })
        }
    }

    /// A session after a turn on the prompt it hands back the ID of.
    async fn spawn_after_a_prompt(session: &WorkflowSession) -> (InteractiveHandle, CaudraId) {
        let handle = session.spawn(false).await;
        let message = CaudraId::generate();
        handle
            .queue
            .prompt(AgentInput {
                message_id: Some(message),
                ..prompt(PROMPT)
            })
            .unwrap();
        within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
        (handle, message)
    }

    #[test_case(RestoreKind::Rewind; "rewind")]
    #[test_case(RestoreKind::Revert; "revert")]
    #[test_case(RestoreKind::Unrevert; "unrevert")]
    fn a_restore_while_a_workspace_sibling_works_is_refused_as_busy(kind: RestoreKind) {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.tab.restore_guard = Some(Arc::new(SiblingWorks));
            let (handle, message) = spawn_after_a_prompt(&session).await;
            let item = stored_prompt_item(&session.state_dir, message);

            let outcome = restore_now(&handle, kind, item).await;
            shutdown_interactive(handle).await;

            assert!(
                matches!(outcome, Ok(RestoreOutcome::Refused(RestoreRefusal::Busy))),
                "{RESTORE_BESIDE_WORK}: {outcome:?}"
            );
            assert_eq!(
                stored_last_prompt(&session.state_dir),
                Some(message),
                "{RESTORE_BESIDE_WORK}"
            );
        });
    }

    #[test_case(RestoreKind::Rewind; "rewind")]
    #[test_case(RestoreKind::Revert; "revert")]
    fn a_restore_holds_its_workspace_siblings_until_it_is_stored(kind: RestoreKind) {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            let stored_at_release = Arc::default();
            session.tab.restore_guard = Some(Arc::new(SiblingsQuiet {
                state_dir: session.state_dir.clone(),
                stored_at_release: Arc::clone(&stored_at_release),
            }));
            let (handle, message) = spawn_after_a_prompt(&session).await;
            let item = stored_prompt_item(&session.state_dir, message);

            let outcome = restore_now(&handle, kind, item).await;
            shutdown_interactive(handle).await;

            assert!(
                matches!(
                    outcome,
                    Ok(RestoreOutcome::Rewound(_) | RestoreOutcome::Applied)
                ),
                "{SIBLINGS_LET_GO_EARLY}: {outcome:?}"
            );
            assert_eq!(
                *stored_at_release.lock().unwrap(),
                [None],
                "{SIBLINGS_LET_GO_EARLY}"
            );
        });
    }

    const SIBLING_HOLD_IGNORED: &str =
        "a session held for a sibling's restore starts nothing until the hold lets go";
    const HELD_WHILE_WORKING: &str = "a session that works is never held for a sibling's restore";

    #[test_case(true; "prompted")]
    #[test_case(false; "nobody_prompted")]
    fn a_session_held_for_a_siblings_restore_starts_nothing_until_let_go(prompted: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let hold = handle
                .hold_for_sibling_restore()
                .expect(SIBLING_HOLD_IGNORED);
            if prompted {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
            } else {
                SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            }
            // The loop answers a rewind only once nothing it may claim waits.
            for _ in 0..2 {
                let _ = handle.rewind(None).await;
            }
            let held = handle.run_rx.try_iter().count();
            drop(hold);
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let released = handle.run_rx.try_iter().count();
            shutdown_interactive(handle).await;

            assert_eq!((held, released), (0, 1), "{SIBLING_HOLD_IGNORED}");
        });
    }

    #[test]
    fn a_session_that_works_is_not_held_for_a_siblings_restore() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let responses = hold_requests(&session);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();

            let held = handle.hold_for_sibling_restore().is_some();
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert!(!held, "{HELD_WHILE_WORKING}");
        });
    }

    /// The conversation a session saved, as a resume would restore it.
    fn saved_conversation(state_dir: &StateDir) -> Value {
        let saved = crate::load_stored_session(session_id(), state_dir).unwrap();
        let head = resolve_history_head(
            saved.messages(),
            saved.meta.history_head,
            saved.meta.pending_revert.is_some(),
        );
        let history =
            History::restored(active_history_items(saved.messages(), head).unwrap()).unwrap();
        serde_json::to_value(history.as_slice()).unwrap()
    }

    #[test]
    fn a_cancelled_compaction_keeps_the_conversation_and_ends_cancelled() {
        const KEPT: &str = "a cancelled compaction must leave the saved conversation as it was";
        const ENDED: &str = "a cancelled compaction must end its run as cancelled";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let before = {
                let _turn = handle.mode_route.turn.lock().await;
                saved_conversation(&session.state_dir)
            };
            let (_unanswered, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            session.started.drain();

            handle.queue.compact(None, None).unwrap();
            session.started.recv_async().await.unwrap();
            handle.cancel_run(CancelTarget::Current);
            let reason = loop {
                match handle.event_rx.recv_async().await.unwrap().event {
                    AgentEvent::Done { reason, .. } => break reason,
                    AgentEvent::Error { message } => panic!("{ENDED}: {message}"),
                    _ => {}
                }
            };
            let after = {
                let _turn = handle.mode_route.turn.lock().await;
                saved_conversation(&session.state_dir)
            };
            shutdown_interactive(handle).await;

            assert_eq!(reason, DoneReason::Cancelled, "{ENDED}");
            assert_eq!(after, before, "{KEPT}");
        });
    }

    async fn run_ended(events: &NativeSubscription) -> DoneReason {
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            match envelope.event {
                AgentEvent::Done { reason, .. } if envelope.subagent.is_none() => return reason,
                AgentEvent::Error { message } => panic!("turn failed: {message}"),
                _ => {}
            }
        }
    }

    /// Returns once the mode change `set_mode` left pending was adopted.
    async fn adopted(handle: &InteractiveHandle) {
        while handle.mode_route.adoption().is_some() {
            smol::future::yield_now().await;
        }
        drop(handle.mode_route.turn.lock().await);
    }

    /// Holds the session between admitting `prompt` as run `run_id` and
    /// starting it, until the returned guard drops.
    async fn admitted<'a>(
        handle: &'a InteractiveHandle,
        text: &str,
        run_id: u64,
    ) -> AsyncMutexGuard<'a, ()> {
        let turn = handle.mode_route.turn.lock().await;
        handle.queue.prompt(prompt(text)).unwrap();
        while handle.cancels.current() != Some(run_id) {
            smol::future::yield_now().await;
        }
        turn
    }

    /// A cancel that names the run that just ended, landing after the next
    /// prompt was taken but before its run started, is stale and leaves that
    /// run alone; one for the current run stops it before it starts.
    #[test_case(CancelTarget::Run(FIRST_RUN), CancelOutcome::Stale { current: Some(FIRST_RUN + 1) }, DoneReason::EndTurn; "stale")]
    #[test_case(CancelTarget::Current, CancelOutcome::Cancelled { run_id: FIRST_RUN + 1 }, DoneReason::Cancelled; "current")]
    fn a_cancel_in_the_admission_window_reaches_only_the_run_it_names(
        target: CancelTarget,
        outcome: CancelOutcome,
        ended: DoneReason,
    ) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);

            let admission = admitted(&handle, SECOND_PROMPT, FIRST_RUN + 1).await;
            assert_eq!(handle.cancel_run(target), outcome);
            drop(admission);

            assert_eq!(run_ended(&handle.event_rx).await, ended);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_cancel_for_a_run_not_started_yet_cancels_it_when_it_starts() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);

            assert_eq!(
                handle.cancel_run(CancelTarget::Run(FIRST_RUN + 1)),
                CancelOutcome::Cancelled {
                    run_id: FIRST_RUN + 1
                }
            );
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();

            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::Cancelled);
            shutdown_interactive(handle).await;
        });
    }

    fn rate_limited() -> AgentError {
        AgentError::Api {
            status: RATE_LIMITED,
            message: RATE_LIMIT_BODY.into(),
            retry_after: Some(LONG_BACKOFF),
        }
    }

    async fn retry_announced(events: &NativeSubscription) {
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            if matches!(envelope.event, AgentEvent::Retry { .. }) {
                return;
            }
        }
    }

    /// The backoff outlasts the test runner, so reaching the second request
    /// at all is the proof the command cut it short.
    #[test_case(|reply| SessionCommand::Run { command: AgentCommand::RetryNow, reply }, false; "retry_now")]
    #[test_case(|reply| SessionCommand::Conversation { task_id: None, command: LiveCommand::RetryNow, reply }, false; "conversation_retry_now")]
    #[test_case(|reply| SessionCommand::Conversation { task_id: None, command: LiveCommand::Switch(Box::new(SettingsChange::thinking(ThinkingConfig::Off))), reply }, true; "live_switch")]
    fn a_waiting_retry_goes_at_once_when_the_conversation_is_steered(
        steer: fn(ControlReply<()>) -> SessionCommand,
        switch: bool,
    ) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            session.provider.errors.lock().unwrap().push(rate_limited());
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            retry_announced(&handle.event_rx).await;

            let (reply, response) = ControlReply::channel();
            handle.request(steer(reply).into()).unwrap();
            response.try_recv().unwrap().unwrap();

            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            assert_eq!(session.provider.requests.lock().unwrap().len(), 2);
            let applied = handle.cancels.control().live.take_applied();
            assert_eq!(
                applied.and_then(|change| change.thinking),
                switch.then_some(ThinkingConfig::Off)
            );
            shutdown_interactive(handle).await;
        });
    }

    /// A mode change while a run runs lets it finish in the mode it started
    /// in, and the next run starts in the new one.
    #[test]
    fn a_mode_change_mid_run_applies_at_the_next_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let before = handle.permissions.mode();

            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();

            assert_eq!(
                handle.permissions.mode(),
                before,
                "{MODE_WAITS_FOR_THE_RUN}"
            );
            responses.send(text_answer()).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            responses.send(text_answer()).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            assert_eq!(handle.permissions.mode(), PermissionMode::Ask);
            let planned: Vec<bool> = session
                .provider
                .requests
                .lock()
                .unwrap()
                .iter()
                .map(|request| {
                    request
                        .iter()
                        .filter_map(Message::first_text_content)
                        .any(|text| text.contains(crate::prompt::PLAN_MODE_MARKER))
                })
                .collect();
            assert_eq!(planned, [false, true]);
            shutdown_interactive(handle).await;
        });
    }

    async fn command<T: Send + 'static>(
        handle: &InteractiveHandle,
        command: impl FnOnce(ControlReply<T>) -> SessionCommand,
    ) -> Result<T, ControlError> {
        let (reply, response) = ControlReply::channel();
        let control: &dyn SessionControl = handle;
        control.request(command(reply).into()).unwrap();
        response.recv_async().await.unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_selected_mode_keeps_one_plan_across_switches() {
        const LOCAL_PLAN: &str = "a local session plans in a file";
        const PLAN_KEPT: &str = "a return to plan mode revises the same plan";
        const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            std::fs::set_permissions(
                session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            let handle = session.spawn(false).await;
            let select = |mode| {
                command(&handle, move |reply| SessionCommand::SetMode {
                    mode,
                    reply,
                })
            };

            let planned = select(StoredMode::Plan).await.unwrap();
            let AgentMode::Plan(plan) = &planned else {
                panic!("{LOCAL_PLAN}");
            };
            assert!(plan.starts_with(handle.state_dir.persistent_path()));
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            assert_eq!(select(StoredMode::Build).await.unwrap(), AgentMode::Build);

            assert_eq!(
                select(StoredMode::Plan).await.unwrap(),
                planned,
                "{PLAN_KEPT}"
            );
            assert!(
                session.provider.requests.lock().unwrap()[0]
                    .iter()
                    .filter_map(Message::first_text_content)
                    .any(|text| text.contains(crate::prompt::PLAN_MODE_MARKER))
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn selected_thinking_reaches_the_next_prompt() {
        const SELECTED: &str = "high";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn(false).await;

            let thinking = command(&handle, |reply| SessionCommand::SetThinking {
                thinking: SELECTED.into(),
                reply,
            })
            .await
            .unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);

            assert_eq!(thinking.to_string(), SELECTED);
            let systems = session.provider.systems.lock().unwrap().clone();
            let asked: Vec<ThinkingConfig> = systems
                .iter()
                .zip(session.provider.thinking.lock().unwrap().iter())
                .filter(|(system, _)| *system != crate::prompt::TITLE_SYSTEM)
                .map(|(_, thinking)| thinking.clone())
                .collect();
            assert_eq!(asked, [thinking]);
            shutdown_interactive(handle).await;
        });
    }

    /// The thinking a client such as ACP selects after its last prompt reaches the run a wake
    /// starts, as it reaches the client's next prompt.
    #[test]
    fn selected_thinking_reaches_the_next_run_nobody_prompted() {
        const SELECTED: &str = "high";
        const SELECTION_UNAPPLIED: &str = "a woken run thinks as the session last selected";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;

            let thinking = command(&handle, |reply| SessionCommand::SetThinking {
                thinking: SELECTED.into(),
                reply,
            })
            .await
            .unwrap();
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [false, true], "{SELECTION_UNAPPLIED}");
            let systems = session.provider.systems.lock().unwrap().clone();
            let asked: Vec<ThinkingConfig> = systems
                .iter()
                .zip(session.provider.thinking.lock().unwrap().iter())
                .filter(|(system, _)| *system != crate::prompt::TITLE_SYSTEM)
                .map(|(_, thinking)| thinking.clone())
                .collect();
            assert_eq!(
                asked,
                [ThinkingConfig::Off, thinking],
                "{SELECTION_UNAPPLIED}"
            );
        });
    }

    const PICKED_SPEC: &str = "anthropic/claude-picked";
    const RECENT_NEVER_KEPT: &str =
        "a model picked through the session must join the recent models";
    const RECENT_POLL: Duration = Duration::from_millis(10);

    #[test]
    fn a_picked_model_joins_the_recent_models() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;

            command(&handle, |reply| SessionCommand::SetModel {
                spec: PICKED_SPEC.into(),
                reply,
            })
            .await
            .unwrap();

            within(RECENT_NEVER_KEPT, async {
                while !caudra_storage::model::read_recents(&session.state_dir)
                    .iter()
                    .any(|spec| spec == PICKED_SPEC)
                {
                    Timer::after(RECENT_POLL).await;
                }
            })
            .await;
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_prompted_run_takes_a_picked_model_at_its_next_request() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();

            command(&handle, |reply| SessionCommand::SetModel {
                spec: PICKED_SPEC.into(),
                reply,
            })
            .await
            .unwrap();

            assert!(handle.cancels.control().live.is_pending());
            respond.send(text_answer()).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_compaction_before_any_prompt_leaves_the_selected_reasoning_in_force() {
        const SELECTED: &str = "high";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            session.history = vec![Message::user(PROMPT.into())];
            let handle = session.spawn(false).await;

            let thinking = command(&handle, |reply| SessionCommand::SetThinking {
                thinking: SELECTED.into(),
                reply,
            })
            .await
            .unwrap();
            handle.queue.compact(None, None).unwrap();
            wait_for_turn(&handle.event_rx).await;

            assert_eq!(handle.btw_prompt.load().opts.thinking, thinking);
            shutdown_interactive(handle).await;
        });
    }

    const STATE_FOLLOWED: &str = "each controller must see every change another one made, once, and an attach must start from them";
    const CLIENT_STATE_KEPT: &str =
        "a controller's saved draft and unsent work must survive later saves and a reload";

    /// The state changes `events` delivered, up to and including the title `last`.
    async fn state_changes(events: &NativeSubscription, last: &str) -> Vec<SessionStateChange> {
        let mut changes = Vec::new();
        loop {
            if let AgentEvent::SessionState(change) =
                events.recv_async().await.expect(EVENTS_CLOSED).event
            {
                let done = matches!(&*change, SessionStateChange::Title { title } if title == last);
                changes.push(*change);
                if done {
                    return changes;
                }
            }
        }
    }

    #[test]
    fn every_controller_sees_each_state_change_once_and_an_attach_starts_from_them() {
        const SELECTED: &str = "high";
        const TITLE: &str = "named by another controller";
        const LAST_TITLE: &str = "the last change";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn(false).await;
            let controllers = [handle.events.subscribe(), handle.events.subscribe()];
            let set_thinking = || {
                command(&handle, |reply| SessionCommand::SetThinking {
                    thinking: SELECTED.into(),
                    reply,
                })
            };
            let set_title = |title: &'static str| {
                command(&handle, move |reply| SessionCommand::SetTitle {
                    title: title.into(),
                    reply,
                })
            };

            set_thinking().await.unwrap();
            set_thinking().await.unwrap();
            handle
                .set_mode(AgentMode::ReadOnly, PermissionMode::Ask)
                .await
                .unwrap();
            set_title(TITLE).await.unwrap();
            set_title(LAST_TITLE).await.unwrap();
            let mut seen = Vec::new();
            for controller in &controllers {
                seen.push(state_changes(controller, LAST_TITLE).await);
            }
            let attached = handle.events.subscribe().snapshot;
            shutdown_interactive(handle).await;

            assert_eq!(seen[0], seen[1], "{STATE_FOLLOWED}");
            let [
                SessionStateChange::Selection(thinking),
                SessionStateChange::Selection(mode),
                SessionStateChange::PermissionMode { mode: permission },
                SessionStateChange::Title { title },
                SessionStateChange::Title { .. },
            ] = seen[0].as_slice()
            else {
                panic!("{STATE_FOLLOWED}: {:?}", seen[0]);
            };
            assert_eq!(thinking.mode, None, "{STATE_FOLLOWED}");
            assert_eq!(
                thinking.thinking.as_deref(),
                Some(SELECTED),
                "{STATE_FOLLOWED}"
            );
            assert_eq!(mode.mode, Some(SelectedMode::ReadOnly), "{STATE_FOLLOWED}");
            assert_eq!(*permission, PermissionMode::Ask, "{STATE_FOLLOWED}");
            assert_eq!(title, TITLE, "{STATE_FOLLOWED}");
            assert_eq!(&attached.state.selection, mode, "{STATE_FOLLOWED}");
            assert_eq!(
                attached.state.permission_mode,
                Some(PermissionMode::Ask),
                "{STATE_FOLLOWED}"
            );
            assert_eq!(
                attached.state.title.as_deref(),
                Some(LAST_TITLE),
                "{STATE_FOLLOWED}"
            );
            assert_eq!(attached.cwd, Some(session.project), "{STATE_FOLLOWED}");
        });
    }

    #[test]
    fn a_title_is_named_and_stored_with_its_whitespace_collapsed() {
        const TITLE: &str = "named by a controller";
        const TITLE_COLLAPSED: &str =
            "a title must be named and stored with its whitespace collapsed, as the TUI names it";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let controller = handle.events.subscribe();
            let padded = format!(
                "{}{}",
                TITLE.replace(' ', "\n\t "),
                " ".repeat(MAX_TITLE_BYTES)
            );

            command(&handle, |reply| SessionCommand::SetTitle {
                title: padded,
                reply,
            })
            .await
            .unwrap();
            state_changes(&controller, TITLE).await;
            shutdown_interactive(handle).await;

            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.title, TITLE, "{TITLE_COLLAPSED}");
        });
    }

    #[test]
    fn a_saved_client_state_survives_later_saves_and_a_reload() {
        const DRAFT: &str = "half a thought";
        const TASK: &str = "task-1";
        const STEER: &str = "look at the tests first";
        const RECOVERED: &str = "a prompt the runtime let go of";
        const HELD: &str = "a prompt the client holds back";
        const TITLE: &str = "saved again after the client state";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let state = ClientState {
                draft: Some(DRAFT.into()),
                draft_images: Vec::new(),
                draft_pastes: vec![StoredPasteRange {
                    start: 0,
                    end: DRAFT.len(),
                }],
                unsent_steers: HashMap::from([(
                    TASK.to_owned(),
                    vec![StoredQueuedDraft {
                        text: STEER.into(),
                        paste_ranges: Vec::new(),
                    }],
                )]),
                recovered_queue: Some(RecoveredQueue {
                    prompts: vec![StoredQueuedPrompt {
                        text: RECOVERED.into(),
                        mode: None,
                        images: Vec::new(),
                        paste_ranges: Vec::new(),
                    }],
                    admissions: vec![StoredPromptAdmission::Steer],
                    together: true,
                }),
                mode: Some(StoredMode::Plan),
                held: vec![StoredQueuedPrompt {
                    text: HELD.into(),
                    mode: None,
                    images: Vec::new(),
                    paste_ranges: Vec::new(),
                }],
            };

            command(&handle, |reply| SessionCommand::SetMode {
                mode: StoredMode::Build,
                reply,
            })
            .await
            .unwrap();
            command(&handle, |reply| SessionCommand::SaveClientState {
                state: Box::new(state.clone()),
                reply,
            })
            .await
            .unwrap();
            command(&handle, |reply| SessionCommand::SetTitle {
                title: TITLE.into(),
                reply,
            })
            .await
            .unwrap();
            shutdown_interactive(handle).await;

            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            let mut expected = meta.clone();
            state.apply(&mut expected);
            assert_eq!(meta, expected, "{CLIENT_STATE_KEPT}");
            assert_eq!(
                meta.input_draft.as_deref(),
                Some(DRAFT),
                "{CLIENT_STATE_KEPT}"
            );
            assert_eq!(
                meta.queued_messages[0].text, RECOVERED,
                "{CLIENT_STATE_KEPT}"
            );
            assert_eq!(meta.mode, Some(StoredMode::Plan), "{CLIENT_STATE_KEPT}");
            assert_eq!(
                meta.held_queued_messages[0].text, HELD,
                "{CLIENT_STATE_KEPT}"
            );
        });
    }

    #[test]
    fn a_selection_the_session_cannot_run_is_refused() {
        const UNKNOWN_SPEC: &str = "nowhere/no-such-model";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;

            let model = command(&handle, |reply| SessionCommand::SetModel {
                spec: UNKNOWN_SPEC.into(),
                reply,
            })
            .await;
            let fast = command(&handle, |reply| SessionCommand::SetFast {
                fast: true,
                reply,
            })
            .await;

            assert!(
                matches!(&model, Err(ControlError::Failed(error)) if error.starts_with(INVALID_MODEL)),
                "{:?}",
                model.map(|selected| selected.model.spec())
            );
            assert!(matches!(fast, Err(ControlError::Failed(error)) if error == FAST_UNSUPPORTED));
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn an_engaged_autopilot_pays_for_a_compaction() {
        const PAID: &str = "a compaction while autopilot is engaged must count toward its cost";
        /// USD per million tokens.
        const PRICE: f64 = 3.0;
        const SUMMARY_TOKENS: u32 = 1_000;
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.pricing = ModelPricing {
                input: PRICE,
                output: PRICE,
                ..ModelPricing::default()
            };
            session.history = vec![Message::user(PROMPT.into())];
            let handle = session
                .spawn_with(false, None, false, None, Some(autopilot_params()))
                .await;
            let autopilot = handle.autopilot.clone().unwrap();
            autopilot.engage(false, None);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let mut summary = text_answer();
            summary.usage = TokenUsage {
                input: SUMMARY_TOKENS,
                output: SUMMARY_TOKENS,
                ..TokenUsage::default()
            };
            let billed = session.model.billed_cost(&summary.usage, false);
            responses.send(summary).unwrap();

            handle.queue.compact(None, None).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            assert!(billed.is_some_and(|cost| cost > 0.0));
            assert_eq!(
                autopilot.stored().map(|stored| stored.cost_usd),
                billed,
                "{PAID}"
            );
        });
    }

    #[test_case(true; "interrupt_then_explicit_resume")]
    #[test_case(false; "plan_mode_then_explicit_start")]
    fn explicit_workflow_controls_rearm_without_model_requests_rearming(resume: bool) {
        const PLAN_FILE: &str = "plan.md";
        smol::block_on(async {
            let session = WorkflowSession::new(true);
            let handle = session.spawn_session(true, None, true).await;
            let workflow = &handle.workflow().unwrap();
            let run = trust_and_start(workflow).await;
            session.started.recv_async().await.unwrap();
            let request = || {
                if resume {
                    WorkflowRequest::Resume {
                        run_id: run.run_id.clone(),
                        agent_budget: None,
                    }
                } else {
                    WorkflowRequest::Start(caudra_workflow::LaunchRequest {
                        name: WORKFLOW_NAME.into(),
                        args: serde_json::json!({}),
                        agent_budget: None,
                    })
                }
            };
            let superseded = handle.workflow_control(request());
            if resume {
                handle.interrupt().await.unwrap();
            } else {
                handle
                    .set_mode(
                        AgentMode::Plan(session.project.join(PLAN_FILE)),
                        PermissionMode::Ask,
                    )
                    .await
                    .unwrap();
            }
            assert_eq!(workflow.active_count(), 0);
            assert!(workflow.request(request()).await.is_err());
            assert!(
                handle
                    .background
                    .as_ref()
                    .unwrap()
                    .workflow_admission()
                    .await
                    .is_err()
            );
            assert!(
                matches!(superseded.await, Err(WorkflowError::Internal(message)) if message == STALE_WORKFLOW_CONTROL)
            );
            handle.workflow_control(request()).await.unwrap();
            session.started.recv_async().await.unwrap();
            assert_eq!(workflow.active_count(), 1);
            if !resume {
                let requests = session.provider.requests.lock().unwrap();
                assert!(
                    requests
                        .last()
                        .unwrap()
                        .iter()
                        .filter_map(Message::first_text_content)
                        .any(|text| text.contains(crate::prompt::TASK_PLAN_CONTRACT))
                );
            }
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn waiting_explicit_workflow_start_does_not_block_interrupt_or_rearm_after_it() {
        smol::block_on(async {
            let session = WorkflowSession::new(true);
            let handle = session.spawn_session(true, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let mut waiting = Box::pin(handle.workflow_control(WorkflowRequest::Start(
                caudra_workflow::LaunchRequest {
                    name: WORKFLOW_NAME.into(),
                    args: serde_json::json!({}),
                    agent_budget: None,
                },
            )));
            assert!(
                futures_lite::future::poll_once(&mut waiting)
                    .await
                    .is_none()
            );
            let waiting = smol::spawn(waiting);
            handle.interrupt().await.unwrap();
            assert!(
                matches!(waiting.await, Err(WorkflowError::Internal(message)) if message == STALE_WORKFLOW_CONTROL)
            );
            assert!(
                handle
                    .background
                    .as_ref()
                    .unwrap()
                    .workflow_admission()
                    .await
                    .is_err()
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test_case(false, PermissionLifetime::Once; "acp_once")]
    #[test_case(false, PermissionLifetime::Conversation; "acp_conversation")]
    #[test_case(true, PermissionLifetime::Conversation; "headless_conversation")]
    fn interactive_permission_approval_and_revocation_survive_restart(
        workflows: bool,
        lifetime: PermissionLifetime,
    ) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(workflows).await;
            handle
                .permissions
                .set_session_mode(Some(PermissionMode::Ask));
            let initial = handle
                .permissions
                .conversation_permission_snapshot()
                .unwrap();
            assert!(initial.revision.row_present);
            let database = SessionDatabase::open_read_only(&session.state_dir).unwrap();
            let version = database.write_version(session_id()).unwrap();
            let pending = pending_permission(&handle.permissions).await;
            let reusable = lifetime == PermissionLifetime::Conversation;
            assert!(handle.permissions.answer(
                PERMISSION_REQUEST_ID,
                if reusable {
                    PermissionAnswer::AllowSession
                } else {
                    PermissionAnswer::AllowOnce
                },
            ));
            pending.await.unwrap();
            let approved = handle
                .permissions
                .conversation_permission_snapshot()
                .unwrap();
            assert_eq!(approved.records.len(), usize::from(reusable));
            assert_eq!(database.write_version(session_id()).unwrap(), version);
            assert_eq!(
                database
                    .permission_snapshot(initial.revision.owner)
                    .unwrap(),
                approved,
            );
            let (events, _rx) = flume::unbounded();
            let events = EventSender::new(events, 0);
            assert_eq!(
                enforce_test_permission(&handle.permissions, None, &events)
                    .await
                    .is_ok(),
                reusable,
            );
            shutdown_interactive(handle).await;
            let stored: StoredSession = database.load(session_id()).unwrap();
            assert_eq!(stored.meta.structured_permission_rules, approved.records);
            assert_eq!(
                stored.meta.permission_generation,
                approved.revision.generation
            );

            let handle = session.spawn(workflows).await;
            assert!(!handle.permissions.is_yolo());
            assert_eq!(
                handle.permissions.conversation_permission_snapshot(),
                Some(approved.clone())
            );
            assert_eq!(
                enforce_test_permission(&handle.permissions, None, &events)
                    .await
                    .is_ok(),
                reusable,
            );
            if let Some(record) = approved.records.first() {
                assert_eq!(
                    handle
                        .permissions
                        .revoke_structured_rule(&record.id)
                        .unwrap(),
                    Some(RevokedRuleScope::Conversation),
                );
            }
            let revoked = handle
                .permissions
                .conversation_permission_snapshot()
                .unwrap();
            assert!(!revoked.records.iter().any(PermissionRuleRecord::is_active));
            let stored: StoredSession = database.load(session_id()).unwrap();
            assert_eq!(stored.meta.structured_permission_rules, revoked.records);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;
            let stored: StoredSession = database.load(session_id()).unwrap();
            assert_eq!(stored.meta.structured_permission_rules, revoked.records);
            assert_eq!(
                stored.meta.permission_generation,
                revoked.revision.generation
            );

            let handle = session.spawn(workflows).await;
            assert_eq!(
                handle.permissions.conversation_permission_snapshot(),
                Some(revoked)
            );
            assert!(
                enforce_test_permission(&handle.permissions, None, &events)
                    .await
                    .is_err()
            );
            shutdown_interactive(handle).await;
        });
    }

    /// Trusts the project script by the digest the catalog reports, as an SDK
    /// client would, and starts it.
    async fn trust_and_start(workflow: &WorkflowHandle) -> RunSnapshot {
        let Ok(WorkflowResponse::Catalog(catalog)) = workflow.request(WorkflowRequest::List).await
        else {
            panic!("expected the catalog");
        };
        let digest = catalog
            .entries
            .iter()
            .find(|entry| entry.name == WORKFLOW_NAME)
            .expect("the project workflow is listed")
            .digest
            .clone();
        workflow
            .request(WorkflowRequest::Trust {
                name: WORKFLOW_NAME.into(),
                digest,
            })
            .await
            .unwrap();
        match workflow
            .request(WorkflowRequest::Start(caudra_workflow::LaunchRequest {
                name: WORKFLOW_NAME.into(),
                args: serde_json::json!({}),
                agent_budget: None,
            }))
            .await
        {
            Ok(WorkflowResponse::Started(run)) => *run,
            other => panic!("expected a started run, got {other:?}"),
        }
    }

    async fn wait_for_run(events: &NativeSubscription, run_id: &str, status: RunStatus) {
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            if let AgentEvent::Workflow(event) = &envelope.event
                && let WorkflowEvent::Snapshot(snapshot) = event.as_ref()
                && snapshot.run_id == run_id
            {
                if snapshot.status == status {
                    return;
                }
                assert!(
                    !snapshot.status.is_terminal(),
                    "unexpected workflow outcome: {snapshot:?}"
                );
            }
        }
    }

    async fn wait_for_task_injection(events: &NativeSubscription) -> (String, TaskEventOrigin) {
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            match envelope.event {
                AgentEvent::Injected {
                    text,
                    task_event: Some(origin),
                    ..
                } => return (text, origin),
                AgentEvent::Done { .. } if envelope.subagent.is_none() => {
                    panic!("{TASK_INJECTION_MISSING}")
                }
                AgentEvent::Error { message } => panic!("turn failed: {message}"),
                _ => {}
            }
        }
    }

    #[cfg(unix)]
    async fn tool_done(events: &NativeSubscription, call: &str) -> ToolDoneEvent {
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            match envelope.event {
                AgentEvent::ToolDone(done) if done.id == call => return *done,
                AgentEvent::Error { message } => panic!("turn failed: {message}"),
                _ => {}
            }
        }
    }

    async fn wait_for_turn(events: &NativeSubscription) {
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            match &envelope.event {
                AgentEvent::Done { .. } if envelope.subagent.is_none() => return,
                AgentEvent::Error { message } => panic!("turn failed: {message}"),
                _ => {}
            }
        }
    }

    /// A rewind the loop answers once no run is going and nothing it may claim waits: one
    /// refused as busy waits out the run and asks again.
    async fn rewind_when_settled(handle: &InteractiveHandle) -> Result<BeforePrompt, RewindError> {
        loop {
            match handle.rewind(None).await {
                Err(RewindError::Busy) => wait_for_turn(&handle.event_rx).await,
                answered => return answered,
            }
        }
    }

    fn prompt(message: &str) -> AgentInput {
        AgentInput {
            message: message.into(),
            mode: AgentMode::Build,
            plan: None,
            images: Vec::new(),
            documents: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: Vec::new(),
            thinking: crate::ThinkingConfig::default(),
            fast: false,
            prompt: None,
            resume: false,
            message_id: None,
        }
    }

    #[test_case(true ; "named")]
    #[test_case(false ; "the_last_one")]
    fn a_rewind_leaves_the_prompt_and_what_followed_out_of_the_next_turn(named: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let rewound = CaudraId::generate();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let second = AgentInput {
                message_id: Some(rewound),
                ..prompt(SECOND_PROMPT)
            };
            handle.queue.prompt(second).unwrap();
            wait_for_turn(&handle.event_rx).await;

            let before = handle.rewind(named.then_some(rewound)).await.unwrap();
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;

            assert_eq!(before.message, rewound);
            assert_eq!(before.text, SECOND_PROMPT);
            let requests = session.provider.requests.lock().unwrap();
            let said: Vec<_> = requests
                .last()
                .unwrap()
                .iter()
                .filter_map(Message::first_text_content)
                .collect();
            assert!(said.contains(&PROMPT), "{said:?}");
            assert!(said.contains(&RETRIED_PROMPT), "{said:?}");
            assert!(!said.contains(&SECOND_PROMPT), "{said:?}");
        });
    }

    #[test_case(false; "last_prompt")]
    #[test_case(true; "named_prompt")]
    fn session_control_rewind_delegates_to_existing_persisted_rewind(named: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let message = CaudraId::generate();
            handle
                .queue
                .prompt(AgentInput {
                    message_id: Some(message),
                    ..prompt(PROMPT)
                })
                .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let (reply, response) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::Rewind {
                        message: named.then_some(message),
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            let result = within(NO_CONTROL_REPLY, response.recv_async())
                .await
                .unwrap()
                .unwrap();
            let RestoreOutcome::Rewound(before) = result else {
                panic!("expected rewound prompt");
            };
            assert_eq!(before.message, message);
            assert_eq!(before.text, PROMPT);
            handle.queue.prompt(prompt(RETRIED_PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let requests = session.provider.requests.lock().unwrap();
            let said: Vec<_> = requests
                .last()
                .unwrap()
                .iter()
                .filter_map(Message::first_text_content)
                .collect();
            assert!(!said.contains(&PROMPT), "{said:?}");
            assert!(said.contains(&RETRIED_PROMPT), "{said:?}");
        });
    }

    #[test]
    fn a_rewind_to_no_prompt_of_the_conversation_is_refused() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let unknown = CaudraId::generate();

            let refused = handle.rewind(Some(unknown)).await;

            assert!(
                matches!(refused, Err(RewindError::UnknownPrompt(id)) if id == unknown),
                "{refused:?}"
            );
        });
    }

    #[test]
    fn a_rewind_to_the_last_prompt_of_an_unprompted_conversation_is_refused() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;

            let refused = handle.rewind(None).await;

            assert!(matches!(refused, Err(RewindError::NoPrompt)), "{refused:?}");
        });
    }

    async fn transition(
        handle: &InteractiveHandle,
        transition: Transition,
    ) -> Result<TransitionReceipt, ControlError> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::Transition { transition, reply }.into())
            .unwrap();
        within(NO_CONTROL_REPLY, response.recv_async())
            .await
            .unwrap()
    }

    /// The run id the next main turn ends under.
    async fn turn_run_id(events: &NativeSubscription) -> u64 {
        loop {
            let envelope = events.recv_async().await.expect(EVENTS_CLOSED);
            match &envelope.event {
                AgentEvent::Done { .. } if envelope.subagent.is_none() => return envelope.run_id,
                AgentEvent::Error { message } => panic!("turn failed: {message}"),
                _ => {}
            }
        }
    }

    fn last_request_texts(session: &WorkflowSession) -> Vec<String> {
        let requests = session.provider.requests.lock().unwrap();
        requests
            .last()
            .unwrap()
            .iter()
            .filter_map(Message::first_text_content)
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_restore_takes_up_its_history_in_place_and_saves_it() {
        const RESTORED_GENERATION: u64 = 7;
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let first_run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;

            let receipt = transition(
                &handle,
                Transition::Restore {
                    history: Vec::new(),
                    rewrite_generation: RESTORED_GENERATION,
                    model: None,
                },
            )
            .await
            .unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            let next_run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;

            assert!(receipt.boundary_run_id > first_run);
            assert_eq!(next_run, receipt.boundary_run_id);
            assert_eq!(receipt.rewrite_generation, RESTORED_GENERATION);
            let said = last_request_texts(&session);
            assert!(!said.iter().any(|text| text == PROMPT), "{said:?}");
            assert!(said.iter().any(|text| text == SECOND_PROMPT), "{said:?}");
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.meta.rewrite_generation, RESTORED_GENERATION);
        });
    }

    #[test]
    fn a_profile_switch_saves_the_profile_and_builds_the_next_turn_from_it() {
        const PROFILE: &str = "review";
        const PROFILE_BODY: &str = "Review every change twice.";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let profile =
                SystemPromptProfile::builtin(PROFILE, CONTROL_LABEL, PROFILE_BODY.into(), PROFILE);

            let receipt = transition(
                &handle,
                Transition::Profile {
                    name: PROFILE.into(),
                    profile: Some(Arc::new(profile)),
                },
            )
            .await
            .unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            let next_run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;

            assert_eq!(next_run, receipt.boundary_run_id);
            let system = session.provider.systems.lock().unwrap().last().cloned();
            assert!(system.is_some_and(|system| system.contains(PROFILE_BODY)));
            let said = last_request_texts(&session);
            assert!(said.iter().any(|text| text == PROMPT), "{said:?}");
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.meta.system_prompt_profile.as_deref(), Some(PROFILE));
        });
    }

    #[test]
    fn a_local_cd_moves_the_session_its_instructions_and_its_workflows() {
        const INSTRUCTIONS: &str = "Instructions of the other root.";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(other.join("AGENTS.md"), INSTRUCTIONS).unwrap();
            let handle = session.spawn(true).await;
            let control: &dyn SessionControl = &handle;
            assert!(
                control
                    .capabilities()
                    .supports(&UnsupportedControl::LocalWorkspace)
            );

            let receipt = transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other.clone(),
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let next_run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;

            assert_eq!(next_run, receipt.boundary_run_id);
            let system = session.provider.systems.lock().unwrap().last().cloned();
            let said = last_request_texts(&session);
            assert!(
                system.is_some_and(|system| system.contains(INSTRUCTIONS))
                    || said.iter().any(|text| text.contains(INSTRUCTIONS)),
                "{said:?}"
            );
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.cwd, other.to_string_lossy());
            assert_eq!(handle.permissions.project_cwd(), other);
            let workflow = handle.workflow().expect(NO_RUNTIME);
            let Ok(WorkflowResponse::Catalog(catalog)) =
                workflow.request(WorkflowRequest::List).await
            else {
                panic!("expected the catalog");
            };
            assert!(
                catalog
                    .entries
                    .iter()
                    .all(|entry| entry.name != WORKFLOW_NAME),
                "the workflow runtime still reads the old root"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn workflow_model_route_updates_without_another_main_prompt() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(true).await;
            let workflow = handle.workflow().expect(NO_RUNTIME);
            let route = handle.model_route.as_ref().expect(NO_RUNTIME);
            let mut model = Model::from_spec(MODEL_SPEC).unwrap();
            model.id = UPDATED_MODEL_ID.into();
            route.install(Arc::clone(&session.provider) as Arc<dyn Provider>, model);

            let run = trust_and_start(&workflow).await;
            wait_for_run(&handle.event_rx, &run.run_id, RunStatus::Completed).await;
            session.started.try_recv().expect(AGENT_NEVER_STARTED);

            assert_eq!(session.provider.models(), vec![UPDATED_MODEL_ID]);
            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;
        });
    }

    #[test]
    fn interactive_policy_is_installed_before_dispatch_removed_and_failed_closed_on_refresh() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (workspace, service) =
                crate::remote_project_context::tests::AssetService::permission_fixture();
            let handle = session.spawn_in(false, Some(workspace)).await;
            let (events, _) = flume::unbounded();
            let events = EventSender::new(events, 0);
            let check = || async {
                handle
                    .permissions
                    .enforce(
                        &ToolKey::native("file_read"),
                        &crate::tools::PermissionScopes::single("opaque-file".into()),
                        &serde_json::json!({}),
                        &events,
                        None,
                        "initial-deny",
                        &CancelToken::none(),
                        None,
                    )
                    .await
            };
            assert!(check().await.is_err());
            assert!(session.provider.models().is_empty());
            service.remove_permissions();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            assert!(check().await.is_ok());
            let requests = session.provider.models().len();
            service.corrupt_permissions();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            loop {
                if let AgentEvent::Error { .. } = handle.event_rx.recv_async().await.unwrap().event
                {
                    break;
                }
            }
            assert_eq!(session.provider.models().len(), requests);
            assert!(check().await.is_err());
            service.remove_permissions();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            assert!(check().await.is_ok());
            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;
        });
    }

    #[test_case(false, false; "refreshes_and_persists_while_idle")]
    #[test_case(true, false; "bad_remote_policy_keeps_original_history")]
    #[test_case(false, true; "active_children_block_remote_transition_and_are_cancelled")]
    fn manual_compaction_refreshes_remote_policy_without_another_prompt(corrupt: bool, busy: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (workspace, service) = AssetService::permission_fixture();
            let handle = session.spawn_in(false, Some(workspace)).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let before = {
                let _turn = handle.mode_route.turn.lock().await;
                crate::load_stored_session(session_id(), &session.state_dir).unwrap()
            };
            if corrupt {
                service.corrupt_permissions();
            } else {
                service.remove_permissions();
            }
            let (trigger, cancelled) = CancelToken::new();
            let child = busy.then(|| {
                handle
                    .subagent_cancels
                    .insert(PERMISSION_REQUEST_ID.to_owned(), trigger)
            });
            let failed = corrupt || busy;
            handle.queue.compact(None, None).unwrap();
            if failed {
                loop {
                    match handle.event_rx.recv_async().await.unwrap().event {
                        AgentEvent::Error { .. } => break,
                        AgentEvent::Done { .. } => {
                            panic!("unsafe remote refresh completed compaction")
                        }
                        _ => {}
                    }
                }
            } else {
                wait_for_turn(&handle.event_rx).await;
            }
            let _turn = handle.mode_route.turn.lock().await;
            let saved = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            let restore = |session: &StoredSession| {
                let head = resolve_history_head(
                    session.messages(),
                    session.meta.history_head,
                    session.meta.pending_revert.is_some(),
                );
                History::restored(active_history_items(session.messages(), head).unwrap()).unwrap()
            };
            let saved = restore(&saved);
            let before = restore(&before);
            if failed {
                assert_eq!(
                    serde_json::to_value(saved.as_slice()).unwrap(),
                    serde_json::to_value(before.as_slice()).unwrap(),
                );
            } else {
                assert!(
                    saved
                        .active_items()
                        .iter()
                        .any(|item| item.supersedes.is_some())
                );
                assert!(saved.as_slice().iter().any(|message| {
                    message.user_text().is_some_and(|text| {
                        text.contains(crate::prompt::ENVIRONMENT_MARKER)
                            && text.contains(REMOTE_PLATFORM)
                    })
                }));
            }
            let (events, _) = flume::unbounded();
            let allowed = handle
                .permissions
                .enforce(
                    &ToolKey::native("file_read"),
                    &PermissionScopes::single("opaque-file".into()),
                    &serde_json::json!({}),
                    &EventSender::new(events, 0),
                    None,
                    PERMISSION_REQUEST_ID,
                    &CancelToken::none(),
                    None,
                )
                .await;
            assert_eq!(allowed.is_err(), failed);
            if let Some(slot) = child {
                assert!(cancelled.is_cancelled());
                handle
                    .subagent_cancels
                    .retire(&PERMISSION_REQUEST_ID.to_owned(), slot);
            }
            drop(_turn);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn remote_cd_rebuilds_subsequent_workflow_agents_and_persists_logical_cursor() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (workspace, service) =
                crate::stored_session::tests::remote_workspace("workflow-cd", WORKFLOW_SOURCE);
            let handle = session.spawn_in(true, Some(workspace)).await;
            let workflow = handle.workflow().unwrap();
            let transition = workflow.suspend().await.unwrap();
            assert!(workflow.suspend().await.is_err());
            assert!(
                workflow
                    .request(WorkflowRequest::Start(caudra_workflow::LaunchRequest {
                        name: WORKFLOW_NAME.into(),
                        args: serde_json::json!({}),
                        agent_budget: None,
                    }))
                    .await
                    .is_err()
            );
            drop(transition);
            assert_eq!(
                handle.change_remote_directory("nested").await.unwrap(),
                "nested"
            );
            let run = trust_and_start(&workflow).await;
            wait_for_run(&handle.event_rx, &run.run_id, RunStatus::Completed).await;
            // The directory reaches an agent as an announcement now, not as
            // part of the prompt it caches.
            let announced = format!("{:?}", session.provider.requests.lock().unwrap());
            assert!(announced.contains("nested"), "{announced}");
            let loaded = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            assert_eq!(loaded.cwd, "nested");
            assert_eq!(
                loaded.workspace_binding().unwrap().cursor(),
                Some(handle.remote_workspace_session().unwrap().cursor())
            );
            service
                .revision
                .store(2, std::sync::atomic::Ordering::SeqCst);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let run = trust_and_start(&workflow).await;
            wait_for_run(&handle.event_rx, &run.run_id, RunStatus::Completed).await;
            assert_eq!(handle.remote_cwd().as_deref(), Some("nested"));
            assert!(
                session
                    .provider
                    .requests
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .iter()
                    .filter_map(Message::first_text_content)
                    .any(|text| text.contains("nested"))
            );
            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;
        });
    }

    #[test]
    fn remote_cd_persistence_conflict_keeps_the_previous_cursor() {
        const PERSISTENCE_ERROR: &str = "cd: remote workspace cursor could not be persisted";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (workspace, _) =
                crate::stored_session::tests::remote_workspace("cd-persistence", "");
            let handle = session.spawn_in(false, Some(workspace)).await;
            let before = handle.remote_workspace_session().unwrap();
            let mut competing =
                crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            competing.set_title("competing writer".into());
            competing.save(&session.state_dir).unwrap();

            assert_eq!(
                handle.change_remote_directory("nested").await.unwrap_err(),
                PERSISTENCE_ERROR
            );
            assert_eq!(handle.remote_cwd().as_deref(), Some("."));
            assert_eq!(
                handle.remote_workspace_session().unwrap().cursor(),
                before.cursor()
            );
            let stored = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            assert_eq!(stored.cwd, ".");
            assert!(session.provider.models().is_empty());
            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;
        });
    }

    #[test]
    fn active_remote_workflow_blocks_cwd_and_authoritative_revision_changes() {
        smol::block_on(async {
            let session = WorkflowSession::new(true);
            let (workspace, service) =
                crate::stored_session::tests::remote_workspace("workflow-busy", WORKFLOW_SOURCE);
            let handle = session.spawn_in(true, Some(workspace)).await;
            let workflow = handle.workflow().unwrap();
            trust_and_start(&workflow).await;
            session.started.recv_async().await.unwrap();
            assert!(handle.change_remote_directory("nested").await.is_err());
            assert_eq!(handle.remote_cwd().as_deref(), Some("."));
            service
                .revision
                .store(2, std::sync::atomic::Ordering::SeqCst);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            loop {
                let envelope = handle.event_rx.recv_async().await.unwrap();
                if let AgentEvent::Error { message } = envelope.event {
                    assert!(message.contains("quiescent"), "{message}");
                    break;
                }
            }
            assert_eq!(session.provider.models().len(), 1);
            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;
        });
    }

    #[test]
    fn a_finished_run_is_reported_in_the_next_prompt_once_and_acknowledged() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(true).await;
            let workflow = handle.workflow().expect(NO_RUNTIME);
            let run = trust_and_start(&workflow).await;
            wait_for_run(&handle.event_rx, &run.run_id, RunStatus::Completed).await;
            assert_eq!(workflow.pending_completions(), 1);

            let read_only_claim = completion_messages(&workflow).await.unwrap();
            assert_eq!(
                read_only_claim[0].workflow_event,
                Some(WorkflowEventOrigin {
                    run_id: run.run_id.clone(),
                    revision: workflow.state().runs[0].revision
                })
            );
            assert_eq!(workflow.pending_completions(), 1);

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;

            let prompts = session.provider.user_prompts();
            let reported = format!("{COMPLETION_HEADING}\nReport: {ANSWER}");
            assert!(prompts.contains(&PROMPT.to_owned()), "got {prompts:?}");
            {
                let requests = session.provider.requests.lock().unwrap();
                assert!(
                    requests
                        .last()
                        .unwrap()
                        .iter()
                        .any(|message| message.is_observation()
                            && message.first_text_content() == Some(reported.as_str()))
                );
            }
            assert!(
                prompts.contains(&SECOND_PROMPT.to_owned()),
                "{REPORTED_ONCE}: got {prompts:?}"
            );
            assert_eq!(workflow.pending_completions(), 0);
            assert!(!workflow.state().runs[0].outbox_pending);

            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;
            assert_eq!(
                workflow.request(WorkflowRequest::List).await,
                Err(WorkflowError::Unavailable)
            );
        });
    }

    #[test_case(false; "acp_does_not_wake")]
    #[test_case(true; "sdk_wakes_without_task_events")]
    fn workflow_completion_after_parent_done_respects_background_capability(enabled: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(true, None, enabled).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            if enabled {
                assert!(!handle.run_rx.recv_async().await.unwrap().automatic);
            }
            let workflow = &handle.workflow().unwrap();
            let run = trust_and_start(workflow).await;
            wait_for_run(&handle.event_rx, &run.run_id, RunStatus::Completed).await;
            if enabled {
                wait_for_turn(&handle.event_rx).await;
                let automatic = handle.run_rx.recv_async().await.unwrap();
                assert!(automatic.automatic);
                assert!(automatic.task_event_ids.is_empty());
                assert_eq!(automatic.workflow_events.len(), 1);
                assert_eq!(automatic.workflow_events[0].run_id, run.run_id);
            } else {
                assert_eq!(workflow.pending_completions(), 1);
                assert_eq!(session.provider.requests.lock().unwrap().len(), 2);
                handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            {
                let _turn = handle.mode_route.turn.lock().await;
                assert_eq!(workflow.pending_completions(), 0);
                let requests = session.provider.requests.lock().unwrap();
                let report = requests
                    .last()
                    .unwrap()
                    .iter()
                    .find(|message| {
                        message
                            .workflow_event
                            .as_ref()
                            .is_some_and(|origin| origin.run_id == run.run_id)
                    })
                    .unwrap();
                assert!(report.is_observation());
                assert!(report.task_event.is_none());
            }
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn saved_workflow_receipt_prevents_reinjection_after_compaction_and_recovery() {
        const SUMMARY: &str = "Compacted workflow conversation";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(true).await;
            let workflow = &handle.workflow().unwrap();
            let run = trust_and_start(workflow).await;
            wait_for_run(&handle.event_rx, &run.run_id, RunStatus::Completed).await;
            let claims = completion_messages(workflow).await.unwrap();
            assert_eq!(claims.len(), 1);
            acknowledge_workflow_messages(workflow, &claims)
                .await
                .unwrap();
            assert_eq!(workflow.pending_completions(), 1);
            shutdown_interactive(handle).await;
            {
                let mut store = SessionStore::open_in(
                    session.state_dir.clone(),
                    session_id(),
                    &session.project.to_string_lossy(),
                    MODEL_SPEC,
                )
                .unwrap();
                let permissions = permission_manager();
                store
                    .record_turn(
                        &History::new(claims.clone()),
                        MODEL_SPEC.into(),
                        &permissions,
                    )
                    .unwrap();
                let compacted = History::new(vec![Message::observation(SUMMARY.into())]);
                store
                    .record_turn(&compacted, MODEL_SPEC.into(), &permissions)
                    .unwrap();
            }
            let handle = session.spawn(true).await;
            let workflow = &handle.workflow().unwrap();
            assert!(
                workflow
                    .received_completion(claims[0].workflow_event.clone().unwrap())
                    .await
                    .unwrap()
            );
            acknowledge_workflow_messages(workflow, &claims)
                .await
                .unwrap();
            assert!(completion_messages(workflow).await.unwrap().is_empty());
            assert_eq!(workflow.pending_completions(), 0);
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_report_undelivered_at_exit_reaches_the_restored_session_once() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(true).await;
            let run = trust_and_start(handle.workflow().as_ref().expect(NO_RUNTIME)).await;
            wait_for_run(&handle.event_rx, &run.run_id, RunStatus::Completed).await;
            shutdown_interactive(handle).await;

            let handle = session.spawn(true).await;
            let workflow = handle.workflow().expect(NO_RUNTIME);
            assert_eq!(workflow.pending_completions(), 1);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let reports = session
                .provider
                .requests
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .iter()
                .filter(|message| {
                    message
                        .workflow_event
                        .as_ref()
                        .is_some_and(|origin| origin.run_id == run.run_id)
                })
                .count();
            assert_eq!(reports, 1, "{REPORTED_ONCE}");
            assert_eq!(workflow.pending_completions(), 0);
            shutdown_interactive(handle).await;

            let handle = session.spawn(true).await;
            let workflow = handle.workflow().expect(NO_RUNTIME);
            assert_eq!(workflow.pending_completions(), 0, "{REPORTED_ONCE}");
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn client_eof_interrupts_an_active_run_before_the_session_closes() {
        smol::block_on(async {
            let session = WorkflowSession::new(true);
            let handle = session.spawn(true).await;
            let workflow = handle.workflow().expect(NO_RUNTIME);
            let run = trust_and_start(&workflow).await;
            session
                .started
                .recv_async()
                .await
                .expect(AGENT_NEVER_STARTED);
            assert_eq!(workflow.active_count(), 1);

            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;

            let store = WorkflowStore::spawn(session.state_dir.clone(), session_id()).unwrap();
            let row = store.load_run(run.run_id).await.unwrap().unwrap();
            store.shutdown().await;
            assert_eq!(row.status, WorkflowRunStatus::Interrupted);
        });
    }

    #[test_case(false, FeatureFlags::all(); "without_workflow_mode")]
    #[test_case(true, FeatureFlags::all().without(Feature::Workflows); "with_workflows_off")]
    fn a_session_without_workflows_attaches_no_runtime(
        workflow_mode: bool,
        features: FeatureFlags,
    ) {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.features = features;
            let handle = session.spawn(workflow_mode).await;
            assert!(handle.workflow().is_none());
            let InteractiveHandle { open, task, .. } = handle;
            drop(open);
            task.await;
        });
    }

    fn completed_run(result: Option<Value>) -> RunSnapshot {
        RunSnapshot {
            run_id: "run-1".into(),
            display_name: "echo-2".into(),
            workflow_name: WORKFLOW_NAME.into(),
            source_kind: caudra_workflow::SourceKind::Project,
            source_path: None,
            objective: None,
            status: RunStatus::Completed,
            pause_kind: None,
            pause_message: None,
            revision: 1,
            execution_epoch: 0,
            phase: None,
            phases: Vec::new(),
            phase_history: Vec::new(),
            agent_budget: 1,
            usage: caudra_workflow::RunUsage::default(),
            roster: Vec::new(),
            result,
            error: None,
            logs: Vec::new(),
            outbox_pending: true,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn a_completion_block_names_the_run_and_carries_its_report_and_scratch_path() {
        let run = completed_run(Some(serde_json::json!({
            "report": ANSWER,
            "path": "/tmp/scratch/notes.md",
        })));

        assert_eq!(
            completion_block(&run),
            format!(
                "Workflow echo-2 (echo) finished with status completed.\nReport: {ANSWER}\nScratch file: /tmp/scratch/notes.md"
            )
        );
    }

    #[test]
    fn a_completion_block_bounds_a_result_without_a_report() {
        let run = completed_run(Some(Value::String("x".repeat(COMPLETION_TEXT_LIMIT + 1))));

        let block = completion_block(&run);

        assert!(block.ends_with(TRUNCATED_SUFFIX));
        assert!(block.len() < COMPLETION_TEXT_LIMIT + COMPLETION_HEADING.len() + 64);
    }

    #[test_case(
        Some(serde_json::json!(["one", "two"])),
        RunStatus::Completed
        => "Workflow echo-2 (echo) finished with status completed.\nResult: [\"one\",\"two\"]";
        "a_result_without_a_report_is_its_json"
    )]
    #[test_case(
        Some(serde_json::json!({ "report": "x".repeat(COMPLETION_TEXT_LIMIT * 2) })),
        RunStatus::Completed
        => format!(
            "Workflow echo-2 (echo) finished with status completed.\nReport: {}{TRUNCATED_SUFFIX}",
            "x".repeat(COMPLETION_TEXT_LIMIT)
        );
        "a_long_report_is_bounded"
    )]
    #[test_case(None, RunStatus::Cancelled => "Workflow echo-2 (echo) finished with status cancelled."; "a_cancelled_run_is_its_status_alone")]
    fn a_completion_block_as_the_agent_reads_it(
        result: Option<Value>,
        status: RunStatus,
    ) -> String {
        completion_block(&RunSnapshot {
            status,
            ..completed_run(result)
        })
    }

    #[test]
    fn a_completion_block_reports_a_pause_and_an_error() {
        let run = RunSnapshot {
            status: RunStatus::Paused,
            pause_message: Some("check the draft".into()),
            error: Some("boom".into()),
            ..completed_run(None)
        };

        assert_eq!(
            completion_block(&run),
            "Workflow echo-2 (echo) finished with status paused.\nPaused: check the draft\nError: boom"
        );
    }

    const AUTOMATION_DESCRIPTION: &str = "Drives a headless session";
    const AUTOMATIONS_DIR: &str = "automations";
    const COURIER: &str = "courier";
    const GREETER: &str = "greeter";
    const WATCHER: &str = "watcher";
    const GOALS: &str = "goals";
    const FIRE_ID: &str = "fire-1";
    const GUIDE: &str = "guide";
    const AUTOMATION_MESSAGE: &str = "check CI";
    const GUIDANCE: &str = "check the parser first";
    /// A tool no session offers, so a call to it fails and the run asks the model again.
    const UNOFFERED_TOOL: &str = "unoffered_tool";
    const UNOFFERED_CALL: &str = "unoffered-call";
    const ARMED_TRIGGER: &str = r#"{ kind: "armed" }"#;
    const IDLE_TRIGGER: &str = r#"{ kind: "idle" }"#;
    const GOAL_FINISHED_TRIGGER: &str = r#"{ kind: "goal_finished" }"#;
    const ARM_ALWAYS: &str = r#"arm: "always""#;
    const LOG_BODY: &str = r#"await log("seen");"#;
    const LAUNCH_PROFILE: &str = "launcher";
    const LAUNCH_PROFILE_BODY: &str = "Work the queue.";
    const FALLBACK_PLAN: &str = "fallback-plan.md";
    const AUTOMATION_START_MS: i64 = 1_790_000_000_000;
    const AUTOMATION_TITLE: &str = "Ship the release";
    const AUTOMATION_RUN: u64 = 0;
    /// USD.
    const TURN_COST: f64 = 0.25;
    const TURN_FAILURE: &str = "boom";
    const TURN_WINDOW: Duration = Duration::from_millis(ROLLING_WINDOW_MS.unsigned_abs());

    const NO_AUTOMATIONS: &str = "the session must start its automation runtime";
    const NO_MCP: &str = "a cd must leave the session on the servers of where it moved to";
    const NO_CONTROLS: &str = "every save must keep the runtime's controls";
    const NO_CLAIM: &str = "a settled session must claim the queued message";
    const NOT_A_TRACE: &str = "a firing request must answer with its trace";
    const RUNTIME_CLOSED: &str = "the runtime must answer while the session runs";
    const FALLBACK_RUN: &str = "a run no prompt came before must run under the fallback mode";
    const CLAIM_CARRIED: &str = "the run must carry the message it claimed";
    const REGISTERED: &str = "the runtime must be registered exactly while it serves the session";
    const PAUSED_BY_INTERRUPT: &str = "an interrupt must pause the session's automations";
    const PROMPT_UNPAUSES: &str =
        "a prompt must clear the latch, and armed must fire with reason unpaused";
    const PAUSED_BY_SDK_REQUEST: &str =
        "an SDK pause request must hold the session's automations as the SDK's";
    const RUN_GOES_ON: &str = "an SDK pause request must let the run in progress reach its answer";
    const STOP_NEVER_PAUSES: &str = "neither a stop nor EOF may pause the session's automations";
    const NOTHING_AFTER_EOF: &str = "no automation run may start after EOF";
    const IDLE_ONCE: &str = "idle must fire once per busy period";
    const UNTIL_RUN_END: &str =
        "the session must stay busy until the forwarder hands over the run's end";
    const IDLE_CARRIES_RUN: &str = "idle must carry who started the period and its last run";
    const CLAIMED_GOAL_SET: &str = "a claimed goal must be set before its turn";
    const HELD_UNTIL_CLOCK: &str = "a delivery the turn rate holds must wait for its time";
    const REFUSAL_NOTICED: &str = "a refused claimed goal must reach the host as a notice";
    const GOAL_REPORTED: &str = "a goal that ends must fire goal_finished with its verdict";
    const ERROR_BACKS_OFF: &str =
        "an error ending a claimed run must back deliveries off without pausing";
    const SAVED_FIRST: &str = "a save request must save the session before its arming binds";
    const REARMS_ON_RESUME: &str = "a binding must re-arm on resume";
    const CLI_ARMS_FIRST_START: &str =
        "only the first start may arm the command line's automations; a cd re-arms the profile's";
    const GUIDE_QUEUED: &str = "the guide item must wait in the outbox";
    const GUIDE_HELD: &str = "a guide item must not join a run while a prompt waits";
    const GUIDE_AFTER_PROMPT: &str = "a guide item must join the waiting prompt's run after it";
    const COMPLETION_CARRIED: &str =
        "a completion must wake a session nobody prompted, and ride with no later run";

    /// A [`WorkflowSession`] with its workflow runtime, as an SDK session has one, that serves
    /// automations from its own user scripts on a fake clock, and falls back to plan mode for a
    /// run no prompt came before.
    struct AutomatedSession {
        session: WorkflowSession,
        config_dir: TempDir,
        clock: Arc<FakeClock>,
    }

    impl AutomatedSession {
        fn new() -> Self {
            Self {
                session: WorkflowSession::new(false),
                config_dir: TempDir::new().unwrap(),
                clock: FakeClock::new(AUTOMATION_START_MS),
            }
        }

        fn script(&self, name: &str, triggers: &[&str], fields: &[&str], body: &str) {
            write_script(
                &self.config_dir.path().join(AUTOMATIONS_DIR),
                name,
                triggers,
                fields,
                body,
            );
        }

        /// A profile from the session's config directory whose frontmatter arms `armed`.
        fn profile(&self, armed: &str) -> Arc<SystemPromptProfile> {
            let profiles = self.config_dir.path().join(PROFILE_DIR);
            std::fs::create_dir_all(&profiles).unwrap();
            std::fs::write(
                profiles.join(format!("{LAUNCH_PROFILE}.md")),
                format!("---\nautomations: [{armed}]\n---\n{LAUNCH_PROFILE_BODY}"),
            )
            .unwrap();
            PromptProfileCatalog::discover_with(Some(self.config_dir.path()), false)
                .get(LAUNCH_PROFILE)
                .unwrap()
        }

        async fn spawn(&self, config: AutomationsConfig) -> InteractiveHandle {
            self.spawn_arming(config, Vec::new()).await
        }

        /// Starts the session with `armings` on the host's command line.
        async fn spawn_arming(
            &self,
            config: AutomationsConfig,
            armings: Vec<ProfileArming>,
        ) -> InteractiveHandle {
            let fallback = AgentMode::Plan(self.session.project.join(FALLBACK_PLAN));
            let automations = AutomationParams {
                mode: Arc::new(move || fallback.clone()),
                fast: false,
                config,
                clock: Arc::clone(&self.clock) as Arc<dyn Clock>,
                http: None,
                user_config_dir: Some(self.config_dir.path().to_path_buf()),
                frontend: Frontend::Sdk,
                armings,
            };
            self.session
                .spawn_with(true, None, true, Some(automations), None)
                .await
        }
    }

    /// `<name>.ts` in `dir`, a user script, which needs no trust.
    fn write_script(dir: &Path, name: &str, triggers: &[&str], fields: &[&str], body: &str) {
        let fields: String = fields.iter().map(|field| format!(", {field}")).collect();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(format!("{name}.{AUTOMATION_EXTENSION}")),
            format!(
                "export const meta = {{ name: \"{name}\", description: \"{AUTOMATION_DESCRIPTION}\", triggers: [{}]{fields} }};\n{body}",
                triggers.join(", ")
            ),
        )
        .unwrap();
    }

    fn message_body() -> String {
        format!(r#"await message("{AUTOMATION_MESSAGE}");"#)
    }

    fn goal_body() -> String {
        format!(r#"await set_goal("{GOAL}", {{ replace: false }});"#)
    }

    fn guide_body() -> String {
        format!(r#"await message("{GUIDANCE}", {{ delivery: "guide" }});"#)
    }

    fn unoffered_call() -> StreamResponse {
        StreamResponse {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    UNOFFERED_CALL,
                    UNOFFERED_TOOL,
                    serde_json::json!({}),
                )],
                ..Default::default()
            },
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        }
    }

    fn position_of(request: &[Message], text: &str) -> Option<usize> {
        request.iter().position(|message| {
            message
                .first_text_content()
                .is_some_and(|content| content.contains(text))
        })
    }

    /// Ends the session as the SDK does at stdin EOF.
    async fn eof(handle: InteractiveHandle) {
        let InteractiveHandle {
            open,
            cancel_tx,
            task,
            ..
        } = handle;
        drop(open);
        let _ = cancel_tx.try_send(());
        task.await;
    }

    /// Returns once the runtime has handled everything signalled before.
    async fn barrier(handle: &AutomationHandle) {
        handle
            .request(AutomationRequest::List)
            .await
            .expect(RUNTIME_CLOSED);
    }

    /// Where a test reads automation events: a runtime's own feed, or the session's events.
    trait AutomationFeed {
        async fn next_automation(&self) -> AutomationEvent;
    }

    impl AutomationFeed for Receiver<AutomationEvent> {
        async fn next_automation(&self) -> AutomationEvent {
            self.recv_async().await.expect(EVENTS_CLOSED)
        }
    }

    impl AutomationFeed for NativeSubscription {
        async fn next_automation(&self) -> AutomationEvent {
            loop {
                if let AgentEvent::Automation(event) =
                    self.recv_async().await.expect(EVENTS_CLOSED).event
                {
                    return *event;
                }
            }
        }
    }

    /// The next firing of `name` that ended as `status`.
    async fn firing(
        events: &impl AutomationFeed,
        name: &str,
        status: FiringStatus,
    ) -> FiringSummary {
        loop {
            if let AutomationEvent::Firing { firing, .. } = events.next_automation().await
                && firing.automation == name
                && firing.status == status
            {
                return *firing;
            }
        }
    }

    /// The next notice handed to the host: the automation it names, the firing it came from,
    /// and its text.
    async fn notice(events: &impl AutomationFeed) -> (String, Option<String>, String) {
        loop {
            if let AutomationEvent::Notice {
                automation,
                fire_id,
                text,
            } = events.next_automation().await
            {
                return (automation, fire_id, text);
            }
        }
    }

    async fn fired_on(handle: &AutomationHandle, fire_id: &str) -> EventDetail {
        let trace = AutomationRequest::Firing {
            fire_id: fire_id.to_owned(),
        };
        match handle.request(trace).await {
            Ok(AutomationResponse::Firing(detail)) => {
                serde_json::from_value::<FiredEvent>(detail.event)
                    .unwrap()
                    .detail
            }
            other => panic!("{NOT_A_TRACE}: {other:?}"),
        }
    }

    /// The store of the fixture's saved session.
    fn fixture_store(fixture: &AutomationFixture) -> SessionStore {
        SessionStore::open_in(
            fixture.state_dir().clone(),
            fixture.session_id(),
            &fixture.project().to_string_lossy(),
            MODEL_SPEC,
        )
        .unwrap()
    }

    /// `store`'s runtimes as the SDK serves them, its automations, the events they announce, and
    /// the store that keeps their controls.
    async fn served(
        fixture: &AutomationFixture,
        store: SessionStore,
    ) -> (
        SessionRuntimes,
        Arc<SdkAutomations>,
        Receiver<AutomationEvent>,
        Arc<Mutex<Option<SessionStore>>>,
    ) {
        served_beside(fixture, store, None).await
    }

    /// As [`served`], in a session with `autopilot`.
    async fn served_beside(
        fixture: &AutomationFixture,
        store: SessionStore,
        autopilot: Option<AutopilotHandle>,
    ) -> (
        SessionRuntimes,
        Arc<SdkAutomations>,
        Receiver<AutomationEvent>,
        Arc<Mutex<Option<SessionStore>>>,
    ) {
        let session_id = store.session.id;
        let store = Arc::new(Mutex::new(Some(store)));
        let work = SessionRuntimes::new(
            session_id,
            PlanEntry::Drain,
            SaveResponder::Await(session_save(&store, flume::unbounded().0.into())),
        );
        let events = work.subscribe();
        let pending = PendingAutomations {
            deps: AutomationDeps {
                frontend: Frontend::Sdk,
                ..fixture.deps(session_id, &[])
            },
            mode: Arc::new(|| AgentMode::Build),
            fast: false,
        };
        let automations = pending
            .start(&work, store.lock().await.as_mut().unwrap(), autopilot)
            .await
            .expect(NO_AUTOMATIONS);
        (work, Arc::new(automations), events, store)
    }

    fn main_run(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id: AUTOMATION_RUN,
            task: None,
            workflow: None,
        }
    }

    fn answered(cost: f64) -> AgentEvent {
        AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
            message: text_answer().message,
            usage: TokenUsage::default(),
            model: MODEL_SPEC.into(),
            provider: String::new(),
            purpose: LedgerPurpose::Chat,
            interrupted: false,
            cost: Some(cost),
            billing: Billing::Api,
            account: None,
            context_size: None,
            context_window: 0,
        }))
    }

    #[test_case(false; "interactive")]
    #[test_case(true; "print_forwarding")]
    fn session_activity_counts_admission_and_chat_events_only(print: bool) {
        let tmp = TempDir::new().unwrap();
        let mut store = store_in(&tmp);
        let group_id = CaudraId::generate();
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

    fn ended() -> AgentEvent {
        AgentEvent::Done {
            usage: TokenUsage::default(),
            num_turns: 1,
            reason: DoneReason::EndTurn,
        }
    }

    fn arm(name: &str) -> AutomationRequest {
        AutomationRequest::Arm {
            name: name.to_owned(),
            args: None,
            origin: ArmOrigin::Manual,
        }
    }

    #[test]
    fn session_control_automation_signals_and_requests_reach_the_live_runtime() {
        let session = AutomatedSession::new();
        // The process's first session start pays the cold model-data load, so it stays outside
        // the deadline, which bounds the control round trips alone.
        let handle = smol::block_on(session.spawn(AutomationsConfig::default()));
        smol::block_on(future::race(
            async move {
                let control: &dyn SessionControl = &handle;
                let runtime = &handle.automations.current().expect(NO_AUTOMATIONS);

                control.automation_signal(SessionSignal::Pause {
                    by: PauseSource::User,
                });
                control
                    .automation_control(AutomationRequest::List)
                    .await
                    .unwrap();
                assert_eq!(
                    runtime
                        .state()
                        .session
                        .controls
                        .pause
                        .as_ref()
                        .map(|pause| &pause.source),
                    Some(&PauseSource::User)
                );

                let (reply, response) = ControlReply::channel();
                control
                    .request(SessionRequest::Automation {
                        request: AutomationRequest::Resume,
                        reply,
                    })
                    .unwrap();
                assert!(matches!(
                    response.recv_async().await.unwrap(),
                    Ok(AutomationResponse::Controls(_))
                ));
                assert!(runtime.state().session.controls.pause.is_none());
                eof(handle).await;
            },
            async {
                Timer::after(CONTROL_DEADLINE).await;
                panic!("{NO_CONTROL_REPLY}");
            },
        ));
    }

    #[test]
    fn an_armed_message_starts_the_first_run_under_the_fallback_mode() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(COURIER, &[ARMED_TRIGGER], &[ARM_ALWAYS], &message_body());
            let handle = session.spawn(AutomationsConfig::default()).await;
            assert!(
                AutomationHandle::lookup(session_id()).is_some(),
                "{REGISTERED}"
            );

            let run = handle.run_rx.recv_async().await.unwrap();
            wait_for_turn(&handle.event_rx).await;
            eof(handle).await;

            assert!(run.automatic);
            let claimed: Vec<_> = run
                .automation_events
                .iter()
                .map(|origin| origin.automation.as_str())
                .collect();
            assert_eq!(claimed, [COURIER], "{CLAIM_CARRIED}");
            let request = session.session.provider.requests.lock().unwrap()[0].clone();
            assert!(
                request
                    .iter()
                    .any(|message| message.automation_event.is_some()
                        && message
                            .first_text_content()
                            .is_some_and(|text| text.contains(AUTOMATION_MESSAGE))),
                "{CLAIM_CARRIED}"
            );
            let meta = StoredSession::load(session_id(), &session.session.state_dir)
                .unwrap()
                .meta;
            assert_eq!(meta.mode, Some(StoredMode::Plan), "{FALLBACK_RUN}");
            assert!(
                AutomationHandle::lookup(session_id()).is_none(),
                "{REGISTERED}"
            );
        });
    }

    #[test]
    fn every_subscriber_gets_each_automation_firing() {
        const FANNED_OUT: &str = "every subscriber must get the firing, not one of them";
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GREETER, &[ARMED_TRIGGER], &[ARM_ALWAYS], LOG_BODY);
            let handle = session.spawn(AutomationsConfig::default()).await;

            let first = firing(&handle.event_rx, GREETER, FiringStatus::Completed).await;
            let second = firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;
            eof(handle).await;

            assert_eq!(first.fire_id, second.fire_id, "{FANNED_OUT}");
        });
    }

    /// A client that observes the automations reads the ones the session started itself, and
    /// takes once every event they announced since, also one announced before it looked.
    /// Nothing is held for any other client.
    #[test_case(true; "a_client_that_observes_them")]
    #[test_case(false; "no_client_observes_them")]
    fn an_observing_client_reads_the_automations_the_session_started(observing: bool) {
        const FED_SINCE_START: &str =
            "an observing client must take every automation event since the start, once";
        smol::block_on(async {
            let mut session = AutomatedSession::new();
            session.session.tab.client_automations =
                observing.then(|| Arc::new(ClientAutomations::default()));
            session.script(GREETER, &[ARMED_TRIGGER], &[ARM_ALWAYS], LOG_BODY);
            let handle = session.spawn(AutomationsConfig::default()).await;

            let fired = firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;
            let heard = match handle.automation_feed.take() {
                Some(feed) => Some(
                    firing(&feed, GREETER, FiringStatus::Completed)
                        .await
                        .fire_id,
                ),
                None => None,
            };
            let taken_again = handle.automation_feed.take().is_some();
            let served = handle.runtimes().automations().is_some();
            eof(handle).await;

            let fed = observing.then_some(fired.fire_id);
            assert_eq!(heard, fed, "{FED_SINCE_START}");
            assert!(!taken_again, "{FED_SINCE_START}");
            assert!(served, "{NO_AUTOMATIONS}");
        });
    }

    #[test_case(false; "idle")]
    #[test_case(true; "mid_run")]
    fn an_interrupt_pauses_automations_until_the_next_prompt(mid_run: bool) {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GREETER, &[ARMED_TRIGGER], &[ARM_ALWAYS], LOG_BODY);
            let (responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;
            if mid_run {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                session.session.started.recv_async().await.unwrap();
            }

            handle.interrupt().await.unwrap();
            barrier(&automations).await;
            let latch = automations.state().session.controls.pause.clone();
            assert_eq!(
                latch.map(|latch| latch.reason).as_deref(),
                Some(PAUSED_BY_SDK),
                "{PAUSED_BY_INTERRUPT}"
            );

            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            session.session.started.recv_async().await.unwrap();
            barrier(&automations).await;
            assert!(
                automations.state().session.controls.pause.is_none(),
                "{PROMPT_UNPAUSES}"
            );
            responses.send(text_answer()).unwrap();
            let unpaused =
                firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;
            assert_eq!(
                fired_on(&automations, &unpaused.fire_id).await,
                EventDetail::Armed {
                    reason: ArmedReason::Unpaused
                },
                "{PROMPT_UNPAUSES}"
            );
            eof(handle).await;
        });
    }

    /// What `automation_pause` asks of the runtime: unlike an interrupt, it holds the
    /// automations and leaves the run in progress alone.
    #[test]
    fn an_sdk_pause_request_holds_automations_while_the_run_goes_on() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GREETER, &[ARMED_TRIGGER], &[ARM_ALWAYS], LOG_BODY);
            let (responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.session.started.recv_async().await.unwrap();

            let paused = automations
                .request(AutomationRequest::Pause {
                    by: PauseSource::Sdk,
                })
                .await;
            responses.send(text_answer()).unwrap();
            let run = turn_events(&handle.event_rx).await;
            eof(handle).await;

            let Ok(AutomationResponse::Controls(view)) = paused else {
                panic!("{PAUSED_BY_SDK_REQUEST}: {paused:?}");
            };
            assert_eq!(
                view.controls.pause.map(|latch| latch.source),
                Some(PauseSource::Sdk),
                "{PAUSED_BY_SDK_REQUEST}"
            );
            assert!(
                run.iter()
                    .any(|event| matches!(event, AgentEvent::TurnComplete(_))),
                "{RUN_GOES_ON}"
            );
        });
    }

    #[test]
    fn neither_a_stop_nor_eof_pauses_automations() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GREETER, &[ARMED_TRIGGER], &[ARM_ALWAYS], LOG_BODY);
            let handle = session.spawn(AutomationsConfig::default()).await;
            firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;

            handle.cancel_tx.send_async(()).await.unwrap();
            // A bounded channel of one takes the second stop once the loop took the first.
            handle.cancel_tx.send_async(()).await.unwrap();
            eof(handle).await;

            let controls = StoredSession::load(session_id(), &session.session.state_dir)
                .unwrap()
                .meta
                .automations
                .expect(NO_CONTROLS);
            assert_eq!(controls.pause, None, "{STOP_NEVER_PAUSES}");
            assert_eq!(controls.armed, [GREETER], "{NO_CONTROLS}");
        });
    }

    /// The runtime that served the old directory stops, and one where the session moved to
    /// takes its controls and fires to the same host.
    #[test]
    fn a_local_cd_restarts_the_sessions_automations_in_the_new_directory() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GREETER, &[ARMED_TRIGGER], &[], LOG_BODY);
            let other = session.session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(AutomationsConfig::default()).await;
            let before = handle.automations.current().expect(NO_AUTOMATIONS);
            before.request(arm(GREETER)).await.unwrap();
            firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other,
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let after = handle.automations.current().expect(NO_AUTOMATIONS);
            let refired = firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;
            let refired = fired_on(&after, &refired.fire_id).await;
            let stopped = before.request(AutomationRequest::List).await;
            let armed = saved_controls(&after).armed;
            eof(handle).await;

            assert_eq!(stopped.err(), Some(AutomationError::Unavailable));
            assert_eq!(armed, [GREETER], "{NO_CONTROLS}");
            assert_eq!(
                refired,
                EventDetail::Armed {
                    reason: ArmedReason::Resume
                }
            );
        });
    }

    /// The command line arms its automations on the session's first start alone, so one the
    /// session disarmed stays disarmed after a cd, while the profile's stays armed.
    #[test]
    fn a_local_cd_leaves_a_disarmed_command_line_arming_disarmed() {
        smol::block_on(async {
            let mut session = AutomatedSession::new();
            for name in [GREETER, COURIER] {
                session.script(name, &[GOAL_FINISHED_TRIGGER], &[], LOG_BODY);
            }
            session.session.profile = Some(session.profile(GREETER));
            let other = session.session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let cli = ProfileArming {
                name: COURIER.to_owned(),
                args: None,
            };
            let handle = session
                .spawn_arming(AutomationsConfig::default(), vec![cli])
                .await;
            let before = handle.automations.current().expect(NO_AUTOMATIONS);
            before.booted().await;
            let launched = saved_controls(&before).armed;
            before
                .request(AutomationRequest::Disarm {
                    name: COURIER.to_owned(),
                })
                .await
                .unwrap();

            transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other,
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await
            .unwrap();
            let after = handle.automations.current().expect(NO_AUTOMATIONS);
            after.booted().await;
            let armed = saved_controls(&after).armed;
            let origin = after
                .state()
                .find(GREETER)
                .and_then(|greeter| greeter.armed);
            eof(handle).await;

            assert_eq!(launched, [COURIER, GREETER], "{NO_CONTROLS}");
            assert_eq!(
                (armed, origin),
                (vec![GREETER.to_owned()], Some(ArmOrigin::Profile)),
                "{CLI_ARMS_FIRST_START}"
            );
        });
    }

    #[test]
    fn no_automation_run_starts_after_eof() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(COURIER, &[ARMED_TRIGGER], &[], &message_body());
            let (_responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.session.started.recv_async().await.unwrap();
            automations.request(arm(COURIER)).await.unwrap();
            firing(&handle.automation_events, COURIER, FiringStatus::Completed).await;

            eof(handle).await;

            assert_eq!(
                session.session.provider.requests.lock().unwrap().len(),
                1,
                "{NOTHING_AFTER_EOF}"
            );
        });
    }

    #[test]
    fn a_guide_item_waits_for_a_queued_prompt_and_joins_its_run() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GUIDE, &[ARMED_TRIGGER], &[], &guide_body());
            let (responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.session.started.recv_async().await.unwrap();
            automations.request(arm(GUIDE)).await.unwrap();
            firing(&handle.automation_events, GUIDE, FiringStatus::Completed).await;
            barrier(&automations).await;
            assert_eq!(automations.state().outbox.len(), 1, "{GUIDE_QUEUED}");
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();

            responses.send(unoffered_call()).unwrap();
            session.session.started.recv_async().await.unwrap();
            responses.send(text_answer()).unwrap();
            session.session.started.recv_async().await.unwrap();
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            wait_for_turn(&handle.event_rx).await;
            eof(handle).await;

            let requests = session.session.provider.requests.lock().unwrap().clone();
            assert_eq!(position_of(&requests[1], GUIDANCE), None, "{GUIDE_HELD}");
            let prompted = position_of(&requests[2], SECOND_PROMPT).expect(GUIDE_AFTER_PROMPT);
            let guided = position_of(&requests[2], GUIDANCE).expect(GUIDE_AFTER_PROMPT);
            assert!(prompted < guided, "{GUIDE_AFTER_PROMPT}");
        });
    }

    #[test]
    fn a_completion_wakes_a_session_nobody_prompted_ahead_of_the_automation_run_after_it() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(COURIER, &[ARMED_TRIGGER], &[], &message_body());
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            let workflow = handle.workflow().expect(NO_RUNTIME);
            let finished = trust_and_start(&workflow).await;
            wait_for_run(&handle.event_rx, &finished.run_id, RunStatus::Completed).await;
            let woken = handle.run_rx.recv_async().await.unwrap();
            wait_for_turn(&handle.event_rx).await;

            automations.request(arm(COURIER)).await.unwrap();
            let delivered = handle.run_rx.recv_async().await.unwrap();
            wait_for_turn(&handle.event_rx).await;
            eof(handle).await;

            let carried = |run: &InteractiveRun| {
                let claimed: Vec<_> = run
                    .automation_events
                    .iter()
                    .map(|origin| origin.automation.clone())
                    .collect();
                let completed: Vec<_> = run
                    .workflow_events
                    .iter()
                    .map(|origin| origin.run_id.clone())
                    .collect();
                (run.started_by.clone(), claimed, completed)
            };
            assert_eq!(
                carried(&woken),
                (
                    Some(StartedBy::Workflow),
                    Vec::new(),
                    vec![finished.run_id.clone()]
                ),
                "{COMPLETION_CARRIED}"
            );
            let (_, claimed, completed) = carried(&delivered);
            assert_eq!(
                (claimed, completed),
                (vec![COURIER.to_owned()], Vec::new()),
                "{COMPLETION_CARRIED}"
            );
        });
    }

    /// A client that observes the session's automations itself says when a `next` delivery may
    /// take its turn: until it does, the item waits, and a prompt runs ahead of it.
    #[test]
    fn a_delivery_waits_for_the_client_that_observes_the_automations() {
        const DELIVERY_HELD: &str =
            "a delivery must wait for the client that observes the automations to let it go";
        smol::block_on(async {
            let mut session = AutomatedSession::new();
            let client = Arc::new(ClientAutomations::default());
            session.session.tab.client_automations = Some(Arc::clone(&client));
            session.script(COURIER, &[ARMED_TRIGGER], &[], &message_body());
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);

            automations.request(arm(COURIER)).await.unwrap();
            firing(&handle.automation_events, COURIER, FiringStatus::Completed).await;
            barrier(&automations).await;
            let held = automations.state().outbox.len();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let prompted = handle.run_rx.recv_async().await.unwrap();
            wait_for_turn(&handle.event_rx).await;
            client.set_ready(true);
            let delivered = handle.run_rx.recv_async().await.unwrap();
            wait_for_turn(&handle.event_rx).await;
            eof(handle).await;

            assert_eq!(held, 1, "{DELIVERY_HELD}");
            assert_eq!(
                prompted.started_by,
                Some(StartedBy::User),
                "{DELIVERY_HELD}"
            );
            let claimed: Vec<_> = delivered
                .automation_events
                .iter()
                .map(|origin| origin.automation.as_str())
                .collect();
            assert_eq!(claimed, [COURIER], "{DELIVERY_HELD}");
        });
    }

    /// What a session owes on its own account while a removal decides whether it leaves.
    #[derive(Clone, Copy, Debug)]
    enum OwedStart {
        Wake,
        Automation,
        Checkin,
        Kickoff,
    }

    impl OwedStart {
        fn started(self, run: &InteractiveRun) -> bool {
            match self {
                Self::Wake => run.started_by == Some(StartedBy::Mailbox),
                Self::Automation => matches!(
                    &run.started_by,
                    Some(StartedBy::Automation { automation, .. }) if automation == COURIER
                ),
                Self::Checkin => run.started_by == Some(StartedBy::Goal),
                Self::Kickoff => run.started_by == Some(StartedBy::User),
            }
        }
    }

    /// A removal deciding whether the session leaves holds what the session starts on its own
    /// account, and refuses none of it: once the session stays, each start it owes runs once.
    #[test_case(OwedStart::Wake ; "a_mailbox_wake")]
    #[test_case(OwedStart::Automation ; "an_automation_delivery")]
    #[test_case(OwedStart::Checkin ; "a_goal_checkin")]
    #[test_case(OwedStart::Kickoff ; "a_goal_kickoff")]
    fn a_start_owed_while_the_session_vacates_runs_once_it_stays(owed: OwedStart) {
        const VACATE_HOLD_IGNORED: &str = "a start owed while a removal decides whether the session leaves must wait, then run once after it stays";
        const CHILD: &str = "vacate-child";
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(COURIER, &[ARMED_TRIGGER], &[], &message_body());
            let (responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            let tasks = handle.background.as_ref().expect(NO_RUNTIME);
            let _child = if let OwedStart::Checkin = owed {
                handle.goal.set(GOAL).unwrap();
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                session.session.started.recv_async().await.unwrap();
                let child = background_child(tasks, CHILD).await;
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
                let sender = handle.queue.sender();
                if sender.is_processing() {
                    let _ = sender.run_finished().recv_async().await;
                }
                handle.run_rx.drain();
                Some(child)
            } else {
                None
            };

            let (agreed, order) = vacate_async(&handle).await;
            assert!(agreed.is_ok(), "{agreed:?}");
            match owed {
                OwedStart::Wake => {
                    SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap()
                }
                OwedStart::Automation => {
                    automations.request(arm(COURIER)).await.unwrap();
                    firing(&handle.automation_events, COURIER, FiringStatus::Completed).await;
                    barrier(&automations).await;
                }
                OwedStart::Checkin => tasks.stop().await.unwrap(),
                OwedStart::Kickoff => {
                    handle.goal.set_pending_kickoff(GOAL).unwrap();
                }
            }
            // The loop answers a rewind only once nothing it may claim waits, and a run started
            // meanwhile would wait for answers that come only after the session stays.
            within(VACATE_HOLD_IGNORED, async {
                for _ in 0..2 {
                    let _ = handle.rewind(None).await;
                }
            })
            .await;
            let held = handle.run_rx.drain().count();
            drop(order);
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            for _ in 0..2 {
                let _ = handle.rewind(None).await;
            }
            let released: Vec<_> = handle.run_rx.drain().collect();
            eof(handle).await;

            assert_eq!(held, 0, "{VACATE_HOLD_IGNORED}");
            assert!(
                matches!(&released[..], [run] if owed.started(run)),
                "{VACATE_HOLD_IGNORED}: {:?}",
                released
                    .iter()
                    .map(|run| run.started_by.clone())
                    .collect::<Vec<_>>()
            );
        });
    }

    #[test_case(false; "a_prompt")]
    #[test_case(true; "an_automation")]
    fn idle_names_who_started_the_busy_period(automated: bool) {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(WATCHER, &[IDLE_TRIGGER], &[ARM_ALWAYS], LOG_BODY);
            if automated {
                session.script(COURIER, &[ARMED_TRIGGER], &[ARM_ALWAYS], &message_body());
            }
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            let started_by = if automated {
                let courier =
                    firing(&handle.automation_events, COURIER, FiringStatus::Completed).await;
                StartedBy::Automation {
                    automation: COURIER.into(),
                    fire_id: courier.fire_id,
                }
            } else {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                StartedBy::User
            };

            let idle = firing(&handle.automation_events, WATCHER, FiringStatus::Completed).await;
            let EventDetail::Idle(detail) = fired_on(&automations, &idle.fire_id).await else {
                panic!("{IDLE_CARRIES_RUN}");
            };
            eof(handle).await;

            assert_eq!(
                (detail.started_by, detail.runs, detail.last_response),
                (started_by, 1, Untrusted::text(ANSWER)),
                "{IDLE_CARRIES_RUN}"
            );
            let idles = automations
                .state()
                .recent
                .iter()
                .filter(|firing| firing.automation == WATCHER)
                .count();
            assert_eq!(idles, 1, "{IDLE_ONCE}");
        });
    }

    #[cfg(unix)]
    const WORK_GROUP: &str = "ci-triage";
    #[cfg(unix)]
    const WORK_PATTERN: &str = "ci.*";
    #[cfg(unix)]
    const WORK_TOPIC: &str = "ci.failures";
    #[cfg(unix)]
    const WORK_REQUEST: &str = "nightly-failure";
    /// Where [`PeerHost::start_in`] keeps the history its sessions share.
    #[cfg(unix)]
    const PEER_HISTORY: &str = "history";
    #[cfg(unix)]
    const IDLE_CARRIES_WORK: &str = "a session no client observes must take its group work reports into the idle that ends the busy period";

    /// Group work the session paused reaches the idle that ends its busy period, the runtime
    /// taking the session's work reports since no client observes its automations.
    #[cfg(unix)]
    #[test]
    fn idle_carries_the_work_reported_in_its_busy_period() {
        smol::block_on(async {
            let (_directory, host, cwd) = messaging_host();
            let messaging = MessagingConfig::default();
            let now = Timestamp::now().as_millisecond().unsigned_abs();
            MessageLog::open(
                &StateDir::from_path(cwd.join(PEER_HISTORY)),
                &history_retention(&messaging),
                now,
            )
            .unwrap()
            .create_group(
                WORK_GROUP,
                &[WORK_PATTERN.to_owned()],
                &GroupPolicy::default(),
                now,
            )
            .unwrap();
            let topic = PeerAudience::Topic {
                topic: WORK_TOPIC.into(),
            };
            let receipt = sender(&host, cwd)
                .publish(topic, PEERED, WORK_REQUEST)
                .await
                .unwrap();
            let work = receipt.queued[0].work.clone();
            let session = AutomatedSession {
                session: WorkflowSession {
                    peer_host: Some(Arc::clone(&host)),
                    ..WorkflowSession::new(false)
                },
                ..AutomatedSession::new()
            };
            session.script(WATCHER, &[IDLE_TRIGGER], &[ARM_ALWAYS], LOG_BODY);
            let handle = session.spawn(AutomationsConfig::default()).await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            handle
                .peer()
                .current()
                .expect(IDLE_CARRIES_WORK)
                .manage_work(&work, WorkAction::Pause)
                .await
                .unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();

            let idle = firing(&handle.automation_events, WATCHER, FiringStatus::Completed).await;
            let EventDetail::Idle(detail) = fired_on(&automations, &idle.fire_id).await else {
                panic!("{IDLE_CARRIES_WORK}");
            };
            eof(handle).await;

            let reported: Vec<_> = detail
                .work
                .iter()
                .map(|report| report.work.as_str())
                .collect();
            assert_eq!(reported, [work.as_str()], "{IDLE_CARRIES_WORK}");
        });
    }

    #[test]
    fn a_claimed_goal_is_set_before_its_turn() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(GOALS, &[ARMED_TRIGGER], &[ARM_ALWAYS], &goal_body());
            let (_responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(AutomationsConfig::default()).await;

            session.session.started.recv_async().await.unwrap();
            let active = handle.goal.active_condition();
            eof(handle).await;

            assert_eq!(active.as_deref(), Some(GOAL), "{CLAIMED_GOAL_SET}");
        });
    }

    #[test]
    fn a_goal_the_turn_rate_holds_waits_for_the_clock_and_a_refusal_reaches_the_host() {
        smol::block_on(async {
            let session = AutomatedSession::new();
            session.script(COURIER, &[ARMED_TRIGGER], &[ARM_ALWAYS], &message_body());
            session.script(GOALS, &[IDLE_TRIGGER], &[ARM_ALWAYS], &goal_body());
            let handle = session
                .spawn(AutomationsConfig {
                    turns_per_hour: 1,
                    ..AutomationsConfig::default()
                })
                .await;
            let automations = handle.automations.current().expect(NO_AUTOMATIONS);
            let claimed = firing(&handle.automation_events, GOALS, FiringStatus::Completed).await;
            barrier(&automations).await;
            let waits: Vec<_> = automations
                .state()
                .outbox
                .iter()
                .map(|item| item.wait)
                .collect();
            assert!(
                matches!(waits[..], [Some(WaitReason::TurnRateFull { .. })]),
                "{HELD_UNTIL_CLOCK}"
            );

            handle.goal.set(OTHER_GOAL).unwrap();
            session.clock.advance(TURN_WINDOW);
            let refused = notice(&handle.automation_events).await;
            eof(handle).await;

            assert_eq!(
                refused,
                (
                    GOALS.to_owned(),
                    Some(claimed.fire_id),
                    GOAL_ACTIVE.to_owned()
                ),
                "{REFUSAL_NOTICED}"
            );
        });
    }

    #[test]
    fn the_session_settles_only_once_the_forwarder_hands_over_the_run_end() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            write_script(
                &fixture.user_scripts(),
                WATCHER,
                &[IDLE_TRIGGER],
                &[ARM_ALWAYS],
                LOG_BODY,
            );
            let (work, automations, events, _) = served(&fixture, fixture_store(&fixture)).await;
            let goal = GoalHandle::default();

            automations.run_started(AUTOMATION_RUN, StartedBy::User, AUTOMATION_TITLE, &goal);
            automations
                .shared
                .forwarded(&main_run(answered(TURN_COST)), &goal);
            assert_eq!(
                automations.shared.blockers(false, Vec::new()),
                [SettleBlocker::Busy],
                "{UNTIL_RUN_END}"
            );
            automations.shared.forwarded(&main_run(ended()), &goal);
            let blockers = automations.shared.blockers(false, Vec::new());
            automations.observe(AUTOMATION_TITLE, &goal, blockers);
            let idle = firing(&events, WATCHER, FiringStatus::Completed).await;
            let EventDetail::Idle(detail) = fired_on(automations.handle(), &idle.fire_id).await
            else {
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
            let fixture = AutomationFixture::default();
            write_script(
                &fixture.user_scripts(),
                WATCHER,
                &[GOAL_FINISHED_TRIGGER],
                &[ARM_ALWAYS],
                LOG_BODY,
            );
            let (work, automations, events, _) = served(&fixture, fixture_store(&fixture)).await;

            automations
                .shared
                .forwarded(&main_run(event), &GoalHandle::default());
            let finished = firing(&events, WATCHER, FiringStatus::Completed).await;
            let EventDetail::GoalFinished(detail) =
                fired_on(automations.handle(), &finished.fire_id).await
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
            let fixture = AutomationFixture::default();
            let autopilot = AutopilotHandle::default();
            autopilot.engage(true, None);
            let (work, automations, host, _) =
                served_beside(&fixture, fixture_store(&fixture), Some(autopilot)).await;
            let goal = GoalHandle::default();
            goal.set(OTHER_GOAL).unwrap();
            let claim = OutboxClaim {
                automation: GOALS.into(),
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

            automations.set_goal(&goal, &claim);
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
            let fixture = AutomationFixture::default();
            write_script(
                &fixture.user_scripts(),
                COURIER,
                &[ARMED_TRIGGER],
                &[ARM_ALWAYS],
                &message_body(),
            );
            let (work, automations, events, _) = served(&fixture, fixture_store(&fixture)).await;
            firing(&events, COURIER, FiringStatus::Completed).await;
            let goal = GoalHandle::default();

            let claim = automations.shared.claim().await.expect(NO_CLAIM);
            let started_by = StartedBy::Automation {
                automation: claim.automation,
                fire_id: claim.fire_id,
            };
            automations.run_started(AUTOMATION_RUN, started_by, AUTOMATION_TITLE, &goal);
            automations.shared.forwarded(
                &main_run(AgentEvent::Error {
                    message: TURN_FAILURE.into(),
                }),
                &goal,
            );
            barrier(automations.handle()).await;
            let controls = automations.handle().state().session.controls.clone();
            work.shutdown(|| ()).await.unwrap();

            assert_eq!(
                (controls.delivery_backoff.errors, controls.pause),
                (1, None),
                "{ERROR_BACKS_OFF}"
            );
        });
    }

    #[test]
    fn a_save_request_saves_the_session_before_its_arming_binds_and_a_resume_rearms_it() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            write_script(
                &fixture.user_scripts(),
                GREETER,
                &[ARMED_TRIGGER],
                &[],
                LOG_BODY,
            );
            let unsaved = StoredSession::new(MODEL_SPEC, &fixture.project().to_string_lossy());
            let session = unsaved.id;
            let lease = Arc::new(SessionLease::acquire(fixture.state_dir(), session).unwrap());
            let store = SessionStore::from_session(
                fixture.state_dir().clone(),
                unsaved,
                true,
                lease,
                Duty::Runtime,
            );
            let (work, automations, host, store) = served(&fixture, store).await;

            automations.handle().request(arm(GREETER)).await.unwrap();
            firing(&host, GREETER, FiringStatus::Completed).await;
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
                .automations;
            let resumed = AutomationRuntime::spawn(AutomationDeps {
                frontend: Frontend::Sdk,
                controls,
                ..fixture.deps(session, &[])
            })
            .await
            .expect(NO_AUTOMATIONS);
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

    const AUTOPILOT_CONTINUATIONS: u32 = 10;
    const RESUMED_CONTINUATIONS: u32 = 2;
    const PLAN_FILE: &str = "plan.md";
    const PLAN_TEXT: &str = "# Plan: retry uploads\nWrap the upload in a retry loop.";
    const OTHER_PLAN_TEXT: &str = "# Plan: a subagent's notes";
    #[cfg(unix)]
    const PLAN_READY: &str = "The plan is written. Shall I implement it?";
    const PLAN_WRITE_CALL: &str = "plan-write";
    #[cfg(unix)]
    const IMPLEMENT_VERDICT: &str = r#"{"action":"implement","reason":"the plan covers it"}"#;
    const IMPLEMENT_SEQ: u32 = 3;
    #[cfg(unix)]
    const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
    const IMPLEMENT_RUN: u64 = 4;
    const CHILD_TASK: &str = "autopilot-child";
    const NO_AUTOPILOT: &str = "the session must attach the autopilot its host asked for";
    const ANNOUNCED_ONCE: &str = "an engagement must be announced once, and its end once";
    const INTERRUPT_ENDS: &str = "an interrupt must end autopilot as the interrupt's stop";
    #[cfg(unix)]
    const IMPLEMENTED: &str =
        "the plan autopilot chose must run in build mode, opened by autopilot's implement message";
    #[cfg(unix)]
    const COUNTED_ONCE: &str = "a run autopilot starts must count one continuation";
    const RESUMED_ENGAGED: &str = "a resumed engagement must stay engaged with the budget it used";
    const RESUMED_CHECKIN: &str = "a resumed engagement must owe its goal one check-in";
    const MAIN_PLAN_ONLY: &str = "only the main agent's plan and choice may be implemented";
    const PLAN_ANNOUNCED: &str =
        "each new plan the main agent writes must be announced once and kept for an attach";
    const SPEND_COUNTED: &str = "a subagent's spend must reach the autopilot cost limit";
    const FIRST_ENGAGEMENT: u32 = 1;
    const AUTOPILOT_START_MS: i64 = 1_790_000_000_000;
    const DECIDED_SEQ: u32 = 0;
    const STOOD_DOWN_SEQ: u32 = 1;
    const LOGGED_SUBJECT: &str = "shell: cargo test";
    const LOGGED_REASON: &str = "the user should decide";
    const HUMAN_ANSWER: &str = "allow";
    const ENGAGEMENT_LOGGED: &str =
        "an engagement's start and end must reach the session's engagement log";
    const AUTOPILOT_LOGGED: &str =
        "every decision row must reach the session's log, with what became of it";

    fn autopilot_params() -> AutopilotParams {
        AutopilotParams {
            limits: AutopilotConfig {
                max_continuations: Some(AUTOPILOT_CONTINUATIONS),
                ..AutopilotConfig::default()
            },
            mode: Arc::new(|| AgentMode::Build) as ModeResolver,
            fast: false,
        }
    }

    #[cfg(unix)]
    fn answer_text(text: &str) -> StreamResponse {
        let mut response = text_answer();
        response.message.content = vec![ContentBlock::Text { text: text.into() }];
        response
    }

    #[cfg(unix)]
    fn plan_write_response() -> StreamResponse {
        StreamResponse {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    PLAN_WRITE_CALL,
                    plan::NAME,
                    serde_json::json!({"action": "write", "content": PLAN_TEXT}),
                )],
                ..Default::default()
            },
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        }
    }

    /// Skips caveats: the engagement's readiness check runs on the executor beside the
    /// test, so it can announce one for the live engagement before or after its end.
    async fn next_engagement_event(events: &NativeSubscription) -> AutopilotEvent {
        loop {
            match events.recv_async().await.expect(EVENTS_CLOSED).event {
                AgentEvent::Autopilot(AutopilotEvent::Caveat { .. }) => {}
                AgentEvent::Autopilot(event) => return event,
                _ => {}
            }
        }
    }

    fn child() -> SubagentInfo {
        SubagentInfo {
            parent_tool_use_id: CHILD_TASK.into(),
            task_id: CHILD_TASK.into(),
            name: CHILD_TASK.into(),
            prompt: None,
            model: None,
            thinking: None,
            fast: false,
            steer_tx: None,
            control: None,
        }
    }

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
    fn a_tab_session_runs_under_the_autopilot_its_permissions_hold() {
        const ONE_AUTOPILOT: &str =
            "a session handed permissions engages the autopilot they answer prompts through";
        smol::block_on(async {
            let permissions = Arc::new(permission_manager());
            let handed = AutopilotHandle::default();
            permissions.set_autopilot(Some(handed.clone()));
            let session = tab_session(TabRuntime {
                permissions: Some(permissions),
                ..TabRuntime::default()
            });
            let handle = session
                .spawn_with(false, None, false, None, Some(autopilot_params()))
                .await;

            handle.engage_autopilot(false);
            shutdown_interactive(handle).await;

            assert!(handed.is_engaged(), "{ONE_AUTOPILOT}");
        });
    }

    #[test]
    fn an_engagement_is_announced_once_and_an_interrupt_ends_it() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session
                .spawn_with(false, None, false, None, Some(autopilot_params()))
                .await;
            let autopilot = handle.autopilot.clone().expect(NO_AUTOPILOT);
            let interrupted = AutopilotEnd::Stopped {
                by: AutopilotStopper::Interrupt,
            };

            handle.engage_autopilot(false);
            handle.engage_autopilot(true);
            handle.interrupt().await.unwrap();

            assert_eq!(
                next_engagement_event(&handle.event_rx).await,
                AutopilotEvent::Engaged {
                    engagement: FIRST_ENGAGEMENT,
                    goal: None,
                },
                "{ANNOUNCED_ONCE}"
            );
            assert!(
                matches!(
                    next_engagement_event(&handle.event_rx).await,
                    AutopilotEvent::Ended { reason, engagement: FIRST_ENGAGEMENT, .. }
                        if reason == interrupted
                ),
                "{ANNOUNCED_ONCE}"
            );
            assert!(!autopilot.is_engaged(), "{INTERRUPT_ENDS}");
            assert!(
                !handle.end_autopilot(AutopilotStopper::Sdk),
                "{ANNOUNCED_ONCE}"
            );
            shutdown_interactive(handle).await;
            let stored = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta
                .autopilot
                .expect(INTERRUPT_ENDS);
            assert_eq!(
                (stored.engaged, stored.last_end),
                (false, Some(interrupted.clone())),
                "{INTERRUPT_ENDS}"
            );
            let [row] = SessionDatabase::open(&session.state_dir)
                .unwrap()
                .load_autopilot_engagements(session_id())
                .unwrap()
                .try_into()
                .unwrap();
            assert_eq!(
                (row.engagement, row.end, row.ended_at_ms.is_some()),
                (FIRST_ENGAGEMENT, Some(interrupted), true),
                "{ENGAGEMENT_LOGGED}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn the_plan_autopilot_chose_runs_in_build_mode_under_its_implement_message() {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            crate::tools::native::register(&session.registry, FeatureFlags::all()).unwrap();
            session.host_cwd = Some(session.project.clone());
            for private in [session.state_dir.persistent_path(), &session.project] {
                std::fs::set_permissions(private, Permissions::from_mode(PRIVATE_DIRECTORY_MODE))
                    .unwrap();
            }
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session
                .spawn_with(false, None, false, None, Some(autopilot_params()))
                .await;
            let autopilot = handle.autopilot.clone().expect(NO_AUTOPILOT);
            handle.engage_autopilot(false);
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE)),
                    PermissionMode::Yolo,
                )
                .await
                .unwrap();
            for response in [
                plan_write_response(),
                answer_text(PLAN_READY),
                answer_text(IMPLEMENT_VERDICT),
                text_answer(),
            ] {
                responses.send(response).unwrap();
            }

            handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            let planned = turn_events(&handle.event_rx).await;
            let chosen: Vec<_> = planned
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::Autopilot(AutopilotEvent::ImplementPlan { seq }) => Some(*seq),
                    _ => None,
                })
                .collect();
            let [seq] = chosen[..] else {
                panic!("{IMPLEMENTED}: {planned:?}");
            };
            wait_for_turn(&handle.event_rx).await;

            let requests = session.provider.requests.lock().unwrap().clone();
            let implement_run = requests.last().expect(IMPLEMENTED);
            assert!(
                implement_run.iter().any(|message| {
                    message.autopilot_event
                        == Some(AutopilotOrigin {
                            seq,
                            kind: AutopilotMessageKind::Implement,
                        })
                        && message
                            .user_text()
                            .is_some_and(|text| text.contains(PLAN_TEXT))
                }),
                "{IMPLEMENTED}"
            );
            assert_eq!(
                handle.mode_route.mode.load_full().as_deref(),
                Some(&AgentMode::Build),
                "{IMPLEMENTED}"
            );
            assert_eq!(
                autopilot.stored().map(|stored| stored.continuations),
                Some(1),
                "{COUNTED_ONCE}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_written_plan_is_announced_and_an_attach_sees_it() {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            crate::tools::native::register(&session.registry, FeatureFlags::all()).unwrap();
            session.host_cwd = Some(session.project.clone());
            for private in [session.state_dir.persistent_path(), &session.project] {
                std::fs::set_permissions(private, Permissions::from_mode(PRIVATE_DIRECTORY_MODE))
                    .unwrap();
            }
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn_with(false, None, false, None, None).await;
            let plan_path = session.project.join(PLAN_FILE);
            handle
                .set_mode(AgentMode::Plan(plan_path.clone()), PermissionMode::Yolo)
                .await
                .unwrap();
            for response in [plan_write_response(), answer_text(PLAN_READY)] {
                responses.send(response).unwrap();
            }

            handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            let planned = turn_events(&handle.event_rx).await;
            let attached = handle.events.subscribe().snapshot.state.plan;
            shutdown_interactive(handle).await;

            let announced: Vec<_> = planned
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::SessionState(change) => match change.as_ref() {
                        SessionStateChange::Plan { plan } => Some(plan),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            let [plan] = announced[..] else {
                panic!("{PLAN_ANNOUNCED}: {planned:?}");
            };
            assert_eq!(
                (plan.target(), plan.content()),
                (&PlanTarget::Local(plan_path), PLAN_TEXT),
                "{PLAN_ANNOUNCED}"
            );
            assert_eq!(attached.as_ref(), Some(plan), "{PLAN_ANNOUNCED}");
        });
    }

    #[test]
    fn the_plan_handoff_tells_only_a_main_plan_that_changed() {
        let handoff = PlanHandoff::default();
        let main = |event| Envelope {
            event,
            subagent: None,
            run_id: IMPLEMENT_RUN,
            task: None,
            workflow: None,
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
    fn a_resumed_engagement_keeps_its_budget_and_owes_its_goal_one_checkin() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let mut stored = SessionStore::open_in(
                session.state_dir.clone(),
                session_id(),
                &session.project.to_string_lossy(),
                MODEL_SPEC,
            )
            .unwrap();
            stored.goal.set(GOAL).unwrap();
            stored.session.meta.autopilot = Some(Box::new(StoredAutopilot {
                engaged: true,
                engagement: 1,
                owns_goal: true,
                engaged_at_ms: None,
                continuations: RESUMED_CONTINUATIONS,
                cost_usd: 0.0,
                subscription_cost_usd: 0.0,
                elapsed_ms: 0,
                retries: 0,
                last_end: None,
            }));
            stored.save().unwrap();
            drop(stored);

            let handle = session
                .spawn_with(false, None, false, None, Some(autopilot_params()))
                .await;
            let autopilot = handle.autopilot.clone().expect(NO_AUTOPILOT);
            session.started.recv_async().await.unwrap();

            let resumed = autopilot.stored().expect(RESUMED_ENGAGED);
            assert_eq!(
                (resumed.engaged, resumed.owns_goal, resumed.continuations),
                (true, true, RESUMED_CONTINUATIONS + 1),
                "{RESUMED_ENGAGED}"
            );
            let checkin = agent::goal_checkin_message(GOAL);
            assert!(
                session
                    .provider
                    .requests
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .iter()
                    .any(|message| message.first_text_content() == Some(checkin.as_str())),
                "{RESUMED_CHECKIN}"
            );
            responses.send(text_answer()).unwrap();
            responses.send(goal_met()).unwrap();
            let checked = turn_events(&handle.event_rx).await;
            assert!(
                checked
                    .iter()
                    .any(|event| matches!(event, AgentEvent::GoalFinished { .. })),
                "{RESUMED_CHECKIN}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn the_plan_handoff_takes_only_the_main_agent_s_choice_and_plan() {
        let handoff = PlanHandoff::default();
        let main = |event| Envelope {
            event,
            subagent: None,
            run_id: IMPLEMENT_RUN,
            task: None,
            workflow: None,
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
                workflow: None,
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
                    workflow: None,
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

    const GATE_HOLDS: &str = "a gating controller must hold each next turn until it lets it go";
    const GATE_LIFTED: &str = "withdrawing the gating controller must let its held turn go";
    const THIRD_PROMPT: &str = "one more";
    const ADOPTED: &str = "a settled selection must reach the /btw prefix without a turn";
    const DRAINED: &str = "a tab hears the drain of the run that emptied the queue, headless never";
    const RENDERS: &str = "only a tab's session offers HTML rendering, for as long as it lives";
    const RESTORE_REPORTED: &str = "a tab opens on a broken history, reports it and runs nothing";
    const TASK_HOST: &str = "only a tab's session builds a task continuation host";
    const COMPACTED_UNANNOUNCED: &str =
        "a compaction with no message behind it ends without queue events";
    const REARMED: &str = "only a prompt with something typed in it rearms background work";
    const PUBLISHED: &str = "the handle reads the prefix the session's sidecars publish";

    fn tab_session(tab: TabRuntime) -> WorkflowSession {
        WorkflowSession {
            tab,
            ..WorkflowSession::new(false)
        }
    }

    /// Envelopes the session sent, once it ended by itself or was closed.
    async fn ended_events(handle: InteractiveHandle) -> Vec<Envelope> {
        let InteractiveHandle {
            open,
            task,
            event_rx,
            ..
        } = handle;
        drop(open);
        task.await;
        iter::from_fn(|| event_rx.try_recv().ok()).collect()
    }

    fn assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
            ..Default::default()
        }
    }

    #[test_case(true ; "a_gate_holds_the_next_turn_until_its_controller_lets_it_go")]
    #[test_case(false ; "without_a_gate_the_next_turn_goes_at_once")]
    fn a_gating_controller_holds_each_next_turn(gated: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let controller = CaudraId::generate();
            if gated {
                handle.queue.allow_next_turn(controller, true);
            }
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let rewound = rewind_when_settled(&handle).await;

            if !gated {
                assert_eq!(
                    session.provider.user_prompts(),
                    [PROMPT, SECOND_PROMPT],
                    "{GATE_HOLDS}"
                );
                shutdown_interactive(handle).await;
                return;
            }
            assert_eq!(session.provider.user_prompts(), [PROMPT], "{GATE_HOLDS}");
            assert!(
                matches!(rewound, Err(RewindError::PromptsWaiting)),
                "{GATE_HOLDS}"
            );
            handle.queue.allow_next_turn(controller, true);
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            handle.queue.prompt(prompt(THIRD_PROMPT)).unwrap();
            queue_request(&handle, |reply| QueueRequest::WithdrawController {
                controller,
                reply,
            })
            .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT, SECOND_PROMPT, THIRD_PROMPT],
                "{GATE_LIFTED}"
            );
        });
    }

    #[test_case(true ; "an_adoption_puts_the_settled_selection_in_force")]
    #[test_case(false ; "without_one_the_prefix_keeps_its_selection")]
    fn a_settled_selection_is_adopted_without_a_turn(adopt: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            if adopt {
                handle.queue.sender().request_adoption(AgentInput {
                    thinking: ThinkingConfig::Adaptive,
                    ..prompt(PROMPT)
                });
            }
            // The loop claims an adoption before it answers a transition.
            let _ = handle.rewind(None).await;
            let thinking = handle.btw_prompt().load().opts.thinking.clone();
            let adoption_pending = handle.queue.sender().adoption_pending();
            shutdown_interactive(handle).await;

            assert!(!adoption_pending, "{ADOPTED}");
            assert_eq!(
                thinking,
                if adopt {
                    ThinkingConfig::Adaptive
                } else {
                    ThinkingConfig::Off
                },
                "{ADOPTED}"
            );
            assert!(session.provider.models().is_empty(), "{ADOPTED}");
        });
    }

    const GATE_WAITED: &str = "a run waits for its client's gate before it starts";
    const GATE_REFUSED: &str =
        "while its client refuses runs, a run fails as session_stop and nothing settled is adopted";
    const STOP_REFUSED: &str = "the session's work could not be stopped";
    const PICKED_THINKING: &str = "high";
    const STALE_PICK: &str = "a tab holding the model slot drops a pick still pending as a run starts, and any other session applies it";

    /// A client's gate: a run waits while `held` is locked, and none may start while `refusal`
    /// names why.
    struct ClientGate {
        held: smol::lock::Mutex<()>,
        entered: flume::Sender<()>,
        refusal: Option<&'static str>,
    }

    impl RunGate for ClientGate {
        fn enter(&self) -> Pin<Box<dyn Future<Output = RunPass<'_>> + Send + '_>> {
            Box::pin(async {
                let _ = self.entered.send(());
                Box::new(self.held.lock().await) as RunPass<'_>
            })
        }

        fn admission_error(&self) -> Option<&'static str> {
            self.refusal
        }
    }

    fn client_gate(refusal: Option<&'static str>) -> (Arc<ClientGate>, flume::Receiver<()>) {
        let (entered, entries) = flume::unbounded();
        let gate = ClientGate {
            held: smol::lock::Mutex::new(()),
            entered,
            refusal,
        };
        (Arc::new(gate), entries)
    }

    #[test_case(true ; "while_a_person_chooses")]
    #[test_case(false ; "while_its_client_refuses_runs")]
    fn a_tab_refuses_a_goal_as_its_client_does(choosing: bool) {
        smol::block_on(async {
            let (refusal, tab) = if choosing {
                let choice: SubmissionRefusal = Arc::new(|| Some(CHOICE_PENDING));
                (
                    CHOICE_PENDING,
                    TabRuntime {
                        submission_refusal: Some(choice),
                        ..TabRuntime::default()
                    },
                )
            } else {
                (
                    STOP_REFUSED,
                    TabRuntime {
                        run_gate: Some(client_gate(Some(STOP_REFUSED)).0),
                        ..TabRuntime::default()
                    },
                )
            };
            let session = tab_session(tab);
            let handle = session.spawn(false).await;
            handle.goal.set(GOAL).unwrap();

            let admitted = command(&handle, |reply| {
                SessionCommand::Goal(GoalRequest::Set {
                    condition: OTHER_GOAL.into(),
                    reply,
                })
            })
            .await;
            let active = handle.goal.active_condition();
            shutdown_interactive(handle).await;

            assert!(
                matches!(
                    admitted,
                    Ok(GoalAdmission::Refused(QueueRefusal::AdmissionBlocked(ref message)))
                        if message == refusal
                ),
                "{REFUSED_AS_THE_TUI_DOES}: {admitted:?}"
            );
            assert_eq!(active.as_deref(), Some(GOAL), "{REFUSED_AS_THE_TUI_DOES}");
        });
    }

    /// The TUI saves a continuation limit as it is set, so a session its runtime writes is
    /// saved before the change is answered, and one its client writes is left to the client.
    #[test_case(Duty::Runtime, Some(GOAL_LIMIT) ; "by_its_runtime")]
    #[test_case(Duty::Client, None ; "by_its_client")]
    fn a_continuation_limit_is_saved_as_it_is_set(persistence: Duty, saved: Option<u32>) {
        const SAVED_AS_SET: &str =
            "a continuation limit is stored by whoever writes the session, as it is set";
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                persistence,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;

            let answered = command(&handle, |reply| {
                SessionCommand::Goal(GoalRequest::SetContinuationLimit {
                    limit: GOAL_LIMIT,
                    reply,
                })
            })
            .await;
            let stored = StoredSession::load(session_id(), &session.state_dir)
                .ok()
                .and_then(|stored| stored.meta.goal_continuation_limit);
            shutdown_interactive(handle).await;

            assert!(answered.is_ok(), "{SAVED_AS_SET}: {answered:?}");
            assert_eq!(stored, saved, "{SAVED_AS_SET}");
        });
    }

    #[test]
    fn a_run_waits_while_its_client_holds_the_gate() {
        smol::block_on(async {
            let (gate, entries) = client_gate(None);
            let session = tab_session(TabRuntime {
                run_gate: Some(Arc::clone(&gate) as Arc<dyn RunGate>),
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let held = gate.held.lock().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let entered =
                futures_lite::future::or(async { entries.recv_async().await.is_ok() }, async {
                    wait_for_turn(&handle.event_rx).await;
                    false
                })
                .await;
            assert!(entered, "{GATE_WAITED}");
            let asked_while_held = session.provider.user_prompts();
            drop(held);
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert!(asked_while_held.is_empty(), "{GATE_WAITED}");
            assert_eq!(session.provider.user_prompts(), [PROMPT], "{GATE_WAITED}");
        });
    }

    #[test]
    fn a_refused_run_fails_as_session_stop_and_adopts_nothing() {
        smol::block_on(async {
            let (gate, _entries) = client_gate(Some(STOP_REFUSED));
            let session = tab_session(TabRuntime {
                run_gate: Some(gate),
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            handle.queue.sender().request_adoption(AgentInput {
                thinking: ThinkingConfig::Adaptive,
                ..prompt(PROMPT)
            });
            // The loop claims an adoption before it answers a transition.
            let _ = handle.rewind(None).await;
            let thinking = handle.btw_prompt().load().opts.thinking.clone();
            let adoption_pending = handle.queue.sender().adoption_pending();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let errors: Vec<String> = ended_events(handle)
                .await
                .into_iter()
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::Error { message } => Some(message),
                    _ => None,
                })
                .collect();

            let refused = AgentError::Tool {
                tool: SESSION_STOP.into(),
                message: STOP_REFUSED.into(),
            };
            assert_eq!(errors, [refused.user_message()], "{GATE_REFUSED}");
            assert!(session.provider.user_prompts().is_empty(), "{GATE_REFUSED}");
            assert!(!adoption_pending, "{GATE_REFUSED}");
            assert_eq!(thinking, ThinkingConfig::Off, "{GATE_REFUSED}");
        });
    }

    #[test_case(true ; "a_tab_holding_the_model_slot_drops_it")]
    #[test_case(false ; "an_idle_live_switch_applies_to_the_next_run")]
    fn a_pick_pending_as_a_run_starts(tab_holds_the_slot: bool) {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let provider: Arc<dyn Provider> = session.provider.clone();
            let slot = ModelSlot {
                model: session.model.clone(),
                provider,
                home: None,
            };
            let session = WorkflowSession {
                tab: TabRuntime {
                    model: tab_holds_the_slot.then(|| Arc::new(ArcSwap::from_pointee(slot))),
                    ..TabRuntime::default()
                },
                ..session
            };
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            command(&handle, |reply| SessionCommand::SwitchConversation {
                task_id: None,
                model: None,
                thinking: Some(PICKED_THINKING.into()),
                reply,
            })
            .await
            .unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            shutdown_interactive(handle).await;

            let asked: Vec<String> = session
                .provider
                .thinking
                .lock()
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(asked.len(), 2, "{STALE_PICK}");
            assert_ne!(asked[0], PICKED_THINKING, "{STALE_PICK}");
            assert_eq!(
                asked[1] == PICKED_THINKING,
                !tab_holds_the_slot,
                "{STALE_PICK}"
            );
        });
    }

    #[test_case(true ; "a_tab_hears_the_drain")]
    #[test_case(false ; "headless_never_hears_it")]
    fn the_queue_drain_follows_the_run_that_emptied_it(announce_drain: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                announce_drain,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;
            let drained: Vec<u64> = ended_events(handle)
                .await
                .into_iter()
                .filter(|envelope| matches!(envelope.event, AgentEvent::QueueDrained))
                .map(|envelope| envelope.run_id)
                .collect();

            let expected: &[u64] = if announce_drain { &[run] } else { &[] };
            assert_eq!(drained, expected, "{DRAINED}");
        });
    }

    #[test_case(true ; "a_tab_renders_html")]
    #[test_case(false ; "headless_does_not")]
    fn a_tab_session_hosts_html_rendering_while_it_lives(render_html: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                render_html,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let while_open = crate::code::render::available(session_id());
            shutdown_interactive(handle).await;

            assert_eq!(while_open, render_html, "{RENDERS}");
            assert!(!crate::code::render::available(session_id()), "{RENDERS}");
        });
    }

    #[test_case(true ; "a_tab_opens_and_reports_it")]
    #[test_case(false ; "headless_fails_to_start")]
    fn a_history_that_fails_to_restore(open_on_restore_error: bool) {
        smol::block_on(async {
            let session = WorkflowSession {
                history: vec![Message::user(PROMPT.into()), assistant(ANSWER)],
                duplicated_history: true,
                ..tab_session(TabRuntime {
                    open_on_restore_error,
                    ..TabRuntime::default()
                })
            };
            let spawned = session.try_spawn_with(false, None, false, None, None).await;
            if !open_on_restore_error {
                assert!(
                    spawned.is_err_and(|error| error.0.starts_with(RESTORE_FAILED)),
                    "{RESTORE_REPORTED}"
                );
                return;
            }
            let handle = spawned.unwrap();
            let InteractiveHandle {
                task,
                event_rx,
                queue,
                ..
            } = handle;
            // The session ends by itself, before anything could reach it.
            task.await;
            let errors: Vec<String> = iter::from_fn(|| event_rx.try_recv().ok())
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::Error { message } => Some(message),
                    _ => None,
                })
                .collect();

            assert!(
                matches!(errors.as_slice(), [message] if message.starts_with(RESTORE_FAILED)),
                "{RESTORE_REPORTED}: {errors:?}"
            );
            assert!(
                matches!(queue.prompt(prompt(PROMPT)), Err(ControlError::Closed)),
                "{RESTORE_REPORTED}"
            );
            assert!(session.provider.models().is_empty(), "{RESTORE_REPORTED}");
        });
    }

    #[test_case(true ; "a_tab_gets_one")]
    #[test_case(false ; "headless_does_not")]
    fn a_tab_session_builds_its_task_host(task_host: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                task_host,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let built = handle.task_host().is_some();
            shutdown_interactive(handle).await;

            assert_eq!(built, task_host, "{TASK_HOST}");
        });
    }

    #[test]
    fn a_reader_stops_the_subagents_the_sessions_tasks_register() {
        const CHILD: &str = "registered-child";
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                task_host: true,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let (trigger, token) = CancelToken::new();
            handle
                .task_host()
                .unwrap()
                .subagent_cancels
                .insert(CHILD.into(), trigger);
            let seen = handle.subagent_cancels.active_count();
            handle
                .run_command(AgentCommand::CancelSubagent {
                    tool_use_id: CHILD.into(),
                })
                .unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(seen, 1);
            assert!(token.is_cancelled());
        });
    }

    #[test]
    fn a_compaction_with_no_message_ends_without_queue_events() {
        smol::block_on(async {
            let session = WorkflowSession {
                history: vec![Message::user(PROMPT.into()), assistant(ANSWER)],
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn(false).await;
            let (reply, response) = ControlReply::channel();
            handle
                .request(SessionCommand::Compact { reply }.into())
                .unwrap();
            response.recv_async().await.unwrap().unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let events = ended_events(handle).await;

            assert!(
                !events.iter().any(|envelope| matches!(
                    envelope.event,
                    AgentEvent::QueueCompactStarted { .. }
                        | AgentEvent::QueueCompactFinished { .. }
                )),
                "{COMPACTED_UNANNOUNCED}"
            );
        });
    }

    #[test]
    fn only_typed_input_rearms_background_work() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let background = handle.background.clone().unwrap();
            handle.interrupt().await.unwrap();
            let admitted = || async { background.workflow_admission().await.is_ok() };

            handle.queue.prompt(prompt("")).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let after_automatic = admitted().await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let after_typed = admitted().await;
            shutdown_interactive(handle).await;

            assert!(!after_automatic, "{REARMED}");
            assert!(after_typed, "{REARMED}");
        });
    }

    #[test]
    fn the_handle_reads_what_the_sidecars_publish() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let system = handle.btw_prompt().load().system.clone();
            shutdown_interactive(handle).await;

            assert!(!system.is_empty(), "{PUBLISHED}");
        });
    }

    const CLIENT_RUN: u64 = 7;
    const NUMBERED: &str =
        "a run takes the id the runtime gives it, not the one it was queued under";
    const RECORD_KEPT: &str = "a session writes its record only when its client does not";
    const WAKES_LEFT: &str = "a mailbox wake starts one automatic run";
    const QUEUED_AFTER_RUN: &str = "what a client queues after a run must still run";

    #[test]
    fn a_run_takes_the_id_the_runtime_gives_it() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn(false).await;
            handle.queue.sender().push(QueueItem::prepared(
                prompt(PROMPT),
                CLIENT_RUN,
                PromptAdmission::Queue,
                None,
            ));
            let run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_ne!(run, CLIENT_RUN, "{NUMBERED}");
        });
    }

    /// The TUI queues a `/compact` and a prompt typed after a run, and waits for each to drain.
    #[test]
    fn what_a_client_queues_after_a_run_still_runs() {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                announce_drain: true,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            handle.queue.compact(None, None).unwrap();
            let compacted = within(QUEUED_AFTER_RUN, run_ended(&handle.event_rx)).await;
            within(QUEUED_AFTER_RUN, async {
                while !matches!(
                    handle
                        .event_rx
                        .recv_async()
                        .await
                        .expect(EVENTS_CLOSED)
                        .event,
                    AgentEvent::QueueDrained
                ) {}
            })
            .await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            within(QUEUED_AFTER_RUN, turn_run_id(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(compacted, DoneReason::EndTurn, "{QUEUED_AFTER_RUN}");
        });
    }

    #[test_case(true ; "while_another_holds_its_record")]
    #[test_case(false ; "while_its_writer_stalls")]
    fn a_session_its_client_stores_is_named_at_once(record_held: bool) {
        const TITLE: &str = "named while storage stalls";
        const NAMED_AT_ONCE: &str =
            "a client that stores the record must never wait on it or a save to name the session";
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                persistence: Duty::Client,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let controller = handle.events.subscribe();
            let store = handle.store.upgrade().unwrap();
            let held = if record_held {
                Some(store.lock().await)
            } else {
                None
            };
            let paused = (!record_held).then(|| handle.writer.upgrade().unwrap().pause());

            let (reply, response) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::SetTitle {
                        title: TITLE.into(),
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            assert!(matches!(response.try_recv(), Ok(Ok(()))), "{NAMED_AT_ONCE}");
            drop((held, paused));
            state_changes(&controller, TITLE).await;
            shutdown_interactive(handle).await;
        });
    }

    /// What the session answered `request` with before the caller's next step, if it did.
    fn answered_at_once<T: Send + 'static>(
        handle: &InteractiveHandle,
        request: impl FnOnce(ControlReply<T>) -> GoalRequest,
    ) -> Option<T> {
        let (reply, response) = ControlReply::channel();
        handle
            .request(SessionCommand::Goal(request(reply)).into())
            .unwrap();
        response.try_recv().ok()?.ok()
    }

    #[test_case(Duty::Client, true, true ; "set_while_another_holds_the_record_its_client_stores")]
    #[test_case(Duty::Client, true, false ; "set_while_the_writer_its_client_saves_through_stalls")]
    #[test_case(Duty::Client, false, true ; "cleared_while_another_holds_the_record_its_client_stores")]
    #[test_case(Duty::Client, false, false ; "cleared_while_the_writer_its_client_saves_through_stalls")]
    #[test_case(Duty::Runtime, true, true ; "set_while_another_holds_its_record")]
    #[test_case(Duty::Runtime, true, false ; "set_while_its_writer_stalls")]
    #[test_case(Duty::Runtime, false, true ; "cleared_while_another_holds_its_record")]
    #[test_case(Duty::Runtime, false, false ; "cleared_while_its_writer_stalls")]
    fn a_goal_change_never_waits_on_the_record(persistence: Duty, set: bool, record_held: bool) {
        const CHANGED_AT_ONCE: &str =
            "a goal set or cleared must never wait on the record or a save to answer";
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                persistence,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            handle.goal.set(GOAL).unwrap();
            let store = handle.store.upgrade().unwrap();
            let held = if record_held {
                Some(store.lock().await)
            } else {
                None
            };
            let paused = (!record_held).then(|| handle.writer.upgrade().unwrap().pause());

            let answered = if set {
                let admitted = answered_at_once(&handle, |reply| GoalRequest::Set {
                    condition: OTHER_GOAL.into(),
                    reply,
                });
                matches!(admitted, Some(GoalAdmission::Started { .. }))
            } else {
                answered_at_once(&handle, |reply| GoalRequest::Clear { reply })
                    .flatten()
                    .is_some()
            };
            handle.goal.clear();
            drop((held, paused));
            handle.written().await;
            let logged: Vec<String> = logged_goals(&session.state_dir)
                .into_iter()
                .map(|(_, condition, _)| condition)
                .collect();
            shutdown_interactive(handle).await;

            assert!(answered, "{CHANGED_AT_ONCE}");
            let expected: &[&str] = match (persistence, set) {
                (Duty::Client, _) => &[],
                (Duty::Runtime, true) => &[GOAL, OTHER_GOAL],
                (Duty::Runtime, false) => &[GOAL],
            };
            assert_eq!(logged, expected, "{GOAL_SET_LOGGED}");
        });
    }

    #[test_case(Duty::Runtime ; "the_runtime_saves_it")]
    #[test_case(Duty::Client ; "its_client_saves_it")]
    fn a_stopped_task_takes_a_switch_for_its_next_continuation(persistence: Duty) {
        const STOPPED_TASK: &str = "stopped-task";
        const RETARGETED: &str = "a stopped task must keep a switch for its next continuation";
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                persistence,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let history = handle.shares.subagent_history.clone();
            history.reserve(STOPPED_TASK).unwrap().complete(Vec::new());

            command(&handle, |reply| SessionCommand::Conversation {
                task_id: Some(STOPPED_TASK.into()),
                command: LiveCommand::Switch(Box::new(SettingsChange::thinking(
                    ThinkingConfig::Off,
                ))),
                reply,
            })
            .await
            .unwrap();
            shutdown_interactive(handle).await;

            let switched = Some(StoredThinking::from(ThinkingConfig::Off));
            let held = history.snapshot().records()[STOPPED_TASK]
                .spec()
                .and_then(|spec| spec.thinking.clone());
            assert_eq!(held, switched, "{RETARGETED}");
            if persistence == Duty::Runtime {
                let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
                assert_eq!(
                    stored.subagent_task_specs()[STOPPED_TASK].thinking,
                    switched,
                    "{RETARGETED}"
                );
            }
        });
    }

    /// A running task whose lease already ended still holds a stopped record, so the answer
    /// is the runtime's own choice, not what the store reads afterwards.
    #[test_case(true ; "a_running_task_is_switched_live")]
    #[test_case(false ; "a_stopped_task_is_retargeted")]
    fn a_task_switch_answers_what_it_did(running: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                persistence: Duty::Client,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let history = handle.shares.subagent_history.clone();
            history.reserve(CHILD_TASK).unwrap().complete(Vec::new());
            let control = ConversationControl::default();
            if running {
                handle.task_conversations.observe(&Envelope {
                    event: AgentEvent::TextDelta {
                        text: ANSWER.into(),
                    },
                    subagent: Some(SubagentInfo {
                        control: Some(control.clone()),
                        ..child()
                    }),
                    run_id: CONTROL_RUN_ID,
                    task: None,
                    workflow: None,
                });
            }

            let switched = command(&handle, |reply| SessionCommand::SwitchTask {
                task_id: CHILD_TASK.into(),
                change: Box::new(SettingsChange::thinking(ThinkingConfig::Off)),
                reply,
            })
            .await
            .unwrap();
            shutdown_interactive(handle).await;

            let held = history.snapshot().records()[CHILD_TASK].spec().cloned();
            let expected = if running {
                TaskSwitched::Live
            } else {
                TaskSwitched::Retargeted(held.unwrap())
            };
            assert_eq!(switched, expected);
            assert_eq!(control.live.is_pending(), running);
        });
    }

    #[test]
    fn a_session_its_client_stores_moves_while_its_writer_stalls() {
        const MOVED_AT_ONCE: &str =
            "a client that stores the record must never wait on a save for its session to move";
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                persistence: Duty::Client,
                ..TabRuntime::default()
            });
            let other = session.project.with_file_name("other");
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(false).await;
            let paused = handle.writer.upgrade().unwrap().pause();

            let moved = transition(
                &handle,
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: other,
                    permissions: PermissionsConfig::default(),
                })),
            )
            .await;
            drop(paused);
            shutdown_interactive(handle).await;

            assert!(moved.is_ok(), "{MOVED_AT_ONCE}: {moved:?}");
        });
    }

    #[test_case(Duty::Runtime ; "the_runtime_stores_the_session")]
    #[test_case(Duty::Client ; "the_client_keeps_the_record")]
    fn a_session_writes_its_record_unless_its_client_does(persistence: Duty) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                persistence,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let stored = StoredSession::load(session_id(), &session.state_dir);
            match persistence {
                Duty::Runtime => assert!(!stored.unwrap().messages().is_empty(), "{RECORD_KEPT}"),
                Duty::Client => assert!(
                    matches!(
                        stored,
                        Err(SessionError::Storage(StorageError::NotFound(_)))
                    ),
                    "{RECORD_KEPT}"
                ),
            }
        });
    }

    #[test]
    fn a_mailbox_wake_starts_one_automatic_run() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn_session(false, None, true).await;
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            // The loop answers a rewind only once nothing it may claim waits.
            for _ in 0..2 {
                let _ = handle.rewind(None).await;
            }
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true], "{WAKES_LEFT}");
        });
    }

    const TURN_HOLD_IGNORED: &str =
        "a wake waits while a controller holds the next turn, and runs once it lets go";
    const AUTOMATIC_READINESS_IGNORED: &str = "a wake waits until its controller lets it go, then runs while that controller still holds the queued turn";
    const STOP_LATCH_IGNORED: &str = "after the session's work failed to stop, runs fail as session_stop until a stop goes through";
    const RUN_STARTS_MISSED: &str =
        "every subscribed reader sees each run start, beside the one consumer of run_rx";
    const OPENING_RUN_MISSED: &str =
        "a front end that subscribed before the session opened hears the resume it opens with";
    const INTERRUPT_MISCOUNTED: &str =
        "a failed run counts the interrupts behind it from the run id its client queued it under";
    const CLIENT_QUEUED_RUN: u64 = 5;
    /// The generation a runtime that numbers no client's runs starts in.
    const FIRST_GENERATION: u64 = 0;

    #[test]
    fn a_held_turn_holds_a_wake_until_its_controller_lets_it_go() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let controller = CaudraId::generate();
            handle.queue.allow_next_turn(controller, false);
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            // The loop answers a rewind only once nothing it may claim waits.
            for _ in 0..2 {
                let _ = handle.rewind(None).await;
            }
            let held = handle.run_rx.try_iter().count();
            handle.queue.allow_next_turn(controller, true);
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let released: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(held, 0, "{TURN_HOLD_IGNORED}");
            assert_eq!(released, [true], "{TURN_HOLD_IGNORED}");
        });
    }

    /// A front end that holds its queued turns while session work settles still lets the wake
    /// that delivers that work go, once it says so of the runs nobody prompted.
    #[test]
    fn a_wake_runs_once_its_controller_lets_it_go_while_the_queued_turn_stays_held() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let controller = CaudraId::generate();
            handle.queue.allow_next_turn(controller, false);
            handle.queue.allow_automatic_runs(controller, false, None);
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            // The loop answers a rewind only once nothing it may claim waits.
            for _ in 0..2 {
                let _ = handle.rewind(None).await;
            }
            let held = handle.run_rx.try_iter().count();
            handle.queue.allow_automatic_runs(controller, true, None);
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let runs: Vec<_> = handle
                .run_rx
                .try_iter()
                .map(|run| (run.automatic, run.started_by))
                .collect();
            let turn_held = handle.queue.turn_held();
            shutdown_interactive(handle).await;

            assert_eq!(held, 0, "{AUTOMATIC_READINESS_IGNORED}");
            assert_eq!(
                runs,
                [(true, Some(StartedBy::Mailbox))],
                "{AUTOMATIC_READINESS_IGNORED}"
            );
            assert!(turn_held, "{AUTOMATIC_READINESS_IGNORED}");
        });
    }

    #[test]
    fn a_failed_stop_refuses_the_next_run() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(true).await;
            handle.runtimes().retire_workflow().await;
            handle.cancel_tx.send(()).unwrap();
            // The loop takes a stop before it answers a transition.
            let _ = handle.rewind(None).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let errors: Vec<String> = ended_events(handle)
                .await
                .into_iter()
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::Error { message } => Some(message),
                    _ => None,
                })
                .collect();

            let refused = AgentError::Tool {
                tool: SESSION_STOP.into(),
                message: STOP_FAILED_REFUSAL.into(),
            };
            assert_eq!(errors, [refused.user_message()], "{STOP_LATCH_IGNORED}");
            assert!(
                session.provider.user_prompts().is_empty(),
                "{STOP_LATCH_IGNORED}"
            );
        });
    }

    #[test]
    fn a_stop_that_goes_through_lifts_the_refusal() {
        smol::block_on(async {
            let fails = Arc::new(AtomicBool::new(true));
            let answers = Arc::clone(&fails);
            let workflow = WorkflowHandle::scripted(move |_| {
                if answers.load(Ordering::Acquire) {
                    Err(WorkflowError::Unavailable)
                } else {
                    Ok(WorkflowResponse::Runs(Vec::new()))
                }
            });
            let latch = StopLatch::default();
            latch.stop(None, Some(&workflow)).await;
            let failed = latch.refusal();
            fails.store(false, Ordering::Release);
            latch.stop(None, Some(&workflow)).await;

            assert_eq!(
                (failed, latch.refusal()),
                (Some(STOP_FAILED_REFUSAL), None),
                "{STOP_LATCH_IGNORED}"
            );
        });
    }

    #[test_case(true ; "beside_the_run_rx_consumer")]
    #[test_case(false ; "without_background_delivery")]
    fn every_reader_of_run_starts_sees_each_run(background: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, background).await;
            let readers = [handle.run_starts.subscribe(), handle.run_starts.subscribe()];
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let consumed = handle.run_rx.try_iter().count();
            shutdown_interactive(handle).await;

            let seen = readers.map(|reader| reader.try_iter().count());
            assert_eq!(seen, [1, 1], "{RUN_STARTS_MISSED}");
            assert_eq!(consumed, usize::from(background), "{RUN_STARTS_MISSED}");
        });
    }

    #[test]
    fn a_reader_of_the_tabs_run_starts_hears_the_resume_the_session_opens_with() {
        smol::block_on(async {
            let tab = TabRuntime::default();
            let reader = tab.run_starts.subscribe();
            let session = WorkflowSession {
                history: vec![Message::user(PROMPT.into())],
                tab,
                ..WorkflowSession::new(false)
            };
            store_interrupted(&session);
            let handle = session.spawn_session(false, None, true).await;
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let started: Vec<_> = reader.try_iter().map(|run| run.started_by).collect();
            assert_eq!(started, [Some(StartedBy::Resume)], "{OPENING_RUN_MISSED}");
        });
    }

    #[test_case(0, false ; "an_interrupt_queued_under_the_run_waits_for_the_client")]
    #[test_case(1, true ; "an_interrupt_queued_after_it_runs_next")]
    fn a_failed_run_counts_interrupts_from_the_id_its_client_queued_it_under(
        behind: u64,
        proceeds: bool,
    ) {
        let (sender, receiver) = queue();
        sender.push(QueueItem::prepared(
            prompt(SECOND_PROMPT),
            CLIENT_QUEUED_RUN + behind,
            PromptAdmission::Interrupt,
            None,
        ));
        let next = NextInput::Prompt(QueuedPrompts {
            queued_run: CLIENT_QUEUED_RUN,
            ..QueuedPrompts::default()
        });
        let mut run = QueuedRun::start(&receiver, &next, FIRST_GENERATION);
        run.failed = true;
        drop(run);

        assert_eq!(
            !receiver.claim_idle(FIRST_GENERATION).is_empty(),
            proceeds,
            "{INTERRUPT_MISCOUNTED}"
        );
    }

    const DISPLAYED_UNANNOUNCED: &str =
        "a prompt its client already shows runs without being announced as consumed";
    const DISPLAYED_UNBATCHED: &str = "a prompt its client already shows never joins a batch";
    const RUN_FAILED: &str = "the run failed";
    const PAUSED_AFTER_FAILURE: &str =
        "a failed run pauses the queue only while a controller gates the session's turns";
    const ROUTE_SELECTED: &str = "a prompt nobody wrote takes the selected route";
    const SELECTED_MODEL_ID: &str = "claude-selected";
    const COMMITTED_MODEL_ID: &str = "claude-committed";

    /// A prompt its client queued already shown, as the TUI queues one.
    fn displayed(input: AgentInput, run_id: u64) -> QueueItem {
        QueueItem::Message {
            text: input.message.clone(),
            prepared: true,
            image_count: 0,
            paste_ranges: Vec::new(),
            input: Box::new(input),
            run_id,
            admission: PromptAdmission::Queue,
            displayed: true,
            controller: None,
        }
    }

    /// An input nobody wrote, as a client queues a wake. With no preamble it only wakes the
    /// conversation for its peers.
    fn wake(preamble: Vec<Message>) -> AgentInput {
        AgentInput {
            preamble,
            ..prompt("")
        }
    }

    #[test]
    fn a_prompt_its_client_already_shows_runs_unannounced() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            handle
                .queue
                .sender()
                .push(displayed(prompt(PROMPT), handle.cancels.min_run_id()));
            let mut announced = false;
            loop {
                let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                match envelope.event {
                    AgentEvent::QueueItemConsumed { .. }
                    | AgentEvent::QueueBatchConsumed { .. } => {
                        announced = true;
                    }
                    AgentEvent::Done { .. } if envelope.subagent.is_none() => break,
                    AgentEvent::Error { message } => panic!("turn failed: {message}"),
                    _ => {}
                }
            }
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT],
                "{DISPLAYED_UNANNOUNCED}"
            );
            assert!(!announced, "{DISPLAYED_UNANNOUNCED}");
        });
    }

    #[test]
    fn a_batch_leaves_out_a_prompt_its_client_already_shows() {
        let claimed = NextInput::claimed(vec![
            (QueueItemId::new(), displayed(prompt(PROMPT), 1)),
            (
                QueueItemId::new(),
                QueueItem::prepared(prompt(SECOND_PROMPT), 1, PromptAdmission::Queue, None),
            ),
        ]);

        let NextInput::Prompt(prompts) = claimed else {
            panic!("{DISPLAYED_UNBATCHED}");
        };
        let messages: Vec<_> = prompts
            .inputs
            .iter()
            .map(|input| input.message.as_str())
            .collect();
        assert_eq!(messages, [SECOND_PROMPT], "{DISPLAYED_UNBATCHED}");
        assert_eq!(prompts.consumed.len(), 1, "{DISPLAYED_UNBATCHED}");
    }

    /// Only a controller that gates the session's turns lifts the pause a failed run leaves, so
    /// the queue pauses only while one does: its next turn waits once the controller lets it go.
    #[test_case(false ; "without_a_gating_controller_the_queue_runs_on")]
    #[test_case(true ; "a_gating_controller_finds_it_paused")]
    fn a_failed_run_pauses_the_queue_for_a_gating_controller(gated: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            session
                .provider
                .errors
                .lock()
                .unwrap()
                .push(AgentError::Config {
                    message: RUN_FAILED.into(),
                });
            let handle = session.spawn(false).await;
            let controller = gated.then(CaudraId::generate);
            if let Some(controller) = controller {
                handle.queue.allow_next_turn(controller, true);
            }
            handle.queue.sender().set_paused(true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            handle.queue.sender().set_paused(false);
            while !matches!(
                handle
                    .event_rx
                    .recv_async()
                    .await
                    .expect(EVENTS_CLOSED)
                    .event,
                AgentEvent::Error { .. }
            ) {}
            let mut rewound = rewind_when_settled(&handle).await;
            if let Some(controller) = controller {
                handle.queue.allow_next_turn(controller, true);
                rewound = rewind_when_settled(&handle).await;
            }
            shutdown_interactive(handle).await;

            let prompts = session.provider.user_prompts();
            if gated {
                assert_eq!(prompts, [PROMPT], "{PAUSED_AFTER_FAILURE}");
                assert!(
                    matches!(rewound, Err(RewindError::PromptsWaiting)),
                    "{PAUSED_AFTER_FAILURE}"
                );
            } else {
                assert_eq!(prompts, [PROMPT, SECOND_PROMPT], "{PAUSED_AFTER_FAILURE}");
            }
        });
    }

    #[cfg(unix)]
    const PICKED_AS_PEER: &str =
        "a peer wake a tab's runtime picked asks no model once its messages are taken";

    /// A tab's runtime picks a peer wake, and its messages are gone before the run takes them
    /// in.
    #[cfg(unix)]
    #[test]
    fn a_peer_wake_a_tabs_runtime_picked_runs_as_one() {
        smol::block_on(async {
            let directory = tempfile::Builder::new()
                .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let cwd = directory.path().canonicalize().unwrap();
            let host = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
            let session = WorkflowSession {
                peer_host: Some(Arc::clone(&host)),
                messaging: MessagingConfig {
                    inbound: caudra_config::InboundPolicy::Accept,
                    ..MessagingConfig::default()
                },
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn_session(false, None, true).await;
            let (held, release) = handle.pick_hold.arm();
            let sender = host
                .register(PeerDescriptor {
                    session_id: CaudraId::generate(),
                    name: PEER_REQUEST.into(),
                    cwd,
                    mode: AgentMode::Build,
                    permission_mode: PermissionMode::Ask,
                    inbound: caudra_config::InboundPolicy::Auto,
                    blocked: false,
                    busy: false,
                })
                .unwrap();
            let target = sender
                .list_named()
                .await
                .unwrap()
                .into_iter()
                .find(|peer| peer.cwd == session.project)
                .expect(PICKED_AS_PEER)
                .target;
            sender
                .send_named(&target, PEERED, None, PEER_REQUEST)
                .await
                .unwrap();
            within(TURN_NEVER_ENDED, held.recv_async()).await.unwrap();
            handle
                .peer()
                .current()
                .and_then(|peer| peer.claim())
                .expect(PICKED_AS_PEER)
                .commit();
            release.send(()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let runs: Vec<_> = handle.run_rx.try_iter().map(|run| run.automatic).collect();
            shutdown_interactive(handle).await;

            assert_eq!(runs, [true], "{PICKED_AS_PEER}");
            assert!(
                session.provider.requests.lock().unwrap().is_empty(),
                "{PICKED_AS_PEER}"
            );
        });
    }

    #[test]
    fn a_prompt_nobody_wrote_takes_the_selected_route() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn(false).await;
            let shares = handle.shares();
            let slot = |id: &str| {
                let current = shares.model_slot.load_full();
                let mut model = current.model.clone();
                model.id = id.into();
                Arc::new(ModelSlot {
                    model,
                    provider: Arc::clone(&current.provider),
                    home: None,
                })
            };
            shares.effective_model_slot.store(slot(COMMITTED_MODEL_ID));
            shares.model_slot.store(slot(SELECTED_MODEL_ID));
            handle
                .queue
                .prompt(wake(vec![Message::observation(PROMPT.into())]))
                .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.models(),
                [SELECTED_MODEL_ID],
                "{ROUTE_SELECTED}"
            );
        });
    }

    const FOLLOWS_THE_SWITCH: &str =
        "work outside a tab's turns runs on the model the tab switched its slot to";
    const PICK_KEPT: &str = "a model a tab picks while a run streams outlasts the run";
    const COMPACTS_ON_PICK: &str =
        "a compaction between runs summarizes on the model the tab picked";

    /// A tab session over `session`'s provider that hands over its model slot, and the slot.
    fn slotted(mut session: WorkflowSession) -> (WorkflowSession, Arc<ArcSwap<ModelSlot>>) {
        let slot = Arc::new(ArcSwap::from_pointee(ModelSlot {
            model: session.model.clone(),
            provider: Arc::clone(&session.provider) as Arc<dyn Provider>,
            home: None,
        }));
        session.tab.model = Some(Arc::clone(&slot));
        (session, slot)
    }

    fn picked(slot: &ArcSwap<ModelSlot>) -> Arc<ModelSlot> {
        let current = slot.load_full();
        let mut model = current.model.clone();
        model.id = SELECTED_MODEL_ID.into();
        Arc::new(ModelSlot {
            model,
            provider: Arc::clone(&current.provider),
            home: None,
        })
    }

    #[test]
    fn a_tabs_task_host_follows_the_model_it_switched_to() {
        smol::block_on(async {
            let (session, slot) = slotted(tab_session(TabRuntime {
                task_host: true,
                ..TabRuntime::default()
            }));
            let handle = session.spawn(false).await;
            let shares = handle.shares();
            shares.effective_model_slot.store(picked(&slot));
            let task_host = shares.task_host.clone().unwrap();
            let followed = (task_host.model)().1.id.clone();
            shutdown_interactive(handle).await;

            assert_eq!(followed, SELECTED_MODEL_ID, "{FOLLOWS_THE_SWITCH}");
        });
    }

    #[test]
    fn a_model_a_tab_picks_while_a_run_streams_outlasts_the_run() {
        smol::block_on(async {
            let (session, slot) = slotted(tab_session(TabRuntime::default()));
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, session.started.recv_async())
                .await
                .unwrap();
            slot.store(picked(&slot));
            respond
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
                .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(slot.load().model.id, SELECTED_MODEL_ID, "{PICK_KEPT}");
        });
    }

    #[test]
    fn a_compaction_summarizes_on_the_model_a_tab_picked() {
        smol::block_on(async {
            let (session, slot) = slotted(tab_session(TabRuntime::default()));
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            slot.store(picked(&slot));
            handle.queue.compact(None, None).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!(
                session.provider.models().last().map(String::as_str),
                Some(SELECTED_MODEL_ID),
                "{COMPACTS_ON_PICK}"
            );
        });
    }

    const SHARED: &str = "a tab reads what the session's loop holds now";
    const SWAP_TAKEN: &str = "a client's swap is taken up before the runs behind its boundary, as the tab's loop took it";
    const SHARED_TASK: &str = "task-shared";
    const SWAPPED_CONVERSATION: &str = "A conversation the client swapped in.";
    const SWAPPED_MODEL_SPEC: &str = "anthropic/claude-swapped";
    const SWAPPED_PROFILE: &str = "review";
    const SWAPPED_PROFILE_BODY: &str = "Review every change twice.";
    const SWAPPED_INSTRUCTIONS: &str = "Instructions of the other root.";
    const SWAPPED_ROOT: &str = "other";
    const SAVED_BEFORE_THE_MOVE: &str = "a save of a tab's state asked after it handed a move over answered before the loop took the move up";
    const MOVE_UNANSWERED: &str = "a save of a tab's state asked after a move never answered";
    const NESTED: &str = "nested";

    #[test]
    fn a_tab_reads_what_its_sessions_turn_left() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let shares = handle.shares();
            shares
                .subagent_history
                .reserve(SHARED_TASK)
                .unwrap()
                .complete(vec![Message::user(PROMPT.into())]);
            handle
                .queue
                .prompt(AgentInput {
                    mode: AgentMode::ReadOnly,
                    ..prompt(PROMPT)
                })
                .unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let history = format!("{:?}", shares.history.load().messages);
            assert!(history.contains(PROMPT), "{SHARED}: {history}");
            assert_eq!(
                *shares.execution_mode.load_full(),
                AgentMode::ReadOnly,
                "{SHARED}"
            );
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            assert!(
                stored.subagent_messages().contains_key(SHARED_TASK),
                "{SHARED}"
            );
        });
    }

    #[test]
    fn a_tab_shares_the_locks_and_the_mail_of_its_sessions_tools() {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                task_host: true,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let shares = handle.shares();
            handle
                .queue
                .allow_automatic_runs(CaudraId::generate(), false, None);
            SessionMailbox::notify(session_id(), MAILED.into(), true).unwrap();
            let mail_waits = shares
                .mailbox
                .as_ref()
                .is_some_and(SessionMailbox::wake_pending);
            shutdown_interactive(handle).await;

            let task_host = shares.task_host.unwrap();
            assert!(
                Arc::ptr_eq(&shares.path_locks, &task_host.path_locks),
                "{SHARED}"
            );
            assert!(mail_waits, "{SHARED}");
        });
    }

    enum Swapped {
        History,
        Profile,
        Local,
        Remote,
    }

    /// The remote workspace moved to [`NESTED`], as a cd resolves it.
    async fn nested(workspace: WorkspaceSession) -> Swap {
        let resolved = workspace
            .workspace()
            .services()
            .read
            .as_ref()
            .unwrap()
            .navigate_directory(
                workspace.binding(),
                workspace.cursor(),
                &DirectoryNavigation::new(NESTED).unwrap(),
            )
            .await
            .unwrap();
        let cwd = resolved.resource.path.as_ref().unwrap().to_string();
        let workspace = workspace.with_cursor(resolved).unwrap();
        let context = crate::remote_project_context::load_remote_project_context(
            &workspace,
            FeatureFlags::all(),
        )
        .await
        .unwrap();
        Swap::Remote(WorkspaceRebind {
            workspace,
            context,
            cwd,
        })
    }

    #[test_case(Swapped::History ; "history")]
    #[test_case(Swapped::Profile ; "profile")]
    #[test_case(Swapped::Local ; "local")]
    #[test_case(Swapped::Remote ; "remote")]
    fn a_client_swap_is_taken_up_before_the_runs_behind_its_boundary(swapped: Swapped) {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let other = session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(other.join("AGENTS.md"), SWAPPED_INSTRUCTIONS).unwrap();
            let remote = matches!(swapped, Swapped::Remote)
                .then(|| crate::stored_session::tests::remote_workspace(NESTED, ""));
            let handle = session
                .spawn_in(
                    false,
                    remote.as_ref().map(|(workspace, _)| workspace.clone()),
                )
                .await;
            let swap = match swapped {
                Swapped::History => Swap::History {
                    history: History::new(vec![Message::user(SWAPPED_CONVERSATION.into())]),
                    model: Some(Arc::new(ModelSlot {
                        model: Model::from_spec(SWAPPED_MODEL_SPEC).unwrap(),
                        provider: session.provider.clone(),
                        home: None,
                    })),
                },
                Swapped::Profile => Swap::Profile(Some(Arc::new(SystemPromptProfile::builtin(
                    SWAPPED_PROFILE,
                    CONTROL_LABEL,
                    SWAPPED_PROFILE_BODY.into(),
                    SWAPPED_PROFILE,
                )))),
                Swapped::Local => Swap::Local {
                    cwd: other.clone(),
                    mcp: None,
                },
                Swapped::Remote => nested(handle.remote_workspace_session().unwrap()).await,
            };
            let shares = handle.shares();
            let boundary = handle.cancels.open_boundary();
            let installed = Arc::new(AtomicBool::new(false));
            shares
                .swaps
                .send(BoundarySwap {
                    boundary,
                    swap,
                    changes: None,
                    runtimes: Some(SwapRuntimes {
                        workflow: None,
                        background: None,
                        install: Box::new({
                            let installed = Arc::clone(&installed);
                            move || installed.store(true, Ordering::Release)
                        }),
                    }),
                })
                .unwrap();
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            let run = within(TURN_NEVER_ENDED, turn_run_id(&handle.event_rx)).await;
            let cwd = handle.events.snapshot().cwd;
            shutdown_interactive(handle).await;

            assert_eq!(run, boundary, "{SWAP_TAKEN}");
            assert!(installed.load(Ordering::Acquire), "{SWAP_TAKEN}");
            let said = last_request_texts(&session);
            let system = session.provider.systems.lock().unwrap().last().cloned();
            let system = system.unwrap_or_default();
            match swapped {
                Swapped::History => {
                    assert!(
                        said.iter().any(|text| text == SWAPPED_CONVERSATION),
                        "{said:?}"
                    );
                    assert_eq!(
                        shares.effective_model_slot.load().model.spec(),
                        SWAPPED_MODEL_SPEC,
                        "{SWAP_TAKEN}"
                    );
                }
                Swapped::Profile => assert!(system.contains(SWAPPED_PROFILE_BODY), "{system}"),
                Swapped::Local => {
                    assert!(
                        system.contains(SWAPPED_INSTRUCTIONS)
                            || said.iter().any(|text| text.contains(SWAPPED_INSTRUCTIONS)),
                        "{said:?}"
                    );
                    assert_eq!(cwd, Some(other), "{SWAP_TAKEN}");
                }
                Swapped::Remote => {
                    assert!(said.iter().any(|text| text.contains(NESTED)), "{said:?}");
                    assert_eq!(cwd, Some(PathBuf::from(NESTED)), "{SWAP_TAKEN}");
                }
            }
        });
    }

    #[test]
    fn a_tab_session_in_a_sandbox_names_its_platform_and_directory_after_a_cd() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let (workspace, _) = crate::stored_session::tests::remote_workspace(NESTED, "");
            let handle = session.spawn_in(false, Some(workspace)).await;
            assert_eq!(
                handle.change_remote_directory(NESTED).await.unwrap(),
                NESTED
            );
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let said = last_request_texts(&session).join("\n");
            for expected in [
                format!("Platform: {REMOTE_PLATFORM}"),
                format!("Working directory: {NESTED}"),
            ] {
                assert!(said.contains(&expected), "{expected:?} in {said}");
            }
            let host = format!("Platform: {}", template::env_vars().apply("{platform}"));
            assert!(!said.contains(&host), "{host:?} in {said}");
        });
    }

    const ARCHIVED_TOOL: &str = "archived_tool";
    const ARCHIVED_CALL: &str = "archived-call";
    const ARCHIVED_CALL_REUSED: &str =
        "a resumed session must not reuse a call id its compaction archived";

    /// A transcript whose only tool call a compaction replaced with its summary.
    fn compacted_store(store: &mut SessionStore) {
        let mut history = History::new(vec![
            Message::user(PROMPT.into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    ARCHIVED_CALL,
                    ARCHIVED_TOOL,
                    serde_json::json!({}),
                )],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: ARCHIVED_CALL.into(),
                    content: ANSWER.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
        ]);
        store
            .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();
        let replaced = history.item_head();
        history.replace_superseding(vec![Message::user(COMPACTION_SUMMARY.into())], replaced);
        store
            .record_turn(&history, MODEL_SPEC.into(), &permission_manager())
            .unwrap();
    }

    #[test_case(false ; "resumed")]
    #[test_case(true ; "resumed_then_rewound")]
    fn a_resumed_session_keeps_what_its_compaction_archived(rewound: bool) {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.seed_store = Some(compacted_store);
            session.resume_stored = true;
            session
                .registry
                .register(
                    Arc::new(NamedMock::new(ARCHIVED_TOOL, ToolAudience::MAIN)),
                    NamedMock::source(),
                )
                .unwrap();
            let handle = session.spawn(false).await;
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            if rewound {
                responses.send(text_answer()).unwrap();
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                wait_for_turn(&handle.event_rx).await;
                handle.rewind(None).await.unwrap();
            }
            responses
                .send(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            ARCHIVED_CALL,
                            ARCHIVED_TOOL,
                            serde_json::json!({}),
                        )],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                })
                .unwrap();
            responses.send(text_answer()).unwrap();

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            shutdown_interactive(handle).await;

            let stored = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            let head = resolve_history_head(
                stored.messages(),
                stored.meta.history_head,
                stored.meta.pending_revert.is_some(),
            );
            let calls: Vec<String> = transcript_history_items(stored.messages(), head)
                .unwrap()
                .into_iter()
                .filter_map(|item| match item.kind {
                    HistoryItemKind::ToolCall { call_id, .. } => Some(call_id),
                    _ => None,
                })
                .collect();
            assert_eq!(calls.len(), 2, "{calls:?}");
            assert_ne!(calls[0], calls[1], "{ARCHIVED_CALL_REUSED}");
        });
    }

    const OPENED_WITHOUT_BACKGROUND: &str =
        "a session whose background tasks cannot start opens without them";
    const BACKGROUND_RECOVERED: &str =
        "the session's readers follow the background tasks a later boundary started";
    const WORKFLOW_ENABLED: &str = "a boundary starts the workflow runtime the config now enables";
    const WORKFLOW_RESTARTED: &str = "a local swap restarts the workflow runtime where it moved";
    const AUTOMATIONS_RESTARTED: &str =
        "a workflow runtime a boundary started serves the automations it stopped, still armed";
    const LOST_RESULT_RECOVERED: &str =
        "an open recovers a task result an earlier build lost and lets its held wakes go";
    const LOST_TASK: &str = "lost-result-task";
    const LOST_INVOCATION: &str = "lost-result-invocation";
    const LOST_REPLY: &str = "the reply the earlier build never delivered";

    /// Hands `swap` over as a client that starts no runtimes for it, and waits for its boundary.
    async fn hand_over(handle: &InteractiveHandle, swap: Swap) {
        let watcher = handle.events.subscribe();
        handle
            .shares()
            .swaps
            .send(BoundarySwap {
                boundary: handle.cancels.open_boundary(),
                swap,
                changes: None,
                runtimes: None,
            })
            .unwrap();
        within(SWAP_TAKEN, async {
            while !matches!(
                watcher.recv_event_async().await.unwrap(),
                SessionEvent::Boundary(_)
            ) {}
        })
        .await;
    }

    #[test]
    fn readers_follow_background_tasks_a_boundary_recovered_and_keep_them_afterward() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let refused = Refuse::next(Refusable::Background);
            let handle = session.spawn_session(false, None, true).await;
            drop(refused);
            let readers = handle.resources.clone();
            let opened_without = handle.background.is_none() && readers.load().background.is_none();

            hand_over(&handle, Swap::Profile(None)).await;
            let recovered = readers.load().background.clone();
            hand_over(&handle, Swap::Profile(None)).await;
            let kept = readers.load().background.clone();
            shutdown_interactive(handle).await;

            assert!(opened_without, "{OPENED_WITHOUT_BACKGROUND}");
            let recovered = recovered.expect(BACKGROUND_RECOVERED);
            assert!(
                kept.is_some_and(|kept| kept.same_runtime(&recovered)),
                "{BACKGROUND_RECOVERED}"
            );
        });
    }

    #[test]
    fn a_boundary_starts_the_workflow_runtime_the_config_newly_enables() {
        smol::block_on(async {
            let session = WorkflowSession {
                features: FeatureFlags::all().without(Feature::Workflows),
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn(true).await;
            let opened_without = handle.workflow().is_none();
            handle.shares().settings.publish(SessionSettings {
                config: AgentConfig {
                    features: FeatureFlags::all(),
                    ..session.config()
                },
                prompt_profiles: Arc::new(PromptProfileCatalog::default()),
                mcp: None,
            });

            transition(
                &handle,
                Transition::Profile {
                    name: BUILTIN_PROFILE_NAME.into(),
                    profile: None,
                },
            )
            .await
            .unwrap();
            let started = handle.workflow();
            let read = handle.resources.load().workflow.clone();
            shutdown_interactive(handle).await;

            assert!(opened_without, "{WORKFLOW_ENABLED}");
            assert!(started.is_some(), "{WORKFLOW_ENABLED}");
            assert!(read.is_some(), "{WORKFLOW_ENABLED}");
        });
    }

    #[test]
    fn a_handed_local_swap_restarts_the_workflow_runtime_where_the_session_moved() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let other = session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(true).await;
            let retired = handle.workflow().expect(NO_RUNTIME);

            hand_over(
                &handle,
                Swap::Local {
                    cwd: other,
                    mcp: None,
                },
            )
            .await;
            let status = || WorkflowRequest::Status { run_id: None };
            let retired_serves = retired.request(status()).await.is_ok();
            let restarted = handle.workflow().expect(WORKFLOW_RESTARTED);
            let restarted_serves = restarted.request(status()).await.is_ok();
            let read = handle.resources.load().workflow.clone();
            let read_serves = match read {
                Some(read) => read.request(status()).await.is_ok(),
                None => false,
            };
            shutdown_interactive(handle).await;

            assert!(!retired_serves, "{WORKFLOW_RESTARTED}");
            assert!(restarted_serves, "{WORKFLOW_RESTARTED}");
            assert!(read_serves, "{WORKFLOW_RESTARTED}");
        });
    }

    /// A tab that moved its session itself hands the move over and leaves the record to the
    /// runtime: the record moves with it, and a save of the tab's state asked after the move
    /// answers only once the loop took the move up, however long it runs first.
    #[test]
    fn a_local_cd_stores_where_the_tab_moved() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let moved_to = session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&moved_to).unwrap();
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            handle
                .shares()
                .swaps
                .send(BoundarySwap {
                    boundary: handle.cancels.open_boundary(),
                    swap: Swap::Local {
                        cwd: moved_to.clone(),
                        mcp: None,
                    },
                    changes: None,
                    runtimes: None,
                })
                .unwrap();

            let mut saving = Box::pin(handle.save_client_state(ClientState::default()));
            let early = future::poll_once(&mut saving).await;
            SessionWriter::shared(&session.state_dir)
                .flushed()
                .recv_async()
                .await
                .unwrap()
                .unwrap();
            let flushed = future::poll_once(&mut saving).await;
            responses.send(text_answer()).unwrap();
            let saved = within(MOVE_UNANSWERED, saving).await;
            let stored = StoredSession::load(session_id(), &session.state_dir).unwrap();
            shutdown_interactive(handle).await;

            assert!(
                early.is_none() && flushed.is_none(),
                "{SAVED_BEFORE_THE_MOVE}"
            );
            assert!(saved.is_ok(), "{saved:?}");
            assert_eq!(stored.cwd, moved_to.to_string_lossy());
        });
    }

    /// What has a boundary start a workflow runtime, which stops the automations it finds.
    enum WorkflowStartAt {
        /// The config now enables the workflows the session opened without.
        Enabled,
        /// A tab's client hands over a local swap, so the runtime restarts where it moved.
        HandedLocalSwap,
    }

    #[test_case(WorkflowStartAt::Enabled ; "the_config_enables_workflows")]
    #[test_case(WorkflowStartAt::HandedLocalSwap ; "a_client_hands_over_a_local_swap")]
    fn a_boundary_that_starts_a_workflow_runtime_restarts_the_automations_on_it(
        start: WorkflowStartAt,
    ) {
        smol::block_on(async {
            let mut session = AutomatedSession::new();
            session.script(GREETER, &[ARMED_TRIGGER], &[], LOG_BODY);
            match start {
                WorkflowStartAt::Enabled => {
                    session.session.features = FeatureFlags::all().without(Feature::Workflows);
                }
                WorkflowStartAt::HandedLocalSwap => {}
            }
            let other = session.session.project.with_file_name(SWAPPED_ROOT);
            std::fs::create_dir_all(&other).unwrap();
            let handle = session.spawn(AutomationsConfig::default()).await;
            let before = handle.automations.current().expect(NO_AUTOMATIONS);
            before.request(arm(GREETER)).await.unwrap();
            firing(&handle.automation_events, GREETER, FiringStatus::Completed).await;

            match start {
                WorkflowStartAt::Enabled => {
                    handle.shares().settings.publish(SessionSettings {
                        config: AgentConfig {
                            features: FeatureFlags::all(),
                            ..session.session.config()
                        },
                        prompt_profiles: Arc::new(PromptProfileCatalog::default()),
                        mcp: None,
                    });
                    transition(
                        &handle,
                        Transition::Profile {
                            name: BUILTIN_PROFILE_NAME.into(),
                            profile: None,
                        },
                    )
                    .await
                    .unwrap();
                }
                WorkflowStartAt::HandedLocalSwap => {
                    hand_over(
                        &handle,
                        Swap::Local {
                            cwd: other,
                            mcp: None,
                        },
                    )
                    .await;
                }
            }
            let started = handle.workflow().is_some();
            let after = handle.automations.current().expect(NO_AUTOMATIONS);
            let serves = after.request(AutomationRequest::List).await.is_ok();
            let armed = saved_controls(&after).armed;
            eof(handle).await;

            assert!(started, "{AUTOMATIONS_RESTARTED}");
            assert!(serves, "{AUTOMATIONS_RESTARTED}");
            assert_eq!(armed, [GREETER], "{AUTOMATIONS_RESTARTED}");
        });
    }

    /// A finished background task whose result an earlier build lost, left running, with the
    /// wakes it held for that without a reason.
    fn lost_result(store: &mut SessionStore) {
        store.subagent_history = SubagentHistoryStore::seeded(HashMap::from([(
            LOST_TASK.to_owned(),
            Arc::new(vec![Message::user(PROMPT.into()), assistant(LOST_REPLY)]),
        )]));
        store.session.meta.automatic_wakes_suppressed = true;
        store.session.meta.wakes_suppressed_reason = None;
        store.save().unwrap();
        SessionDatabase::open(&store.dir)
            .unwrap()
            .save_background_task_runtime(
                session_id(),
                &TaskRecord {
                    payload: Default::default(),
                    owner: Default::default(),
                    created_at: 0,
                    updated_at: 0,
                    sequence: 1,
                    task_id: LOST_TASK.into(),
                    invocation_id: LOST_INVOCATION.into(),
                    root_call_id: LOST_TASK.into(),
                    generation: 1,
                    state: "running".into(),
                    background: true,
                    receipt_accepted: true,
                    mode: "build".into(),
                    request: serde_json::json!({"call_id": LOST_TASK, "label": LOST_TASK}),
                    outcome: None,
                    output_ref: None,
                    spec: Value::Null,
                    events: Vec::new(),
                },
                &TranscriptWrite::Save(StoredTranscript::new("[]").unwrap()),
                &RuntimeRetry::new(None, &|| false),
            )
            .unwrap();
    }

    #[test]
    fn an_open_recovers_a_lost_task_result_and_lets_the_wakes_held_for_it_go() {
        smol::block_on(async {
            let session = WorkflowSession {
                seed_store: Some(lost_result),
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn_session(false, None, true).await;
            let (work, _) = handle.restored.take().expect(LOST_RESULT_RECOVERED);
            shutdown_interactive(handle).await;
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;

            assert_eq!(
                work.recovered,
                vec![LOST_TASK.to_owned()],
                "{LOST_RESULT_RECOVERED}"
            );
            assert!(
                work.jobs.iter().all(|job| job.task_id != LOST_TASK),
                "{LOST_RESULT_RECOVERED}"
            );
            assert!(!meta.automatic_wakes_suppressed, "{LOST_RESULT_RECOVERED}");
        });
    }

    const TAB_PERMISSIONS: &str =
        "a tab's session checks with the permissions the tab set up, leaving them as set";
    const TAB_MODEL: &str = "a tab's session runs on the model slot the tab holds";
    const TAB_MODEL_SPEC: &str = "anthropic/claude-tab";

    #[test_case(true ; "a_tab_hands_its_own")]
    #[test_case(false ; "headless_builds_its_own")]
    fn a_session_checks_with_the_permissions_its_tab_set_up(handed: bool) {
        smol::block_on(async {
            let tab_permissions = Arc::new(PermissionManager::new_nonpersistent(
                PermissionsConfig::default(),
                PathBuf::new(),
                Arc::default(),
            ));
            let set_up = tab_permissions.mode();
            let session = tab_session(TabRuntime {
                permissions: handed.then(|| Arc::clone(&tab_permissions)),
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let checks_with = Arc::clone(&handle.permissions);
            shutdown_interactive(handle).await;

            assert_eq!(
                Arc::ptr_eq(&checks_with, &tab_permissions),
                handed,
                "{TAB_PERMISSIONS}"
            );
            let (mode, expected) = if handed {
                (tab_permissions.mode(), set_up)
            } else {
                (checks_with.mode(), PermissionMode::Yolo)
            };
            assert_eq!(mode, expected, "{TAB_PERMISSIONS}");
        });
    }

    #[test]
    fn a_session_runs_on_the_model_slot_its_tab_holds() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let provider: Arc<dyn Provider> = session.provider.clone();
            let slot = |model: &Model| {
                Arc::new(ModelSlot {
                    model: model.clone(),
                    provider: Arc::clone(&provider),
                    home: None,
                })
            };
            let tab_slot = Arc::new(ArcSwap::new(slot(&session.model)));
            let session = WorkflowSession {
                tab: TabRuntime {
                    model: Some(Arc::clone(&tab_slot)),
                    ..TabRuntime::default()
                },
                ..session
            };
            let handle = session.spawn(false).await;
            let shares = handle.shares();
            let model = Model::from_spec(TAB_MODEL_SPEC).unwrap();
            tab_slot.store(slot(&model));
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert!(Arc::ptr_eq(&shares.model_slot, &tab_slot), "{TAB_MODEL}");
            assert_eq!(session.provider.models(), [model.id], "{TAB_MODEL}");
        });
    }

    const TAB_STATE: &str = "a tab's session runs its tools on the state the tab holds";
    const TAB_RECORDER: &str =
        "each run records with the recorder its tab's slot holds as the run starts";
    const RESTORED_ONCE: &str = "what a session restored cut off is taken once";
    const TAB_BASH_LINES: usize = 17;
    const OPEN_CALL: &str = "open-call";

    #[test_case(true ; "a_tab_hands_its_own")]
    #[test_case(false ; "headless_makes_its_own")]
    fn a_session_runs_its_tools_on_the_state_its_tab_holds(handed: bool) {
        smol::block_on(async {
            let locks = PathLocks::fresh();
            let lines = ToolOutputLines {
                bash: TAB_BASH_LINES,
                ..ToolOutputLines::default()
            };
            let tab_resources = SessionResourceSlot::new(SessionReadResources {
                history: SharedHistory::default(),
                answers: Arc::default(),
                background: None,
                workflow: None,
            });
            let session = tab_session(TabRuntime {
                path_locks: handed.then(|| Arc::clone(&locks)),
                tool_output_lines: if handed {
                    lines
                } else {
                    ToolOutputLines::default()
                },
                resources: handed.then(|| tab_resources.clone()),
                task_host: true,
                ..TabRuntime::default()
            });
            let handle = session.spawn(false).await;
            let shares = handle.shares();
            let resources = handle.resources.clone();
            shutdown_interactive(handle).await;

            let task_host = shares.task_host.unwrap();
            assert_eq!(
                Arc::ptr_eq(&task_host.path_locks, &locks),
                handed,
                "{TAB_STATE}"
            );
            assert_eq!(task_host.tool_output_lines == lines, handed, "{TAB_STATE}");
            assert!(
                Arc::ptr_eq(&resources.load().history, &shares.history),
                "{TAB_STATE}"
            );
            assert_eq!(
                Arc::ptr_eq(&tab_resources.load().history, &shares.history),
                handed,
                "{TAB_STATE}"
            );
        });
    }

    #[test]
    fn each_run_records_with_the_recorder_its_tab_slot_holds() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let changes = Arc::new(FakeChanges::default());
            let opened = changes.recorder(&session.project);
            let swapped = changes.recorder(&session.project);
            let slot: RecorderSlot = Arc::new(ArcSwapOption::from(Some(Arc::new(opened.clone()))));
            let session = WorkflowSession {
                tab: TabRuntime {
                    changes: Some(Arc::clone(&slot)),
                    ..TabRuntime::default()
                },
                ..session
            };
            let handle = session.spawn(false).await;
            slot.store(Some(Arc::new(swapped.clone())));
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            assert_eq!((opened.runs(), swapped.runs()), (0, 1), "{TAB_RECORDER}");
        });
    }

    #[test]
    fn a_session_hands_what_it_restored_cut_off_to_one_reader() {
        smol::block_on(async {
            let session = WorkflowSession {
                history: vec![
                    Message::user(PROMPT.into()),
                    Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::tool_use(
                            OPEN_CALL,
                            TODOWRITE_TOOL_NAME,
                            serde_json::json!({}),
                        )],
                        ..Default::default()
                    },
                ],
                resume_interrupted: ResumeInterrupted::Off,
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn_session(false, None, true).await;
            let first = handle.restored.take();
            let again = handle.restored.take();
            shutdown_interactive(handle).await;

            let (_, dangling) = first.expect(RESTORED_ONCE);
            let closed: Vec<&str> = dangling.iter().map(|call| call.call_id.as_str()).collect();
            assert_eq!(closed, [OPEN_CALL], "{RESTORED_ONCE}");
            assert!(again.is_none(), "{RESTORED_ONCE}");
        });
    }

    const NO_BACKGROUND: &str = "a tab that asks for no background tasks must start without them";
    const CLIENT_SAVES: &str =
        "a session whose client writes its record must leave its automations' saves to the client";
    const PLAN_ENTRY: &str = "a move into plan must stop workflow runs only where the tab drains";
    const HANDED_STORAGE: &str =
        "an attached session must keep its record where its front end keeps it";
    #[cfg(unix)]
    const HANDED_PEER_TOOLS: &str = "a session handed a peer host must keep the peer tools";
    #[cfg(unix)]
    const OWN_PEER: &str = "a session handed a peer host must register one peer of its own";

    #[test_case(true ; "a_tab_without_them")]
    #[test_case(false ; "the_hosts_default")]
    fn a_tab_can_start_its_session_without_background_tasks(without_background: bool) {
        smol::block_on(async {
            let session = tab_session(TabRuntime {
                without_background,
                ..TabRuntime::default()
            });
            let handle = session.spawn_session(false, None, true).await;
            let started = handle.background.is_some();
            shutdown_interactive(handle).await;

            assert_eq!(started, !without_background, "{NO_BACKGROUND}");
        });
    }

    #[test]
    fn a_client_that_writes_the_record_saves_it_before_an_arming_binds() {
        smol::block_on(async {
            let mut session = AutomatedSession::new();
            session.session.tab.persistence = Duty::Client;
            session.session.tab.client_automations = Some(Arc::new(ClientAutomations::default()));
            session.script(GREETER, &[ARMED_TRIGGER], &[], LOG_BODY);
            let handle = session.spawn(AutomationsConfig::default()).await;
            let feed = handle.automation_feed.take().expect(CLIENT_SAVES);
            let automations = handle.runtimes().automations().expect(NO_AUTOMATIONS);
            automations.handle().request(arm(GREETER)).await.unwrap();
            within(CLIENT_SAVES, async {
                while !matches!(feed.next_automation().await, AutomationEvent::SaveSession) {}
            })
            .await;
            let state_dir = &session.session.state_dir;
            let saved_before = StoredSession::load(session_id(), state_dir).is_ok();
            let mut record =
                StoredSession::new(MODEL_SPEC, &session.session.project.to_string_lossy());
            record.id = session_id();
            record.save(state_dir).unwrap();
            automations.handle().signal(SessionSignal::Saved);
            within(
                CLIENT_SAVES,
                firing(&feed, GREETER, FiringStatus::Completed),
            )
            .await;
            eof(handle).await;

            assert!(!saved_before, "{CLIENT_SAVES}");
        });
    }

    #[test_case(PlanEntry::Keep, 1 ; "a_tab_keeps_them")]
    #[test_case(PlanEntry::Drain, 0 ; "headless_drains_them")]
    fn a_move_into_plan_stops_workflow_runs_as_the_tab_says(plan_entry: PlanEntry, running: usize) {
        smol::block_on(async {
            let session = WorkflowSession {
                tab: TabRuntime {
                    plan_entry,
                    ..TabRuntime::default()
                },
                ..WorkflowSession::new(true)
            };
            let handle = session.spawn_session(true, None, true).await;
            let workflow = &handle.workflow().unwrap();
            trust_and_start(workflow).await;
            session.started.recv_async().await.unwrap();
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            let active = workflow.active_count();
            shutdown_interactive(handle).await;

            assert_eq!(active, running, "{PLAN_ENTRY}");
        });
    }

    #[test]
    fn an_attached_session_keeps_its_record_where_its_front_end_keeps_it() {
        smol::block_on(async {
            let session = WorkflowSession {
                handed: true,
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            shutdown_interactive(handle).await;

            let stored = crate::load_stored_session(session_id(), &session.state_dir).unwrap();
            assert!(
                format!("{:?}", stored.messages()).contains(PROMPT),
                "{HANDED_STORAGE}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_session_handed_a_peer_host_registers_its_peer_and_keeps_the_peer_tools() {
        smol::block_on(async {
            let directory = tempfile::Builder::new()
                .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let cwd = directory.path().canonicalize().unwrap();
            let host = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
            let registry = ToolRegistry::default();
            crate::tools::native::register(
                &registry,
                FeatureFlags::NONE.with(Feature::CrossSessionMessaging),
            )
            .unwrap();
            let session = WorkflowSession {
                registry: Arc::new(registry),
                peer_host: Some(Arc::clone(&host)),
                handed: true,
                ..WorkflowSession::new(false)
            };
            let descriptor = |session_id, name: &str, cwd: PathBuf| PeerDescriptor {
                session_id,
                name: name.into(),
                cwd,
                mode: AgentMode::Build,
                permission_mode: PermissionMode::Ask,
                inbound: caudra_config::InboundPolicy::Auto,
                blocked: false,
                busy: false,
            };
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let observer = host
                .register(descriptor(CaudraId::generate(), PEER_REQUEST, cwd))
                .unwrap();
            let listed = observer
                .list_named()
                .await
                .unwrap()
                .into_iter()
                .filter(|listed| listed.cwd == session.project)
                .count();
            shutdown_interactive(handle).await;

            let tools = session.provider.tools.lock().unwrap();
            let offered = tools[0]
                .as_array()
                .into_iter()
                .flatten()
                .any(|tool| tool["name"] == crate::tools::native::peers::LIST_NAME);
            assert!(offered, "{HANDED_PEER_TOOLS}");
            assert_eq!(listed, 1, "{OWN_PEER}");
        });
    }

    const GROUP_WORK_TAKEN: &str = "a session in a consumer group must take its work";
    const BUSY_TOLD: &str = "a session must tell its peers it is busy only while it runs";
    const HOLD_TOLD: &str = "a front end's hold must reach the session's peer";
    const CANCEL_PAUSES: &str = "cancelling the run working on an item must pause it at once";
    const LEASED: &str = "leased";
    const PAUSING: &str = "pausing";

    /// A session that registers its own peer with `source`'s host and joins its group.
    #[cfg(unix)]
    fn group_member(source: &crate::peers::WorkSource, hang: bool) -> WorkflowSession {
        WorkflowSession {
            peer_host: Some(Arc::clone(&source.host)),
            messaging: MessagingConfig {
                inbound: caudra_config::InboundPolicy::Accept,
                ..MessagingConfig::default()
            },
            seed_store: Some(|store| {
                store.session.meta.peer_controls = Some(StoredPeerControls {
                    groups: vec![crate::peers::TEST_GROUP.into()],
                    ..StoredPeerControls::default()
                });
            }),
            ..WorkflowSession::new(hang)
        }
    }

    /// Resolves once `peer`'s descriptor says what `told` asks.
    async fn told(peer: &PeerSession, told: impl Fn(&PeerDescriptor) -> bool) {
        loop {
            let changed = peer.notified();
            if told(&peer.descriptor()) {
                return;
            }
            changed.await;
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_session_takes_the_work_of_its_consumer_groups() {
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let session = group_member(&source, false);
            let handle = session.spawn(false).await;
            source.publish().await;
            within(GROUP_WORK_TAKEN, session.started.recv_async())
                .await
                .unwrap();
            shutdown_interactive(handle).await;

            let requests = session.provider.requests.lock().unwrap();
            assert!(
                format!("{:?}", requests[0]).contains(crate::peers::TEST_WORK_TEXT),
                "{GROUP_WORK_TAKEN}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_session_tells_its_peers_it_is_busy_while_it_runs() {
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let session = group_member(&source, true);
            let handle = session.spawn(false).await;
            let peer = handle.peer().current().expect(BUSY_TOLD);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            let busy = peer.descriptor().busy;
            handle.cancel_run(CancelTarget::Current);
            within(BUSY_TOLD, told(&peer, |descriptor| !descriptor.busy)).await;
            shutdown_interactive(handle).await;

            assert!(busy, "{BUSY_TOLD}");
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_front_end_hold_reaches_the_sessions_peer() {
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let hold = PeerHold::default();
            let mut session = group_member(&source, false);
            session.tab.peer_hold = Some(hold.clone());
            let handle = session.spawn(false).await;
            let peer = handle.peer().current().expect(HOLD_TOLD);
            for blocked in [true, false] {
                hold.set(blocked, false);
                within(
                    HOLD_TOLD,
                    told(&peer, |descriptor| descriptor.blocked == blocked),
                )
                .await;
            }
            shutdown_interactive(handle).await;
        });
    }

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
}
