mod agent_loop;
mod automation;
mod command_router;
pub(crate) mod shared_queue;
mod workflow;

use caudra_agent::AnswerBroker;
use std::collections::HashSet;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use caudra_agent::agent::task_runner::WorkflowHostContext;
use caudra_agent::automation::manager::RuntimeDeps;
use caudra_agent::background::{BackgroundTasks, BackgroundTransition};
use caudra_agent::context::{ContextKey, ContextStore};
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::prompt::profile::{BUILTIN_PROFILE_NAME, SystemPromptProfile};
use caudra_agent::restart::{self, DanglingCall, RestoredWork};
pub(crate) use caudra_agent::session::control::AgentCommand;
use caudra_agent::session::control::{
    AutomationControl, AutomationFuture, ControlCapabilities, ControlError, QueueControl,
    QueueRemoval, RunControl, RunController, SessionControl, SessionController, SessionRequest,
    TaskControl, TaskFuture, TaskOperation, TaskTarget, TransitionReceipt, WorkflowControl,
    WorkflowFuture,
};
use caudra_agent::session::transition::Swap;
use caudra_agent::session::turn::RemoteRefresh;
use caudra_agent::session::{
    PlanEntry, RunCancels, SaveResponder, SessionAutomations, SessionReadResources,
    SessionResourceSlot, SessionRuntimes, WorkStart,
};
use caudra_agent::tools::{PathLocks, ToolContext, ToolRegistry};
use caudra_agent::types::TodoItem;
use caudra_agent::workflow::WorkflowHandle;
use caudra_agent::{
    AgentConfig, AgentEvent, AgentMode, CancelMap, CancelToken, EventSender, History,
    HistorySnapshot, McpCommand, McpConfigErrors, McpHandle, McpSnapshotReader, SessionMailbox,
    SharedHistory, SubagentHistoryStore, ToolOutputLines,
};
use caudra_automation::event::SessionView;
use caudra_automation::request::{
    AutomationError, AutomationRequest, ProfileArming, SessionSignal,
};
use caudra_automation::snapshot::AutomationEvent;
use caudra_config::{AutomationsConfig, Feature, ModelPolicy};
use caudra_lua::EventHandle;
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::id::SessionRef;
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::sessions::SessionLease;
use caudra_storage::tool_outputs::ToolOutputStore;
use caudra_workflow::{WorkflowError, WorkflowRequest};
use caudra_workspace::WorkspaceSession;
use futures_lite::future;
use jiff::Timestamp;

use caudra_agent::session::{EnvelopeSender, NativeSubscription, SessionEvents, SessionSnapshot};
use caudra_providers::{CacheKey, HistoryItem, Message, project_messages};
use tracing::{info, warn};

use crate::app::App;
use crate::app::automation::AutomationLink;
use crate::app::background_delivery::DeliveryFence;
use crate::app::file_revert::RecorderSlot;
use crate::off_loop::LetGoOffLoop;

#[cfg(test)]
pub(crate) use self::agent_loop::tests::tools_preview_source;
use self::agent_loop::{AgentLoop, LoopRuntimes, LoopTransition};
use self::automation::AutomationSpawn;
use self::command_router::spawn_command_router;
pub(crate) use self::shared_queue::{QueueSender, QueuedMessage};
pub(crate) use self::workflow::SharedMode;
use self::workflow::{AnswerChannel, WorkflowSpawn, answer_channel};
pub(crate) use caudra_agent::session::control::SessionSettings as Settings;
pub(crate) use caudra_agent::session::turn::ModelSlot;
pub(crate) use caudra_agent::session::{BtwPrompt, SharedBtwPrompt, ToolsPreviewSource};
use caudra_agent::session::{LiveSettings, PrefixPublisher};

/// Startup is cancelled like a run under this id, before any real run.
const STARTUP_RUN_ID: u64 = 0;
const TRANSITION_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
const HISTORY_RESTORE_FAILED: &str = "Failed to restore history";
const BACKGROUND_TRANSITION_BUSY: &str =
    "Wait for background tasks to settle before changing the workspace";

pub(crate) fn reserve_background_transition(
    tasks: &BackgroundTasks,
) -> Result<BackgroundTransition, String> {
    let transition = tasks.suspend()?;
    if tasks.active_count() != 0 {
        return Err(BACKGROUND_TRANSITION_BUSY.into());
    }
    smol::block_on(future::or(transition.drain(), async {
        smol::Timer::after(TRANSITION_DRAIN_TIMEOUT).await;
        Err(BACKGROUND_TRANSITION_BUSY.into())
    }))?;
    Ok(transition)
}

pub(crate) async fn task_context(
    host: &WorkflowHostContext,
    workflow: Option<&WorkflowHandle>,
    cancel: CancelToken,
    events: EventSender,
    call_id: &str,
) -> Result<ToolContext, String> {
    let mut host = host.clone();
    if let Some(workspace) = &host.workspace_session {
        let (context, cwd) = RemoteRefresh {
            workspace,
            previous: host.remote_project_context.as_deref(),
            cwd: None,
            permissions: &host.permissions,
            background: None,
            workflow,
            subagents: &host.subagent_cancels,
            features: host.config.features,
        }
        .load()
        .await
        .map_err(|error| error.user_message())?;
        host.loaded_instructions =
            caudra_agent::agent::load_remote_instructions(&context, host.host_cwd.as_deref())
                .loaded;
        host.remote_project_context = Some(context);
        host.task_environment = host.task_environment.set("{cwd}", cwd);
    }
    host.tool_context(cancel, events, call_id).await
}

/// What a transition starts the session's owed runtimes from: the parts of
/// a spawn the handles do not keep.
pub(crate) struct TransitionDeps<'a> {
    pub(crate) config: &'a AgentConfig,
    pub(crate) tool_output_lines: ToolOutputLines,
    pub(crate) permissions: &'a Arc<PermissionManager>,
    pub(crate) lua_handle: &'a EventHandle,
}

/// Input channels (`run_control`, `queue`) are per-agent, so an old
/// loop can never steal new input. The output channel (`agent_tx`/`agent_rx`)
/// is per-tab: [`Self::switch_session`] reuses it, so anyone still holding a
/// sender (a Lua restore reply, a click, an old agent winding down) can always
/// deliver. Stale events are filtered by `run_id`, not by killing the channel.
pub(crate) struct AgentHandles {
    run_control: RunController,
    transitions: flume::Sender<LoopTransition>,
    pub(crate) session_control: SessionController,
    pub(crate) control_rx: flume::Receiver<SessionRequest>,
    pub(crate) agent_rx: NativeSubscription,
    pub(crate) agent_tx: EnvelopeSender,
    pub(crate) events: SessionEvents,
    pub(crate) answers: Arc<AnswerBroker>,
    pub(crate) history: SharedHistory,
    pub(crate) read_resources: SessionResourceSlot,
    /// The rewrite generation the agent's history was restored in.
    rewrite_generation: u64,
    pub(crate) btw_prompt: SharedBtwPrompt,
    pub(crate) context_store: ContextStore,
    tools_preview_source: Arc<ToolsPreviewSource>,
    /// Resolved for the active lane without replacing the selected Chat slot.
    pub(crate) effective_model_slot: Arc<ArcSwap<ModelSlot>>,
    /// The main runs' cancels, picks and backoff wake. The app holds a clone
    /// of the control.
    pub(crate) cancels: Arc<RunCancels>,
    pub(crate) execution_mode: SharedMode,
    pub(crate) mcp_handle: Option<McpHandle>,
    pub(crate) mcp_config_errors: McpConfigErrors,
    pub(crate) queue: QueueSender,
    pub(crate) goal: caudra_agent::GoalHandle,
    subagent_cancels: Arc<CancelMap<String>>,
    pub(crate) timeouts: caudra_providers::Timeouts,
    model_policy: Arc<ModelPolicy>,
    prompt_profiles: Arc<PromptProfileCatalog>,
    mailbox: Option<SessionMailbox>,
    /// The session's workflow and automation runtimes. Session-lifetime:
    /// a transition keeps it and only a change of session id replaces it.
    /// The automations start once the app exists, by
    /// [`Self::start_automations`]: their launch facts come from the app.
    work: Option<SessionRuntimes>,
    /// The automation events this session takes while its automations run.
    automation_events: Option<flume::Receiver<AutomationEvent>>,
    pub(crate) background: Option<BackgroundTasks>,
    /// What the previous process left cut off when this loop opened a
    /// session, for the app to take once it has drawn the transcript.
    pub(crate) interrupted: Option<(RestoredWork, Vec<DanglingCall>)>,
    pub(crate) task_host: Option<Arc<WorkflowHostContext>>,
    /// The session's continual learner, while one runs.
    pub(crate) learner: Arc<arc_swap::ArcSwapOption<caudra_agent::learning::LearnerHandle>>,
    delivery_fence: Arc<DeliveryFence>,
    background_enabled: bool,
    session_id: Option<CaudraId>,
    subagent_history: SubagentHistoryStore,
    pub(crate) background_wake_rx: flume::Receiver<()>,
    _background_notifier: Option<smol::Task<()>>,
    /// Tab-lifetime, like the output channel: the loop being replaced and the
    /// workflow agents that outlive it may still be writing, so every
    /// generation queues on the same per-file locks.
    path_locks: Arc<PathLocks>,
    /// Tab-lifetime: the one registry every generation's turns resolve tools from.
    registry: Arc<ToolRegistry>,
    workspace_session: Option<WorkspaceSession>,
    remote_project_context: Option<Arc<caudra_agent::remote_project_context::RemoteProjectContext>>,
    /// The directory Caudra itself runs in. Set only in a sandbox session,
    /// where `{cwd}` names a path inside the VM and this one does not.
    host_cwd: Option<PathBuf>,
    local_documents: Option<Arc<LocalDocumentStore>>,
    settings: LiveSettings,
    task: smol::Task<()>,
}

impl RunControl for AgentHandles {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        self.run_control.run_command(command)
    }
}

impl SessionControl for AgentHandles {
    fn capabilities(&self) -> ControlCapabilities {
        self.session_control.capabilities()
    }

    fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
        self.session_control.request(request)
    }
}

impl TaskControl for AgentHandles {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        self.session_control.task_control(target, operation)
    }
}

impl WorkflowControl for AgentHandles {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        let Some(workflow) = self.workflow_handle() else {
            return Box::pin(async { Err(WorkflowError::Unavailable) });
        };
        workflow.workflow_control(request)
    }
}

impl AutomationControl for AgentHandles {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        let Some(automations) = self.automations() else {
            return Box::pin(async { Err(AutomationError::Unavailable) });
        };
        automations.handle().automation_control(request)
    }

    fn automation_signal(&self, signal: SessionSignal) {
        if let Some(automations) = self.automations() {
            automations.handle().automation_signal(signal);
        }
    }
}

impl AgentHandles {
    /// MCP is shared across sessions and agent respawns; the event loop starts it
    /// once and shuts it down at exit. Only the agent loop task lives here.
    /// The workflow runtime needs `state_dir` alongside a session id; without
    /// both the session runs with no workflow support.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn(
        model_slot: &Arc<ArcSwap<ModelSlot>>,
        initial_history: Vec<HistoryItem>,
        rewrite_generation: u64,
        archived_history: Vec<HistoryItem>,
        todos: Option<Vec<TodoItem>>,
        config: AgentConfig,
        tool_output_lines: ToolOutputLines,
        permissions: &Arc<PermissionManager>,
        session_id: Option<SessionRef>,
        session_lease: Option<Arc<SessionLease>>,
        timeouts: caudra_providers::Timeouts,
        lua_handle: EventHandle,
        mcp_handle: Option<McpHandle>,
        mcp_config_errors: McpConfigErrors,
        model_policy: Arc<ModelPolicy>,
        goal: caudra_agent::GoalHandle,
        subagent_history: SubagentHistoryStore,
        system_prompt_profile: Option<Arc<SystemPromptProfile>>,
        prompt_profiles: Arc<PromptProfileCatalog>,
        state_dir: Option<StateDir>,
        change_recorder: RecorderSlot,
        workspace_session: Option<WorkspaceSession>,
        remote_project_context: Option<
            Arc<caudra_agent::remote_project_context::RemoteProjectContext>,
        >,
        host_cwd: Option<PathBuf>,
        local_documents: Option<Arc<LocalDocumentStore>>,
        background_enabled: bool,
    ) -> Self {
        let background = background_enabled
            .then(|| state_dir.clone())
            .flatten()
            .zip(session_id.as_ref())
            .and_then(|(storage, session)| {
                smol::block_on(BackgroundTasks::spawn(storage, session.id()))
                    .map_err(|error| warn!(%error, "background tasks unavailable"))
                    .ok()
            });
        let mut initial_history = initial_history;
        let interrupted =
            take_interrupted(background.as_ref(), &mut initial_history, &subagent_history);
        let work = session_id.as_ref().map(|session| {
            SessionRuntimes::new(session.id(), PlanEntry::Keep, SaveResponder::Subscribers)
        });
        let mut handles = spawn_agent_internal(
            SessionEvents::channel(SessionSnapshot {
                session_id: session_id.as_ref().map(SessionRef::id),
                epoch: rewrite_generation,
                history_revision: rewrite_generation,
                ..SessionSnapshot::default()
            }),
            None,
            None,
            model_slot,
            Arc::new(ArcSwap::new(model_slot.load_full())),
            Arc::new(ArcSwap::from_pointee(AgentMode::default())),
            initial_history,
            rewrite_generation,
            archived_history,
            todos,
            config,
            tool_output_lines,
            state_dir.clone().map(ToolOutputStore::new).map(Arc::new),
            permissions,
            mcp_handle,
            mcp_config_errors,
            session_id,
            session_lease,
            timeouts,
            lua_handle,
            model_policy,
            goal,
            subagent_history,
            system_prompt_profile,
            Arc::clone(&prompt_profiles),
            state_dir,
            work,
            answer_channel(),
            background,
            background_enabled,
            Arc::default(),
            PathLocks::fresh(),
            Arc::clone(ToolRegistry::global_arc()),
            change_recorder,
            workspace_session,
            remote_project_context,
            host_cwd,
            local_documents,
        );
        handles.interrupted = Some(interrupted);
        handles
    }

    pub(crate) fn workflow_handle(&self) -> Option<WorkflowHandle> {
        self.work.as_ref().and_then(SessionRuntimes::workflow)
    }

    fn automations(&self) -> Option<Arc<SessionAutomations>> {
        self.work.as_ref().and_then(SessionRuntimes::automations)
    }

    /// Settings the session's next turn starts with, and the next loop a
    /// session switch starts.
    pub(crate) fn publish_settings(&mut self, settings: Settings) {
        self.prompt_profiles = Arc::clone(&settings.prompt_profiles);
        if self.mcp_handle.is_none() {
            self.mcp_handle.clone_from(&settings.mcp);
        }
        let _ = self.run_command(AgentCommand::CacheWarming(settings.config.cache_warming));
        self.settings.publish(settings);
    }

    /// Interrupts every run of this session and waits for the runtimes to
    /// close, in the order [`SessionRuntimes::shutdown`] keeps, with the
    /// answers closing between the automations and the background tasks.
    /// Idempotent, so exit can call it ahead of the agent join.
    pub(crate) fn shutdown_workflow(&mut self) {
        self.automation_events = None;
        self.background = None;
        let answers = &self.answers;
        shutdown_work(self.work.as_ref(), || answers.close());
    }

    /// Exit's stop, in the order headless closes a session: the automations,
    /// then every run and subagent cancelled with the answers closed, then
    /// the background tasks and the workflow runtime.
    pub(crate) fn shutdown(&mut self) {
        self.automation_events = None;
        self.background = None;
        shutdown_work(self.work.as_ref(), || {
            self.answers.close();
            self.cancels.cancel_all();
            self.subagent_cancels.cancel_all();
        });
    }

    /// The app keeps its handles, whose mirror holds the final counters for
    /// the save that follows.
    fn shutdown_automations(&mut self) {
        self.automation_events = None;
        if let Some(work) = &self.work {
            smol::block_on(work.stop_automations());
        }
    }

    /// Starts this session's automation runtime unless one already serves
    /// it, and points the app at it. Only the session focused at launch
    /// takes the CLI's `cli` entries.
    pub(crate) fn start_automations(
        &mut self,
        app: &mut App,
        config: &AutomationsConfig,
        cli: Vec<ProfileArming>,
    ) {
        if self.automations().is_some() {
            return;
        }
        let facts = app.automation_facts(false, None, Timestamp::now().as_second());
        let started = self
            .automation_spawn(app, config, cli, facts)
            .deps()
            .and_then(|deps| self.serve_automations(deps));
        app.automation = started.map_or_else(AutomationLink::default, AutomationLink::new);
    }

    /// Starts the automations on `deps` and takes their events from the
    /// first.
    fn serve_automations(&mut self, deps: RuntimeDeps) -> Option<Arc<SessionAutomations>> {
        let work = self.work.as_ref()?;
        let events = work.subscribe();
        let started = smol::block_on(work.start_automations(deps))?;
        self.automation_events = Some(events);
        Some(started)
    }

    /// What this session's automation runtime starts from. It reaches the
    /// session's workflow runtime only while one runs, which the session's
    /// runtimes keep true by stopping the automations whenever one starts.
    fn automation_spawn<'a>(
        &'a self,
        app: &'a App,
        config: &AutomationsConfig,
        cli: Vec<ProfileArming>,
        facts: SessionView,
    ) -> AutomationSpawn<'a> {
        AutomationSpawn {
            state_dir: app.storage.clone(),
            session_id: app.state.session.id,
            workspace_session: self.workspace_session.as_ref(),
            sandbox: app
                .state
                .session
                .workspace_binding()
                .is_some_and(|binding| binding.sandbox_record().is_some()),
            project_cwd: app.permissions.project_cwd(),
            features: app.features,
            config: config.clone(),
            controls: app.state.session.meta.automations.clone(),
            profile: app.state.system_prompt_profile.as_deref(),
            cli,
            facts,
        }
    }

    pub(crate) fn automation_events(&self) -> Option<&flume::Receiver<AutomationEvent>> {
        self.automation_events.as_ref()
    }

    pub(crate) fn mailbox_wake_pending(&self) -> bool {
        self.mailbox
            .as_ref()
            .is_some_and(SessionMailbox::wake_pending)
    }

    pub(crate) fn mcp_reader(&self) -> McpSnapshotReader {
        self.mcp_handle
            .as_ref()
            .map(McpHandle::reader)
            .unwrap_or_else(McpSnapshotReader::empty)
    }

    pub(crate) fn apply_to_app(&self, app: &mut App) {
        let sandbox = app
            .state
            .session
            .workspace_binding()
            .and_then(|binding| binding.sandbox_record());
        let gate = app.sandbox_live.network_gate.clone();
        let fence = Arc::clone(&self.delivery_fence);
        self.queue.set_dispatch_guard(Arc::new(move || {
            fence.dispatch_allowed()
                && sandbox.is_none_or(|id| gate.lock().is_ok_and(|gate| gate.blocker(id).is_none()))
        }));
        app.answers = Some(Arc::clone(&self.answers));
        app.run_control = Some(self.run_control.clone());
        app.shared_history = Some(Arc::clone(&self.history));
        app.agent_rewrite_generation = self.rewrite_generation;
        app.agent_first_run_id = app.run_id;
        app.forget_merged_history();
        app.btw_prompt = Some(Arc::clone(&self.btw_prompt));
        app.subagent_history = Some(self.subagent_history.clone());
        app.learner = Some(Arc::clone(&self.learner));
        app.context_store = Some(self.context_store.clone());
        app.tools_preview_source = Some(Arc::clone(&self.tools_preview_source));
        if app
            .execution_mode
            .as_ref()
            .is_none_or(|mode| !Arc::ptr_eq(mode, &self.execution_mode))
        {
            self.execution_mode
                .store(Arc::new(app.execution_agent_mode()));
        }
        app.execution_mode = Some(Arc::clone(&self.execution_mode));
        self.queue
            .set_execution_mode(AgentMode::clone(&self.execution_mode.load()));
        app.effective_model_slot = Some(Arc::clone(&self.effective_model_slot));
        app.main_control = Some(self.cancels.control().clone());
        app.queue.set_shared(self.queue.clone());
        if self.goal.status().is_none() {
            self.goal.adopt(&app.state.goal);
        }
        app.state.goal = self.goal.clone();
        app.workflow.set_handle(self.workflow_handle());
        app.background = self.background.clone();
        app.task_host = self.task_host.clone();
        app.background_delivery.invalidate();
        app.background_delivery.fence = Arc::clone(&self.delivery_fence);
        let restore_tx =
            caudra_agent::EventSender::new(self.agent_tx.clone(), crate::app::RESTORE_RUN_ID);
        app.restore_event_tx = Some(restore_tx.clone());
        for chat in &mut app.chats {
            chat.set_restore_channel(Some(restore_tx.clone()));
        }
    }

    pub(crate) fn cancel(mut self) {
        self.shutdown_automations();
        let _ = self.run_command(AgentCommand::CancelAll);
    }

    /// The workspace the session follows from now on, which its loop took
    /// up through a transition.
    pub(crate) fn follow_workspace(
        &mut self,
        workspace: WorkspaceSession,
        context: Arc<caudra_agent::remote_project_context::RemoteProjectContext>,
    ) {
        self.workspace_session = Some(workspace);
        self.remote_project_context = Some(context);
    }

    pub(crate) fn send_mcp(&self, cmd: McpCommand) {
        if let Some(ref h) = self.mcp_handle {
            h.send(cmd);
        }
    }

    pub(crate) fn claim_mailbox_wake(&self) -> Vec<Message> {
        self.mailbox
            .as_ref()
            .map(SessionMailbox::claim_wake)
            .unwrap_or_default()
    }

    /// Background subagents plus the workflow runs in progress: both keep
    /// working after the turn that started them, and both must be over before
    /// the session counts as quiescent.
    pub(crate) fn active_background_tasks(&self) -> usize {
        self.subagent_cancels.active_count()
            + self.active_workflow_runs()
            + self
                .background
                .as_ref()
                .map_or(0, BackgroundTasks::active_count)
    }

    /// Runs whose script is executing right now, which no agent turn owns.
    pub(crate) fn active_workflow_runs(&self) -> usize {
        self.workflow_handle()
            .map_or(0, |workflow| workflow.active_count())
    }

    pub(crate) fn runs_session(&self, id: CaudraId) -> bool {
        self.session_id == Some(id)
    }

    /// Takes up `history` in place, as the session saved it.
    pub(crate) fn restore(
        &mut self,
        history: Vec<HistoryItem>,
        rewrite_generation: u64,
        model: Option<Arc<ModelSlot>>,
        deps: &TransitionDeps,
        app: &mut App,
    ) -> Result<TransitionReceipt, ControlError> {
        let session = &app.state.session;
        let archived = crate::archived_session_history(session);
        let todos = crate::session_todos(session, &archived, &history);
        let rewrite_generation = rewrite_generation.max(
            app.shared_history
                .as_ref()
                .map_or(0, |history| history.load().rewrite_generation),
        );
        let history = History::restored(history)
            .map_err(|error| ControlError::Failed(format!("{HISTORY_RESTORE_FAILED}: {error}")))?
            .with_rewrite_generation(rewrite_generation)
            .with_archived(archived)
            .with_todos(todos);
        self.open_boundary(
            Swap::History { history, model },
            rewrite_generation,
            deps,
            app,
        )
    }

    /// Hands `swap` to the loop to take up between runs. The queue, the
    /// questions waiting, the session's work and every link carry over.
    pub(crate) fn transition(
        &mut self,
        swap: Swap,
        deps: &TransitionDeps,
        app: &mut App,
    ) -> Result<TransitionReceipt, ControlError> {
        let rewrite_generation = self.history.load().rewrite_generation;
        self.open_boundary(swap, rewrite_generation, deps, app)
    }

    /// Ends the app's runs at a new boundary and has the app follow it at
    /// once, never waiting for the loop: it takes `swap` up before it starts
    /// another run, and its Boundary event follows in the session's events.
    fn open_boundary(
        &mut self,
        swap: Swap,
        rewrite_generation: u64,
        deps: &TransitionDeps,
        app: &mut App,
    ) -> Result<TransitionReceipt, ControlError> {
        let runtimes = self.start_owed_runtimes(matches!(swap, Swap::Local), deps, app);
        self.cancels.issue(app.run_id);
        let boundary = self.cancels.open_boundary();
        self.transitions
            .send(LoopTransition {
                boundary,
                swap,
                changes: app.change_recorder.load_full().as_deref().cloned(),
                runtimes,
            })
            .map_err(|_| ControlError::Closed)?;
        let receipt = TransitionReceipt {
            boundary_run_id: boundary,
            rewrite_generation,
        };
        app.execution_mode = Some(Arc::clone(&self.execution_mode));
        self.apply_to_app(app);
        app.refresh_workflow_cards();
        app.mirror_boundary(&receipt);
        Ok(receipt)
    }

    /// Starts through the session's owner what it owes the session at a
    /// boundary: the background tasks that never started, and a workflow
    /// runtime the config now enables, or, once the session `relocated`
    /// with no run in flight, one restarted where it now is.
    fn start_owed_runtimes(
        &mut self,
        relocated: bool,
        deps: &TransitionDeps,
        app: &mut App,
    ) -> Option<LoopRuntimes> {
        let work = self.work.clone()?;
        let recovered = self.background_enabled && self.background.is_none();
        if recovered {
            self.background = smol::block_on(BackgroundTasks::spawn(
                app.storage.clone(),
                app.state.session.id,
            ))
            .map_err(|error| app.flash(error))
            .ok();
            (self.background_wake_rx, self._background_notifier) =
                background_notifier(self.background.clone());
        }
        let retired = relocated && work.workflow().is_some();
        if retired {
            smol::block_on(work.retire_workflow());
        }
        let owed_workflow =
            work.workflow().is_none() && deps.config.features.enabled(Feature::Workflows);
        if !(recovered || retired || owed_workflow) {
            return None;
        }
        let workflow = owed_workflow
            .then(|| {
                WorkflowSpawn {
                    background: self.background.clone(),
                    state_dir: app.storage.clone(),
                    session_id: work.session_id(),
                    effective_model_slot: &self.effective_model_slot,
                    execution_mode: &self.execution_mode,
                    config: deps.config,
                    tool_output_lines: deps.tool_output_lines,
                    permissions: deps.permissions,
                    mcp_handle: self.mcp_handle.as_ref(),
                    timeouts: self.timeouts,
                    lua_handle: deps.lua_handle,
                    model_policy: &self.model_policy,
                    subagent_history: &self.subagent_history,
                    prompt_profiles: &self.prompt_profiles,
                    task_prompt_profile_name: Arc::from(
                        app.state
                            .system_prompt_profile
                            .as_ref()
                            .map_or(BUILTIN_PROFILE_NAME, |profile| profile.name()),
                    ),
                    context_publisher: self.context_store.publisher(ContextKey::Main),
                    answer: Arc::clone(&self.answers),
                    events: self.agent_tx.clone(),
                    path_locks: Arc::clone(&self.path_locks),
                    changes: app.change_recorder.load_full().as_deref().cloned(),
                    workspace_session: self.workspace_session.clone(),
                    remote_project_context: self.remote_project_context.clone(),
                    host_cwd: self.host_cwd.clone(),
                    local_documents: self.local_documents.clone(),
                }
                .start()
            })
            .flatten();
        let started = smol::block_on(work.start(WorkStart {
            workflow,
            background: self.background.clone(),
            automations: None,
        }));
        if let Err(error) = started {
            warn!(%error, session_id = %work.session_id(), "session runs without workflows");
        }
        let workflow = work.workflow();
        let resources = Arc::new(SessionReadResources {
            history: Arc::clone(&self.history),
            answers: Arc::clone(&self.answers),
            background: self.background.clone(),
            workflow: workflow.clone(),
        });
        let slot = self.read_resources.clone();
        Some(LoopRuntimes {
            workflow,
            background: self.background.clone(),
            install: Box::new(move || {
                slot.replace(resources);
            }),
        })
    }

    /// Runs the session the app now holds, another than this loop's, on a
    /// fresh loop, its own runtimes and queue, keeping only the tab's
    /// output channel.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn switch_session(
        &mut self,
        history: Vec<HistoryItem>,
        model_slot: &Arc<ArcSwap<ModelSlot>>,
        config: AgentConfig,
        tool_output_lines: ToolOutputLines,
        permissions: &Arc<PermissionManager>,
        app: &mut App,
        lua_handle: EventHandle,
        session_lease: Option<Arc<SessionLease>>,
    ) {
        // The output channel survives the switch, so this bump is the only
        // thing that makes the old loop's in-flight envelopes stale.
        app.run_id += 1;
        let slot = model_slot.load();
        if let Err(e) = smol::block_on(slot.provider.reload_auth()) {
            warn!(error = %e, "failed to reload auth, continuing with existing credentials");
        }
        let subagent_history = stored_subagent_history(&app.state.session);
        // The runtimes follow the session, not the loop: the new session gets
        // its own only once the previous ones have stopped and drained, the
        // automations first, so the app cannot reach them meanwhile.
        let work = match self.work.take() {
            Some(current) if current.session_id() == app.state.session.id => current,
            stale => {
                if let Some(stale) = stale {
                    self.automation_events = None;
                    app.automation = AutomationLink::default();
                    let answers = &self.answers;
                    shutdown_work(Some(&stale), || answers.close());
                    self.background = None;
                }
                SessionRuntimes::new(
                    app.state.session.id,
                    PlanEntry::Keep,
                    SaveResponder::Subscribers,
                )
            }
        };
        let had_automations = work.automations().is_some();
        let answers = if work.workflow().is_some() {
            Arc::clone(&self.answers)
        } else {
            answer_channel()
        };
        let background = if self.background_enabled {
            smol::block_on(BackgroundTasks::spawn(
                app.storage.clone(),
                app.state.session.id,
            ))
            .map_err(|error| app.flash(error))
            .ok()
        } else {
            None
        };
        let mut history = history;
        let interrupted = take_interrupted(background.as_ref(), &mut history, &subagent_history);
        let archived = crate::archived_session_history(&app.state.session);
        let todos = crate::session_todos(&app.state.session, &archived, &history);
        let mut new = spawn_agent_internal(
            (
                self.agent_tx.clone(),
                self.events.clone(),
                NativeSubscription::closed(),
            ),
            None,
            Some(app.run_id),
            model_slot,
            Arc::new(ArcSwap::new(model_slot.load_full())),
            Arc::new(ArcSwap::from_pointee(app.execution_agent_mode())),
            history,
            app.state.session.meta.rewrite_generation,
            archived,
            todos,
            config,
            tool_output_lines,
            Some(Arc::new(ToolOutputStore::new(app.storage.clone()))),
            permissions,
            self.mcp_handle.clone(),
            self.mcp_config_errors.clone(),
            Some(SessionRef::from(app.state.session.id)),
            session_lease,
            self.timeouts,
            lua_handle,
            Arc::clone(&self.model_policy),
            app.state.goal.clone(),
            subagent_history,
            app.state.system_prompt_profile.clone(),
            Arc::clone(&self.prompt_profiles),
            Some(app.storage.clone()),
            Some(work),
            answers,
            background,
            self.background_enabled,
            Arc::default(),
            Arc::clone(&self.path_locks),
            Arc::clone(&self.registry),
            Arc::clone(&app.change_recorder),
            self.workspace_session.clone(),
            self.remote_project_context.clone(),
            self.host_cwd.clone(),
            self.local_documents.clone(),
        );
        new.interrupted = Some(interrupted);
        mem::swap(&mut new.agent_rx, &mut self.agent_rx);
        let mut old = mem::replace(self, new);
        if self.automations().is_some() {
            self.automation_events = old.automation_events.take();
        } else if had_automations {
            app.automation = AutomationLink::default();
        }
        // Repoint the app at the new queue before dropping `old`, otherwise the app keeps
        // the last old `QueueSender` alive and the old loop parks in `recv_notify` forever.
        self.apply_to_app(app);
        app.refresh_workflow_cards();
        app.flush_restored_queue();
        old.cancel();
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    #[cfg(test)]
    fn into_task(self) -> smol::Task<()> {
        self.task
    }

    /// Hand back the agent task, dropping every channel so the loop can
    /// wind down, and what the loop still sends once those are gone: exit
    /// [`Self::shutdown`]s first, awaits all tabs at once via [`join_all`]
    /// instead of paying a serial timeout per tab, then applies the loops'
    /// last events.
    pub(crate) fn into_task_and_events(self) -> (smol::Task<()>, NativeSubscription) {
        (self.task, self.agent_rx)
    }
}

/// Wait for every agent task under one shared timeout, not one per task.
pub(crate) fn join_all(tasks: Vec<smol::Task<()>>, timeout: Duration) -> bool {
    info!(
        count = tasks.len(),
        "waiting for agents to finish (timeout {timeout:?})"
    );
    smol::block_on(async {
        let finished = futures_lite::future::or(
            async {
                for task in tasks {
                    task.await;
                }
                true
            },
            async {
                smol::Timer::after(timeout).await;
                false
            },
        )
        .await;
        if !finished {
            warn!("agents did not finish within {timeout:?}, forcing shutdown");
        }
        finished
    })
}

/// Wakes the app whenever `background` changes.
fn background_notifier(
    background: Option<BackgroundTasks>,
) -> (flume::Receiver<()>, Option<smol::Task<()>>) {
    let (wake_tx, wake_rx) = flume::bounded(1);
    let notifier = background.map(|background| {
        smol::spawn(async move {
            loop {
                let changed = background.listen();
                if wake_tx.send_async(()).await.is_err() {
                    break;
                }
                changed.await;
            }
        })
    });
    (wake_rx, notifier)
}

/// Stops the session's runtimes, with `interrupt` in its place in the order,
/// or only interrupts when the session has none.
fn shutdown_work(work: Option<&SessionRuntimes>, interrupt: impl FnOnce()) {
    let Some(work) = work else {
        return interrupt();
    };
    if let Err(error) = smol::block_on(work.shutdown(interrupt)) {
        warn!(%error, "background task shutdown failed");
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_agent_internal(
    (agent_tx, events, agent_rx): (EnvelopeSender, SessionEvents, NativeSubscription),
    read_resources: Option<SessionResourceSlot>,
    boundary: Option<u64>,
    model_slot: &Arc<ArcSwap<ModelSlot>>,
    effective_model_slot: Arc<ArcSwap<ModelSlot>>,
    execution_mode: SharedMode,
    initial_history: Vec<HistoryItem>,
    rewrite_generation: u64,
    archived_history: Vec<HistoryItem>,
    todos: Option<Vec<TodoItem>>,
    config: AgentConfig,
    tool_output_lines: ToolOutputLines,
    tool_output_store: Option<Arc<ToolOutputStore>>,
    permissions: &Arc<PermissionManager>,
    mcp_handle: Option<McpHandle>,
    mcp_config_errors: McpConfigErrors,
    session_id: Option<SessionRef>,
    session_lease: Option<Arc<SessionLease>>,
    timeouts: caudra_providers::Timeouts,
    lua_handle: EventHandle,
    model_policy: Arc<ModelPolicy>,
    goal: caudra_agent::GoalHandle,
    subagent_history: SubagentHistoryStore,
    system_prompt_profile: Option<Arc<SystemPromptProfile>>,
    prompt_profiles: Arc<PromptProfileCatalog>,
    state_dir: Option<StateDir>,
    work: Option<SessionRuntimes>,
    answers: AnswerChannel,
    background: Option<BackgroundTasks>,
    background_enabled: bool,
    delivery_fence: Arc<DeliveryFence>,
    path_locks: Arc<PathLocks>,
    registry: Arc<ToolRegistry>,
    change_recorder: RecorderSlot,
    workspace_session: Option<WorkspaceSession>,
    remote_project_context: Option<Arc<caudra_agent::remote_project_context::RemoteProjectContext>>,
    host_cwd: Option<PathBuf>,
    local_documents: Option<Arc<LocalDocumentStore>>,
) -> AgentHandles {
    let (background_wake_rx, background_notifier) = background_notifier(background.clone());
    let (run_control, cmd_rx) = RunController::channel();
    let (transitions, transition_rx) = flume::unbounded();
    let (session_control, control_rx) = SessionController::channel(ControlCapabilities::all());
    let (queue_tx, queue_rx) = shared_queue::queue();
    queue_tx.announce_removals({
        let removals = agent_tx.downgrade();
        Arc::new(move |removal: QueueRemoval| {
            if let Some(sender) = removals.upgrade() {
                EventSender::new(sender, crate::app::RESTORE_RUN_ID).try_send(
                    AgentEvent::QueueItemRemoved {
                        id: removal.id,
                        message_id: removal.message_id,
                    },
                );
            }
        })
    });
    events.track_queue(queue_tx.revision());
    let queue_rx = Arc::new(queue_rx);
    // Keep the incoming items visible if restore validation fails. A valid
    // AgentLoop synchronously replaces this with its sanitized snapshot.
    let shared_history: SharedHistory = Arc::new(ArcSwap::from_pointee(HistorySnapshot {
        rewrite_generation,
        ..HistorySnapshot::new(initial_history.clone())
    }));
    let prefix = PrefixPublisher::new(
        &effective_model_slot.load(),
        session_id.as_ref().map(CacheKey::session),
    );
    let context_store = ContextStore::new();
    let cancels = Arc::new(RunCancels::default());
    let startup = cancels.arm_startup(STARTUP_RUN_ID);
    let subagent_cancels: Arc<CancelMap<String>> = Arc::new(CancelMap::new());
    let mailbox = session_id
        .as_ref()
        .map(|session_id| SessionMailbox::register(session_id.id()));
    let prompt_profiles = prompt_profiles.keeping(system_prompt_profile.as_ref());
    let task_prompt_profile_name: Arc<str> = Arc::from(
        system_prompt_profile
            .as_ref()
            .map_or(BUILTIN_PROFILE_NAME, |profile| profile.name()),
    );
    // Before the loop, so its `workflow` tool reaches the runtime from the
    // first turn.
    if let Some(work) = &work {
        let workflow = state_dir
            .filter(|_| work.workflow().is_none())
            .and_then(|state_dir| {
                WorkflowSpawn {
                    background: background.clone(),
                    state_dir,
                    session_id: work.session_id(),
                    effective_model_slot: &effective_model_slot,
                    execution_mode: &execution_mode,
                    config: &config,
                    tool_output_lines,
                    permissions,
                    mcp_handle: mcp_handle.as_ref(),
                    timeouts,
                    lua_handle: &lua_handle,
                    model_policy: &model_policy,
                    subagent_history: &subagent_history,
                    prompt_profiles: &prompt_profiles,
                    task_prompt_profile_name: Arc::clone(&task_prompt_profile_name),
                    context_publisher: context_store.publisher(ContextKey::Main),
                    answer: Arc::clone(&answers),
                    events: agent_tx.clone(),
                    path_locks: Arc::clone(&path_locks),
                    changes: change_recorder.load_full().as_deref().cloned(),
                    workspace_session: workspace_session.clone(),
                    remote_project_context: remote_project_context.clone(),
                    host_cwd: host_cwd.clone(),
                    local_documents: local_documents.clone(),
                }
                .start()
            });
        let started = smol::block_on(work.start(WorkStart {
            workflow,
            background: background.clone(),
            automations: None,
        }));
        if let Err(error) = started {
            warn!(%error, session_id = %work.session_id(), "session runs without workflows");
        }
    }
    let workflow = work.as_ref().and_then(SessionRuntimes::workflow);
    let settings = LiveSettings::default();
    let agent_loop = AgentLoop::new(
        Arc::clone(&registry),
        Arc::clone(model_slot),
        Arc::clone(&effective_model_slot),
        config,
        settings.clone(),
        tool_output_lines,
        tool_output_store,
        initial_history,
        archived_history,
        todos,
        Arc::clone(&shared_history),
        prefix,
        context_store.clone(),
        mcp_handle.clone(),
        Arc::clone(permissions),
        agent_tx.clone(),
        Arc::clone(&answers),
        queue_rx,
        (transition_rx, events.clone()),
        Arc::clone(&cancels),
        session_id.clone(),
        mailbox.clone(),
        timeouts,
        lua_handle,
        Arc::clone(&subagent_cancels),
        subagent_history.clone(),
        Arc::clone(&model_policy),
        goal.clone(),
        system_prompt_profile,
        Arc::clone(&prompt_profiles),
        workflow.clone(),
        background.clone(),
        Arc::clone(&delivery_fence),
        Arc::clone(&execution_mode),
        Arc::clone(&path_locks),
        change_recorder,
        workspace_session.clone(),
        remote_project_context.clone(),
        host_cwd.clone(),
        local_documents.clone(),
    );

    spawn_command_router(
        cmd_rx,
        Arc::clone(&cancels),
        Arc::clone(&subagent_cancels),
        cancels.control().retry_now.clone(),
        agent_loop.cache_warmer(),
    );
    let btw_prompt = agent_loop.btw_prompt();
    let tools_preview_source = agent_loop.tools_preview_source();
    let learner = agent_loop.learner_handle();
    let task_host = agent_loop
        .task_host()
        .map(Arc::new)
        .map_err(|error| warn!(%error, "task continuation host unavailable"))
        .ok();
    let resources = SessionReadResources {
        history: Arc::clone(&shared_history),
        answers: Arc::clone(&answers),
        background: background.clone(),
        workflow,
    };
    let read_resources = if let Some(first_run_id) = boundary {
        let slot = read_resources.unwrap_or_else(|| SessionResourceSlot::new(resources.clone()));
        let resources = Arc::new(resources);
        events.reset_with(
            session_id.as_ref().map(SessionRef::id),
            first_run_id,
            rewrite_generation,
            || slot.replace(resources),
        );
        slot
    } else {
        SessionResourceSlot::new(resources)
    };
    let session_lease = session_lease.map(LetGoOffLoop::new);
    let task = smol::spawn(async move {
        let _session_lease = session_lease;
        agent_loop.run(startup).await;
    });

    AgentHandles {
        run_control,
        transitions,
        session_control,
        control_rx,
        agent_rx,
        agent_tx,
        events,
        answers,
        history: shared_history,
        read_resources,
        rewrite_generation,
        btw_prompt,
        context_store,
        tools_preview_source,
        effective_model_slot,
        cancels,
        execution_mode,
        mcp_handle,
        mcp_config_errors,
        queue: queue_tx,
        goal,
        subagent_cancels,
        timeouts,
        model_policy,
        prompt_profiles,
        mailbox,
        work,
        automation_events: None,
        background,
        interrupted: None,
        background_enabled,
        task_host,
        learner,
        delivery_fence,
        session_id: session_id.map(|session| session.id()),
        subagent_history,
        background_wake_rx,
        _background_notifier: background_notifier,
        path_locks,
        registry,
        workspace_session,
        remote_project_context,
        host_cwd,
        local_documents,
        settings,
        task,
    }
}

/// What the previous process left cut off for a session this loop opens,
/// with the open calls ending `history` answered for what became of them,
/// and the results an earlier build lost to a busy database recovered.
fn take_interrupted(
    background: Option<&BackgroundTasks>,
    history: &mut Vec<HistoryItem>,
    subagent_history: &SubagentHistoryStore,
) -> (RestoredWork, Vec<DanglingCall>) {
    let Some(background) = background else {
        return (RestoredWork::default(), Vec::new());
    };
    let mut work = background.take_restored();
    match project_messages(history) {
        Ok(parent) => {
            let interrupted = work
                .jobs
                .iter()
                .map(|job| job.invocation_id.clone())
                .collect();
            work.recovered = smol::block_on(background.recover_lost_results(
                &parent,
                &subagent_history.snapshot(),
                &interrupted,
            ));
            work.jobs
                .retain(|job| !work.recovered.contains(&job.task_id));
            work.transcripts
                .retain(|task_id, _| !work.recovered.contains(task_id));
            work.dangling
                .retain(|task_id, _| !work.recovered.contains(task_id));
        }
        Err(error) => warn!(%error, "could not read history to recover lost task results"),
    }
    let dangling = restart::close_interrupted_items(history, &work);
    (work, dangling)
}

pub(crate) fn stored_subagent_history(session: &crate::AppSession) -> SubagentHistoryStore {
    let active_history = crate::active_session_history(session).unwrap_or_else(|error| {
        warn!(%error, "failed to resolve active history for subagent restoration");
        Vec::new()
    });
    let mut versions =
        caudra_agent::active_task_history_versions_with_outputs(&active_history, |call_id| {
            session.tool_outputs().get(call_id).map(AsRef::as_ref)
        });
    let mut reachable = crate::app::reachable_subagent_ids(
        &active_history,
        session.subagent_messages(),
        session.tool_outputs(),
        session.subagents(),
    );
    reachable.extend(
        versions
            .iter()
            .filter(|(_, version_id)| session.subagent_messages().contains_key(*version_id))
            .map(|(task_id, _)| task_id.clone()),
    );
    let legacy_fallback = reachable.is_empty()
        || active_history.iter().any(|item| {
            matches!(
                &item.kind,
                caudra_providers::HistoryItemKind::AssistantText {
                    retained_subagent_ids,
                    is_compaction_summary: true,
                    ..
                } if retained_subagent_ids.is_empty()
            )
        });
    let mut active_calls = caudra_agent::history_tool_call_ids(&active_history);
    for task_id in &reachable {
        if let Some(history) = session.subagent_messages().get(task_id) {
            active_calls.extend(caudra_agent::history_tool_call_ids(history));
        }
    }
    reachable.extend(
        session
            .subagent_task_specs()
            .iter()
            .filter(|(task_id, spec)| {
                if !spec.is_generic() {
                    return false;
                }
                let descriptor = session
                    .subagents()
                    .iter()
                    .find(|subagent| subagent.tool_use_id == **task_id);
                descriptor.is_none()
                    || active_calls.contains(*task_id)
                    || descriptor
                        .and_then(|subagent| subagent.root_tool_use_id.as_ref())
                        .is_some_and(|root| active_calls.contains(root))
            })
            .map(|(task_id, _)| task_id.clone()),
    );
    if legacy_fallback {
        reachable.extend(
            session
                .subagent_messages()
                .keys()
                .filter(|task_id| !session.subagent_task_specs().contains_key(*task_id))
                .filter(|task_id| {
                    !session.subagents().iter().any(|subagent| {
                        subagent.tool_use_id.as_str() != task_id.as_str()
                            && subagent.parent_tool_use_id.as_ref() == Some(*task_id)
                    })
                })
                .cloned(),
        );
    }
    for subagent in session.subagents() {
        if reachable.contains(&subagent.tool_use_id)
            && !versions.contains_key(&subagent.tool_use_id)
            && let Some(version_id) = &subagent.parent_tool_use_id
        {
            versions.insert(subagent.tool_use_id.clone(), version_id.clone());
        }
    }
    let version_ids: HashSet<&str> = versions
        .iter()
        .filter_map(|(task_id, version_id)| {
            (task_id != version_id && session.subagent_messages().contains_key(version_id))
                .then_some(version_id.as_str())
        })
        .collect();
    let histories = reachable
        .iter()
        .filter(|task_id| !version_ids.contains(task_id.as_str()))
        .filter_map(|task_id| {
            let version_id = versions.get(task_id).unwrap_or(task_id);
            let items = session.subagent_messages().get(version_id)?;
            match project_messages(items) {
                Ok(messages) => Some((task_id.clone(), Arc::new(messages))),
                Err(error) => {
                    warn!(%error, %task_id, "failed to restore subagent history");
                    None
                }
            }
        })
        .collect();
    let specs = session
        .subagent_task_specs()
        .iter()
        .filter(|(task_id, spec)| reachable.contains(*task_id) && !spec.is_version())
        .map(|(task_id, spec)| (task_id.clone(), spec.clone()))
        .collect();
    SubagentHistoryStore::seeded_with_versions(histories, specs, versions)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::thread;
    use std::time::Instant;

    use caudra_agent::automation::store::AutomationStore;
    use caudra_agent::automation::testing::AutomationFixture;
    use caudra_agent::automation::workflows::NO_WORKFLOWS;
    use caudra_agent::prompt::profile::{PROFILE_DIR, PROFILE_EXTENSION};
    use caudra_agent::prompt::{
        CONFIGURATION_CHANGED_MARKER, CONFIGURATION_RESTORED_PROMPT, ENVIRONMENT_MARKER,
        INSTRUCTIONS_CHANGED_MARKER, INSTRUCTIONS_RESTORED_PROMPT, MEMORY_UPDATED_MARKER,
    };
    use caudra_agent::session::SessionEvent;
    use caudra_agent::session::control::Controller;
    use caudra_agent::tools::test_support::NamedMock;
    use caudra_agent::tools::{TODOWRITE_TOOL_NAME, ToolAudience};
    use caudra_agent::types::CompactOutcome;
    use caudra_agent::{AgentEvent, AgentInput, McpPromptRef, PromptAdmission, QueueDelivery};
    use caudra_automation::host::{Failure, FailureKind};
    use caudra_automation::request::{AutomationRequest, AutomationResponse};
    use caudra_automation::snapshot::{ActionRow, ActionStatus, AutomationState};
    use caudra_config::{Feature, FeatureFlags, PermissionsConfig};
    use caudra_providers::Model;
    use caudra_providers::provider::{BoxFuture, Provider};
    use caudra_providers::{
        AgentError, CacheKey, ContentBlock, ModelInfo, ProviderEvent, RequestOptions, Role,
        StopReason, StreamResponse,
    };
    use caudra_storage::sessions::{PermissionMode, hold_lease_catalog};
    use caudra_workflow::{LaunchRequest, WorkflowRequest, WorkflowResponse};
    use caudra_workspace::PlanRef;
    use futures_lite::future;
    use serde_json::Value;
    use smol::Timer;
    use tempfile::TempDir;
    use test_case::test_case;

    use crate::app::tests::test_app;
    use crate::app::{Mode, PlanState};

    use super::shared_queue::{QueueItem, QueuedMessage};

    use super::*;

    const LONG_TIMEOUT: Duration = Duration::from_secs(60);
    const SHORT_TIMEOUT: Duration = Duration::from_millis(50);
    const EXECUTOR_DEADLINE: Duration = Duration::from_secs(10);
    const LEASE_POLL: Duration = Duration::from_millis(10);
    const EXECUTOR_STALLED: &str = "letting go of the lease stalled the executor";
    const BOUNDARY_NOT_TAKEN_UP: &str = "the loop never took up the transition";
    const LEASE_KEPT: &str = "the agent task never let go of the session lease";
    const PROBE_TEXT: &str = "probe-through-old-sender";
    const SUBSCRIBER_STALLED: &str = "native subscriber lost the respawn probe";
    const RESTORED_TEXT: &str = "restored-queued-message";
    const RESUMED_HISTORY_TEXT: &str = "resumed-conversation";
    const PLAN_PATH: &str = ".caudra/plans/runtime-mode.md";
    const PLAN_REF: &str = "plan-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const COMMITTED_MODEL: &str = "committed-model";
    const SELECTED_MODEL: &str = "pending-model";
    const ROUTE_REQUEST_MISSING: &str = "runtime did not request the expected model route";
    const REVIEW_WORKFLOW: &str = "review-changes";
    const WORKFLOW_BUDGET: u32 = 1;
    const STARTER: &str = "starter";
    const STARTER_FIELDS: &str = r#"triggers: [{ kind: "armed" }], workflows: ["review-changes"]"#;
    const START_BODY: &str =
        r#"await start_workflow("review-changes", { scope: "main" }, { agent_budget: 1 });"#;
    const WATCHER: &str = "watcher";
    const WATCHER_FIELDS: &str = r#"triggers: [{ kind: "workflow_finished", workflows: ["review-changes"], statuses: ["interrupted"] }]"#;
    const WATCHER_BODY: &str = r#"await notify("interrupted");"#;
    const FIRING_LIMIT: usize = 16;
    const AUTOMATIONS_ON: &str = "the app enables automations";
    const AUTOMATIONS_STARTED: &str = "the automation runtime started";
    const AUTOMATION_EVENTS_STOPPED: &str = "the automation runtime stopped publishing";
    const ONE_ACTION: &str = "the firing made one call";
    const RUN_REACHED: &str = "the start reached the session's workflow runtime";
    const NO_FIRING_FOR_TEARDOWN: &str =
        "a run interrupted by the shutdown must not reach automations that are going away";
    const WORK_STARTED: &str = "the session's work started with its workflow runtime";
    const PLAN_KEEPS_WORK: &str = "a TUI session entering plan must keep its workflow runs going";
    const ANSWER_TEXT: &str = "answered";
    const NO_REQUEST: &str = "the turn never reached the provider";
    /// The run a loop admits until a respawn moves it on.
    const FIRST_RUN: u64 = 0;
    const PROFILE_NAME: &str = "review";
    const LOADED_PROFILE: &str = "Review carefully.";
    const EDITED_PROFILE: &str = "Review every line.";
    /// Frontmatter that is never closed.
    const BROKEN_PROFILE: &str = "---\nlayout: custom\nReview every line.";
    const STALE_PROFILE: &str = "a respawned agent must build from the profile as last reloaded";
    const PROFILE_DROPPED: &str = "a session must keep the profile it loaded once the file is lost";
    const FROZEN_PROMPT: &str = "an edited profile must leave the cached prompt as it was";
    const EDIT_UNNOTED: &str = "the bound prompt must say which profile built it";
    const STALE_COMPACTION_CONTEXT: &str = "stale-compaction-context";
    const COMPACTION_FINISHED: &str = "manual compaction must finish before the next turn";
    const BATCH_PROMPT: &str = "test:batch";
    const BATCH_PROMPT_MISSING: &str = "a batched MCP prompt was not expanded";
    const COMPACTION_PROVIDER_FAILED: &str = "compaction provider failed";

    struct StubProvider(Option<flume::Sender<String>>);

    impl Provider for StubProvider {
        fn stream_message<'a>(
            &'a self,
            model: &'a Model,
            _messages: &'a [Message],
            _system: &'a str,
            _tools: &'a serde_json::Value,
            _event_tx: &'a flume::Sender<ProviderEvent>,
            _opts: RequestOptions,
            _cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                if let Some(requests) = &self.0 {
                    requests
                        .send(model.id.clone())
                        .map_err(|_| AgentError::Channel)?;
                }
                future::pending().await
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    fn stub_spawn() -> (
        AgentHandles,
        Arc<ArcSwap<ModelSlot>>,
        Arc<PermissionManager>,
    ) {
        stub_spawn_with(Vec::new())
    }

    fn stub_spawn_with(
        initial_history: Vec<Message>,
    ) -> (
        AgentHandles,
        Arc<ArcSwap<ModelSlot>>,
        Arc<PermissionManager>,
    ) {
        stub_spawn_with_session(initial_history, None, None, None)
    }

    fn stub_spawn_with_session(
        initial_history: Vec<Message>,
        session_id: Option<SessionRef>,
        session_lease: Option<Arc<SessionLease>>,
        state_dir: Option<StateDir>,
    ) -> (
        AgentHandles,
        Arc<ArcSwap<ModelSlot>>,
        Arc<PermissionManager>,
    ) {
        spawn_with_provider(
            Arc::new(StubProvider(None)),
            initial_history,
            session_id,
            session_lease,
            state_dir,
        )
    }

    fn spawn_with_provider(
        provider: Arc<dyn Provider>,
        initial_history: Vec<Message>,
        session_id: Option<SessionRef>,
        session_lease: Option<Arc<SessionLease>>,
        state_dir: Option<StateDir>,
    ) -> (
        AgentHandles,
        Arc<ArcSwap<ModelSlot>>,
        Arc<PermissionManager>,
    ) {
        let model_slot = Arc::new(ArcSwap::from_pointee(ModelSlot {
            model: crate::components::test_model(),
            provider,
            home: None,
        }));
        let permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            PathBuf::from("/tmp"),
            Arc::default(),
        ));
        let handles = AgentHandles::spawn(
            &model_slot,
            crate::history_items(&initial_history),
            0,
            Vec::new(),
            None,
            AgentConfig {
                features: if state_dir.is_some() {
                    FeatureFlags::NONE.with(Feature::Workflows)
                } else {
                    FeatureFlags::NONE
                },
                summarize_memory: false,
                ..Default::default()
            },
            ToolOutputLines::default(),
            &permissions,
            session_id,
            session_lease,
            caudra_providers::Timeouts::default(),
            EventHandle::disconnected_for_test(),
            None,
            McpConfigErrors::new(PathBuf::new()),
            Arc::new(ModelPolicy::default()),
            caudra_agent::GoalHandle::default(),
            SubagentHistoryStore::default(),
            None,
            Arc::new(PromptProfileCatalog::default()),
            state_dir,
            RecorderSlot::default(),
            None,
            None,
            None,
            None,
            false,
        );
        (handles, model_slot, permissions)
    }

    /// The cached prefix of one request, and the conversation that follows it.
    struct Request {
        tools: String,
        system: String,
        conversation: String,
    }

    /// Answers every request at once and reports what it was sent.
    struct PrefixRecorder(flume::Sender<Request>);

    impl Provider for PrefixRecorder {
        fn stream_message<'a>(
            &'a self,
            _model: &'a Model,
            messages: &'a [Message],
            system: &'a str,
            tools: &'a serde_json::Value,
            _event_tx: &'a flume::Sender<ProviderEvent>,
            _opts: RequestOptions,
            _cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                let conversation = messages
                    .iter()
                    .flat_map(|message| &message.content)
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                self.0
                    .send(Request {
                        tools: tools.to_string(),
                        system: system.to_owned(),
                        conversation,
                    })
                    .map_err(|_| AgentError::Channel)?;
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: ANSWER_TEXT.into(),
                        }],
                        ..Default::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..Default::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// Queues a prompt for the loop started at `run_id`, which a respawn moves
    /// on, and returns the request it sent.
    fn ask(handles: &AgentHandles, received: &flume::Receiver<Request>, run_id: u64) -> Request {
        handles.queue.push(QueueItem::Message {
            text: PROBE_TEXT.into(),
            prepared: false,
            image_count: 0,
            paste_ranges: Vec::new(),
            input: Box::new(AgentInput {
                message: PROBE_TEXT.into(),
                mode: AgentMode::Build,
                plan: None,
                images: Vec::new(),
                documents: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                preamble: Vec::new(),
                thinking: Default::default(),
                fast: false,
                prompt: None,
                resume: false,
                message_id: None,
            }),
            run_id,
            admission: PromptAdmission::Queue,
            displayed: true,
            controller: None,
        });
        received.recv_timeout(LONG_TIMEOUT).expect(NO_REQUEST)
    }

    fn tool_names(tools: &str) -> Vec<String> {
        let tools: Vec<Value> = serde_json::from_str(tools).unwrap();
        tools
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect()
    }

    #[test_case(false; "first_prompt")]
    #[test_case(true; "last_prompt")]
    fn every_batched_input_expands_its_mcp_prompt(last: bool) {
        let (requests, _received) = flume::unbounded();
        let (handles, _, _) = spawn_with_provider(
            Arc::new(PrefixRecorder(requests)),
            Vec::new(),
            None,
            None,
            None,
        );
        let prompt = McpPromptRef {
            qualified_name: BATCH_PROMPT.into(),
            arguments: Default::default(),
        };
        let expected = smol::block_on(caudra_agent::mcp::prompt_preamble(None, &prompt, false))
            .unwrap_err()
            .user_message();
        let app = test_app();
        handles.queue.set_paused(true);
        handles.queue.set_delivery(QueueDelivery::TogetherNextTurn);
        for is_last in [false, true] {
            let message = QueuedMessage {
                text: PROBE_TEXT.into(),
                images: Vec::new(),
                mentions: Vec::new(),
                commits: Vec::new(),
                paste_ranges: Vec::new(),
            };
            let mut input = app.build_agent_input(&message);
            input.mode = AgentMode::Build;
            input.prompt = (is_last == last).then(|| Box::new(prompt.clone()));
            handles.queue.push(QueueItem::Message {
                text: message.text,
                input: Box::new(input),
                image_count: 0,
                paste_ranges: Vec::new(),
                run_id: FIRST_RUN,
                admission: PromptAdmission::Queue,
                displayed: false,
                prepared: true,
                controller: None,
            });
        }
        handles.queue.allow_next_turn(true);
        handles.queue.set_paused(false);
        loop {
            match handles
                .agent_rx
                .recv_timeout(LONG_TIMEOUT)
                .expect(BATCH_PROMPT_MISSING)
                .event
            {
                AgentEvent::Error { message } => {
                    assert_eq!(message, expected);
                    break;
                }
                AgentEvent::Done { .. } => panic!("{BATCH_PROMPT_MISSING}"),
                _ => {}
            }
        }
        handles.cancel();
    }

    fn finished_events(handles: &AgentHandles) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        loop {
            let event = handles
                .agent_rx
                .recv_timeout(LONG_TIMEOUT)
                .expect(COMPACTION_FINISHED)
                .event;
            assert!(!matches!(&event, AgentEvent::Error { .. }), "{event:?}");
            let done = matches!(event, AgentEvent::Done { .. });
            events.push(event);
            if done {
                return events;
            }
        }
    }

    struct ControlledCompactionProvider {
        requests: flume::Sender<()>,
        replies: flume::Receiver<Result<StreamResponse, AgentError>>,
    }

    impl Provider for ControlledCompactionProvider {
        fn stream_message<'a>(
            &'a self,
            _model: &'a Model,
            _messages: &'a [Message],
            _system: &'a str,
            _tools: &'a serde_json::Value,
            _event_tx: &'a flume::Sender<ProviderEvent>,
            _opts: RequestOptions,
            _cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                self.requests.send(()).map_err(|_| AgentError::Channel)?;
                self.replies
                    .recv_async()
                    .await
                    .map_err(|_| AgentError::Channel)?
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[test_case(CompactOutcome::Done; "done")]
    #[test_case(CompactOutcome::Failed { reason: COMPACTION_PROVIDER_FAILED.into() }; "failed")]
    #[test_case(CompactOutcome::Cancelled; "cancelled")]
    fn controlled_idle_compaction_publishes_its_own_outcome(expected: CompactOutcome) {
        smol::block_on(future::race(
            async {
                let (requests, received) = flume::unbounded();
                let (responses, replies) = flume::unbounded();
                let (handles, _, _) = spawn_with_provider(
                    Arc::new(ControlledCompactionProvider { requests, replies }),
                    vec![Message::user(RESUMED_HISTORY_TEXT.into())],
                    None,
                    None,
                    None,
                );
                let mut handles = Box::new(handles);
                handles.publish_settings(Settings {
                    config: turns_only(),
                    prompt_profiles: Arc::default(),
                    mcp: None,
                });
                let message_id = CaudraId::generate();
                let id = handles.queue.push(QueueItem::Compact {
                    run_id: FIRST_RUN,
                    message_id: Some(message_id),
                    controller: Some(Controller {
                        id: CaudraId::generate(),
                        label: PROBE_TEXT.into(),
                    }),
                });
                received.recv_async().await.unwrap();
                match &expected {
                    CompactOutcome::Done => responses
                        .send(Ok(StreamResponse {
                            message: Message {
                                role: Role::Assistant,
                                content: vec![ContentBlock::Text {
                                    text: ANSWER_TEXT.into(),
                                }],
                                ..Default::default()
                            },
                            stop_reason: Some(StopReason::EndTurn),
                            ..Default::default()
                        }))
                        .unwrap(),
                    CompactOutcome::Failed { reason } => responses
                        .send(Err(AgentError::Config {
                            message: reason.clone(),
                        }))
                        .unwrap(),
                    CompactOutcome::Cancelled => handles
                        .run_command(AgentCommand::Cancel { run_id: FIRST_RUN })
                        .unwrap(),
                }
                let mut started = false;
                loop {
                    let envelope = handles.agent_rx.recv_async().await.unwrap();
                    match envelope.event {
                        AgentEvent::QueueCompactStarted {
                            id: actual,
                            message_id: actual_message,
                        } => {
                            assert!(!started);
                            started = true;
                            assert_eq!((actual, actual_message), (id, message_id));
                        }
                        AgentEvent::QueueCompactFinished {
                            id: actual,
                            message_id: actual_message,
                            outcome,
                        } => {
                            assert!(started);
                            assert_eq!((actual, actual_message), (id, message_id));
                            assert_eq!(outcome, expected);
                            break;
                        }
                        _ => {}
                    }
                }
                handles.cancel();
            },
            async {
                Timer::after(LONG_TIMEOUT).await;
                panic!("{COMPACTION_FINISHED}");
            },
        ));
    }

    #[test_case(false; "summarized_reminders")]
    #[test_case(true; "retained_reminders")]
    fn manual_compaction_refreshes_standing_context_without_an_extra_turn(retained: bool) {
        crate::components::register_native_tools();
        let stale: Vec<_> = [
            ENVIRONMENT_MARKER,
            INSTRUCTIONS_CHANGED_MARKER,
            MEMORY_UPDATED_MARKER,
            CONFIGURATION_CHANGED_MARKER,
        ]
        .into_iter()
        .map(|marker| Message::observation(format!("{marker}\n{STALE_COMPACTION_CONTEXT}")))
        .collect();
        let mut initial = vec![Message::user(RESUMED_HISTORY_TEXT.into())];
        if retained {
            initial.push(Message::user(PROBE_TEXT.into()));
        }
        initial.extend(stale);
        let (requests, received) = flume::unbounded();
        let (mut handles, _, _) = spawn_with_provider(
            Arc::new(PrefixRecorder(requests)),
            initial,
            None,
            None,
            None,
        );
        handles.publish_settings(Settings {
            config: AgentConfig {
                disabled_tools: [TODOWRITE_TOOL_NAME.to_owned()].into_iter().collect(),
                ..turns_only()
            },
            prompt_profiles: Arc::default(),
            mcp: None,
        });
        handles.queue.push(QueueItem::compact(FIRST_RUN));
        let events = finished_events(&handles);
        received.recv_timeout(LONG_TIMEOUT).expect(NO_REQUEST);
        assert!(received.is_empty());
        let injected: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Injected { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            injected
                .iter()
                .all(|text| !text.contains(STALE_COMPACTION_CONTEXT))
        );
        for notice in [
            INSTRUCTIONS_RESTORED_PROMPT,
            caudra_agent::prompt::MEMORY_UNAVAILABLE_PROMPT,
            CONFIGURATION_RESTORED_PROMPT,
        ] {
            assert!(injected.contains(&notice));
        }
        let environment = injected
            .iter()
            .find(|text| text.contains(ENVIRONMENT_MARKER))
            .unwrap();
        assert!(environment.contains(&crate::components::test_model().spec()));
        assert!(environment.contains(caudra_agent::template::env_vars().apply("{date}").as_ref()));
        let before = handles.btw_prompt.load_full();
        assert!(!tool_names(&before.tools.to_string()).contains(&TODOWRITE_TOOL_NAME.to_owned()));
        assert!(handles.context_store.latest(&ContextKey::Main).is_some());

        let next = ask(&handles, &received, FIRST_RUN);
        let next_events = finished_events(&handles);
        assert_eq!(next.system, before.system);
        assert_eq!(next.tools, before.tools.to_string());
        assert!(next_events.iter().all(|event| !matches!(event,
            AgentEvent::Injected { text, .. }
                if [ENVIRONMENT_MARKER, INSTRUCTIONS_CHANGED_MARKER, MEMORY_UPDATED_MARKER, CONFIGURATION_CHANGED_MARKER]
                    .iter().any(|marker| text.contains(marker))
        )));
        assert!(received.is_empty());
        smol::block_on(handles.into_task().cancel());
    }

    #[test]
    fn a_configuration_change_keeps_the_cached_prefix_until_a_rebuild() {
        crate::components::register_native_tools();
        let (requests, received) = flume::unbounded();
        let (mut handles, model_slot, _permissions) = spawn_with_provider(
            Arc::new(PrefixRecorder(requests)),
            Vec::new(),
            None,
            None,
            None,
        );
        let first = ask(&handles, &received, FIRST_RUN);
        assert!(tool_names(&first.tools).contains(&TODOWRITE_TOOL_NAME.to_owned()));

        handles.publish_settings(Settings {
            config: AgentConfig {
                disabled_tools: [TODOWRITE_TOOL_NAME.to_owned()].into_iter().collect(),
                summarize_memory: false,
                ..Default::default()
            },
            prompt_profiles: Arc::default(),
            mcp: None,
        });
        let kept = ask(&handles, &received, FIRST_RUN);

        assert_eq!(kept.tools, first.tools);
        assert_eq!(kept.system, first.system);
        assert!(kept.conversation.contains(CONFIGURATION_CHANGED_MARKER));

        let mut switched = crate::components::test_model();
        switched.id = SELECTED_MODEL.into();
        let provider = Arc::clone(&model_slot.load().provider);
        model_slot.store(Arc::new(ModelSlot {
            model: switched,
            provider,
            home: None,
        }));
        let rebuilt = ask(&handles, &received, FIRST_RUN);

        assert!(!tool_names(&rebuilt.tools).contains(&TODOWRITE_TOOL_NAME.to_owned()));
        assert!(
            rebuilt
                .conversation
                .contains(CONFIGURATION_RESTORED_PROMPT.trim())
        );
        smol::block_on(handles.into_task().cancel());
    }

    #[test]
    fn the_shared_sidecars_publish_the_prefix_a_turn_sends() {
        let (requests, received) = flume::unbounded();
        let (handles, _model_slot, _permissions) = spawn_with_provider(
            Arc::new(PrefixRecorder(requests)),
            Vec::new(),
            None,
            None,
            None,
        );
        let sent = ask(&handles, &received, FIRST_RUN);
        let published = handles.btw_prompt.load_full();
        assert_eq!(published.system, sent.system);
        assert_eq!(published.tools.to_string(), sent.tools);
        smol::block_on(handles.into_task().cancel());
    }

    #[test]
    fn a_respawned_loop_declares_the_tools_of_the_injected_registry() {
        const SESSION_TOOL: &str = "session_scoped";
        const INJECTED_IGNORED: &str = "the turn declared tools from another registry";
        let (requests, received) = flume::unbounded();
        let (mut handles, model_slot, permissions) = spawn_with_provider(
            Arc::new(PrefixRecorder(requests)),
            Vec::new(),
            None,
            None,
            None,
        );
        let registry = Arc::new(ToolRegistry::new());
        registry
            .register(
                Arc::new(NamedMock::new(SESSION_TOOL, ToolAudience::MAIN)),
                NamedMock::source(),
            )
            .unwrap();
        handles.registry = registry;
        let mut app = test_app();
        respawn(&mut handles, &model_slot, &permissions, &mut app);

        let request = ask(&handles, &received, app.run_id);
        assert_eq!(
            tool_names(&request.tools),
            [SESSION_TOOL],
            "{INJECTED_IGNORED}"
        );
        assert!(!ToolRegistry::global().has(SESSION_TOOL));
        smol::block_on(handles.into_task().cancel());
    }

    /// Saves `saved` as the `review` profile, or deletes it when `None`, and
    /// reads the profiles again.
    fn reread_profiles(dir: &TempDir, saved: Option<&str>) -> PromptProfileCatalog {
        let profiles = dir.path().join(PROFILE_DIR);
        let file = profiles.join(format!("{PROFILE_NAME}.{PROFILE_EXTENSION}"));
        match saved {
            Some(text) => {
                fs::create_dir_all(&profiles).unwrap();
                fs::write(&file, text).unwrap();
            }
            None => fs::remove_file(&file).unwrap(),
        }
        PromptProfileCatalog::discover_with(Some(dir.path()), false)
    }

    /// What the event loop does once the profiles are read again: every tab
    /// takes them, and every agent gets them with the settings.
    fn reload_profiles(handles: &mut AgentHandles, app: &mut App, catalog: PromptProfileCatalog) {
        let catalog = Arc::new(catalog);
        app.adopt_prompt_profiles(&catalog);
        handles.publish_settings(Settings {
            config: turns_only(),
            prompt_profiles: catalog,
            mcp: None,
        });
    }

    /// A tab whose agent runs the `review` profile as first saved, and records
    /// each request it sends.
    fn running_loaded_profile(
        dir: &TempDir,
    ) -> (
        AgentHandles,
        Arc<ArcSwap<ModelSlot>>,
        Arc<PermissionManager>,
        App,
        flume::Receiver<Request>,
    ) {
        crate::components::register_native_tools();
        let (requests, received) = flume::unbounded();
        let (mut handles, model_slot, permissions) = spawn_with_provider(
            Arc::new(PrefixRecorder(requests)),
            Vec::new(),
            None,
            None,
            None,
        );
        let mut app = crate::app::tests::test_app();
        let loaded = reread_profiles(dir, Some(LOADED_PROFILE));
        app.state.system_prompt_profile = loaded.get(PROFILE_NAME);
        reload_profiles(&mut handles, &mut app, loaded);
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        (handles, model_slot, permissions, app, received)
    }

    #[test]
    fn manual_compaction_rebuilds_the_profile_for_the_effective_conversation_model() {
        let dir = TempDir::new().unwrap();
        let (mut handles, model_slot, _, mut app, received) = running_loaded_profile(&dir);
        let first = ask(&handles, &received, app.run_id);
        finished_events(&handles);
        assert!(first.system.contains(LOADED_PROFILE));
        reload_profiles(
            &mut handles,
            &mut app,
            reread_profiles(&dir, Some(EDITED_PROFILE)),
        );
        let selected = model_slot.load_full();
        let mut summary_model = selected.model.clone();
        summary_model.id = SELECTED_MODEL.into();
        model_slot.store(Arc::new(ModelSlot {
            model: summary_model,
            provider: Arc::clone(&selected.provider),
            home: None,
        }));
        handles.queue.push(QueueItem::compact(app.run_id));
        let events = finished_events(&handles);
        received.recv_timeout(LONG_TIMEOUT).expect(NO_REQUEST);
        let prompt = handles.btw_prompt.load_full();
        assert!(prompt.system.contains(EDITED_PROFILE));
        assert!(!prompt.system.contains(LOADED_PROFILE));
        assert!(!prompt.outdated_by(app.state.system_prompt_profile.as_deref()));
        assert_eq!(prompt.model.spec(), selected.model.spec());
        assert!(events.iter().all(|event| !matches!(event,
            AgentEvent::Injected { text, .. }
                if text.contains(ENVIRONMENT_MARKER) && text.contains(SELECTED_MODEL)
        )));
        model_slot.store(selected);
        let next = ask(&handles, &received, app.run_id);
        finished_events(&handles);
        assert_eq!(next.system, prompt.system);
        assert_eq!(next.tools, prompt.tools.to_string());
        smol::block_on(handles.into_task().cancel());
    }

    /// `/new` and `/cd` respawn the agent from the profile the tab holds, and a
    /// respawn drops the settings the old agent had yet to adopt.
    #[test]
    fn a_respawned_agent_builds_from_the_profile_as_last_reloaded() {
        let dir = TempDir::new().unwrap();
        let (mut handles, model_slot, permissions, mut app, received) =
            running_loaded_profile(&dir);
        let loaded = ask(&handles, &received, app.run_id);
        assert!(loaded.system.contains(LOADED_PROFILE));

        reload_profiles(
            &mut handles,
            &mut app,
            reread_profiles(&dir, Some(EDITED_PROFILE)),
        );
        respawn(&mut handles, &model_slot, &permissions, &mut app);

        let respawned = ask(&handles, &received, app.run_id);
        assert!(respawned.system.contains(EDITED_PROFILE), "{STALE_PROFILE}");
        assert!(
            !respawned.system.contains(LOADED_PROFILE),
            "{STALE_PROFILE}"
        );
        smol::block_on(handles.into_task().cancel());
    }

    /// Each turn checks that the session's profile resolves, so profiles read
    /// again without it must stop neither the session nor the agent `/new`
    /// respawns.
    #[test_case(None ; "deleted")]
    #[test_case(Some(BROKEN_PROFILE) ; "broken")]
    fn a_session_runs_on_the_profile_it_loaded_once_the_file_is_lost(saved: Option<&str>) {
        let dir = TempDir::new().unwrap();
        let (mut handles, model_slot, permissions, mut app, received) =
            running_loaded_profile(&dir);
        ask(&handles, &received, app.run_id);

        reload_profiles(&mut handles, &mut app, reread_profiles(&dir, saved));
        let adopted = ask(&handles, &received, app.run_id);
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        let respawned = ask(&handles, &received, app.run_id);

        assert!(adopted.system.contains(LOADED_PROFILE), "{PROFILE_DROPPED}");
        assert!(
            respawned.system.contains(LOADED_PROFILE),
            "{PROFILE_DROPPED}"
        );
        smol::block_on(handles.into_task().cancel());
    }

    /// `/system-prompt` notes an edit by weighing the profile the bound prompt
    /// was built from against the tab's, so the prompt keeps naming the old
    /// profile for as long as it carries the old text.
    #[test]
    fn a_bound_prompt_names_its_profile_until_a_rebuild() {
        let dir = TempDir::new().unwrap();
        let (mut handles, model_slot, _permissions, mut app, received) =
            running_loaded_profile(&dir);
        ask(&handles, &received, app.run_id);
        reload_profiles(
            &mut handles,
            &mut app,
            reread_profiles(&dir, Some(EDITED_PROFILE)),
        );
        let outdated = || {
            handles
                .btw_prompt
                .load()
                .outdated_by(app.state.system_prompt_profile.as_deref())
        };

        let kept = ask(&handles, &received, app.run_id);
        assert!(kept.system.contains(LOADED_PROFILE), "{FROZEN_PROMPT}");
        assert!(kept.conversation.contains(CONFIGURATION_CHANGED_MARKER));
        assert!(outdated(), "{EDIT_UNNOTED}");

        let mut switched = crate::components::test_model();
        switched.id = SELECTED_MODEL.into();
        let provider = Arc::clone(&model_slot.load().provider);
        model_slot.store(Arc::new(ModelSlot {
            model: switched,
            provider,
            home: None,
        }));
        let rebuilt = ask(&handles, &received, app.run_id);

        assert!(rebuilt.system.contains(EDITED_PROFILE));
        assert!(!outdated(), "{EDIT_UNNOTED}");
        smol::block_on(handles.into_task().cancel());
    }

    #[test]
    fn agent_task_holds_the_session_lease_until_termination() {
        let temp = tempfile::TempDir::new().unwrap();
        let state_dir = caudra_storage::StateDir::from_path(temp.path().to_path_buf());
        let id = caudra_storage::id::CaudraId::generate();
        let lease = Arc::new(SessionLease::acquire(&state_dir, id).unwrap());
        let (handles, _, _) = stub_spawn_with_session(
            Vec::new(),
            Some(SessionRef::from(id)),
            Some(Arc::clone(&lease)),
            None,
        );
        drop(lease);

        assert!(matches!(
            SessionLease::acquire(&state_dir, id),
            Err(caudra_storage::sessions::SessionError::SessionInUse { .. })
        ));

        smol::block_on(handles.into_task().cancel());
        assert!(lease_freed(&state_dir, id), "{LEASE_KEPT}");
    }

    /// An agent task holding the last share of its session's lease lets go
    /// of it off the executor, so a process keeping the lock every lease
    /// shares stalls no other task, and the lease still comes free after.
    #[test]
    fn a_cancelled_agent_lets_go_of_its_lease_off_the_executor() {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let id = CaudraId::generate();
        let (handles, _, _) = stub_spawn_with_session(
            Vec::new(),
            Some(SessionRef::from(id)),
            Some(Arc::new(SessionLease::acquire(&state_dir, id).unwrap())),
            None,
        );
        let catalog = hold_lease_catalog(&state_dir).unwrap();

        let executor_ran = smol::block_on(future::or(
            async {
                handles.into_task().cancel().await;
                smol::spawn(async {}).await;
                true
            },
            async {
                Timer::after(EXECUTOR_DEADLINE).await;
                false
            },
        ));
        drop(catalog);

        assert!(executor_ran, "{EXECUTOR_STALLED}");
        assert!(lease_freed(&state_dir, id), "{LEASE_KEPT}");
    }

    /// Whether `id`'s lease comes free within [`LONG_TIMEOUT`], since the
    /// last share is let go of on a thread of its own.
    fn lease_freed(state_dir: &StateDir, id: CaudraId) -> bool {
        let until = Instant::now() + LONG_TIMEOUT;
        while Instant::now() < until {
            if SessionLease::acquire(state_dir, id).is_ok() {
                return true;
            }
            thread::sleep(LEASE_POLL);
        }
        false
    }

    /// Settings under which an agent sends its provider nothing but its turns,
    /// where a session's opening prompt would also ask for a title.
    fn turns_only() -> AgentConfig {
        AgentConfig {
            features: FeatureFlags::NONE,
            summarize_memory: false,
            compaction_requirements: false,
            generate_titles: false,
            ..Default::default()
        }
    }

    fn respawn(
        handles: &mut AgentHandles,
        model_slot: &Arc<ArcSwap<ModelSlot>>,
        permissions: &Arc<PermissionManager>,
        app: &mut App,
    ) {
        if handles.runs_session(app.state.session.id) {
            let events = handles.events.subscribe();
            let rewrite_generation = app.state.session.meta.rewrite_generation;
            let config = turns_only();
            let lua_handle = EventHandle::disconnected_for_test();
            let deps = TransitionDeps {
                config: &config,
                tool_output_lines: ToolOutputLines::default(),
                permissions,
                lua_handle: &lua_handle,
            };
            let receipt = handles
                .restore(Vec::new(), rewrite_generation, None, &deps, app)
                .unwrap();
            await_boundary(&events, receipt.boundary_run_id);
            return;
        }
        handles.switch_session(
            Vec::new(),
            model_slot,
            turns_only(),
            ToolOutputLines::default(),
            permissions,
            app,
            EventHandle::disconnected_for_test(),
            None,
        );
    }

    /// Waits for the loop to take up the transition behind `boundary`.
    fn await_boundary(events: &NativeSubscription, boundary: u64) {
        let taken_up = smol::block_on(future::or(
            async {
                while let Ok(event) = events.recv_event_async().await {
                    if let SessionEvent::Boundary(snapshot) = event
                        && snapshot.first_run_id == boundary
                    {
                        return true;
                    }
                }
                false
            },
            async {
                Timer::after(LONG_TIMEOUT).await;
                false
            },
        ));
        assert!(taken_up, "{BOUNDARY_NOT_TAKEN_UP}");
    }

    /// Senders captured before any respawn (Lua restore replies, clicks) must
    /// still reach the live receiver, and restored queue items must land in
    /// the freshly wired queue, not the one that just died.
    #[test]
    fn respawn_twice_keeps_channel_and_delivers_restored_queue() {
        let (mut handles, model_slot, permissions) = stub_spawn();
        let pre_gen1_sender =
            caudra_agent::EventSender::new(handles.agent_tx.clone(), crate::app::RESTORE_RUN_ID);

        let mut app = crate::app::tests::test_app();
        let run_id_before = app.run_id;
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        assert_eq!(app.run_id, run_id_before + 1);

        app.state.session_mut().meta.queued_messages =
            vec![caudra_storage::sessions::StoredQueuedPrompt {
                text: RESTORED_TEXT.into(),
                mode: None,
                images: Vec::new(),
                paste_ranges: Vec::new(),
            }];
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        assert_eq!(
            app.run_id,
            run_id_before + 2,
            "each respawn must bump run_id exactly once"
        );
        app.flush_restored_queue();

        pre_gen1_sender
            .send(AgentEvent::TextDelta {
                text: PROBE_TEXT.into(),
            })
            .expect("pre-generation-1 sender must still deliver after two respawns");

        // The respawned loop claims the restored item as soon as the flush
        // wakes it, so reading the queue here races that claim. Count what
        // the loop reports instead: `claim_idle` removes an item before
        // `QueueItemConsumed` announces it, so the queue has settled by the
        // time the event lands and a second copy would still be sitting in
        // it.
        let mut probe_seen = false;
        let mut consumed = Vec::new();
        while !(probe_seen && !consumed.is_empty()) {
            let envelope = handles
                .agent_rx
                .recv_timeout(LONG_TIMEOUT)
                .expect("probe or restored queue item never reached the tab channel");
            match envelope.event {
                AgentEvent::TextDelta { ref text } if text == PROBE_TEXT => probe_seen = true,
                AgentEvent::QueueItemConsumed { text, .. } => {
                    assert_eq!(envelope.run_id, app.run_id);
                    consumed.push(text);
                }
                _ => {}
            }
        }
        assert_eq!(
            consumed,
            [RESTORED_TEXT],
            "the restored item is delivered exactly once"
        );
        assert!(
            app.queue.text_messages().is_empty(),
            "no duplicate of the restored item is left queued"
        );
    }

    /// The loop being replaced may still be finishing a write when the new one
    /// starts its own, so both have to queue on the same locks.
    #[test]
    fn respawn_keeps_the_lock_domain() {
        let (mut handles, model_slot, permissions) = stub_spawn();
        let before = Arc::clone(&handles.path_locks);
        let mut app = crate::app::tests::test_app();
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        assert!(Arc::ptr_eq(&handles.path_locks, &before));
    }

    #[test]
    fn native_subscriber_survives_respawn_with_the_same_run_fence() {
        let (mut handles, model_slot, permissions) = stub_spawn();
        let subscriber = handles.events.subscribe();
        let sender = handles.agent_tx.clone();
        let mut app = crate::app::tests::test_app();
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        let attached = handles.events.subscribe();
        assert_eq!(attached.snapshot.first_run_id, app.agent_first_run_id);
        assert_eq!(attached.snapshot.run_id, app.run_id);
        assert_eq!(attached.snapshot.epoch, app.agent_rewrite_generation);
        assert_eq!(
            attached.snapshot.history_revision,
            handles.history.load().rewrite_generation
        );
        EventSender::new(sender, app.run_id)
            .send(AgentEvent::TextDelta {
                text: PROBE_TEXT.into(),
            })
            .unwrap();
        smol::block_on(future::race(
            async {
                let next = attached.recv_sequenced_async().await.unwrap();
                assert_eq!(next.envelope.run_id, app.run_id);
                loop {
                    let event = subscriber.recv_sequenced_async().await.unwrap();
                    if matches!(&event.envelope.event, AgentEvent::TextDelta { text } if text == PROBE_TEXT)
                    {
                        assert_eq!(event.sequence, next.sequence);
                        assert_eq!(event.epoch, next.epoch);
                        assert_eq!(event.envelope.run_id, next.envelope.run_id);
                        break;
                    }
                }
            },
            async {
                Timer::after(LONG_TIMEOUT).await;
                panic!("{SUBSCRIBER_STALLED}");
            },
        ));
    }

    #[test_case(0, 1, true, false, 1; "unsaved_compaction")]
    #[test_case(2, 1, true, false, 2; "storage_ahead")]
    #[test_case(0, 2, false, false, 0; "different_session")]
    #[test_case(0, 2, true, true, 0; "reloaded_without_mirror")]
    fn respawn_seeds_the_generation_from_the_history_it_restarts(
        stored: u64,
        mirrored: u64,
        same_session: bool,
        reloaded: bool,
        expected: u64,
    ) {
        let mut app = crate::app::tests::test_app();
        let session = if same_session {
            app.state.session.id
        } else {
            CaudraId::generate()
        };
        let (mut handles, model_slot, permissions) =
            stub_spawn_with_session(Vec::new(), Some(session.into()), None, None);
        handles.apply_to_app(&mut app);
        app.state.session_mut().meta.rewrite_generation = stored;
        handles.history.store(Arc::new(HistorySnapshot {
            rewrite_generation: mirrored,
            ..HistorySnapshot::new(Vec::new())
        }));
        if reloaded {
            app.shared_history = None;
        }
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        assert_eq!(handles.history.load().rewrite_generation, expected);
        assert_eq!(app.agent_rewrite_generation, expected);
    }

    #[test_case(AgentMode::Build; "build")]
    #[test_case(AgentMode::ReadOnly; "read_only")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()); "plan")]
    fn task_host_without_workflows_tracks_live_session_and_respawn(mode: AgentMode) {
        let (mut handles, model_slot, permissions) = stub_spawn();
        let mut app = crate::app::tests::test_app();
        handles.apply_to_app(&mut app);
        let host = Arc::clone(handles.task_host.as_ref().unwrap());
        assert!(handles.workflow_handle().is_none());
        assert!(Arc::ptr_eq(app.task_host.as_ref().unwrap(), &host));
        assert!(Arc::ptr_eq(&host.permissions, &permissions));
        assert!(Arc::ptr_eq(&host.path_locks, &handles.path_locks));
        assert!(Arc::ptr_eq(
            &host.subagent_cancels,
            &handles.subagent_cancels
        ));

        handles.execution_mode.store(Arc::new(mode.clone()));
        let selected = model_slot.load_full();
        let mut model = selected.model.clone();
        model.id = COMMITTED_MODEL.into();
        handles.effective_model_slot.store(Arc::new(ModelSlot {
            model,
            provider: Arc::clone(&selected.provider),
            home: None,
        }));
        assert_eq!((host.mode)(), mode);
        assert_eq!((host.model)().1.id, COMMITTED_MODEL);

        respawn(&mut handles, &model_slot, &permissions, &mut app);
        let replacement = handles.task_host.as_ref().unwrap();
        assert!(!Arc::ptr_eq(replacement, &host));
        assert!(Arc::ptr_eq(app.task_host.as_ref().unwrap(), replacement));
        assert!(Arc::ptr_eq(&replacement.path_locks, &host.path_locks));
        assert!(Arc::ptr_eq(
            &replacement.subagent_cancels,
            &handles.subagent_cancels
        ));
        assert!(!Arc::ptr_eq(
            &replacement.subagent_cancels,
            &host.subagent_cancels
        ));
        assert_eq!(
            replacement.session_id.as_ref().unwrap().id(),
            app.state.session.id
        );
    }

    #[test_case(false; "build_with_pending_plan")]
    #[test_case(true; "plan_with_pending_build")]
    fn first_binding_seeds_execution_mode_and_rebinding_preserves_live_mode(planning: bool) {
        let (handles, _, _) = stub_spawn();
        let mut app = crate::app::tests::test_app();
        app.state.mode = if planning { Mode::Build } else { Mode::Plan };
        app.state.applied_mode = if planning { Mode::Plan } else { Mode::Build };
        app.state.plan = PlanState::Drafting(PLAN_PATH.into());
        let restored_mode = if planning {
            AgentMode::Plan(PLAN_PATH.into())
        } else {
            AgentMode::Build
        };

        handles.apply_to_app(&mut app);
        assert_eq!(**handles.execution_mode.load(), restored_mode);
        let admitted_mode = if planning {
            AgentMode::Build
        } else {
            AgentMode::Plan(PLAN_PATH.into())
        };
        handles
            .execution_mode
            .store(Arc::new(admitted_mode.clone()));
        handles.apply_to_app(&mut app);
        assert_eq!(app.execution_agent_mode(), admitted_mode);
        assert!(Arc::ptr_eq(
            app.execution_mode.as_ref().unwrap(),
            &handles.execution_mode
        ));
    }

    #[test_case(AgentMode::Build; "build")]
    #[test_case(AgentMode::ReadOnly; "read_only")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()); "local_plan")]
    #[test_case(AgentMode::RemotePlan(PlanRef::new(PLAN_REF).unwrap()); "remote_plan")]
    fn respawn_without_workflows_keeps_execution_mode_and_route(mode: AgentMode) {
        let mut app = crate::app::tests::test_app();
        let (mut handles, model_slot, permissions) = stub_spawn_with_session(
            Vec::new(),
            Some(SessionRef::from(app.state.session.id)),
            None,
            None,
        );
        handles.apply_to_app(&mut app);
        handles.execution_mode.store(Arc::new(mode.clone()));
        let execution_mode = Arc::clone(&handles.execution_mode);
        let route = Arc::clone(&handles.effective_model_slot);
        let committed = route.load_full();
        let mut selected_model = committed.model.clone();
        selected_model.id = SELECTED_MODEL.into();
        model_slot.store(Arc::new(ModelSlot {
            model: selected_model,
            provider: Arc::clone(&committed.provider),
            home: None,
        }));
        app.state.mode = if mode.is_planning() {
            Mode::Build
        } else {
            Mode::Plan
        };
        app.state.applied_mode = app.state.mode;
        app.state.plan = PlanState::Drafting(PLAN_PATH.into());
        app.execution_mode = None;

        respawn(&mut handles, &model_slot, &permissions, &mut app);

        assert!(handles.workflow_handle().is_none());
        assert!(Arc::ptr_eq(&handles.execution_mode, &execution_mode));
        assert!(Arc::ptr_eq(&handles.effective_model_slot, &route));
        assert!(Arc::ptr_eq(
            &handles.effective_model_slot.load_full(),
            &committed
        ));
        assert_eq!(app.execution_agent_mode(), mode);
    }

    #[test_case(false; "build_session")]
    #[test_case(true; "plan_session")]
    fn new_session_replaces_execution_mode_and_route(planning: bool) {
        let (mut handles, model_slot, permissions) = stub_spawn();
        let old_mode = Arc::clone(&handles.execution_mode);
        let old_route = Arc::clone(&handles.effective_model_slot);
        let mut app = crate::app::tests::test_app();
        app.state.mode = if planning { Mode::Plan } else { Mode::Build };
        app.state.applied_mode = app.state.mode;
        app.state.plan = PlanState::Drafting(PLAN_PATH.into());
        let expected = app.execution_agent_mode();

        respawn(&mut handles, &model_slot, &permissions, &mut app);

        assert!(!Arc::ptr_eq(&handles.execution_mode, &old_mode));
        assert!(!Arc::ptr_eq(&handles.effective_model_slot, &old_route));
        assert_eq!(app.execution_agent_mode(), expected);
    }

    #[test]
    fn a_workflow_question_stays_answerable_after_the_main_loop_respawns() {
        let mut app = crate::app::tests::test_app();
        Arc::make_mut(&mut app.state.session)
            .save(&app.storage)
            .unwrap();
        let (mut handles, model_slot, permissions) = stub_spawn_with_session(
            Vec::new(),
            Some(SessionRef::from(app.state.session.id)),
            None,
            Some(app.storage.clone()),
        );
        let broker = Arc::clone(&handles.answers);
        let question = smol::block_on(broker.ask(
            &caudra_agent::EventSender::new(flume::unbounded().0, 0),
            caudra_agent::types::QuestionEvent::default(),
        ));

        respawn(&mut handles, &model_slot, &permissions, &mut app);

        assert!(
            app.answers
                .as_ref()
                .unwrap()
                .answer(question.request_id(), PROBE_TEXT.into())
        );
        assert_eq!(question.try_recv().unwrap(), PROBE_TEXT);
        handles.shutdown_workflow();
        smol::block_on(handles.into_task().cancel());
    }

    #[test_case(AgentMode::Build, true, false; "build_automatic_keeps_committed_route")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), true, false; "plan_automatic_keeps_committed_route")]
    #[test_case(AgentMode::Build, false, false; "explicit_input_uses_selected_route")]
    #[test_case(AgentMode::Build, true, true; "workflow_keeps_committed_route")]
    fn respawned_runtime_selects_route_at_admission(
        mode: AgentMode,
        automatic: bool,
        workflow: bool,
    ) {
        let mut app = crate::app::tests::test_app();
        if workflow {
            Arc::make_mut(&mut app.state.session)
                .save(&app.storage)
                .unwrap();
        }
        let (mut handles, model_slot, permissions) = stub_spawn_with_session(
            Vec::new(),
            Some(SessionRef::from(app.state.session.id)),
            None,
            workflow.then(|| app.storage.clone()),
        );
        handles.apply_to_app(&mut app);
        handles.execution_mode.store(Arc::new(mode.clone()));
        let (requests, received) = flume::unbounded();
        let provider: Arc<dyn Provider> = Arc::new(StubProvider(Some(requests)));
        let mut committed_model = crate::components::test_model();
        committed_model.id = COMMITTED_MODEL.into();
        handles.effective_model_slot.store(Arc::new(ModelSlot {
            model: committed_model.clone(),
            provider: Arc::clone(&provider),
            home: None,
        }));
        let mut selected_model = committed_model;
        selected_model.id = SELECTED_MODEL.into();
        model_slot.store(Arc::new(ModelSlot {
            model: selected_model,
            provider,
            home: None,
        }));
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        if workflow {
            permissions.set_session_mode(Some(PermissionMode::Yolo));
            let response = smol::block_on(handles.workflow_handle().unwrap().request(
                WorkflowRequest::Start(LaunchRequest {
                    name: REVIEW_WORKFLOW.into(),
                    args: serde_json::json!({"scope": PROBE_TEXT}),
                    agent_budget: Some(WORKFLOW_BUDGET),
                }),
            ))
            .unwrap();
            assert!(matches!(response, WorkflowResponse::Started(_)));
        } else {
            let text = if automatic {
                String::new()
            } else {
                PROBE_TEXT.into()
            };
            handles.queue.push(QueueItem::Message {
                text: text.clone(),
                prepared: false,
                image_count: 0,
                paste_ranges: Vec::new(),
                input: Box::new(AgentInput {
                    message: text,
                    mode: app.execution_agent_mode(),
                    plan: None,
                    images: Vec::new(),
                    documents: Vec::new(),
                    mentions: Vec::new(),
                    commits: Vec::new(),
                    preamble: vec![Message::observation(PROBE_TEXT.into())],
                    thinking: Default::default(),
                    fast: false,
                    prompt: None,
                    resume: false,
                    message_id: None,
                }),
                run_id: app.run_id,
                admission: PromptAdmission::Queue,
                displayed: true,
                controller: None,
            });
        }

        assert_eq!(
            received
                .recv_timeout(LONG_TIMEOUT)
                .expect(ROUTE_REQUEST_MISSING),
            if automatic {
                COMMITTED_MODEL
            } else {
                SELECTED_MODEL
            }
        );
        assert_eq!(app.execution_agent_mode(), mode);
        handles.shutdown_workflow();
        smol::block_on(handles.into_task().cancel());
    }

    /// If the seeded empty snapshot ever outlived `spawn`, the next checkpoint
    /// would adopt it and wipe a resumed conversation from disk.
    #[test]
    fn spawn_publishes_the_resumed_history_before_the_handles_escape() {
        let (handles, _model_slot, _permissions) =
            stub_spawn_with(vec![Message::user(RESUMED_HISTORY_TEXT.into())]);
        let snapshot = handles.history.load();
        assert_eq!(
            snapshot.messages.len(),
            1,
            "the seeded empty snapshot must be replaced synchronously"
        );
        assert!(matches!(
            &snapshot.messages[0].kind,
            caudra_providers::HistoryItemKind::User { text, .. }
                if text == RESUMED_HISTORY_TEXT
        ));
    }

    #[test]
    fn respawn_publishes_the_new_history_into_the_app_mirror() {
        let (mut handles, model_slot, permissions) = stub_spawn();
        let mut app = crate::app::tests::test_app();
        handles.switch_session(
            crate::history_items(&[Message::user(RESUMED_HISTORY_TEXT.into())]),
            &model_slot,
            AgentConfig {
                summarize_memory: false,
                ..AgentConfig::default()
            },
            ToolOutputLines::default(),
            &permissions,
            &mut app,
            EventHandle::disconnected_for_test(),
            None,
        );

        let mirror = app
            .shared_history
            .as_ref()
            .expect("respawn wires the live mirror into the app");
        let snapshot = mirror.load();
        assert_eq!(
            snapshot.messages.len(),
            1,
            "a checkpoint right after respawn must not see the seeded empty snapshot"
        );
        assert!(matches!(
            &snapshot.messages[0].kind,
            caudra_providers::HistoryItemKind::User { text, .. }
                if text == RESUMED_HISTORY_TEXT
        ));
    }

    #[test]
    fn respawn_readers_follow_a_recovered_background_runtime_and_keep_it_afterward() {
        let mut app = Box::new(crate::app::tests::test_app());
        Arc::make_mut(&mut app.state.session)
            .save(&app.storage)
            .unwrap();
        let (handles, model_slot, permissions) = stub_spawn_with_session(
            Vec::new(),
            Some(SessionRef::from(app.state.session.id)),
            None,
            None,
        );
        let mut handles = Box::new(handles);
        let reader = handles.read_resources.clone();
        let events = handles.events.subscribe();
        assert!(reader.load().background.is_none());
        handles.background_enabled = true;
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        assert!(matches!(
            events.try_recv_event().unwrap(),
            SessionEvent::Boundary(_)
        ));
        let recovered = reader.load().background.clone().unwrap();
        assert!(recovered.same_runtime(handles.background.as_ref().unwrap()));
        respawn(&mut handles, &model_slot, &permissions, &mut app);
        assert!(recovered.same_runtime(reader.load().background.as_ref().unwrap()));
        smol::block_on(recovered.shutdown()).unwrap();
        handles.cancel();
    }

    /// An app with automations and workflows on, whose session has its record,
    /// and its handles, with a workflow runtime when `workflows`.
    fn automated_session(workflows: bool) -> (App, AgentHandles, AutomationFixture) {
        let mut app = crate::app::tests::test_app();
        app.features = FeatureFlags::all();
        Arc::make_mut(&mut app.state.session)
            .save(&app.storage)
            .unwrap();
        let (handles, _, permissions) = stub_spawn_with_session(
            Vec::new(),
            Some(SessionRef::from(app.state.session.id)),
            None,
            workflows.then(|| app.storage.clone()),
        );
        permissions.set_session_mode(Some(PermissionMode::Yolo));
        (app, handles, AutomationFixture::default())
    }

    /// The runtime `start_automations` would start, arming `script` from the
    /// command line, with the fixture's user scripts in place of the user's.
    fn start_automations_with(
        handles: &mut AgentHandles,
        app: &App,
        fixture: &AutomationFixture,
        script: &str,
    ) {
        let cli = vec![ProfileArming {
            name: script.to_owned(),
            args: None,
        }];
        let facts = app.automation_facts(false, None, 0);
        let deps = handles
            .automation_spawn(app, &AutomationsConfig::default(), cli, facts)
            .deps()
            .expect(AUTOMATIONS_ON);
        let started = handles.serve_automations(RuntimeDeps {
            user_config_dir: fixture.deps(app.state.session.id, &[]).user_config_dir,
            ..deps
        });
        assert!(started.is_some(), "{AUTOMATIONS_STARTED}");
    }

    /// Reads the session's own event feed, which a second receiver would split.
    fn automations_until(
        handles: &AgentHandles,
        ready: impl Fn(&AutomationState) -> bool,
    ) -> Arc<AutomationState> {
        let automations = handles.automations().expect(AUTOMATIONS_STARTED);
        let events = handles.automation_events().expect(AUTOMATIONS_STARTED);
        loop {
            let state = automations.handle().state();
            if ready(&state) {
                return state;
            }
            events
                .recv_timeout(LONG_TIMEOUT)
                .expect(AUTOMATION_EVENTS_STOPPED);
        }
    }

    fn only_action(handles: &AgentHandles, script: &str) -> ActionRow {
        let state = automations_until(handles, |state| {
            state
                .recent
                .iter()
                .any(|firing| firing.automation == script && !firing.status.is_pending())
        });
        let fire_id = state.recent[0].fire_id.clone();
        let automations = handles.automations().expect(AUTOMATIONS_STARTED);
        let Ok(AutomationResponse::Firing(detail)) = smol::block_on(
            automations
                .handle()
                .request(AutomationRequest::Firing { fire_id }),
        ) else {
            panic!("{ONE_ACTION}");
        };
        detail.actions.into_iter().next().expect(ONE_ACTION)
    }

    #[test]
    fn started_automations_start_runs_on_the_sessions_workflow_runtime() {
        let (app, mut handles, fixture) = automated_session(true);
        fixture.script(&fixture.user_scripts(), STARTER, STARTER_FIELDS, START_BODY);

        start_automations_with(&mut handles, &app, &fixture, STARTER);
        let action = only_action(&handles, STARTER);

        assert_eq!(action.status, ActionStatus::Done, "{:?}", action.error);
        let run_id = action.target.expect(RUN_REACHED);
        assert!(
            handles
                .workflow_handle()
                .expect(RUN_REACHED)
                .state()
                .runs
                .iter()
                .any(|run| run.run_id == run_id),
            "{RUN_REACHED}"
        );
        handles.shutdown_workflow();
        smol::block_on(handles.into_task().cancel());
    }

    #[test]
    fn without_a_workflow_runtime_a_start_is_unavailable() {
        let (app, mut handles, fixture) = automated_session(false);
        fixture.script(&fixture.user_scripts(), STARTER, STARTER_FIELDS, START_BODY);

        start_automations_with(&mut handles, &app, &fixture, STARTER);
        let action = only_action(&handles, STARTER);

        assert_eq!(
            (action.status, action.error),
            (
                ActionStatus::Failed,
                Some(Failure::new(FailureKind::Unavailable, NO_WORKFLOWS).to_string())
            )
        );
        handles.shutdown_workflow();
        smol::block_on(handles.into_task().cancel());
    }

    /// The runs a shutdown interrupts settle as it closes the workflow
    /// runtime, so a watcher that still ran would record a firing for each.
    #[test]
    fn automations_stop_before_the_shutdown_interrupts_their_runs() {
        let (app, mut handles, fixture) = automated_session(true);
        let (requests, received) = flume::unbounded();
        handles.effective_model_slot.store(Arc::new(ModelSlot {
            model: crate::components::test_model(),
            provider: Arc::new(StubProvider(Some(requests))),
            home: None,
        }));
        fixture.script(
            &fixture.user_scripts(),
            WATCHER,
            WATCHER_FIELDS,
            WATCHER_BODY,
        );
        start_automations_with(&mut handles, &app, &fixture, WATCHER);
        automations_until(&handles, |state| {
            state
                .find(WATCHER)
                .is_some_and(|watcher| watcher.armed.is_some())
        });
        let response = smol::block_on(handles.workflow_handle().unwrap().request(
            WorkflowRequest::Start(LaunchRequest {
                name: REVIEW_WORKFLOW.into(),
                args: serde_json::json!({"scope": PROBE_TEXT}),
                agent_budget: Some(WORKFLOW_BUDGET),
            }),
        ))
        .unwrap();
        assert!(matches!(response, WorkflowResponse::Started(_)));
        received
            .recv_timeout(LONG_TIMEOUT)
            .expect(ROUTE_REQUEST_MISSING);

        handles.shutdown_workflow();

        let store = AutomationStore::spawn(app.storage.clone(), app.state.session.id).unwrap();
        let firings = smol::block_on(store.load_firings(Some(WATCHER.into()), FIRING_LIMIT));
        smol::block_on(store.shutdown());
        assert_eq!(firings.unwrap(), [], "{NO_FIRING_FOR_TEARDOWN}");
        smol::block_on(handles.into_task().cancel());
    }

    /// The TUI's session work enters plan as `PlanEntry::Keep` says, where headless drains it.
    #[test]
    fn entering_plan_keeps_the_sessions_running_workflow() {
        let (mut app, mut handles, _fixture) = automated_session(true);
        let (requests, received) = flume::unbounded();
        handles.effective_model_slot.store(Arc::new(ModelSlot {
            model: crate::components::test_model(),
            provider: Arc::new(StubProvider(Some(requests))),
            home: None,
        }));
        let workflow = handles.workflow_handle().unwrap();
        let response = smol::block_on(workflow.request(WorkflowRequest::Start(LaunchRequest {
            name: REVIEW_WORKFLOW.into(),
            args: serde_json::json!({"scope": PROBE_TEXT}),
            agent_budget: Some(WORKFLOW_BUDGET),
        })))
        .unwrap();
        assert!(matches!(response, WorkflowResponse::Started(_)));
        received
            .recv_timeout(LONG_TIMEOUT)
            .expect(ROUTE_REQUEST_MISSING);

        app.enter_plan();
        let entered = smol::block_on(handles.work.as_ref().expect(WORK_STARTED).enter_plan());

        assert_eq!((entered, app.state.mode), (Ok(()), Mode::Plan));
        assert_eq!(workflow.active_count(), 1, "{PLAN_KEEPS_WORK}");
        handles.shutdown_workflow();
        smol::block_on(handles.into_task().cancel());
    }

    #[test]
    fn join_all_returns_when_all_tasks_complete() {
        assert!(join_all(Vec::new(), LONG_TIMEOUT));
        assert!(join_all(
            (0..3).map(|_| smol::spawn(async {})).collect(),
            LONG_TIMEOUT,
        ));
    }

    #[test]
    fn join_all_stuck_task_returns_after_shared_timeout() {
        let start = Instant::now();
        assert!(!join_all(
            vec![
                smol::spawn(async {}),
                smol::spawn(futures_lite::future::pending::<()>()),
            ],
            SHORT_TIMEOUT,
        ));
        assert!(start.elapsed() >= SHORT_TIMEOUT);
    }
}
