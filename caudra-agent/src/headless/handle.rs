use std::convert::identity;
use std::future::Future;
use std::mem;
#[cfg(debug_assertions)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, Weak};

#[cfg(debug_assertions)]
use arc_swap::ArcSwap;
use arc_swap::ArcSwapOption;
use async_lock::Mutex;
use caudra_automation::request::{AutomationError, AutomationRequest, SessionSignal};
use caudra_automation::snapshot::PauseSource;
use caudra_providers::model::Model;
use caudra_providers::{ModelPurpose, RequestOptions, model_registry};
use caudra_storage::StateDir;
use caudra_storage::autopilot::{AutopilotEnd, AutopilotStopper};
use caudra_storage::id::{CallId, ControllerId, MessageId, SessionRef};
#[cfg(debug_assertions)]
use caudra_storage::prefs::SelectionPrefs;
use caudra_storage::sessions::{PermissionMode, SessionLease, StoredMode};
use caudra_workflow::{WorkflowError, WorkflowRequest};
use caudra_workspace::{DirectoryNavigation, WorkspaceCursor, WorkspaceSession};
use flume::{Receiver, SendError};
use futures_lite::future::Boxed;
#[cfg(debug_assertions)]
use serde_json::Value;
use smol::Task;
use tracing::warn;

#[cfg(debug_assertions)]
use super::AdoptionPolicy;
use super::{
    AutopilotCheck, ForkRequest, GoalDeferral, GuideError, Guided, InteractiveModeRoute,
    InteractiveModelRoute, InteractiveRun, Live, MainSwitch, ModeSelector, PERSIST_FAILED,
    PERSIST_UNAVAILABLE, RemoteWorkspaceState, RevertAction, RewindError, RunStarts,
    STALE_WORKFLOW_CONTROL, SavedRun, Selected, SelectionNews, SessionChoices, SessionRun,
    SessionShares, SessionStore, SharedSession, SubmissionRefusal, Submitting, TASK_NOT_RUNNING,
    TaskConversations, TaskSwitch, TitleError, TransitionRequest, WorkStop, WorkTest,
    announce_goal, announce_host, cancel_session_run, fork_session, goal_kickoff_input,
    hold_siblings, kept, lock_selected, picking_mode, restored, running_prompt, stored_plan,
    user_title,
};
#[cfg(debug_assertions)]
use super::{Broadcast, HeldRewinds, SessionSwaps, TEST_SUPPORT_MODEL, Unbound, detached_queue};
#[cfg(test)]
use super::{IdleWatch, PickHold};
use crate::agent::aside::SessionAsides;
use crate::agent::cache_warming::{WarmStop, WarmerRef};
use crate::agent::task_runner::WorkflowHostContext;
use crate::agent::{GoalStatus, holds_message};
use crate::automation::handle::AutomationHandle;
use crate::autopilot::AutopilotHandle;
use crate::background::{
    BackgroundTasks, CANCELLED_STATE, GuidanceAttachments, SessionWork, guidance_queued,
};
use crate::cancel::{CancelMap, CancelToken};
use crate::context::ContextStore;
use crate::learning::LearnerHandle;
use crate::native::TabReportChannels;
use crate::peers::{NO_PEER, PeerAnswer, PeerCommand};
use crate::permissions::{PERMISSION_NOT_SAVED, PermissionAnswer, PermissionManager};
use crate::prompt::profile::SystemPromptProfile;
use crate::restart::{HeldNotice, RestoredInterruption};
#[cfg(debug_assertions)]
use crate::session::BtwPrompt;
use crate::session::anchor::HistoryAnchor;
use crate::session::changes::{RestoreReport, RevertPending};
#[cfg(debug_assertions)]
use crate::session::choice::ModelChoice;
use crate::session::choice::{PlanPlace, Reasoning};
use crate::session::control::{
    AgentCommand, AutomationControl, AutomationFuture, AutopilotReceipt, AutopilotRequest,
    CancelOutcome, CancelTarget, ClientState, ContinuationOutcome, ControlCapabilities,
    ControlError, ControlReply, Departed, EMPTY_PROMPT_ERR, FORK_WHILE_CANCELLING, ForkInto,
    ForkedSession, GoalAdmission, GoalRequest, LearnerControl, Leave, LiveCommand, LiveControl,
    ModeModel, ModeSelected, PLAN_TARGET_ERR, PlanChoice, QUESTION_WAITING, QueueAdmission,
    QueueControl, QueueItem, QueueOutcome, QueuePrompt, QueueReceipt, QueueRefusal, QueueRequest,
    QueuedMessage, RemoteDirectoryChange, RestoreOutcome, RunControl, SessionCommand,
    SessionControl, SessionModel, SessionRequest, TASK_UNAVAILABLE, TaskControl, TaskFuture,
    TaskGuideReceipt, TaskGuideState, TaskOperation, TaskSwitched, TaskTarget, Transition,
    TransitionReceipt, UnsupportedControl, VacateHook, VacateRequest, WorkflowControl,
    WorkflowFuture, WorkspaceRebindTarget,
};
use crate::session::goal::{self as goal_admission, GOAL_SUBMISSION_ERR};
use crate::session::peer_steward::PeerSlot;
use crate::session::persist::{SessionWriter, acknowledged};
use crate::session::query::QuerySources;
#[cfg(debug_assertions)]
use crate::session::queue::QueueReceiver;
use crate::session::restore_guard::{RestoreGuard, TurnHold};
use crate::session::session_queue::{SessionQueue, drafted_input};
use crate::session::sidecars::task_context;
#[cfg(debug_assertions)]
use crate::session::turn::ModelSlot;
use crate::session::{
    HeldAutomationEvents, NativeSubscription, RunCancels, SessionEvents, SessionResourceSlot,
    SessionRuntimes, SessionStateChange, SharedBtwPrompt, ToolsPreviewSource,
};
#[cfg(debug_assertions)]
use crate::session::{
    LiveSettings, PlanEntry, SaveResponder, SessionReadResources, SessionSnapshot,
};
use crate::session_fork::{BeforePrompt, last_prompt};
use crate::task_guidance::TaskGuidance;
#[cfg(debug_assertions)]
use crate::tools::PathLocks;
use crate::tools::native::plan::PlanTarget;
use crate::types::{Answerer, BACKGROUND_EVENT_RUN_ID};
use crate::workflow::WorkflowHandle;
#[cfg(debug_assertions)]
use crate::{AgentConfig, SharedHistory, SubagentHistoryStore};
use crate::{
    AgentError, AgentEvent, AgentInput, AgentMode, AnswerBroker, ConversationControl, Envelope,
    EventSender, GoalHandle, GuidanceOrigin, InputDraft, McpHandle, PromptAdmission,
    QueueChangeRefusal, QueueItemId, QueuePosition, Replacement, SettingsChange, TaskCard,
    ThinkingConfig,
};

/// A controller's answer to the permission request `request_id`: true once answered, false when
/// no such request waits, an error when it waits on and the answer could not be filed.
fn answer_permission(
    permissions: &PermissionManager,
    request_id: &str,
    answer: PermissionAnswer,
    by: Answerer,
) -> Result<bool, ControlError> {
    if permissions.answer_as(request_id, answer, by) {
        return Ok(true);
    }
    match permissions.pending_request(request_id) {
        Some(_) => Err(ControlError::Failed(PERMISSION_NOT_SAVED.to_owned())),
        None => Ok(false),
    }
}

/// Moves within a session's remote workspace, each resolved from where the workspace stands
/// when it is asked, as `cd` resolves one.
#[derive(Clone)]
pub struct RemoteDirectories(Arc<StdMutex<RemoteWorkspaceState>>);

impl RemoteDirectories {
    /// The cursor the workspace stands at and the move to `path` from it, with the project
    /// context the directory there holds.
    pub async fn resolve(
        &self,
        path: &str,
    ) -> Result<(WorkspaceCursor, RemoteDirectoryChange), String> {
        let (workspace, stored_binding, features) = {
            let state = self
                .0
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
        let display_path = resolved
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
            crate::remote_project_context::load_remote_project_context(&workspace, features)
                .await
                .map_err(|_| "cd: remote project context could not be refreshed".to_owned())?;
        let previous = stored_binding
            .cursor()
            .ok_or("cd: remote cursor is unavailable")?
            .clone();
        Ok((
            previous,
            RemoteDirectoryChange {
                workspace,
                binding,
                context,
                display_path,
            },
        ))
    }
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
    pub(super) task_conversations: Arc<TaskConversations>,
    /// The steering queue each running task's guidance reaches.
    pub task_guidance: TaskGuidance,
    /// The plan the last run a user prompted carried, which a task it
    /// continues outside a turn reads.
    pub(super) prompted_plan: Arc<ArcSwapOption<PlanTarget>>,
    pub(super) choices: SessionChoices,
    /// Tells the session's loop to stop its deferred work, as every cancel
    /// that was not stale does. Each stop carries how far queueing had come when it was sent.
    pub cancel_tx: flume::Sender<QueuePosition>,
    /// The session's subagents by task id, so a host can stop one without
    /// stopping the run that waits on it.
    pub subagent_cancels: Arc<CancelMap<String>>,
    pub model_tx: flume::Sender<Model>,
    pub model_route: Option<InteractiveModelRoute>,
    /// The context gauge's snapshots of the session and its tasks.
    pub(super) context: ContextStore,
    pub(super) tools_preview: Arc<ToolsPreviewSource>,
    /// The prefix the session's last request bound, which a `/btw` continues.
    pub(super) btw_prompt: SharedBtwPrompt,
    pub(super) shares: SessionShares,
    pub session_id: SessionRef,
    pub session_lease: Arc<SessionLease>,
    /// Where the session's database lives, for the host's own reads of it.
    pub state_dir: StateDir,
    pub permissions: Arc<PermissionManager>,
    /// The last run storage holds, for a host that streams a run to some
    /// clients and replays it from storage to others.
    pub saved_run: SavedRun,
    /// What runs the session's workflows and automations for its whole life.
    pub(super) work: SessionRuntimes,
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
    pub(super) automation_events: NativeSubscription,
    /// The session's autopilot, when `autopilot` asked for one.
    pub autopilot: Option<AutopilotHandle>,
    /// The session's side conversations.
    pub(super) aside: Option<SessionAsides>,
    /// Where what the host does itself is announced, such as an engagement
    /// change or guidance it sent a task; see [`announce_host`].
    pub(super) host_events: flume::WeakSender<Envelope>,
    /// Tells each engagement the host starts what it runs without.
    pub(super) autopilot_check: Option<AutopilotCheck>,
    /// The session's record, which a goal the host changes reaches through
    /// [`Self::write_goal_log`]. Weak, so the session's task alone keeps it.
    pub(super) store: Weak<Mutex<Option<SessionStore>>>,
    /// The writer the session's record queues to; see [`Self::written`].
    pub(super) writer: Weak<SessionWriter>,
    /// The pick every save of the session's record keeps; see [`SessionStore::selection`].
    pub(super) selection: Arc<ArcSwapOption<SessionModel>>,
    /// See [`TabRuntime::restore_guard`].
    pub(super) restore_guard: Option<Arc<dyn RestoreGuard>>,
    /// See [`TabRuntime::vacate_hook`].
    pub(super) vacate_hook: Option<Arc<dyn VacateHook>>,
    /// See [`TabRuntime::submission_refusal`].
    pub(super) submission_refusal: Option<SubmissionRefusal>,
    /// Where the session reports to the tab that shows it, and to each link that joins it.
    pub(super) tab_reports: TabReportChannels,
    /// Whether a tab drives the session, which then answers as the tab did: it refuses a
    /// system prompt or directory switch while a question waits, so the question stays
    /// answerable once, and its forks keep their item ids.
    pub(super) tab_driven: bool,
    pub(super) mode_route: Arc<InteractiveModeRoute>,
    /// Stops the session's work as its loop does, latching runs while a stop failed.
    pub(super) work_stop: WorkStop,
    pub(super) transition_tx: flume::Sender<TransitionRequest>,
    pub(super) remote_workspace: Option<Arc<StdMutex<RemoteWorkspaceState>>>,
    /// Wakes the session's loop to weigh the goal's kickoff a busy session owes.
    pub(super) goal_deferral: Arc<GoalDeferral>,
    #[cfg(test)]
    pub(super) pick_hold: Arc<PickHold>,
    #[cfg(test)]
    pub(super) idle_watch: Arc<IdleWatch>,
    pub task: smol::Task<()>,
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
        self.cancels
            .fence_task(tasks.task_control(target, operation))
    }
}

impl InteractiveHandle {
    /// Opens the switch's boundary at once, as a tab running the session in process does, and
    /// leaves the loop to take `profile` up before its next run. Asking the loop instead would
    /// keep the asker waiting for the run the boundary ends, and for a pick it holds. What waits
    /// moves past that run first, so a steer it has not taken yet runs next instead of ending
    /// with it.
    fn switch_profile(
        &self,
        name: String,
        profile: Option<Arc<SystemPromptProfile>>,
    ) -> Result<TransitionReceipt, ControlError> {
        self.queue.move_past_running();
        let boundary = self.cancels.open_boundary();
        self.transition_tx
            .send(TransitionRequest::Profile {
                boundary,
                name,
                profile,
            })
            .map_err(|_| ControlError::Closed)?;
        Ok(TransitionReceipt {
            boundary_run_id: boundary,
            rewrite_generation: self.events.snapshot().history_revision,
        })
    }

    /// Stops the command behind the gate [`TaskControl::task_control`] puts a kill behind.
    fn shell_stop(&self, execution_id: String) -> Boxed<Result<(), ControlError>> {
        let Some(tasks) = self.background.clone() else {
            return Box::pin(async { Err(ControlError::Failed(TASK_UNAVAILABLE.into())) });
        };
        self.cancels.fence_task(async move {
            tasks
                .shells()
                .cancel(&execution_id)
                .map_err(ControlError::Failed)
        })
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
            SessionRequest::ShellStop {
                execution_id,
                reply,
            } => {
                let stopping = self.shell_stop(execution_id);
                smol::spawn(async move {
                    reply.send(stopping.await);
                })
                .detach();
            }
            SessionRequest::ResumeInterrupted { reply } => {
                let restored = self.restored.clone();
                let resuming = self
                    .cancels
                    .fence_task(async move { restored.resume().map_err(ControlError::Failed) });
                smol::spawn(async move {
                    reply.send(resuming.await);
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
        if command.starts_work()
            && let Some(refusal) = self.queue.refusal()
        {
            command.reject(refusal);
            return;
        }
        let capability = command.capability();
        match command {
            SessionCommand::Rewind { message, reply } => {
                let future = self.rewind_reported(message);
                smol::spawn(async move {
                    reply.send(restored(future.await.map(|(prompt, report)| {
                        (RestoreOutcome::Rewound(Box::new(prompt)), report)
                    })));
                })
                .detach();
            }
            SessionCommand::Transition { transition, reply } => {
                if self.tab_driven
                    && matches!(
                        transition,
                        Transition::Profile { .. }
                            | Transition::Rebind(_)
                            | Transition::HeldRebind { .. }
                    )
                    && self.answers.has_pending()
                {
                    reply.send(Err(ControlError::Failed(QUESTION_WAITING.into())));
                } else if let Transition::Profile { name, profile } = transition {
                    reply.send(self.switch_profile(name, profile));
                } else if let Err(SendError(request)) = self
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
                    let dismissed = self.goal.dismiss();
                    let finished = matches!(dismissed, Some(GoalStatus::Finished(_)));
                    let cleared = dismissed.map(|goal| goal.condition().to_owned());
                    if let Some(autopilot) = &self.autopilot {
                        autopilot.drop_goal_ownership();
                    }
                    if cleared.is_some() {
                        announce_goal(&self.host_events, None);
                    }
                    self.write_goal_log();
                    if finished && self.store.strong_count() > 0 {
                        let saved = self.save_with(|_| {});
                        smol::spawn(async move { reply.send(saved.await.map(|()| cleared)) })
                            .detach();
                    } else {
                        reply.send(Ok(cleared));
                    }
                }
                GoalRequest::SetContinuationLimit { limit, reply } => {
                    self.goal.set_continuation_limit(limit);
                    if self.store.strong_count() > 0 {
                        let saved = self.save_with(|_| {});
                        smol::spawn(async move { reply.send(saved.await) }).detach();
                    } else {
                        reply.send(Ok(()));
                    }
                }
                GoalRequest::Announce { reply } => {
                    announce_goal(&self.host_events, self.goal.snapshot().as_ref());
                    reply.send(Ok(()));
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
            } => match self.start_guide(task_id, message, interrupt, None) {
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
                self.commit_selection((*selection).clone());
                if self.store.strong_count() > 0 {
                    self.selection.store(Some(Arc::new(*selection)));
                    let saved = self.save_with(|_| {});
                    smol::spawn(async move { reply.send(saved.await) }).detach();
                } else {
                    reply.send(Ok(()));
                }
            }
            SessionCommand::AdoptSelection { reply } => {
                self.queue.adopt_once_settled(self.selected_input());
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
            SessionCommand::Query { query, reply } => reply.send(
                QuerySources {
                    context: Some(&self.context),
                    tools_preview: Some(&self.tools_preview),
                    btw_prompt: Some(self.btw_prompt.load_full()),
                    subagent_history: Some(&self.shares.subagent_history),
                    permissions: Some(&self.permissions),
                    profile: self.shares.settings.profile(),
                }
                .answer(query)
                .ok_or(ControlError::Unsupported(capability)),
            ),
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
            SessionCommand::PermissionAnswer {
                request_id,
                answer,
                by,
                reply,
            } => reply.send(answer_permission(
                &self.permissions,
                &request_id,
                answer,
                by,
            )),
            SessionCommand::SetModel { spec, reply } => {
                let selecting = self.select_model(&spec);
                let keeping = self.keep_pick();
                smol::spawn(async move {
                    let picked = selecting.await.map_err(ControlError::Failed);
                    reply.send(kept(picked, keeping).await);
                })
                .detach();
            }
            SessionCommand::SetMode {
                mode,
                plan,
                model,
                reply,
            } => {
                let selecting = self.select_mode(mode, plan, model, None);
                let choices = self.choices.clone();
                let keeping = self.keep_pick();
                smol::spawn(async move {
                    let picked = selecting
                        .await
                        .map(|mode| ModeSelected {
                            mode,
                            model: choices.selected().session_model(),
                        })
                        .map_err(ControlError::Failed);
                    reply.send(kept(picked, keeping).await);
                })
                .detach();
            }
            SessionCommand::SetThinking { thinking, reply } => {
                let picked = self
                    .select_thinking(&thinking)
                    .map_err(ControlError::Failed);
                self.reply_picked(picked, reply);
            }
            SessionCommand::SetFast { fast, reply } => {
                let picked = self.select_fast(fast).map_err(ControlError::Failed);
                self.reply_picked(picked, reply);
            }
            SessionCommand::Revert { at, mode, reply } => {
                let future = self.restore(RevertAction::Revert { at, mode });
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
            SessionCommand::Vacate {
                root,
                destination,
                deadline,
                leave,
                reply,
            } => match &self.vacate_hook {
                Some(hook) => hook.vacate(VacateRequest {
                    root,
                    destination,
                    deadline,
                    leave,
                    reply,
                }),
                None => self.vacate(leave, reply),
            },
            SessionCommand::HoldForRemoval {
                worktree: Some(_),
                reply,
            } => self.queue.begin_vacate(reply),
            SessionCommand::HoldForRemoval {
                worktree: None,
                reply,
            } => {
                self.queue.end_vacate();
                reply.send(Ok(false));
            }
            SessionCommand::Mcp { command, reply } => {
                if let Some(mcp) = self.mcp.current() {
                    mcp.send(command);
                }
                reply.send(Ok(()));
            }
            SessionCommand::Peer { command, reply } => self.peer_command(command, reply),
            SessionCommand::Fork { at, into, reply } => {
                let forking = self.fork(at, into);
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
            SessionCommand::SetPrivate { reply, .. }
            | SessionCommand::HoldTransition { reply, .. } => {
                reply.send(Err(ControlError::Unsupported(capability)));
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

    /// Where the session reports to the tab that shows it, which each link to it follows too.
    pub fn tab_reports(&self) -> &TabReportChannels {
        &self.tab_reports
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
            | UnsupportedControl::QueuedPrompts
            | UnsupportedControl::PlanChoice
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
            | UnsupportedControl::ClientState
            | UnsupportedControl::ClientSpend
            | UnsupportedControl::Query
            | UnsupportedControl::Peer => true,
            UnsupportedControl::Privacy => false,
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
        let revision = self.queue.sender().revision();
        let before = revision.get();
        self.serve_queue_request(request);
        let after = revision.get();
        if after != before {
            announce_host(
                &self.host_events,
                AgentEvent::QueueChanged { revision: after },
            );
        }
    }

    fn serve_queue_request(&self, request: QueueRequest) {
        let queue = &self.queue;
        let sender = queue.sender();
        let dispatch = (request.expected_revision().is_some()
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
            if let Some(id) = request.edited_entry()
                && queue
                    .entries()
                    .iter()
                    .any(|entry| entry.id == id && entry.editing)
            {
                request.reject(ControlError::QueueEditing { id });
                return;
            }
        }
        match request {
            QueueRequest::List { reply } => reply.send(Ok(queue.listing())),
            QueueRequest::WithdrawController { controller, reply } => {
                reply.send(Ok(queue.withdraw_controller(controller)));
            }
            QueueRequest::ControllerHold {
                controller,
                generation,
                change,
                reply,
            } => reply.send(Ok(queue.change_holds(controller, generation, change))),
            QueueRequest::Compact {
                message_id,
                controller,
                reply,
            } => {
                let queued = match queue.admit(Some(message_id), &self.shares.history, || {
                    Ok(queue.compact(Some(message_id), Some(controller)))
                }) {
                    Ok(queued) => queued.map(|id| QueueOutcome::Queued(self.receipt(id))),
                    Err(refusal) => Ok(QueueOutcome::Refused(QueueRefusal::AdmissionBlocked(
                        refusal,
                    ))),
                };
                self.reply_queue_admission(reply, queued);
            }
            QueueRequest::Submit {
                prompt,
                admission,
                controller,
                plan_choice,
                reply,
            } => {
                let (input, shown) = match prompt {
                    QueuePrompt::Draft(message) => (drafted_input(message), false),
                    QueuePrompt::Prepared(input) => (*input, false),
                    QueuePrompt::Shown(input) => (*input, true),
                };
                let prompter = controller.clone();
                let admitted = if input.is_blank() && !input.resume {
                    Err(EMPTY_PROMPT_ERR.into())
                } else {
                    queue.admit(input.message_id, &self.shares.history, || {
                        if let Some(refusal) = queue
                            .misses_plan_target(&input)
                            .then(|| PLAN_TARGET_ERR.into())
                            .or_else(|| self.front_end_refusal(Submitting::Prompt))
                        {
                            return Err(refusal);
                        }
                        // The loop claims under the dispatch lock, so held from the Plan check
                        // through the push no run starts in between. An interrupt lets go first:
                        // replacing the run takes the lock again, and it stops whatever runs by
                        // then, so the check cannot go stale for it.
                        let dispatch = queue.sender().lock_dispatch();
                        let Some(admission) = self.plan_admission(&input, admission, plan_choice)
                        else {
                            return Ok(Ok(QueueOutcome::Refused(QueueRefusal::PlanChoice)));
                        };
                        let next_run = self
                            .cancels
                            .current()
                            .map_or_else(|| self.cancels.min_run_id(), |run_id| run_id + 1);
                        Ok(match admission {
                            PromptAdmission::Queue if shown => queue
                                .submit_shown(input, controller)
                                .map(|id| QueueOutcome::Queued(self.receipt(id))),
                            PromptAdmission::Queue => queue
                                .submit(input, admission, controller)
                                .map(|id| QueueOutcome::Queued(self.receipt(id))),
                            PromptAdmission::Steer => queue
                                .submit(input, admission, controller)
                                .map(|id| QueueOutcome::Steered(self.receipt(id))),
                            PromptAdmission::Interrupt => {
                                drop(dispatch);
                                queue
                                    .interrupt_item(input, controller)
                                    .and_then(|item| match queue.update_interrupt(item) {
                                        Ok(id) => Ok(id),
                                        Err(item) => self.interrupt_running(*item),
                                    })
                                    .map(|id| QueueOutcome::Replaced {
                                        id,
                                        run_id: next_run,
                                    })
                            }
                        })
                    })
                };
                let outcome = match admitted {
                    Ok(outcome) => outcome,
                    Err(refusal) => {
                        let refused = QueueRefusal::AdmissionBlocked(refusal);
                        self.reply_queue_admission(reply, Ok(QueueOutcome::Refused(refused)));
                        return;
                    }
                };
                if outcome
                    .as_ref()
                    .is_ok_and(|outcome| !matches!(outcome, QueueOutcome::Refused(_)))
                {
                    self.tab_reports.person_prompts.publish(&prompter);
                }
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
            QueueRequest::Place {
                id, before, reply, ..
            } => reply.send(queue.place(id, before).map_err(Into::into)),
            QueueRequest::Release { id, reply, .. } => reply.send(queue.send_held(id)),
            QueueRequest::Get { id, reply } => reply.send(Ok(queue.input(id).map(Box::new))),
            QueueRequest::Remove { id, reply, .. } => reply.send(Ok(queue.remove(id))),
            QueueRequest::SetAdmission {
                id,
                admission: PromptAdmission::Interrupt,
                reply,
                ..
            } => {
                let taken = self.take_for_takeover(id);
                drop(dispatch);
                reply.send(
                    taken
                        .and_then(|taken| self.take_over(id, taken))
                        .map(|()| true),
                );
            }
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

    /// Has `hook` decide each removal's [`SessionCommand::Vacate`], as a tab's front end does.
    #[cfg(debug_assertions)]
    pub fn with_vacate_hook(mut self, hook: Arc<dyn VacateHook>) -> Self {
        self.vacate_hook = Some(hook);
        self
    }

    /// Opens as a front end that selects its own mode opens a record that keeps `selected`.
    /// For tests of a handle alone: a running loop keeps the route it was given, so the handle
    /// and the loop would hold different routes.
    #[cfg(debug_assertions)]
    pub fn selecting_over(mut self, selected: AgentMode) -> Self {
        let in_force = self.shares.execution_mode.load_full();
        self.mode_route = Arc::new(InteractiveModeRoute::new(
            AdoptionPolicy::Immediate,
            Some(selected),
            &in_force,
            true,
        ));
        self
    }

    /// Hands each rewind this session is asked for to the returned [`HeldRewinds`] to answer.
    #[cfg(debug_assertions)]
    pub fn holding_rewinds(mut self) -> (Self, HeldRewinds) {
        let (transitions, held) = flume::unbounded();
        self.transition_tx = transitions;
        (self, HeldRewinds(held))
    }

    #[cfg(debug_assertions)]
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
            stop_latch: Arc::default(),
            revert_pending: Arc::default(),
            asides: None,
        };
        let resources = SessionResourceSlot::new(SessionReadResources {
            history: Arc::clone(&shares.history),
            answers: Arc::clone(&answers),
            background: None,
            workflow: None,
        });
        let work_stop = WorkStop {
            latch: Arc::clone(&shares.stop_latch),
            reports: Broadcast::default(),
        };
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
            task_guidance: TaskGuidance::default(),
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
                prefs: SelectionPrefs::shared(&state_dir),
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
                plan: None,
                revision: 0,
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
            selection: Arc::default(),
            restore_guard: None,
            vacate_hook: None,
            submission_refusal: None,
            tab_reports: TabReportChannels::default(),
            tab_driven: false,
            mode_route: Arc::default(),
            work_stop,
            transition_tx,
            remote_workspace: None,
            goal_deferral: Arc::default(),
            #[cfg(test)]
            pick_hold: Arc::default(),
            #[cfg(test)]
            idle_watch: Arc::default(),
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
    #[cfg(debug_assertions)]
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

    /// Whether the session stands in a revert, as its record last said.
    pub fn revert_pending(&self) -> &Arc<RevertPending> {
        &self.shares.revert_pending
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

    /// Moves the session onto `model`, on the level last chosen for it if there is one, and fits
    /// its reasoning to it. The pick is remembered for the selected mode and joins the recent
    /// models, and a prompted run on the model it replaces takes it at its next request.
    pub fn set_model(
        &self,
        model: Model,
    ) -> impl Future<Output = Result<SessionModel, AgentError>> + Send + 'static + use<> {
        let route = self.model_route.clone();
        let model_tx = self.model_tx.clone();
        let cache_warmer = self.shares.cache_warmer.clone();
        let news = self.selection_news();
        let main = self.main_switch();
        let store = self.store.clone();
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
            let prefs = &news.choices.prefs;
            prefs.select_model(picking_mode(&news.route, &store).await, &spec);
            prefs.push_recent(&spec);
            let before = news.selection();
            let (selected, replaced, thinking) = {
                let mut selected = news.choices.selected();
                let replaced = selected.model.spec();
                let thinking = selected.reasoning.thinking.clone();
                if let Some(chosen) = prefs.thinking(&spec) {
                    selected.reasoning.thinking = chosen.into();
                }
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
            in_force: Arc::clone(&self.shares.execution_mode),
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

    /// Selects the level `input` names and remembers it for the model. A main run under way
    /// takes a changed level at its next request, as the TUI's does.
    pub fn select_thinking(&self, input: &str) -> Result<ThinkingConfig, String> {
        let news = self.selection_news();
        let before = news.selection();
        let (thinking, changed) = {
            let mut selected = self.choices.selected();
            let Selected { model, reasoning } = &mut *selected;
            let previous = reasoning.thinking.clone();
            reasoning.select_thinking(model, input)?;
            self.choices
                .prefs
                .remember_thinking(&model.spec(), reasoning.thinking.clone().into());
            (reasoning.thinking.clone(), reasoning.thinking != previous)
        };
        if changed {
            self.shares.cache_warmer.stop(WarmStop::PrefixChanged);
            let main = self.main_switch();
            if main.running() {
                main.request(SettingsChange::thinking(thinking.clone()));
            }
        }
        news.announce_change(&before);
        Ok(thinking)
    }

    pub fn select_fast(&self, fast: bool) -> Result<(), String> {
        let news = self.selection_news();
        let before = news.selection();
        let changed = {
            let mut selected = self.choices.selected();
            let Selected { model, reasoning } = &mut *selected;
            let previous = reasoning.fast;
            reasoning.select_fast(model, fast)?;
            reasoning.fast != previous
        };
        if changed {
            self.shares.cache_warmer.stop(WarmStop::PrefixChanged);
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

    /// What the session selected, as an input with no message that puts it in force: the mode
    /// a controller picked, else the one in force, in the plan it names.
    fn selected_input(&self) -> AgentInput {
        let mode = self.mode_route.mode.load_full().map_or_else(
            || AgentMode::clone(&self.shares.execution_mode.load()),
            |mode| AgentMode::clone(&mode),
        );
        let Reasoning { thinking, fast } = self.choices.selected().reasoning.clone();
        AgentInput {
            paste_ranges: Vec::new(),
            message: String::new(),
            plan: mode.plan_target(),
            mode,
            images: Vec::new(),
            documents: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: Vec::new(),
            thinking,
            fast,
            prompt: None,
            resume: false,
            message_id: None,
        }
    }

    /// Stores the pick in force as it is made. A session whose client commits its picks keeps
    /// it in every save, so a save never puts the client's older pick back over a controller's.
    /// Each save reads the pick as it takes the record, so the record keeps the picks' order.
    fn keep_pick(
        &self,
    ) -> Option<impl Future<Output = Result<(), ControlError>> + Send + 'static + use<>> {
        (self.store.strong_count() > 0).then(|| {
            let selection = Arc::clone(&self.selection);
            let choices = self.choices.clone();
            self.save_with(move |store| {
                let picked = choices.selected().session_model();
                if selection.load().is_some() {
                    selection.store(Some(Arc::new(picked)));
                } else {
                    store.session.set_model(picked.model.spec());
                    store.set_reasoning(&picked.thinking, picked.fast);
                }
            })
        })
    }

    /// Answers a controller's pick once the session keeps it; see [`Self::keep_pick`].
    fn reply_picked<T: Send + 'static>(
        &self,
        picked: Result<T, ControlError>,
        reply: ControlReply<T>,
    ) {
        match self.keep_pick() {
            Some(keeping) => {
                smol::spawn(async move { reply.send(kept(picked, Some(keeping)).await) }).detach();
            }
            None => reply.send(picked),
        }
    }

    /// The model `mode` was last left on, as the TUI's mode switch asks for it: none while a
    /// Plan job binding decides what a plan run uses, nor one the session is on already or
    /// its policy refuses.
    fn remembered_model(&self, mode: StoredMode) -> Option<Model> {
        if model_registry::binding(ModelPurpose::Plan).is_some() {
            return None;
        }
        let current = self.choices.selected().model.spec();
        self.choices
            .prefs
            .remembered_model(mode)
            .filter(|spec| *spec != current)
            .and_then(|spec| self.choices.models.resolve(&spec).ok())
    }

    /// The agent mode `mode` runs in, planning in the plan `named` names, else the one the
    /// session has, else a new one, selected as [`Self::set_mode`] selects it. Without
    /// `permission_mode`, the session keeps the one it has. A move to another mode leaves the
    /// session on the model `model` names. The record binds the plan
    /// picked at once, so a return to plan before any run revises the same plan. A tab's own
    /// pick, which keeps the model, names `named` for the runs it does not prompt.
    pub fn select_mode(
        &self,
        mode: StoredMode,
        named: Option<PlanTarget>,
        model: ModeModel,
        permission_mode: Option<PermissionMode>,
    ) -> impl Future<Output = Result<AgentMode, String>> + Send + 'static + use<> {
        let route = Arc::clone(&self.mode_route);
        let store = self.store.clone();
        let choices = self.choices.clone();
        let state_dir = self.state_dir.clone();
        let workspace = self.remote_workspace_session();
        let session_id = self.session_id.to_string();
        let selecting = self.mode_selector();
        if model == ModeModel::Kept {
            route.named_plan.store(Some(Arc::new(named.clone())));
        }
        let moving = (model == ModeModel::Remembered)
            .then(|| self.remembered_model(mode))
            .flatten()
            .map(|model| self.set_model(model));
        async move {
            let left = picking_mode(&route, &store).await;
            let plan = match named.or_else(|| {
                route
                    .mode
                    .load()
                    .as_deref()
                    .and_then(AgentMode::plan_target)
            }) {
                Some(plan) => Some(plan),
                None => stored_plan(&store).await,
            };
            let place = PlanPlace {
                cwd: &choices.cwd,
                state_dir: &state_dir,
                remote: workspace.as_ref().zip(choices.documents.as_deref()),
                session_id: &session_id,
            };
            let agent_mode = place
                .mode(mode, plan.as_ref())
                .inspect_err(|_| route.release_front_end())?;
            selecting
                .select(agent_mode.clone(), permission_mode)
                .await?;
            if let Some(plan) = agent_mode.plan_target()
                && let Some(store) = store.upgrade()
                && let Some(store) = store.lock().await.as_mut()
            {
                store.bind_plan(plan);
            }
            if let Some(moving) = moving.filter(|_| left != mode)
                && let Err(error) = moving.await
            {
                warn!(%error, "the mode switch keeps the model it had");
            }
            Ok(agent_mode)
        }
    }

    /// Selects the mode the next run starts in. It never cancels a run: one
    /// running finishes in the mode it started in, and the change is adopted
    /// once it ends. Idle, it is adopted before this returns, unless it moves into plan
    /// while work outside plan can still finish: that work goes on, and plan is adopted once
    /// it finished. A prompt in plan waits for it, and only a stop ends it early.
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
            background: self.live_background(),
            subagents: Arc::clone(&self.subagent_cancels),
            queue: self.queue.clone(),
            latch: Arc::clone(&self.work_stop.latch),
            store: self.store.clone(),
            mailbox: self.shares.mailbox.clone(),
        }
    }

    /// The background runtime the loop runs now, which it starts later when none started with
    /// the session.
    fn live_background(&self) -> Option<BackgroundTasks> {
        self.resources.load().background.clone()
    }

    /// The session's work that a prompt sent now could start behind. Waiting mail is not such
    /// work: a waiting prompt starts first and takes it.
    fn work_test<'a>(
        &'a self,
        background: Option<&'a BackgroundTasks>,
        workflow: Option<&'a WorkflowHandle>,
    ) -> WorkTest<'a> {
        WorkTest {
            background,
            workflow,
            subagents: &self.subagent_cancels,
            mailbox: None,
            wakes_deliver: true,
        }
    }

    /// The host's only explicit stop: it holds every automation of the session until the next
    /// prompt, idle or not, before it stops the session's work. A background runtime that had
    /// already failed does not fail the stop, so the stop lifts the latch an earlier failed stop
    /// left, and the answer is still that failure. A move into plan that waited is weighed again,
    /// and a prompt in plan that waited for the work runs.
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
        let background = self.live_background();
        let stopped = self
            .work_stop
            .stop_live(background.as_ref(), self.workflow().as_ref())
            .await;
        self.mode_route.changed.notify(usize::MAX);
        match background.as_ref().and_then(BackgroundTasks::failure) {
            Some(failure) => Err(failure),
            None => stopped,
        }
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

    /// Takes the waiting prompt `id` out of the queue for a takeover, once nothing that would
    /// refuse the takeover does, so a refusal leaves it where it waits, with the ids of the
    /// entries that waited ahead of it. Runs under the dispatch lock, so no claim takes it
    /// between the checks and the take.
    fn take_for_takeover(
        &self,
        id: QueueItemId,
    ) -> Result<(QueueItem, Vec<QueueItemId>), ControlError> {
        let queue = &self.queue;
        queue.movable(id)?;
        queue
            .ensure_open()
            .map_err(ControlError::as_queue_refusal)?;
        let input = queue.input(id).ok_or(QueueChangeRefusal::Gone)?;
        if queue.misses_plan_target(&input) {
            return Err(QueueChangeRefusal::PlanChoice.into());
        }
        let ahead = queue.sender().ahead_of(id);
        queue
            .sender()
            .remove_id(id)
            .map(|item| (item, ahead))
            .ok_or_else(|| QueueChangeRefusal::Gone.into())
    }

    /// Replaces the running turn with `item`, which [`Self::take_for_takeover`] took out of
    /// the queue as `id` behind `ahead`, as a prompt sent to replace it does. The session can
    /// only stop taking prompts after the take, and then `item` goes back, as
    /// [`SessionQueue::restore_taken`] keeps it.
    fn take_over(
        &self,
        id: QueueItemId,
        (item, ahead): (QueueItem, Vec<QueueItemId>),
    ) -> Result<(), ControlError> {
        let queue = &self.queue;
        let QueueItem::Message {
            input, controller, ..
        } = &item
        else {
            queue.restore_taken(id, item, &ahead);
            return Err(QueueChangeRefusal::OtherLane.into());
        };
        let replaced = queue
            .interrupt_item((**input).clone(), controller.clone())
            .and_then(|replacement| match queue.update_interrupt(replacement) {
                Ok(_) => Ok(()),
                Err(replacement) => self.interrupt_running(*replacement).map(drop),
            });
        if replaced.is_err() {
            queue.restore_taken(id, item, &ahead);
        }
        replaced.map_err(ControlError::as_queue_refusal)
    }

    /// Puts `item` in the running run's place and stops what the TUI stops when a person
    /// interrupts: that run, with the group work it took in paused, the session's subagents
    /// and the questions waiting for an answer. With no run going, the session's background
    /// work stops first, so the stop never reaches the run `item` starts.
    fn interrupt_running(&self, item: QueueItem) -> Result<QueueItemId, ControlError> {
        let running = self.cancels.current();
        if running.is_none() {
            self.stop_work()?;
        }
        let (id, _) = self.queue.replace_running(item)?;
        if let Some(run_id) = running {
            cancel_session_run(
                &self.cancels,
                self.shares.peer.current().as_ref(),
                CancelTarget::Run(run_id),
            );
        }
        self.subagent_cancels.cancel_all();
        self.answers.withdraw_pending();
        Ok(id)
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

    /// Stops the run going now, or with none the session's work. It never reaches a run whose
    /// input was queued after it was sent.
    pub fn stop_work(&self) -> Result<(), ControlError> {
        self.cancel_tx
            .send(QueuePosition::now())
            .map_err(|_| ControlError::Closed)
    }

    /// Runs `command` on the session's peer registration as its own tab does. One that starts
    /// turns is refused, as a prompt is, while the front end or another controller refuses
    /// prompts.
    fn peer_command(&self, command: PeerCommand, reply: ControlReply<Result<PeerAnswer, String>>) {
        let Some(peer) = self.shares.peer.current() else {
            reply.send(Ok(Err(NO_PEER.to_owned())));
            return;
        };
        if let Some(refusal) = command
            .starts_turns()
            .then(|| self.front_end_refusal(Submitting::Prompt))
            .flatten()
        {
            reply.send(Ok(Err(refusal)));
            return;
        }
        smol::spawn(async move { reply.send(Ok(command.run(&peer).await)) }).detach();
    }

    /// Why the front end or another controller refuses `submitting` now. A tab's refusal
    /// reads its stop latch.
    fn front_end_refusal(&self, submitting: Submitting) -> Option<String> {
        self.submission_refusal
            .as_ref()
            .and_then(|refusal| refusal(submitting))
            .map(String::from)
            .or_else(|| self.queue.controller_refusal(submitting))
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
        if let Some(refusal) = self.front_end_refusal(Submitting::Goal) {
            return GoalAdmission::Refused(QueueRefusal::AdmissionBlocked(refusal));
        }
        let (background, workflow) = (self.live_background(), self.workflow());
        if self.plans_after_other_work()
            && self
                .work_test(background.as_ref(), workflow.as_ref())
                .outstanding(&self.cancels, &self.queue)
        {
            return GoalAdmission::Refused(QueueRefusal::PlanChoice);
        }
        let deferred = self.busy() || !sender.is_empty();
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

    /// Whether work is in hand: a run, a claim, or background work.
    fn busy(&self) -> bool {
        let workflow = self.workflow();
        self.cancels.current().is_some()
            || self.queue.sender().is_processing()
            || SessionWork::capture(
                self.background.as_ref(),
                workflow.as_ref(),
                self.subagent_cancels.active_count(),
            )
            .pending()
    }

    /// The admission `input` takes under `choice` when it would run in Plan behind work running
    /// outside Plan, as the TUI's choice dialog decides it; `None` when the sender asked to be
    /// told. A sender that made no choice gets the Queue lane, whatever its admission, so the
    /// prompt waits for that work as **Queue in Plan** does. Without the conflict it goes in as
    /// sent. Work that can no longer finish is no conflict.
    fn plan_admission(
        &self,
        input: &AgentInput,
        admission: PromptAdmission,
        choice: Option<PlanChoice>,
    ) -> Option<PromptAdmission> {
        let (background, workflow) = (self.live_background(), self.workflow());
        if self.queue.plans(input)
            && !self.shares.execution_mode.load().is_planning()
            && self
                .work_test(background.as_ref(), workflow.as_ref())
                .outstanding(&self.cancels, &self.queue)
        {
            choice.unwrap_or(PlanChoice::Queue).admission()
        } else {
            Some(admission)
        }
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
    /// record, a task queues them once it lets go, since an idle session records no event that
    /// would. A client that writes the record takes them itself. A read of the log awaits
    /// [`Self::written`].
    pub fn write_goal_log(&self) {
        if let Some(deferred) = self.queue_goal_log() {
            deferred.detach();
        }
    }

    /// [`Self::write_goal_log`], handing back the task that queues the rows once the record
    /// is let go when another holds it.
    fn queue_goal_log(&self) -> Option<Task<()>> {
        let store = self.unlogged_goal_store()?.upgrade()?;
        if let Some(mut held) = store.try_lock() {
            if let Some(store) = &mut *held {
                store.write_goal_log();
            }
            return None;
        }
        Some(smol::spawn(async move {
            if let Some(store) = &mut *store.lock().await {
                store.write_goal_log();
            }
        }))
    }

    /// The record the goal owes log rows to.
    fn unlogged_goal_store(&self) -> Option<Weak<Mutex<Option<SessionStore>>>> {
        self.goal.has_unlogged().then(|| self.store.clone())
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

    /// Keeps `state` in every save of the session's record from now on, and resolves once a
    /// save holding it is stored.
    pub fn save_client_state(
        &self,
        state: ClientState,
    ) -> impl Future<Output = Result<(), ControlError>> + Send + 'static + use<> {
        let swapped = self.shares.swaps.ledger.caught_up();
        let saving = self.save_with(move |store| {
            if state.keeps_record {
                store.keep_record();
            }
            store.client = Some(state);
        });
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
            let barrier = {
                let mut store = store.lock().await;
                let store = store.as_mut().ok_or(ControlError::Closed)?;
                change(store);
                store.barrier()
            };
            barrier
                .acked()
                .await
                .map_err(|error| ControlError::Failed(format!("{PERSIST_FAILED}: {error}")))
        }
    }

    /// Forks the conversation as the session holds it, whole or as far as
    /// `at` reaches, into the session `into` names, else
    /// a new one under a lease of its own, as the TUI forks. A fork while a run
    /// goes leaves that run behind and drafts the prompt that started it, and
    /// one while a cancelled run is still ending is refused, as the TUI refuses it. What
    /// the session queued to storage is stored first. The fork keeps the
    /// session's mode, profile, plan and permission mode, and its directory
    /// and workspace unless `into` places it elsewhere.
    pub fn fork(
        &self,
        at: Option<HistoryAnchor>,
        into: Option<Box<ForkInto>>,
    ) -> impl Future<Output = Result<ForkedSession, ControlError>> + Send + 'static + use<> {
        let store = self.store.clone();
        let draining = self.cancels.draining();
        let fork = ForkRequest {
            at,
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
            keeps_item_ids: self.tab_driven,
        };
        async move {
            if draining {
                return Err(ControlError::Failed(FORK_WHILE_CANCELLING.into()));
            }
            let store = store.upgrade().ok_or(ControlError::Closed)?;
            let (dir, source, saved) = {
                let mut store = store.lock().await;
                let store = store
                    .as_mut()
                    .ok_or_else(|| ControlError::Failed(PERSIST_UNAVAILABLE.into()))?;
                (store.dir.clone(), store.session.clone(), store.barrier())
            };
            saved
                .acked()
                .await
                .map_err(|error| ControlError::Failed(error.to_string()))?;
            smol::unblock(move || fork_session(&dir, &source, fork)).await
        }
    }

    /// Sends a user's `message` to the task `task_id`, which reads it as its
    /// user's: a running task at its next step, or with `interrupt` its
    /// current turn stops and the next runs on it. A failed task the main
    /// chat started in the background continues on it instead. The
    /// session's observers see it waiting, as they see the model's. `author` names the
    /// controller that sent it, which a running task's end gives it back to while present.
    pub fn guide_task(
        &self,
        task_id: String,
        message: QueuedMessage,
        interrupt: bool,
        author: Option<ControllerId>,
    ) -> impl Future<Output = Result<TaskGuideReceipt, GuideError>> + Send + 'static + use<> {
        let guided = self.start_guide(task_id, message, interrupt, author);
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
    fn start_guide(
        &self,
        task_id: String,
        message: QueuedMessage,
        interrupt: bool,
        author: Option<ControllerId>,
    ) -> Guided {
        if let Err(error) = message.check_guidance() {
            return Guided::Answered(Err(error));
        }
        let QueuedMessage {
            text,
            images,
            mentions,
            commits,
            paste_ranges,
        } = message;
        let draft = InputDraft { text, paste_ranges };
        let attachments = GuidanceAttachments {
            images,
            mentions,
            commits,
        };
        if let Some(tasks) = &self.background
            && let Some(steered) =
                tasks.steer(&task_id, &draft, attachments.clone(), interrupt, author)
        {
            return Guided::Answered(
                steered
                    .map(|(card, queued)| {
                        self.announce_guidance(&card.task_id, queued, &draft.text, interrupt);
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
                && tasks.can_continue(card)
            {
                if card.state == CANCELLED_STATE {
                    tasks.rearm();
                }
                return Guided::Answered(Ok(self.continue_task(
                    tasks,
                    host,
                    card.clone(),
                    draft.text,
                )));
            }
        } else if let Some(queued) = self.task_guidance.guide(
            &task_id,
            self.live_guidance(draft.clone(), attachments.clone()),
            interrupt,
            author,
        ) {
            self.announce_guidance(&task_id, queued, &draft.text, interrupt);
            return Guided::Answered(Ok(TaskGuideReceipt {
                task_id,
                state: TaskGuideState::LiveSubagent,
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
                    draft.clone(),
                    attachments,
                    interrupt,
                    GuidanceOrigin::User,
                    author,
                )
                .await
                .map_err(GuideError::Refused)?;
            announce_host(
                &events,
                guidance_queued(
                    card.task_id.clone(),
                    queued,
                    &draft.text,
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
    fn live_guidance(&self, draft: InputDraft, attachments: GuidanceAttachments) -> AgentInput {
        let selected = lock_selected(&self.choices.selected);
        AgentInput {
            paste_ranges: draft.paste_ranges,
            message: draft.text,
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
        let call_id = CallId::generate().to_string();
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
                    .continue_settled(&ctx, &expected, request_id, prompt)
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

    /// How moves within the session's remote workspace resolve, `None` for a session on this
    /// machine.
    pub fn remote_directories(&self) -> Option<RemoteDirectories> {
        self.remote_workspace.clone().map(RemoteDirectories)
    }

    pub async fn change_remote_directory(&self, path: &str) -> Result<String, String> {
        let (previous, change) = self
            .remote_directories()
            .ok_or_else(|| "cd: remote workspace is unavailable".to_owned())?
            .resolve(path)
            .await?;
        let cwd = change.display_path.clone();
        let (reply, response) = ControlReply::channel();
        self.request(
            SessionCommand::Transition {
                transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Remote {
                    previous,
                    change: Box::new(change),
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

    /// Whether the conversation, compacted parts included, holds a message
    /// stored under `group`.
    pub fn holds_message(&self, group: MessageId) -> bool {
        holds_message(&self.shares.history.load(), group)
    }

    /// The prompt a [`Self::rewind`] with no target takes back.
    pub fn last_prompt(&self) -> Option<MessageId> {
        last_prompt(&self.shares.history.load().messages)
    }

    /// Takes the conversation back to before the prompt committed as
    /// `message`, or the last one the user wrote when it is `None`, handing
    /// that prompt back. Refused as busy while a run is going, and while
    /// prompts wait to run. One asked between runs that a prompt overtakes is
    /// answered once that run ends.
    pub fn rewind(
        &self,
        message: Option<MessageId>,
    ) -> impl Future<Output = Result<BeforePrompt, RewindError>> + Send + 'static + use<> {
        let rewinding = self.rewind_reported(message);
        async move { rewinding.await.map(|(before, _)| before) }
    }

    /// [`Self::rewind`], with what it left for the tab that asked to follow.
    fn rewind_reported(
        &self,
        message: Option<MessageId>,
    ) -> impl Future<Output = Result<(BeforePrompt, RestoreReport), RewindError>> + Send + 'static + use<>
    {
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
    ) -> impl Future<Output = Result<(RestoreOutcome, RestoreReport), RewindError>>
    + Send
    + 'static
    + use<> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use caudra_storage::id::ItemId;

    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use std::fs;
    use std::time::{Duration, Instant};

    use caudra_automation::event::{ArmedReason, EventDetail, StartedBy};
    use caudra_automation::request::{AutomationRequest, AutomationResponse, ProfileArming};
    use caudra_automation::snapshot::{ArmOrigin, FiringStatus};
    use caudra_config::{
        AutomationsConfig, CacheWarmingMode, Feature, FeatureFlags, MessagingConfig,
    };
    use caudra_providers::model::ThinkingSupport;
    use caudra_providers::{
        AgentError, AutopilotMessageKind, AutopilotOrigin, HistoryItemKind, ImageMediaType,
        Message, StopReason, StreamResponse, WorkflowEventOrigin, active_history_items,
        resolve_history_head, transcript_history_items,
    };
    use caudra_providers::{ContentBlock, Role};
    use caudra_storage::goal_log::{GoalEnd, GoalEvaluationOutcome};
    use caudra_storage::local_documents::LocalDocumentStore;
    use caudra_storage::sessions::{
        MAX_TITLE_BYTES, SessionDatabase, SessionMeta, StoredPlanTarget, StoredQueuedPrompt,
    };
    use caudra_storage::thinking::StoredThinking;
    use caudra_workflow::{RunStatus, WorkflowError, WorkflowResponse};

    use futures_lite::future;
    use smol::Timer;
    use tempfile::TempDir;
    use test_case::test_case;

    use crate::agent::History;
    use crate::agent::cache_warming::{CacheWarmer, WarmerContext};
    use crate::automation::frontend::saved_controls;
    use crate::automation::manager::PAUSED_BY_SDK;
    use crate::headless::AdoptionPolicy;
    use crate::headless::completion_messages;
    use crate::headless::params::TabRuntime;
    use crate::headless::test_support::{
        ANSWER, ARM_ALWAYS, ARMED_TRIGGER, ASIDE_QUESTION, AutomatedSession, CANCEL_PAUSES,
        CHANGE_PROMPT, CHILD_TASK, COMPACTION_SUMMARY, COMPLETION_HEADING, CONTROL_ANSWER,
        CONTROL_DEADLINE, CONTROL_LABEL, CONTROL_RUN_ID, CONTROL_TASK_ID, CONTROLLER_LABEL,
        COURIER, ControllerPick, ENGAGEMENT_LOGGED, EVENTS_CLOSED, FIRST_ENGAGEMENT, FIRST_GOAL,
        FIRST_RUN, GOAL, GOAL_FINISHED_TRIGGER, GOAL_LIMIT, GOAL_REASON, GOAL_SET_LOGGED, GREETER,
        GROUP_WORK_TAKEN, LATER_PICKED_MODEL_SPEC, LOG_BODY, MAILED, MODE_MODEL_NOT_TAKEN,
        MODEL_SPEC, NESTED, NO_AUTOMATIONS, NO_AUTOPILOT, NO_CONTROL_REPLY, NO_CONTROLS, NO_MCP,
        NO_RUNTIME, OTHER_CONTROL_TASK_ID, OTHER_GOAL, PAUSING, PEER_DIRECTORY_MODE,
        PICK_NOT_STORED, PICKED_MODEL_SPEC, PICKED_SPEC, PLAN_ANNOUNCED, PLAN_FILE, PLAN_FILE_NAME,
        PLAN_TEXT, PLAN_WRITE_CALL, PLANNING_PROMPT, PRIVATE_DIRECTORY_MODE, PROMPT,
        REMOTE_PLATFORM, REPORTED_ONCE, RETRIED_PROMPT, SECOND_PROMPT, SESSION_NEVER_STOPPED,
        STARTED_NAMES_ITS_RUN, STOP_LATCH_IGNORED, SWAPPED_ROOT, SettingsPath, TITLE_NEVER_ARRIVED,
        TURN_NEVER_ENDED, VACATED_ROOT, WORKFLOW_NAME, WORKFLOW_SOURCE, WorkflowSession, admitted,
        arm, assistant, autopilot_params, await_control, background_child, background_child_in,
        barrier, child, claimed_texts, command, commit_pick, control_handle, controller_pick,
        defer_goal_check_past_an_empty_pick, enable, ended_events, eof, fired_on, firing, fork_now,
        goal_met, group_member, hand_over, hand_settings, hold_requests, kicks_off,
        last_request_texts, logged_goals, loop_rested, mentions, message_body, next_selection,
        permission_manager, picked_selection, plan_ready, profile_taken_up, prompt, queue_request,
        run_ended, run_turn, select_plan, server_config, server_name, session_id, set_goal,
        shutdown_interactive, state_changes, status_after_shutdown, stored_as, stored_selection,
        submit_interrupt, submit_plan_choice, submit_plan_stop, tab_session, text_answer, told,
        tool_done, transition, trust_and_start, turn_events, turn_run_id, unoffered_call,
        vacate_async, wait_for_run, wait_for_turn, within,
    };
    use crate::learning::LearnerStep;
    use crate::mcp::start_with_config;
    use crate::peers::PeerHost;
    use crate::prompt::profile::{BUILTIN_PROFILE_NAME, PromptProfileCatalog};
    use crate::session::control::{
        AsidePrompt, AsideRequest, CancelTarget, ClientImplement, ControlReply, Controller,
        ControllerHold, HoldChange, LiveCommand, QueueRequest, QueuedMessage, RestoreMode,
        SessionSettings, TaskGuideState,
    };
    use crate::session::scheduler::{
        SESSION_STOP, STOP_FAILED_REFUSAL, WAKES_SUPPRESSED_STOP_REQUESTED, WakeSuppression,
    };
    use crate::session::transition::{BoundarySwap, Swap};
    use crate::session::{ClientAutomations, SelectedMode};
    use crate::session_fork::last_prompt;
    use crate::tools::ToolAudience;
    use crate::tools::native::plan::{self, PlanTarget};
    #[cfg(unix)]
    use crate::tools::test_support::NamedMock;
    use crate::types::{Answerer, AutopilotEvent, HOST_EVENT_RUN_ID, QuestionEvent, SubagentInfo};
    use crate::worktree::CLOSING_WITHIN;
    use crate::{
        DoneReason, GoalVerdict, ImageSource, McpServerStatus, PermissionsConfig, QueueDelivery,
        SessionMailbox, SettingsChange, StoredSession, open_stored_session, template,
    };

    const DESTINATION_ROOT: &str = "/projects/main";

    const NOT_HANDED_TO_HOOK: &str = "a removal its host decides must reach the host's hook";
    const REMOVAL_RUNS_NOT_HELD: &str = "a removal's hold must hold the session's own runs";
    const REMOVAL_RUNS_KEPT: &str = "a lifted removal hold must let the session's runs go";

    const FAR_RUN_ID: u64 = 1000;

    const THINKING_OFF: &str = "off";

    const UNKNOWN_THINKING: &str = "ludicrous";

    const RATE_LIMITED: u16 = 429;

    const RATE_LIMIT_BODY: &str =
        r#"{"error":{"type":"rate_limit_error","message":"input tokens per minute exceeded"}}"#;

    const LONG_BACKOFF: Duration = Duration::from_secs(13 * 60 * 60);

    const MODE_WAITS_FOR_THE_RUN: &str = "a mode change must wait for the running turn to end";

    const ONLY_PLAN_STOPS_WORK: &str = "only a move into plan mode stops session work";

    const A_SWITCH_STOPS_NOTHING: &str =
        "a switch into plan leaves the work outside plan running until a plan prompt stops it";

    const A_PLAN_PROMPT_STOPS_THE_WORK: &str =
        "a plan prompt that chose to stop the work stops what runs outside plan first";

    const CONTROL_GOAL_LIMIT: u32 = 3;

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

    #[test_case(false; "active_goal")]
    #[test_case(true; "finished_result")]
    fn goal_clear_returns_the_condition_it_removed(finished: bool) {
        let (_temp, handle, _cancel) = control_handle();
        let goal = handle.goal.set(CONTROL_LABEL).unwrap();
        if finished {
            handle.goal.apply_evaluation(
                goal.generation,
                GoalVerdict::Met,
                Arc::from(CONTROL_ANSWER),
            );
        }
        for expected in [Some(CONTROL_LABEL.to_owned()), None] {
            let (reply, response) = ControlReply::channel();
            handle
                .request(SessionCommand::Goal(GoalRequest::Clear { reply }).into())
                .unwrap();
            assert_eq!(await_control(response).unwrap(), expected);
            assert!(handle.goal.view().is_none());
        }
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

    type TaskAsk = fn(&InteractiveHandle, TaskTarget) -> Boxed<Result<(), ControlError>>;

    fn asked_task(
        handle: &InteractiveHandle,
        target: TaskTarget,
        operation: TaskOperation,
    ) -> Boxed<Result<(), ControlError>> {
        let asked = handle.task_control(target, operation);
        Box::pin(async move { asked.await.map(drop) })
    }

    fn kill(handle: &InteractiveHandle, target: TaskTarget) -> Boxed<Result<(), ControlError>> {
        asked_task(handle, target, TaskOperation::Kill)
    }

    fn promote(handle: &InteractiveHandle, target: TaskTarget) -> Boxed<Result<(), ControlError>> {
        asked_task(handle, target, TaskOperation::Promote)
    }

    fn stop_shell(
        handle: &InteractiveHandle,
        target: TaskTarget,
    ) -> Boxed<Result<(), ControlError>> {
        handle.shell_stop(target.task_id)
    }

    #[test_case(kill; "kill")]
    #[test_case(promote; "promote")]
    #[test_case(stop_shell; "shell_stop")]
    fn task_control_without_background_runtime_fails_as_the_tui_does(ask: TaskAsk) {
        let (_temp, handle, cancel) = control_handle();
        let target = TaskTarget {
            task_id: CONTROL_TASK_ID.into(),
            invocation_id: CONTROL_TASK_ID.into(),
            generation: CONTROL_RUN_ID,
        };
        assert!(matches!(
            smol::block_on(ask(&handle, target)),
            Err(ControlError::Failed(message)) if message == TASK_UNAVAILABLE
        ));
        assert!(cancel.is_empty());
    }

    /// A shell stop needs what a task's kill needs: a front end that cannot control tasks
    /// refuses both.
    #[test]
    fn a_shell_stop_takes_the_capability_a_kill_takes() {
        let (kill_reply, _) = ControlReply::channel();
        let (stop_reply, _) = ControlReply::channel();
        let kill = SessionRequest::Task {
            target: TaskTarget {
                task_id: CONTROL_TASK_ID.into(),
                invocation_id: CONTROL_TASK_ID.into(),
                generation: CONTROL_RUN_ID,
            },
            operation: TaskOperation::Kill,
            reply: kill_reply,
        };
        let stop = SessionRequest::ShellStop {
            execution_id: CONTROL_TASK_ID.into(),
            reply: stop_reply,
        };
        assert_eq!(stop.capability(), kill.capability());
    }

    /// Resuming what a reopening cut off restarts tasks: a front end that cannot kill one cannot
    /// resume them either.
    #[test]
    fn a_resume_of_interrupted_work_takes_the_capability_a_kill_takes() {
        let (kill_reply, _) = ControlReply::channel();
        let (resume_reply, _) = ControlReply::channel();
        let kill = SessionRequest::Task {
            target: TaskTarget {
                task_id: CONTROL_TASK_ID.into(),
                invocation_id: CONTROL_TASK_ID.into(),
                generation: CONTROL_RUN_ID,
            },
            operation: TaskOperation::Kill,
            reply: kill_reply,
        };
        let resume = SessionRequest::ResumeInterrupted {
            reply: resume_reply,
        };
        assert_eq!(resume.capability(), kill.capability());
    }

    /// A task request asked before the session stopped, started a run or opened a boundary is
    /// stale by the time it would act, as the TUI's delivery fence made it.
    #[test_case(|cancels| { cancels.cancel(CancelTarget::Current); }; "stopped")]
    #[test_case(|cancels| drop(cancels.arm(CONTROL_RUN_ID)); "started_a_run")]
    #[test_case(|cancels| { cancels.open_boundary(); }; "opened_a_boundary")]
    fn a_task_request_after_the_session_stopped_is_stale(move_on: fn(&Arc<RunCancels>)) {
        for ask in [kill as TaskAsk, stop_shell] {
            a_request_asked_before_the_move_is_stale(ask, move_on);
        }
    }

    fn a_request_asked_before_the_move_is_stale(ask: TaskAsk, move_on: fn(&Arc<RunCancels>)) {
        let (temp, mut handle, _cancel) = control_handle();
        let tasks = smol::block_on(BackgroundTasks::spawn(
            StateDir::from_path(temp.path().to_path_buf()),
            session_id(),
        ))
        .unwrap();
        handle.background = Some(tasks.clone());
        let target = TaskTarget {
            task_id: CONTROL_TASK_ID.into(),
            invocation_id: CONTROL_TASK_ID.into(),
            generation: tasks.generation(),
        };
        let unmoved = smol::block_on(ask(&handle, target.clone()));
        let asked = ask(&handle, target);
        move_on(&handle.cancels);

        assert!(matches!(
            smol::block_on(asked),
            Err(ControlError::StaleTask)
        ));
        assert!(!matches!(unmoved, Err(ControlError::StaleTask)));
        smol::block_on(tasks.shutdown()).unwrap();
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

        assert_eq!(cancel.try_recv().map(drop), Ok(()));
        assert!(token.is_cancelled());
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
                at: ItemId::generate().into(),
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

    /// A host's hook that hands every removal's request back to the test.
    struct HandsBack(flume::Sender<VacateRequest>);

    impl VacateHook for HandsBack {
        fn vacate(&self, request: VacateRequest) {
            let _ = self.0.send(request);
        }
    }

    /// A removal asking a session whose host decides how it leaves goes to the host as asked,
    /// the runtime answering nothing itself.
    #[test]
    fn a_removal_its_host_decides_goes_to_the_hosts_hook() {
        let (_temp, mut handle, _cancel) = control_handle();
        let (hook, handed) = flume::unbounded();
        handle.vacate_hook = Some(Arc::new(HandsBack(hook)));
        let (reply, answer) = ControlReply::channel();
        let (_order, leave) = Leave::pair();
        let destination = PathBuf::from(DESTINATION_ROOT);

        handle
            .request(
                SessionCommand::Vacate {
                    root: PathBuf::from(VACATED_ROOT),
                    destination: Some(destination.clone()),
                    deadline: Instant::now() + CLOSING_WITHIN,
                    leave,
                    reply,
                }
                .into(),
            )
            .unwrap();

        let request = handed.try_recv().expect(NOT_HANDED_TO_HOOK);
        assert_eq!(request.root, PathBuf::from(VACATED_ROOT));
        assert_eq!(request.destination, Some(destination));
        assert!(answer.is_empty());
    }

    /// A tab deciding a removal of a session its host runs holds the runs the session starts
    /// on its own account there, answered whether one was current, until it lets them go.
    #[test]
    fn a_removal_hold_holds_the_sessions_own_runs_until_let_go() {
        let (_temp, handle, _cancel) = control_handle();
        let hold = |worktree: Option<PathBuf>| {
            let (reply, answer) = ControlReply::channel();
            handle
                .request(SessionCommand::HoldForRemoval { worktree, reply }.into())
                .unwrap();
            answer.try_recv()
        };

        let held = hold(Some(PathBuf::from(VACATED_ROOT)));
        let holding = handle.queue.vacating();
        let lifted = hold(None);

        assert!(matches!(held, Ok(Ok(false))), "{held:?}");
        assert!(holding, "{REMOVAL_RUNS_NOT_HELD}");
        assert!(matches!(lifted, Ok(Ok(false))), "{lifted:?}");
        assert!(!handle.queue.vacating(), "{REMOVAL_RUNS_KEPT}");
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

    /// The prompt [`WORKFLOW_SOURCE`]'s one agent is started with.
    const WORKER_PROMPT: &str = "hello";

    /// The restarted worker, and the main agent woken by the stopped run's notice.
    const WAITING_REQUESTS: usize = 2;

    const USER_TITLE: &str = "Renaming foo across the tree";

    const LEARNER_MISSING: &str = "a stored local session runs a learner";

    const LEARNER_NEVER_FINISHED: &str = "the learner run never finished";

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

    const CANCELLED_ALONE: &str =
        "cancelling an automatic run must leave a prompt another controller queued";

    const PAUSE_HOLDS: &str =
        "a controller's pause must hold every automatic start until it is lifted";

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

    const FIRST_EVALUATION_SEQ: u64 = 1;

    const GOAL_CHECK_LOGGED: &str = "a run's goal check must reach the goal log under its goal";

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

    /// A goal the host sets while another holds the record reaches the log once it lets go,
    /// though an idle session records no event that would write it.
    #[test]
    fn a_goal_set_while_the_record_is_held_reaches_the_log() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let store = handle.store.upgrade().unwrap();

            let held = store.lock().await;
            handle.goal.set(GOAL).unwrap();
            let deferred = handle.queue_goal_log();
            drop(held);
            drop(store);
            if let Some(deferred) = deferred {
                within(GOAL_SET_LOGGED, deferred).await;
            }
            assert!(!handle.goal.has_unlogged(), "{GOAL_SET_LOGGED}");
            handle.written().await;

            assert_eq!(
                logged_goals(&session.state_dir),
                [(FIRST_GOAL, GOAL.to_owned(), None)],
                "{GOAL_SET_LOGGED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    const ENGAGED_GOAL_RUNS: &str = "autopilot engaged with a goal must run the goal's first turn";

    const CANCEL_LANDING_REFUSES: &str =
        "a goal set while a cancel waits for the next run must be refused as busy";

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
                id: ControllerId::generate(),
                label: label.into(),
            });
            let submit = |text: &str, controller: Controller| {
                queue_request(&handle, |reply| QueueRequest::Submit {
                    prompt: QueuePrompt::Prepared(Box::new(prompt(text))),
                    admission: PromptAdmission::Queue,
                    controller: Some(controller),
                    plan_choice: None,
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

    #[test_case(false, PermissionMode::Ask; "idle_build_parent")]
    #[test_case(true, PermissionMode::Ask; "active_build_parent")]
    #[test_case(false, PermissionMode::Auto; "auto_idle_build_parent")]
    #[test_case(true, PermissionMode::Auto; "auto_active_build_parent")]
    fn a_plan_prompt_after_a_pending_switch_stops_build_work_and_clamps_later_reports(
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
            let permission_before = handle.permissions.mode();
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            handle
                .set_mode(plan.clone(), permission_mode.clone())
                .await
                .unwrap();
            if active {
                assert_eq!(tasks.active_count(), 1, "{MODE_WAITS_FOR_THE_RUN}");
                responses.send(text_answer()).unwrap();
                wait_for_turn(&handle.event_rx).await;
            }
            assert_eq!(tasks.active_count(), 1, "{A_SWITCH_STOPS_NOTHING}");
            assert_eq!(handle.permissions.mode(), permission_before);
            assert!(!handle.shares.execution_mode.load().is_planning());
            *session.provider.responses.lock().unwrap() = None;
            submit_plan_stop(&handle, SECOND_PROMPT);
            wait_for_turn(&handle.event_rx).await;
            assert_eq!(handle.permissions.mode(), permission_mode);
            assert_eq!(tasks.active_count(), 0, "{A_PLAN_PROMPT_STOPS_THE_WORK}");
            assert!(child.send(text_answer()).is_err());
            assert_eq!(*handle.shares.execution_mode.load_full(), plan);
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
    /// the mode the session runs in: plan once adopted, the earlier mode while work outside plan
    /// holds the switch, which also holds back its permission mode.
    #[test_case(false; "adopted")]
    #[test_case(true; "pending")]
    fn a_save_keeps_the_modes_the_session_was_set_to(pending: bool) {
        const CHILD: &str = "holding-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let tasks = handle.background.as_ref().unwrap();
            let child = if pending {
                Some(background_child(tasks, CHILD).await.0)
            } else {
                None
            };
            let permission_before = handle.permissions.persisted_mode();
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE_NAME));
            handle.set_mode(plan, PermissionMode::Yolo).await.unwrap();

            handle
                .save_client_state(ClientState::default())
                .await
                .unwrap();

            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            let expected = if pending {
                (
                    Some(StoredMode::Plan),
                    Some(StoredMode::Build),
                    permission_before,
                )
            } else {
                (
                    Some(StoredMode::Plan),
                    Some(StoredMode::Plan),
                    Some(PermissionMode::Yolo),
                )
            };
            assert_eq!(
                (meta.mode, meta.execution_mode, meta.permission_mode),
                expected,
                "{KEPT_LIVE}"
            );
            if let Some(child) = child {
                child.send(text_answer()).unwrap();
            }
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
    fn a_switch_into_plan_keeps_the_workflow_until_a_plan_prompt() {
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
            assert_eq!(workflow.active_count(), 1, "{A_SWITCH_STOPS_NOTHING}");
            submit_plan_stop(&handle, PROMPT);
            session.started.recv_async().await.unwrap();
            assert_eq!(workflow.active_count(), 0, "{A_PLAN_PROMPT_STOPS_THE_WORK}");
            assert_eq!(workflow.state().runs[0].status, RunStatus::Cancelled);
            handle.interrupt().await.unwrap();
            shutdown_interactive(handle).await;
        });
    }

    const STOP_FAILED_ANSWERED: &str =
        "a plan prompt whose stop failed is answered with why, and nothing stays queued for it";

    const OUTLIVED_CHILD: &str = "outlived-child";

    const BACKGROUND_FAILED_DURING_STOP: &str = "the background runtime failed during the stop";

    /// A failed stop lets a plan prompt start, and the background fails while its start stops
    /// the work again, which fails the stop.
    #[test]
    fn a_failed_plan_start_stop_answers_the_prompt_and_queues_nothing() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_child, _, _) = background_child(tasks, OUTLIVED_CHILD).await;
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            handle.work_stop.latch.latch(true);

            let held = tasks.hold_stops().await;
            let sent = handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(STOP_FAILED_ANSWERED, async {
                while !tasks.stopping() {
                    future::yield_now().await;
                }
            })
            .await;
            tasks.fail_for_test(BACKGROUND_FAILED_DURING_STOP);
            drop(held);
            let failure = within(STOP_FAILED_ANSWERED, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.unwrap();
                    match envelope.event {
                        AgentEvent::QueueItemRemoved { id, failure, .. } if id == sent => {
                            break failure;
                        }
                        AgentEvent::Done { .. } if envelope.subagent.is_none() => {
                            panic!("{STOP_FAILED_ANSWERED}")
                        }
                        _ => {}
                    }
                }
            })
            .await;
            let queued = !handle.queue.sender().is_empty();
            let refusal = handle.work_stop.latch.refusal();
            shutdown_interactive(handle).await;

            assert!(failure.is_some(), "{STOP_FAILED_ANSWERED}");
            assert!(!queued, "{STOP_FAILED_ANSWERED}");
            assert_eq!(refusal, Some(STOP_FAILED_REFUSAL), "{STOP_FAILED_ANSWERED}");
            assert!(
                session.provider.user_prompts().is_empty(),
                "{STOP_FAILED_ANSWERED}"
            );
        });
    }

    const ANSWERED_ONCE: &str =
        "each prompt a failed plan-start stop took must be answered with why, once";

    #[derive(Debug)]
    enum Taken {
        Batch,
        Interrupt,
    }

    /// The failed stop's start took every prompt it answers: two batched prompts in plan, or
    /// one sent to interrupt. Each hears why once, and no run starts.
    #[test_case(Taken::Batch ; "batch")]
    #[test_case(Taken::Interrupt ; "interrupt")]
    fn a_failed_plan_start_stop_answers_each_taken_prompt_once(taken: Taken) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_child, _, _) = background_child(tasks, OUTLIVED_CHILD).await;
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            handle.work_stop.latch.latch(true);

            let held = tasks.hold_stops().await;
            let sent = match taken {
                Taken::Batch => {
                    let sender = handle.queue.sender();
                    let controller = ControllerId::generate();
                    sender.set_delivery(QueueDelivery::TogetherNextTurn);
                    sender.hold_dispatch(controller, true);
                    let sent = [PROMPT, SECOND_PROMPT]
                        .map(|text| handle.queue.prompt(prompt(text)).unwrap())
                        .to_vec();
                    sender.hold_dispatch(controller, false);
                    sent
                }
                Taken::Interrupt => match submit_interrupt(&handle, PROMPT) {
                    QueueOutcome::Started { id, .. } | QueueOutcome::Replaced { id, .. } => {
                        vec![id]
                    }
                    QueueOutcome::Queued(receipt) | QueueOutcome::Steered(receipt) => {
                        vec![receipt.id]
                    }
                    QueueOutcome::Refused(refusal) => panic!("{ANSWERED_ONCE}: {refusal:?}"),
                },
            };
            within(ANSWERED_ONCE, async {
                while !tasks.stopping() {
                    future::yield_now().await;
                }
            })
            .await;
            tasks.fail_for_test(BACKGROUND_FAILED_DURING_STOP);
            drop(held);
            let mut answers = Vec::new();
            within(ANSWERED_ONCE, async {
                while answers.len() < sent.len() {
                    let envelope = handle.event_rx.recv_async().await.unwrap();
                    match envelope.event {
                        AgentEvent::QueueItemRemoved { id, failure, .. } if sent.contains(&id) => {
                            answers.push((id, failure.is_some()));
                        }
                        AgentEvent::Done { .. } if envelope.subagent.is_none() => {
                            panic!("{ANSWERED_ONCE}")
                        }
                        _ => {}
                    }
                }
            })
            .await;
            within(ANSWERED_ONCE, loop_rested(&handle)).await;
            while let Ok(envelope) = handle.event_rx.try_recv() {
                if let AgentEvent::QueueItemRemoved { id, failure, .. } = envelope.event
                    && sent.contains(&id)
                {
                    answers.push((id, failure.is_some()));
                }
            }
            let queued = handle.queue.sender().len();
            shutdown_interactive(handle).await;

            assert_eq!(
                answers,
                sent.iter().map(|id| (*id, true)).collect::<Vec<_>>(),
                "{ANSWERED_ONCE}"
            );
            assert_eq!(queued, 0, "{ANSWERED_ONCE}");
            assert!(
                session.provider.user_prompts().is_empty(),
                "{ANSWERED_ONCE}"
            );
        });
    }

    const FAILED_RUNTIME_HELD: &str =
        "a runtime that failed can never finish its work, so a plan prompt must not wait for it";

    const BACKGROUND_FAILED: &str = "the background runtime failed";

    /// The background fails with its child still running: the prompt in plan starts at once,
    /// and the failed background ends its run, as it ends every run.
    #[test]
    fn a_failed_runtime_never_holds_a_plan_prompt() {
        const CHILD: &str = "stranded-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (_child, _, _) = background_child(tasks, CHILD).await;
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            let pending = handle.mode_route.plan_pending();
            tasks.fail_for_test(BACKGROUND_FAILED);

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(FAILED_RUNTIME_HELD, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.unwrap();
                    if envelope.subagent.is_none()
                        && matches!(
                            envelope.event,
                            AgentEvent::Error { .. } | AgentEvent::Done { .. }
                        )
                    {
                        break;
                    }
                }
            })
            .await;
            let after = (
                handle.shares.execution_mode.load().is_planning(),
                handle.queue.sender().len(),
            );
            let _ = handle.interrupt().await;
            shutdown_interactive(handle).await;

            assert!(pending, "{FAILED_RUNTIME_HELD}");
            assert_eq!(after, (true, 0), "{FAILED_RUNTIME_HELD}");
        });
    }

    const LATCH_KEPT: &str =
        "a plan prompt after a failed stop stops the work again and lifts the latch";

    /// A stop that failed on a failed background latched the session while the switch into plan
    /// waited on a workflow. The plan prompt's start leaves the background out, stops the
    /// workflow, lifts the latch and puts plan in force; the failed background then ends the run,
    /// as it ends every run.
    #[test]
    fn a_failed_latch_is_cleared_by_the_next_plan_prompt() {
        smol::block_on(async {
            let session = WorkflowSession::new(true);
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
            let background = handle.background.as_ref().unwrap();
            background.fail_for_test(BACKGROUND_FAILED);
            handle.stop_work().unwrap();
            let latched = within(LATCH_KEPT, async {
                loop {
                    if let Some(refusal) = handle.work_stop.latch.refusal() {
                        break refusal;
                    }
                    future::yield_now().await;
                }
            })
            .await;

            handle.queue.prompt(prompt(PROMPT)).unwrap();
            within(LATCH_KEPT, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.unwrap();
                    if envelope.subagent.is_none()
                        && matches!(
                            envelope.event,
                            AgentEvent::Error { .. } | AgentEvent::Done { .. }
                        )
                    {
                        break;
                    }
                }
            })
            .await;
            let after = (
                handle.work_stop.latch.refusal(),
                workflow.active_count(),
                handle.shares.execution_mode.load().is_planning(),
            );
            let _ = handle.interrupt().await;
            shutdown_interactive(handle).await;

            assert_eq!(latched, STOP_FAILED_REFUSAL, "{LATCH_KEPT}");
            assert_eq!(after, (None, 0, true), "{LATCH_KEPT}");
        });
    }

    const PLAN_NEVER_ADOPTED: &str =
        "a pending switch into plan must be adopted once nothing holds it, and saved";

    const LATCH_HOLDS_PLAN: &str =
        "a failed stop holds a switch into plan until a plan prompt or an interrupt stops the work";

    const REPORT_LEFT_BUILD: &str =
        "a report run in a pending switch runs in build with the earlier permission mode";

    /// The permission mode a selection's adoption applies, which nothing announces before.
    async fn permission_applied(events: &NativeSubscription) -> PermissionMode {
        loop {
            if let AgentEvent::SessionState(change) =
                events.recv_async().await.expect(EVENTS_CLOSED).event
                && let SessionStateChange::PermissionMode { mode } = *change
            {
                return mode;
            }
        }
    }

    /// Whether the last request the provider got was told it plans: its latest mode marker is
    /// plan's. A session that never left build carries no marker.
    fn last_request_plans(session: &WorkflowSession) -> bool {
        let requests = session.provider.requests.lock().unwrap();
        requests
            .last()
            .unwrap()
            .iter()
            .rev()
            .filter_map(Message::first_text_content)
            .find(|text| {
                text.contains(crate::prompt::PLAN_MODE_MARKER)
                    || text.contains(crate::prompt::BUILD_MODE_MARKER)
            })
            .is_some_and(|text| text.contains(crate::prompt::PLAN_MODE_MARKER))
    }

    fn hold_wakes(store: &mut SessionStore) {
        let mut held = WakeSuppression::default();
        held.suppress(WAKES_SUPPRESSED_STOP_REQUESTED);
        held.save(&mut store.session.meta);
    }

    /// Wakes stay held, so the child's report starts no run: the switch is adopted while the
    /// session idles, with its permission mode, and saved.
    #[test]
    fn a_pending_switch_is_adopted_and_saved_once_the_work_settles() {
        const CHILD: &str = "settling-child";
        smol::block_on(async {
            let session = WorkflowSession {
                seed_store: Some(hold_wakes),
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (child, _, _) = background_child(tasks, CHILD).await;
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE_NAME));
            handle
                .set_mode(plan.clone(), PermissionMode::Ask)
                .await
                .unwrap();
            let held = !handle.shares.execution_mode.load().is_planning();

            child.send(text_answer()).unwrap();
            let applied = within(PLAN_NEVER_ADOPTED, permission_applied(&handle.event_rx)).await;
            within(PLAN_NEVER_ADOPTED, loop_rested(&handle)).await;
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            let in_force = handle.shares.execution_mode.load_full();
            shutdown_interactive(handle).await;

            assert!(held, "{PLAN_NEVER_ADOPTED}");
            assert_eq!(
                (applied, &*in_force),
                (PermissionMode::Ask, &plan),
                "{PLAN_NEVER_ADOPTED}"
            );
            assert_eq!(
                (meta.execution_mode, meta.permission_mode),
                (Some(StoredMode::Plan), Some(PermissionMode::Ask)),
                "{PLAN_NEVER_ADOPTED}"
            );
            assert!(
                session.provider.user_prompts().is_empty(),
                "{PLAN_NEVER_ADOPTED}"
            );
        });
    }

    const PENDING_SWITCH_UNRESOLVED: &str = "a pending switch into plan must end as its resolution says: a plan prompt starts in plan once the work finishes, a stop prompt stops the work first, and a switch back leaves the work and runs in build";

    #[derive(Debug)]
    enum Resolution {
        PlanPromptStart,
        StopChoice,
        SwitchBack,
    }

    /// Wakes stay held, so the child's report starts no run of its own. Each case answers
    /// `(plans, last request plans, work still running)`.
    #[test_case(Resolution::PlanPromptStart => (true, true, 0) ; "plan_prompt_start")]
    #[test_case(Resolution::StopChoice => (true, true, 0) ; "stop_choice")]
    #[test_case(Resolution::SwitchBack => (false, false, 1) ; "switch_back")]
    fn a_pending_switch_resolves(resolution: Resolution) -> (bool, bool, usize) {
        const CHILD: &str = "pending-child";
        smol::block_on(async {
            let session = WorkflowSession {
                seed_store: Some(hold_wakes),
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (child, _, _) = background_child(tasks, CHILD).await;
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            match resolution {
                Resolution::PlanPromptStart => {
                    handle.queue.prompt(prompt(PROMPT)).unwrap();
                    child.send(text_answer()).unwrap();
                }
                Resolution::StopChoice => {
                    submit_plan_stop(&handle, PROMPT);
                }
                Resolution::SwitchBack => {
                    handle
                        .set_mode(AgentMode::Build, PermissionMode::Ask)
                        .await
                        .unwrap();
                    handle.queue.prompt(prompt(PROMPT)).unwrap();
                }
            }
            within(PENDING_SWITCH_UNRESOLVED, wait_for_turn(&handle.event_rx)).await;
            let resolved = (
                handle.shares.execution_mode.load().is_planning(),
                last_request_plans(&session),
                tasks.active_count(),
            );
            let pending = handle.mode_route.plan_pending();
            let _ = child.send(text_answer());
            shutdown_interactive(handle).await;

            assert!(!pending, "{PENDING_SWITCH_UNRESOLVED}");
            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT],
                "{PENDING_SWITCH_UNRESOLVED}"
            );
            resolved
        })
    }

    const PLAN_START_UNSETTLED: &str = "a queued plan prompt must start in plan once the work finishes, or at once over a failed stop, which its start stops again and lifts";

    /// A prompt that chose to queue waits for the child while the last stop went through, and
    /// starts at once while it failed, when its start's stop stops the child.
    #[test_case(false ; "when_work_finishes")]
    #[test_case(true ; "over_a_failed_stop")]
    fn the_plan_start_stop_runs_when_work_finishes_or_a_stop_failed(stop_failed: bool) {
        const CHILD: &str = "queued-over-child";
        smol::block_on(async {
            let session = WorkflowSession {
                seed_store: Some(hold_wakes),
                ..WorkflowSession::new(false)
            };
            let handle = session.spawn_session(false, None, true).await;
            let tasks = handle.background.as_ref().unwrap();
            let (child, _, _) = background_child(tasks, CHILD).await;
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            handle.work_stop.latch.latch(stop_failed);
            submit_plan_choice(&handle, PROMPT, PlanChoice::Queue);
            if !stop_failed {
                child.send(text_answer()).unwrap();
            }
            within(PLAN_START_UNSETTLED, wait_for_turn(&handle.event_rx)).await;
            let after = (
                handle.work_stop.latch.refusal(),
                tasks.active_count(),
                handle.shares.execution_mode.load().is_planning(),
                last_request_plans(&session),
            );
            shutdown_interactive(handle).await;

            assert_eq!(after, (None, 0, true, true), "{PLAN_START_UNSETTLED}");
            assert_eq!(
                session.provider.user_prompts(),
                [PROMPT],
                "{PLAN_START_UNSETTLED}"
            );
        });
    }

    #[test]
    fn an_idle_switch_is_saved_before_it_returns() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            let meta = StoredSession::load(session_id(), &session.state_dir)
                .unwrap()
                .meta;
            shutdown_interactive(handle).await;

            assert_eq!(
                (meta.execution_mode, meta.permission_mode),
                (Some(StoredMode::Plan), Some(PermissionMode::Ask)),
                "{PLAN_NEVER_ADOPTED}"
            );
        });
    }

    const UNOPENABLE_STATE: &str = "not-a-state-dir";

    const SAVE_FAILURE_UNTOLD: &str =
        "a mode put in force must be saved, and a save that failed told to every controller";

    /// An idle switch and a plan prompt's start each save the mode they put in force before
    /// anything runs in it, and tell every controller when the save failed, so no client
    /// believes a mode a reopened session would not come back in.
    #[test_case(false; "an_idle_switch")]
    #[test_case(true; "a_plan_prompt_start")]
    fn a_mode_put_in_force_that_could_not_be_saved_is_told_as_an_error(prompted: bool) {
        const CHILD: &str = "stopped-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE_NAME));
            let _child = if prompted {
                let tasks = handle.background.as_ref().unwrap();
                let child = background_child(tasks, CHILD).await;
                handle
                    .set_mode(plan.clone(), PermissionMode::Ask)
                    .await
                    .unwrap();
                Some(child)
            } else {
                None
            };
            let unopenable = session._temp.path().join(UNOPENABLE_STATE);
            fs::write(&unopenable, PROMPT).unwrap();
            let store = handle.store.upgrade().unwrap();
            let state = {
                let mut held = store.lock().await;
                let record = held.as_mut().unwrap();
                record.database = None;
                mem::replace(&mut record.dir, StateDir::from_path(unopenable))
            };

            if prompted {
                submit_plan_stop(&handle, PROMPT);
            } else {
                handle.set_mode(plan, PermissionMode::Ask).await.unwrap();
            }
            let error = within(SAVE_FAILURE_UNTOLD, async {
                loop {
                    let envelope = handle.event_rx.recv_async().await.expect(EVENTS_CLOSED);
                    if let AgentEvent::Error { message } = envelope.event
                        && envelope.run_id == HOST_EVENT_RUN_ID
                    {
                        break message;
                    }
                }
            })
            .await;
            store.lock().await.as_mut().unwrap().dir = state;
            drop(store);
            let _ = handle.interrupt().await;
            shutdown_interactive(handle).await;

            assert!(
                error.starts_with(PERSIST_FAILED),
                "{SAVE_FAILURE_UNTOLD}: {error}"
            );
        });
    }

    #[test]
    fn a_report_run_in_a_pending_switch_runs_in_build_with_the_earlier_permission_mode() {
        const CHILD: &str = "reporting-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            session.started.drain();
            let tasks = handle.background.as_ref().unwrap();
            let (child, _, _) = background_child(tasks, CHILD).await;
            let permission_before = handle.permissions.mode();
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);

            child.send(text_answer()).unwrap();
            within(REPORT_LEFT_BUILD, session.started.recv_async())
                .await
                .unwrap();
            let during = (
                handle.permissions.mode(),
                handle.shares.execution_mode.load().is_planning(),
            );
            responses.send(text_answer()).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let report_run = handle.run_rx.try_iter().last().unwrap();
            let applied = within(REPORT_LEFT_BUILD, permission_applied(&handle.event_rx)).await;
            let planned = last_request_plans(&session);
            shutdown_interactive(handle).await;

            assert!(report_run.automatic, "{REPORT_LEFT_BUILD}");
            assert_eq!(
                (during, planned),
                ((permission_before, false), false),
                "{REPORT_LEFT_BUILD}"
            );
            assert_eq!(applied, PermissionMode::Ask, "{REPORT_LEFT_BUILD}");
        });
    }

    const IN_FORCE_UNTOLD: &str = "a waiting switch into plan tells every controller the mode \
                                   still in force until plan is adopted";

    /// What ends a switch into plan that the session's work holds.
    enum Wait {
        Idle,
        WorkFinishes,
        PlanPrompt,
        SwitchBack,
    }

    /// An idle switch puts plan in force at once, so its selection names no mode in force. A
    /// held one names build until plan is adopted as the work finishes, until a plan prompt's
    /// start stops the work that a failed stop left, or until a switch back to build.
    #[test_case(Wait::Idle, None; "idle")]
    #[test_case(Wait::WorkFinishes, Some(true); "until_its_work_finishes")]
    #[test_case(Wait::PlanPrompt, Some(true); "until_a_plan_prompt_stops_the_work")]
    #[test_case(Wait::SwitchBack, Some(false); "until_a_switch_back_to_build")]
    fn a_selection_of_plan_names_the_mode_in_force_until_plan_is_adopted(
        wait: Wait,
        cleared_planning: Option<bool>,
    ) {
        const CHILD: &str = "in-force-child";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let events = handle.events.subscribe();
            let child = match &handle.background {
                Some(tasks) if matches!(wait, Wait::WorkFinishes | Wait::SwitchBack) => {
                    Some(background_child(tasks, CHILD).await.0)
                }
                _ => None,
            };
            if matches!(wait, Wait::PlanPrompt) {
                handle.work_stop.latch.settle_for_test(false);
            }
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            let told = within(IN_FORCE_UNTOLD, next_selection(&events))
                .await
                .in_force;
            match wait {
                Wait::Idle => {}
                Wait::WorkFinishes => child.unwrap().send(text_answer()).unwrap(),
                Wait::PlanPrompt => {
                    handle.queue.prompt(prompt(PROMPT)).unwrap();
                }
                Wait::SwitchBack => handle
                    .set_mode(AgentMode::Build, PermissionMode::Ask)
                    .await
                    .unwrap(),
            }
            let cleared = match wait {
                Wait::Idle => None,
                _ => Some(within(IN_FORCE_UNTOLD, next_selection(&events)).await),
            };
            shutdown_interactive(handle).await;

            assert_eq!(
                told,
                cleared_planning.map(|_| SelectedMode::Build),
                "{IN_FORCE_UNTOLD}"
            );
            assert_eq!(
                cleared.map(|cleared| (
                    cleared.in_force,
                    cleared.mode.map(|mode| AgentMode::from(mode).is_planning())
                )),
                cleared_planning.map(|planning| (None, Some(planning))),
                "{IN_FORCE_UNTOLD}"
            );
        });
    }

    /// With nothing finishing, a failed stop still holds the switch, so it is never adopted
    /// past the latch. A plan prompt's start or an SDK interrupt stops the work, which lifts the
    /// latch and puts plan in force.
    #[test_case(true; "a_plan_prompt")]
    #[test_case(false; "an_interrupt")]
    fn a_failed_latch_holds_a_switch_into_plan_until_a_stop_goes_through(prompted: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            handle.work_stop.latch.settle_for_test(false);
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            let held = !handle.shares.execution_mode.load().is_planning();

            if prompted {
                handle.queue.prompt(prompt(PROMPT)).unwrap();
                wait_for_turn(&handle.event_rx).await;
            } else {
                handle.interrupt().await.unwrap();
                within(LATCH_HOLDS_PLAN, permission_applied(&handle.event_rx)).await;
                within(LATCH_HOLDS_PLAN, loop_rested(&handle)).await;
            }
            let after = (
                handle.work_stop.latch.refusal(),
                handle.shares.execution_mode.load().is_planning(),
            );
            shutdown_interactive(handle).await;

            assert!(held, "{LATCH_HOLDS_PLAN}");
            assert_eq!(after, (None, true), "{LATCH_HOLDS_PLAN}");
            assert_eq!(
                session.provider.user_prompts().len(),
                usize::from(prompted),
                "{LATCH_HOLDS_PLAN}"
            );
        });
    }

    const PROMPT_LOST_ITS_MODE: &str =
        "a prompt queued in build before a switch into plan runs in build, then plan takes over";

    #[test]
    fn select_does_not_adopt_plan_while_a_build_prompt_waits_in_a_held_queue() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let controller = ControllerId::generate();
            handle.queue.sender().hold_dispatch(controller, true);
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            let held = !handle.shares.execution_mode.load().is_planning();

            handle.queue.sender().hold_dispatch(controller, false);
            wait_for_turn(&handle.event_rx).await;
            handle.queue.prompt(prompt(SECOND_PROMPT)).unwrap();
            wait_for_turn(&handle.event_rx).await;
            let planned: Vec<bool> = (session.provider.requests.lock().unwrap().iter())
                .map(|request| {
                    request
                        .iter()
                        .filter_map(Message::first_text_content)
                        .any(|text| text.contains(crate::prompt::PLAN_MODE_MARKER))
                })
                .collect();
            shutdown_interactive(handle).await;

            assert!(held, "{PROMPT_LOST_ITS_MODE}");
            assert_eq!(planned, [false, true], "{PROMPT_LOST_ITS_MODE}");
        });
    }

    const CONTROLS_CALLED_OFF: &str =
        "a selection that keeps the mode must leave task controls valid";

    #[test_case(false; "build")]
    #[test_case(true; "plan")]
    fn a_select_that_keeps_the_mode_keeps_task_controls_valid(planned: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let mode = if planned {
                AgentMode::Plan(session.project.join(PLAN_FILE_NAME))
            } else {
                AgentMode::Build
            };
            handle
                .set_mode(mode.clone(), PermissionMode::Ask)
                .await
                .unwrap();
            let epoch = handle.cancels.epoch();

            handle.set_mode(mode, PermissionMode::Yolo).await.unwrap();

            let kept = handle.cancels.epoch();
            shutdown_interactive(handle).await;
            assert_eq!(kept, epoch, "{CONTROLS_CALLED_OFF}");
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

    /// A session that answers side questions refuses one as being removed while it leaves for
    /// a removal.
    #[test]
    fn a_session_leaving_for_a_removal_refuses_a_side_question() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let (agreed, _order) = vacate_async(&handle).await;
            let (reply, response) = ControlReply::channel();

            handle
                .request(
                    SessionCommand::Aside(AsideRequest::Start {
                        task_id: None,
                        prompt: AsidePrompt::Question(ASIDE_QUESTION.into()),
                        controller: None,
                        reply,
                    })
                    .into(),
                )
                .unwrap();

            assert!(agreed.is_ok(), "{agreed:?}");
            assert!(matches!(
                response.try_recv().expect(NO_CONTROL_REPLY),
                Err(ControlError::BeingRemoved)
            ));
        });
    }

    #[derive(Clone, Copy)]
    enum ForkAt {
        Whole,
        BeforeLastPrompt,
        FirstReply,
    }

    /// D7 flipped the runtime's refusal: a spawned session forks itself,
    /// whole, before a prompt or through a reply, numbering its title as the
    /// TUI does and keeping its permission mode.
    #[test_case(ForkAt::Whole; "whole")]
    #[test_case(ForkAt::BeforeLastPrompt; "before_the_last_prompt")]
    #[test_case(ForkAt::FirstReply; "through_the_first_reply")]
    fn session_control_forks_the_stored_conversation(at: ForkAt) {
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
            let saved = {
                let _turn = handle.mode_route.turn.lock().await;
                crate::load_stored_session(session_id(), &session.state_dir).unwrap()
            };
            let first_reply = saved
                .messages()
                .iter()
                .find(|item| matches!(item.kind, HistoryItemKind::AssistantText { .. }))
                .unwrap()
                .group_id;
            let fork = |at| {
                let (reply, response) = ControlReply::channel();
                handle
                    .request(
                        SessionCommand::Fork {
                            at,
                            into: None,
                            reply,
                        }
                        .into(),
                    )
                    .unwrap();
                response
            };
            let anchor = match at {
                ForkAt::Whole => None,
                ForkAt::BeforeLastPrompt => Some(HistoryAnchor::Prompt {
                    message: last_prompt(saved.messages()).unwrap(),
                }),
                ForkAt::FirstReply => Some(HistoryAnchor::Reply {
                    message: first_reply,
                }),
            };

            let forked = within(NO_CONTROL_REPLY, fork(anchor).recv_async())
                .await
                .unwrap()
                .unwrap();
            let unknown = MessageId::generate();
            let refused = within(
                NO_CONTROL_REPLY,
                fork(Some(HistoryAnchor::Prompt { message: unknown })).recv_async(),
            )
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
            let (expected, draft) = match at {
                ForkAt::Whole => (vec![PROMPT, LATER], None),
                ForkAt::BeforeLastPrompt => (vec![PROMPT], Some(LATER)),
                ForkAt::FirstReply => (vec![PROMPT], None),
            };
            assert_eq!(prompts, expected);
            assert_eq!(
                forked.draft.as_ref().map(|draft| draft.text.as_str()),
                draft
            );
            assert!(matches!(
                refused,
                Err(ControlError::Rewind(RewindError::UnknownPrompt(id))) if id == unknown
            ));
        });
    }

    const FORK_ASKED_NO_SAVE: &str = "the fork never asked the writer for a save";

    const RECORD_HELD: &str = "a fork must not hold the record while it waits on the writer";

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

    #[test]
    fn a_fork_never_holds_the_record_while_the_writer_stalls() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn(false).await;
            let paused = handle.writer.upgrade().unwrap().pause();
            let (reply, forking) = ControlReply::channel();
            handle
                .request(
                    SessionCommand::Fork {
                        at: None,
                        into: None,
                        reply,
                    }
                    .into(),
                )
                .unwrap();

            within(FORK_ASKED_NO_SAVE, paused.passes().recv_async())
                .await
                .unwrap();
            drop(within(RECORD_HELD, handle.store.upgrade().unwrap().lock()).await);
            drop(paused);
            let forked = within(NO_CONTROL_REPLY, forking.recv_async())
                .await
                .unwrap();
            shutdown_interactive(handle).await;

            assert!(forked.is_ok(), "{RECORD_HELD}");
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

    const CHOSEN_LEVEL: &str = "high";

    const LEVEL_NOT_RESTORED: &str = "a picked model must come back on the level chosen for it";

    const FITTED_LEVEL_LOST: &str =
        "a model without a level of its own must keep the one the session runs on";

    const LEVEL_NOT_REMEMBERED: &str = "a chosen level must be remembered for its model alone";

    const COMMIT_REMEMBERED: &str = "a selection a client already chose must record nothing";

    const PICK_STALLED: &str = "a pick must answer while the state database is busy";

    const PICK_DEADLINE: Duration = Duration::from_secs(5);

    const RUN_SWITCHED: &str =
        "a run under way must finish on its model when the mode waits for it";

    fn thinking_model(spec: &str) -> Model {
        Model {
            thinking_override: Some(ThinkingSupport::Yes),
            ..Model::from_spec(spec).unwrap()
        }
    }

    fn chosen_level() -> StoredThinking {
        StoredThinking::Effort {
            level: CHOSEN_LEVEL.into(),
        }
    }

    /// Moves the session's preferences into a state dir of their own, which the session's
    /// writer never holds open, so a test can hold its database alone.
    fn own_prefs(handle: &mut InteractiveHandle) -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(temp.path(), Permissions::from_mode(PRIVATE_DIRECTORY_MODE))
            .unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        handle.choices.prefs = SelectionPrefs::shared(&dir);
        (temp, dir)
    }

    /// Holds the state database until `released` sends or [`PICK_DEADLINE`] passes; the
    /// watchdog answers whether the deadline passed first.
    fn hold_state(dir: &StateDir) -> (flume::Sender<()>, std::thread::JoinHandle<bool>) {
        let holder = caudra_storage::state::hold_alone(dir).unwrap();
        let (released, release) = flume::bounded(1);
        let watchdog = std::thread::spawn(move || {
            let stalled = release.recv_timeout(PICK_DEADLINE).is_err();
            drop(holder);
            stalled
        });
        (released, watchdog)
    }

    #[test]
    fn a_picked_model_restores_the_level_chosen_for_it() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            caudra_storage::thinking::persist(&session.state_dir, PICKED_SPEC, &chosen_level());
            let handle = session.spawn(false).await;
            let events = handle.events.subscribe();

            let selected = handle.set_model(thinking_model(PICKED_SPEC)).await.unwrap();

            assert_eq!(
                selected.thinking.to_string(),
                CHOSEN_LEVEL,
                "{LEVEL_NOT_RESTORED}"
            );
            assert_eq!(
                next_selection(&events).await.thinking.as_deref(),
                Some(CHOSEN_LEVEL),
                "{LEVEL_NOT_RESTORED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_model_without_a_chosen_level_keeps_the_fitted_one() {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn(false).await;
            let thinking = handle.select_thinking(CHOSEN_LEVEL).unwrap();

            let selected = handle.set_model(thinking_model(PICKED_SPEC)).await.unwrap();

            assert_eq!(selected.thinking, thinking, "{FITTED_LEVEL_LOST}");
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_chosen_level_is_remembered_for_its_model() {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            let handle = session.spawn(false).await;
            handle.set_model(thinking_model(PICKED_SPEC)).await.unwrap();

            handle.select_thinking(CHOSEN_LEVEL).unwrap();

            caudra_storage::prefs::flushed().recv_async().await.unwrap();
            assert_eq!(
                [PICKED_SPEC, MODEL_SPEC]
                    .map(|spec| caudra_storage::thinking::read(&session.state_dir, spec)),
                [Some(chosen_level()), None],
                "{LEVEL_NOT_REMEMBERED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_runtime_pick_never_waits_on_the_state_database() {
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.model.thinking_override = Some(ThinkingSupport::Yes);
            plan_ready(&session);
            let mut handle = session.spawn(false).await;
            let (_prefs_temp, prefs_dir) = own_prefs(&mut handle);
            let (picked, watchdog) = hold_state(&prefs_dir);
            SelectionPrefs::shared(&prefs_dir).select_model(StoredMode::Plan, MODEL_SPEC);

            command(&handle, |reply| SessionCommand::SetThinking {
                thinking: CHOSEN_LEVEL.into(),
                reply,
            })
            .await
            .unwrap();
            command(&handle, |reply| SessionCommand::SetModel {
                spec: PICKED_SPEC.into(),
                reply,
            })
            .await
            .unwrap();
            let ModeSelected { model, .. } = command(&handle, |reply| SessionCommand::SetMode {
                mode: StoredMode::Plan,
                plan: None,
                model: ModeModel::Remembered,
                reply,
            })
            .await
            .unwrap();
            let _ = picked.send(());

            assert!(!watchdog.join().unwrap(), "{PICK_STALLED}");
            assert_eq!(model.model.spec(), MODEL_SPEC, "{MODE_MODEL_NOT_TAKEN}");
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_level_an_app_chose_is_what_the_runtime_restores() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let mut handle = session.spawn(false).await;
            let (_prefs_temp, prefs_dir) = own_prefs(&mut handle);
            let (picked, watchdog) = hold_state(&prefs_dir);
            SelectionPrefs::shared(&prefs_dir).remember_thinking(PICKED_SPEC, chosen_level());

            let selected = handle.set_model(thinking_model(PICKED_SPEC)).await.unwrap();

            let _ = picked.send(());
            assert!(!watchdog.join().unwrap(), "{PICK_STALLED}");
            assert_eq!(
                selected.thinking.to_string(),
                CHOSEN_LEVEL,
                "{LEVEL_NOT_RESTORED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[test]
    fn a_committed_selection_remembers_nothing() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;

            command(&handle, |reply| SessionCommand::CommitSelection {
                selection: Box::new(SessionModel {
                    model: thinking_model(PICKED_SPEC),
                    thinking: chosen_level().into(),
                    fast: false,
                }),
                reply,
            })
            .await
            .unwrap();

            let prefs = SelectionPrefs::shared(&session.state_dir);
            assert_eq!(
                (
                    prefs.thinking(PICKED_SPEC),
                    prefs.remembered_model(StoredMode::Build),
                    prefs.recents()
                ),
                (None, None, Vec::new()),
                "{COMMIT_REMEMBERED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_mode_switch_during_a_run_brings_its_model_when_the_run_ends() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            plan_ready(&session);
            caudra_storage::model::persist_model(&session.state_dir, StoredMode::Plan, PICKED_SPEC);
            let (respond, responses) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(responses);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();

            select_plan(&handle).await;
            assert!(
                !handle.cancels.control().live.is_pending(),
                "{RUN_SWITCHED}"
            );
            respond.send(text_answer()).unwrap();
            assert_eq!(run_ended(&handle.event_rx).await, DoneReason::EndTurn);
            assert_eq!(
                handle.session_model().model.spec(),
                PICKED_SPEC,
                "{MODE_MODEL_NOT_TAKEN}"
            );
            assert_eq!(
                *session.provider.models.lock().unwrap(),
                [Model::from_spec(MODEL_SPEC).unwrap().id],
                "{RUN_SWITCHED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    const STATE_FOLLOWED: &str = "each controller must see every change another one made, once, and an attach must start from them";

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

    #[test_case(true; "interrupt_then_explicit_resume")]
    #[test_case(false; "plan_mode_then_explicit_start")]
    fn explicit_workflow_controls_rearm_without_model_requests_rearming(resume: bool) {
        const PLAN_FILE: &str = "plan.md";
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let (answers, answered) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(answered);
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
                assert_eq!(workflow.active_count(), 1, "{A_SWITCH_STOPS_NOTHING}");
                submit_plan_stop(&handle, PROMPT);
                session.started.recv_async().await.unwrap();
                assert_eq!(workflow.active_count(), 0, "{A_PLAN_PROMPT_STOPS_THE_WORK}");
                handle.interrupt().await.unwrap();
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
            let worker = |messages: &Vec<Message>| {
                messages.first().and_then(Message::first_text_content) == Some(WORKER_PROMPT)
            };
            // The stopped run's notice may wake the main agent first, and its turn has to end
            // before the restarted worker asks the model.
            let restarted = loop {
                session.started.recv_async().await.unwrap();
                let workers: Vec<_> = (session.provider.requests.lock().unwrap().iter())
                    .filter(|messages| worker(messages))
                    .cloned()
                    .collect();
                if let [_, .., restarted] = workers.as_slice() {
                    break restarted.clone();
                }
                answers.send(text_answer()).unwrap();
            };
            assert_eq!(workflow.active_count(), 1);
            if !resume {
                assert!(
                    restarted
                        .iter()
                        .filter_map(Message::first_text_content)
                        .any(|text| text.contains(crate::prompt::TASK_PLAN_CONTRACT))
                );
            }
            // Whatever asks from now on is answered at once, and one answer each goes to the
            // restarted worker and to a main-agent wake that already asked.
            *session.provider.responses.lock().unwrap() = None;
            for _ in 0..WAITING_REQUESTS {
                answers.send(text_answer()).unwrap();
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

    #[test_case(true ; "named")]
    #[test_case(false ; "the_last_one")]
    fn a_rewind_leaves_the_prompt_and_what_followed_out_of_the_next_turn(named: bool) {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn(false).await;
            let rewound = MessageId::generate();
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
            let message = MessageId::generate();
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
            let RestoreOutcome::Rewound(before) = result.outcome else {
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
            let unknown = MessageId::generate();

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

    const GUIDE: &str = "guide";

    const GUIDANCE: &str = "check the parser first";

    const PAUSED_BY_INTERRUPT: &str = "an interrupt must pause the session's automations";

    const PROMPT_UNPAUSES: &str =
        "a prompt must clear the latch, and armed must fire with reason unpaused";

    const PAUSED_BY_SDK_REQUEST: &str =
        "an SDK pause request must hold the session's automations as the SDK's";

    const RUN_GOES_ON: &str = "an SDK pause request must let the run in progress reach its answer";

    const NOTHING_AFTER_EOF: &str = "no automation run may start after EOF";

    const CLI_ARMS_FIRST_START: &str =
        "only the first start may arm the command line's automations; a cd re-arms the profile's";

    const GUIDE_QUEUED: &str = "the guide item must wait in the outbox";

    const GUIDE_HELD: &str = "a guide item must not join a run while a prompt waits";

    const GUIDE_AFTER_PROMPT: &str = "a guide item must join the waiting prompt's run after it";

    const COMPLETION_CARRIED: &str =
        "a completion must wake a session nobody prompted, and ride with no later run";

    fn guide_body() -> String {
        format!(r#"await message("{GUIDANCE}", {{ delivery: "guide" }});"#)
    }

    fn position_of(request: &[Message], text: &str) -> Option<usize> {
        request.iter().position(|message| {
            message
                .first_text_content()
                .is_some_and(|content| content.contains(text))
        })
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
                Some(
                    defer_goal_check_past_an_empty_pick(&session, &handle, &responses, CHILD).await,
                )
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

    #[cfg(unix)]
    const PLAN_READY: &str = "The plan is written. Shall I implement it?";

    #[cfg(unix)]
    const IMPLEMENT_VERDICT: &str = r#"{"action":"implement","reason":"the plan covers it"}"#;

    const ANNOUNCED_ONCE: &str = "an engagement must be announced once, and its end once";

    const INTERRUPT_ENDS: &str = "an interrupt must end autopilot as the interrupt's stop";

    #[cfg(unix)]
    const IMPLEMENTED: &str =
        "the plan autopilot chose must run in build mode, opened by autopilot's implement message";

    #[cfg(unix)]
    const COUNTED_ONCE: &str = "a run autopilot starts must count one continuation";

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

    /// The run that implements the plan autopilot chose waits for the reply of the controller
    /// that decides it, and once that controller lets go, the runtime implements the plan itself.
    #[cfg(unix)]
    #[test_case(true; "the_controllers_reply_opens_the_run")]
    #[test_case(false; "a_controller_that_lets_go_leaves_the_plan_to_the_runtime")]
    fn an_implement_waits_for_the_controller_that_decides_it(replies: bool) {
        const OPENING: &str = "Implement the plan the controller captured.";
        const DECIDED: &str = "the implement run must open as the deciding controller left it";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            let controller = ControllerId::generate();
            session.tab.controller = Some(controller);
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
            let (chosen_by, planned) = run_turn(&handle.event_rx).await;
            let Some(seq) = planned.iter().find_map(|event| match event {
                AgentEvent::Autopilot(AutopilotEvent::ImplementPlan { seq }) => Some(*seq),
                _ => None,
            }) else {
                panic!("{IMPLEMENTED}: {planned:?}");
            };

            let change = if replies {
                HoldChange::Set(ControllerHold::Implement(Box::new(ClientImplement {
                    chosen_by,
                    opening: Some(Message::autopilot_observation(
                        OPENING.into(),
                        AutopilotOrigin {
                            seq,
                            kind: AutopilotMessageKind::Implement,
                        },
                    )),
                })))
            } else {
                HoldChange::Release
            };
            let applied = command(&handle, |reply| {
                SessionCommand::Queue(QueueRequest::ControllerHold {
                    controller,
                    generation: 0,
                    change,
                    reply,
                })
            })
            .await;
            within(DECIDED, wait_for_turn(&handle.event_rx)).await;

            let requests = session.provider.requests.lock().unwrap().clone();
            let opened_with = |text: &str| {
                requests.last().expect(DECIDED).iter().any(|message| {
                    message.autopilot_event
                        == Some(AutopilotOrigin {
                            seq,
                            kind: AutopilotMessageKind::Implement,
                        })
                        && message.user_text().is_some_and(|user| user.contains(text))
                })
            };
            assert!(matches!(applied, Ok(true)), "{DECIDED}");
            assert!(
                opened_with(if replies { OPENING } else { PLAN_TEXT }),
                "{DECIDED}"
            );
            shutdown_interactive(handle).await;
        });
    }

    /// A tab's mode selection while it plans calls off none of the runs owed since: the plan
    /// autopilot chose still runs.
    #[cfg(unix)]
    #[test]
    fn a_selection_on_a_tab_keeps_the_implement_run_its_plan_owes() {
        const IMPLEMENT_KEPT: &str = "a selection on a tab must keep the implement run owed";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            session.tab.mode_adoption = AdoptionPolicy::Deferred;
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
            handle.engage_autopilot(false);
            handle
                .set_mode(
                    AgentMode::Plan(session.project.join(PLAN_FILE)),
                    PermissionMode::Yolo,
                )
                .await
                .unwrap();
            responses.send(plan_write_response()).unwrap();

            handle.queue.prompt(prompt(PLANNING_PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();
            command(&handle, |reply| SessionCommand::SetMode {
                mode: StoredMode::Plan,
                plan: None,
                model: ModeModel::Remembered,
                reply,
            })
            .await
            .unwrap();
            for response in [
                answer_text(PLAN_READY),
                answer_text(IMPLEMENT_VERDICT),
                text_answer(),
            ] {
                responses.send(response).unwrap();
            }
            wait_for_turn(&handle.event_rx).await;
            within(IMPLEMENT_KEPT, wait_for_turn(&handle.event_rx)).await;

            let requests = session.provider.requests.lock().unwrap().clone();
            assert!(
                requests
                    .last()
                    .expect(IMPLEMENT_KEPT)
                    .iter()
                    .any(|message| {
                        message
                            .autopilot_event
                            .as_ref()
                            .is_some_and(|origin| origin.kind == AutopilotMessageKind::Implement)
                    }),
                "{IMPLEMENT_KEPT}"
            );
            shutdown_interactive(handle).await;
        });
    }

    /// The implement run a plan owes waits on its controller's reply, while the session moves to
    /// build and back into plan behind a running task. The pending switch calls the run off, so
    /// the controller letting go starts nothing.
    #[cfg(unix)]
    #[test]
    fn a_pending_switch_calls_off_owed_implement() {
        const IMPLEMENT_CALLED_OFF: &str =
            "a pending switch into plan must call off the implement run the plan owes";
        const CHILD: &str = "holding-child";
        smol::block_on(async {
            let mut session = WorkflowSession::new(false);
            let controller = ControllerId::generate();
            session.tab.controller = Some(controller);
            crate::tools::native::register(&session.registry, FeatureFlags::all()).unwrap();
            session.host_cwd = Some(session.project.clone());
            for private in [session.state_dir.persistent_path(), &session.project] {
                std::fs::set_permissions(private, Permissions::from_mode(PRIVATE_DIRECTORY_MODE))
                    .unwrap();
            }
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session
                .spawn_with(false, None, true, None, Some(autopilot_params()))
                .await;
            handle.engage_autopilot(false);
            let plan = AgentMode::Plan(session.project.join(PLAN_FILE));
            handle
                .set_mode(plan.clone(), PermissionMode::Yolo)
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
            run_turn(&handle.event_rx).await;
            let tasks = handle.background.as_ref().unwrap();
            let (child, _, _) = background_child(tasks, CHILD).await;
            handle
                .set_mode(AgentMode::Build, PermissionMode::Yolo)
                .await
                .unwrap();
            handle.set_mode(plan, PermissionMode::Yolo).await.unwrap();
            let requests_before = session.provider.requests.lock().unwrap().len();

            command(&handle, |reply| {
                SessionCommand::Queue(QueueRequest::ControllerHold {
                    controller,
                    generation: 0,
                    change: HoldChange::Release,
                    reply,
                })
            })
            .await
            .unwrap();
            within(IMPLEMENT_CALLED_OFF, loop_rested(&handle)).await;
            let requests_after = session.provider.requests.lock().unwrap().len();
            let held = !handle.shares.execution_mode.load().is_planning();
            child.send(text_answer()).unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(requests_after, requests_before, "{IMPLEMENT_CALLED_OFF}");
            assert!(held, "{IMPLEMENT_CALLED_OFF}");
        });
    }

    /// The check-in a goal owes waits on a running task while the session switches into plan.
    /// The switch waits on the same task and calls the check-in off, so the task's end starts
    /// no run and only puts plan in force.
    #[cfg(unix)]
    #[test]
    fn a_pending_switch_calls_off_owed_checkin() {
        const CHECKIN_CALLED_OFF: &str =
            "a pending switch into plan must call off the check-in a goal owes";
        const CHILD: &str = "deferring-child";
        smol::block_on(async {
            let session = AutomatedSession::new();
            std::fs::set_permissions(
                session.session.state_dir.persistent_path(),
                Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
            )
            .unwrap();
            session.script(COURIER, &[ARMED_TRIGGER], &[], &message_body());
            let (responses, rx) = flume::unbounded();
            *session.session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(AutomationsConfig::default()).await;
            let tasks = handle.background.as_ref().expect(NO_RUNTIME);
            let _child =
                defer_goal_check_past_an_empty_pick(&session, &handle, &responses, CHILD).await;

            handle
                .set_mode(
                    AgentMode::Plan(session.session.project.join(PLAN_FILE_NAME)),
                    PermissionMode::Ask,
                )
                .await
                .unwrap();
            let held = !handle.shares.execution_mode.load().is_planning();
            responses.send(goal_met()).unwrap();
            tasks.stop().await.unwrap();
            within(CHECKIN_CALLED_OFF, loop_rested(&handle)).await;
            let started = handle.run_rx.drain().count();
            let planning = handle.shares.execution_mode.load().is_planning();
            eof(handle).await;

            assert!(held && planning, "{CHECKIN_CALLED_OFF}");
            assert_eq!(started, 0, "{CHECKIN_CALLED_OFF}");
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

    const ADOPTED: &str = "a settled selection must reach the /btw prefix without a turn";

    const COMPACTED_UNANNOUNCED: &str =
        "a compaction with no message behind it ends without queue events";

    const REARMED: &str = "only a prompt with something typed in it rearms background work";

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

    const LATCH_REFUSED: &str =
        "while its last stop failed, a run fails as session_stop and nothing settled is adopted";

    const SAVED_GOAL_LIMIT: u32 = 7;

    const SAVE_ASKED_NO_PASS: &str = "the save never asked the writer for a pass";

    const SAVE_HELD_RECORD: &str = "a save must not hold the record while it waits on the writer";

    const CONTROLLER_PICK_LOST: &str =
        "a session whose client commits its picks reopens on a controller's later pick";

    /// Every save keeps the pick the session's client committed last, so a controller's pick
    /// after it must replace it there, or the session reopens on the client's.
    #[test_case(ControllerPick::Model ; "model")]
    #[test_case(ControllerPick::Thinking ; "thinking")]
    #[test_case(ControllerPick::Fast ; "fast")]
    #[cfg_attr(unix, test_case(ControllerPick::Mode ; "a_mode_moving_the_model"))]
    fn a_controller_pick_after_the_client_pick_is_what_the_session_reopens_on(
        pick: ControllerPick,
    ) {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            #[cfg(unix)]
            if matches!(pick, ControllerPick::Mode) {
                plan_ready(&session);
                caudra_storage::model::persist_model(
                    &session.state_dir,
                    StoredMode::Plan,
                    LATER_PICKED_MODEL_SPEC,
                );
            }
            let handle = session.spawn(false).await;
            commit_pick(&handle).await.unwrap();

            let answered = controller_pick(&handle, &pick).await;
            let in_force = stored_as(handle.session_model());
            let after = stored_selection(&session);
            shutdown_interactive(handle).await;

            assert!(answered.is_ok(), "{answered:?}");
            assert_ne!(in_force, stored_as(picked_selection(PICKED_MODEL_SPEC)));
            assert_eq!(after, in_force, "{CONTROLLER_PICK_LOST}");
        });
    }

    /// A run stores the model it ran on as it ends, which must not undo a pick the tab
    /// committed while it ran.
    #[test]
    fn a_run_ending_keeps_the_pick_committed_while_it_ran() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let (responses, rx) = flume::unbounded();
            *session.provider.responses.lock().unwrap() = Some(rx);
            let handle = session.spawn(false).await;
            handle.queue.prompt(prompt(PROMPT)).unwrap();
            session.started.recv_async().await.unwrap();

            let answered = commit_pick(&handle).await;
            responses.send(text_answer()).unwrap();
            within(TURN_NEVER_ENDED, wait_for_turn(&handle.event_rx)).await;
            let saved = handle.save_client_state(ClientState::default()).await;
            let after = stored_selection(&session);
            shutdown_interactive(handle).await;

            assert!(answered.is_ok(), "{PICK_NOT_STORED}: {answered:?}");
            assert!(saved.is_ok(), "{saved:?}");
            assert_eq!(
                after.map(|(model, ..)| model).as_deref(),
                Some(PICKED_MODEL_SPEC),
                "{PICK_NOT_STORED}"
            );
        });
    }

    fn pick_save(reply: ControlReply<()>) -> SessionCommand {
        SessionCommand::CommitSelection {
            selection: Box::new(picked_selection(PICKED_MODEL_SPEC)),
            reply,
        }
    }

    fn client_state_save(reply: ControlReply<()>) -> SessionCommand {
        SessionCommand::SaveClientState {
            state: Box::default(),
            reply,
        }
    }

    fn goal_limit_save(reply: ControlReply<()>) -> SessionCommand {
        SessionCommand::Goal(GoalRequest::SetContinuationLimit {
            limit: SAVED_GOAL_LIMIT,
            reply,
        })
    }

    /// A save answered once stored lets go of the record before it waits on the writer, so
    /// the session's events, which take the record on their way to its clients, keep flowing
    /// while the writer stalls.
    #[test_case(pick_save ; "a_pick")]
    #[test_case(client_state_save ; "client_state")]
    #[test_case(goal_limit_save ; "a_goal_limit")]
    fn a_save_never_holds_the_record_while_the_writer_stalls(
        save: fn(ControlReply<()>) -> SessionCommand,
    ) {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn(false).await;
            let paused = handle.writer.upgrade().unwrap().pause();
            let (reply, saving) = ControlReply::channel();
            handle.request(save(reply).into()).unwrap();

            within(SAVE_ASKED_NO_PASS, paused.passes().recv_async())
                .await
                .unwrap();
            drop(within(SAVE_HELD_RECORD, handle.store.upgrade().unwrap().lock()).await);
            drop(paused);
            let saved = within(NO_CONTROL_REPLY, saving.recv_async()).await.unwrap();
            shutdown_interactive(handle).await;

            assert!(saved.is_ok(), "{SAVE_HELD_RECORD}: {saved:?}");
        });
    }

    #[test]
    fn a_refused_run_fails_as_session_stop_and_adopts_nothing() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn(true).await;
            handle.runtimes().abandon_workflow();
            handle.stop_work().unwrap();
            handle.queue.sender().request_adoption(AgentInput {
                thinking: ThinkingConfig::Adaptive,
                ..prompt(PROMPT)
            });
            // The loop takes a stop, then claims an adoption, before it answers a transition.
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
                message: STOP_FAILED_REFUSAL.into(),
            };
            assert_eq!(errors, [refused.user_message()], "{LATCH_REFUSED}");
            assert!(
                session.provider.user_prompts().is_empty(),
                "{LATCH_REFUSED}"
            );
            assert!(!adoption_pending, "{LATCH_REFUSED}");
            assert_eq!(thinking, ThinkingConfig::Off, "{LATCH_REFUSED}");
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

    const WAKES_LEFT: &str = "a mailbox wake starts one automatic run";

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

    #[test]
    fn a_held_turn_holds_a_wake_until_its_controller_lets_it_go() {
        smol::block_on(async {
            let session = WorkflowSession::new(false);
            let handle = session.spawn_session(false, None, true).await;
            let controller = ControllerId::generate();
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
            let controller = ControllerId::generate();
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

    /// A stop after the workflow runtime shut down, as quiesce shuts it down ahead of a
    /// release, finds nothing left to stop: the shutdown interrupted every run.
    #[test]
    fn a_stop_after_the_workflow_runtime_closed_lets_the_next_run_go() {
        const CLOSED_RUNTIME_STOP_FAILED: &str =
            "a stop failed on a workflow runtime that had already shut down";
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn(true).await;
            handle.runtimes().retire_workflow().await;
            handle.stop_work().unwrap();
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

            assert_eq!(errors, Vec::<String>::new(), "{CLOSED_RUNTIME_STOP_FAILED}");
            assert_eq!(
                session.provider.user_prompts().len(),
                1,
                "{CLOSED_RUNTIME_STOP_FAILED}"
            );
        });
    }

    #[test]
    fn a_failed_stop_refuses_the_next_run() {
        smol::block_on(async {
            let session = tab_session(TabRuntime::default());
            let handle = session.spawn(true).await;
            handle.runtimes().abandon_workflow();
            handle.stop_work().unwrap();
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

    const SAVED_BEFORE_THE_MOVE: &str = "a save of a tab's state asked after it handed a move over answered before the loop took the move up";

    const MOVE_UNANSWERED: &str = "a save of a tab's state asked after a move never answered";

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

    const WORKFLOW_RESTARTED: &str = "a local swap restarts the workflow runtime where it moved";

    const AUTOMATIONS_RESTARTED: &str =
        "a workflow runtime a boundary started serves the automations it stopped, still armed";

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
                    profile_taken_up(&handle, BUILTIN_PROFILE_NAME).await;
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

    const PLAN_ENTRY: &str = "a move into plan must stop workflow runs only where the tab drains";

    /// A session that adopts a switch as a tab does moves into plan at the switch, which stops
    /// workflow runs as the tab's plan entry says.
    #[test_case(PlanEntry::Keep, 1 ; "a_tab_keeps_them")]
    #[test_case(PlanEntry::Drain, 0 ; "a_draining_session_stops_them")]
    fn a_move_into_plan_stops_workflow_runs_as_the_tab_says(plan_entry: PlanEntry, running: usize) {
        smol::block_on(async {
            let session = WorkflowSession {
                tab: TabRuntime {
                    plan_entry,
                    mode_adoption: AdoptionPolicy::Deferred,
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
            handle.interrupt().await.unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(active, running, "{PLAN_ENTRY}");
        });
    }

    const BUSY_TOLD: &str = "a session must tell its peers it is busy only while it runs";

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
    fn a_controller_interrupt_pauses_the_group_work_its_run_took_in() {
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let session = group_member(&source, true);
            let handle = session.spawn(false).await;
            let peer = handle.peer().current().expect(GROUP_WORK_TAKEN);
            source.publish().await;
            within(GROUP_WORK_TAKEN, session.started.recv_async())
                .await
                .unwrap();

            submit_interrupt(&handle, PROMPT);
            let owned = peer.owned_work().await.unwrap();
            within(TURN_NEVER_ENDED, session.started.recv_async())
                .await
                .unwrap();
            handle.cancel_run(CancelTarget::Current);
            shutdown_interactive(handle).await;

            assert_eq!(owned[0].state, PAUSING, "{CANCEL_PAUSES}");
        });
    }

    #[cfg(unix)]
    const PROMPTS_REFUSED: &str = "a person is choosing what the session runs next";
    #[cfg(unix)]
    const PEER_AS_A_PROMPT: &str =
        "a controller's peer command that starts turns is admitted as its prompt is, and only it";

    #[cfg(unix)]
    fn decide(decision: crate::peers::PeerDecision) -> PeerCommand {
        PeerCommand::Decide {
            token: crate::peers::PeerReviewToken::hosted(PROMPT.into(), 1),
            decision,
        }
    }

    #[cfg(unix)]
    fn manage(action: crate::peers::WorkAction) -> PeerCommand {
        PeerCommand::ManageWork {
            work: PROMPT.into(),
            action,
        }
    }

    #[cfg(unix)]
    #[test_case(decide(crate::peers::PeerDecision::Approve), true ; "approve")]
    #[test_case(PeerCommand::SetSubscriptions { topics: Vec::new(), broadcasts: true }, true ; "set_subscriptions")]
    #[test_case(PeerCommand::CatchUp, true ; "catch_up")]
    #[test_case(PeerCommand::JoinGroup(crate::peers::TEST_GROUP.into()), true ; "join_group")]
    #[test_case(manage(crate::peers::WorkAction::Retry), true ; "retry_work")]
    #[test_case(decide(crate::peers::PeerDecision::Reject), false ; "reject")]
    #[test_case(PeerCommand::SetInbound(caudra_config::InboundPolicy::Hold), false ; "hold_inbound")]
    #[test_case(PeerCommand::LeaveGroup(crate::peers::TEST_GROUP.into()), false ; "leave_group")]
    #[test_case(manage(crate::peers::WorkAction::Pause), false ; "pause_work")]
    #[test_case(manage(crate::peers::WorkAction::Cancel), false ; "cancel_work")]
    fn a_peer_command_that_starts_turns_is_refused_as_a_prompt_is(
        peer_command: PeerCommand,
        starts_turns: bool,
    ) {
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let refusal: SubmissionRefusal = Arc::new(|submitting| {
                (submitting == Submitting::Prompt).then_some(PROMPTS_REFUSED)
            });
            let session = WorkflowSession {
                tab: TabRuntime {
                    submission_refusal: Some(refusal),
                    ..TabRuntime::default()
                },
                ..group_member(&source, false)
            };
            let handle = session.spawn(false).await;

            let answered = command(&handle, |reply| SessionCommand::Peer {
                command: peer_command,
                reply,
            })
            .await
            .unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(
                answered == Err(PROMPTS_REFUSED.to_owned()),
                starts_turns,
                "{PEER_AS_A_PROMPT}: {answered:?}"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_controllers_peer_command_acts_on_the_sessions_registration() {
        const ACTED: &str = "a controller's peer command acts on the registration the tab shows";
        smol::block_on(async {
            let source = crate::peers::WorkSource::new().await;
            let session = group_member(&source, false);
            let handle = session.spawn(false).await;
            let peer = handle.peer().current().expect(ACTED);

            let answered = command(&handle, |reply| SessionCommand::Peer {
                command: PeerCommand::SetInbound(caudra_config::InboundPolicy::Hold),
                reply,
            })
            .await
            .unwrap();
            let inbound = peer.inbox_snapshot().map(|inbox| inbox.inbound);
            shutdown_interactive(handle).await;

            assert_eq!(answered, Ok(PeerAnswer::Done), "{ACTED}");
            assert_eq!(inbound, Ok(caudra_config::InboundPolicy::Hold), "{ACTED}");
        });
    }

    #[test]
    fn a_peer_command_finds_no_registration_on_a_session_without_one() {
        smol::block_on(async {
            let handle = tab_session(TabRuntime::default()).spawn(false).await;

            let answered = command(&handle, |reply| SessionCommand::Peer {
                command: PeerCommand::CatchUp,
                reply,
            })
            .await
            .unwrap();
            shutdown_interactive(handle).await;

            assert_eq!(answered, Err(NO_PEER.to_owned()));
        });
    }
}
