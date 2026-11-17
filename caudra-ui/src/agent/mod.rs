mod peer;
pub(crate) mod shared_queue;
#[cfg(test)]
mod turn_tests;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use caudra_acp::{AttachedSession, NativeAttachment, NativeReads, Open, StopFence, TabParams};
use caudra_agent::agent::task_runner::WorkflowHostContext;
use caudra_agent::autopilot::AutopilotHandle;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::context::{ContextKey, ContextStore};
use caudra_agent::headless::{
    Broadcast, InteractiveRun, RunStarts, SessionShares, SubmissionRefusal, Submitting,
};
use caudra_agent::native::{CopiedReads, QueueNotice};
use caudra_agent::restart::RestoredInterruption;
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::changes::ReconcileReport;
#[cfg(test)]
use caudra_agent::session::changes::RevertPending;
pub(crate) use caudra_agent::session::control::AgentCommand;
use caudra_agent::session::control::{
    AutomationControl, AutomationFuture, ControlError, ControlReply, Controller, ControllerHold,
    HoldChange, HostForking, HostImplementing, PlanImplementation, QueueControl, QueueRequest,
    RunControl, SessionCommand, SessionControl, SessionModel, Transition, TransitionReceipt,
    UnsupportedControl, WorkflowControl, WorkflowFuture, WorkspaceRebindTarget,
};
use caudra_agent::session::peer_steward::{PeerHold, PeerSlot};
use caudra_agent::session::scheduler::DeliveryReport;
use caudra_agent::session::session_queue::SessionQueue;
pub(crate) use caudra_agent::session::sidecars::task_context;
use caudra_agent::session::transition::{BoundarySwap, Swap, TransitionHold};
use caudra_agent::session::{
    BacklogLimits, ClientAutomations, EnvelopeSender, NativeSubscription, RunCancels,
    SessionAutomations, SessionEvents, SessionResourceSlot, SessionRuntimes, SessionSelection,
    SessionSnapshot, TAB_BACKLOG,
};
use caudra_agent::task_guidance::{GuidanceEnd, TaskGuidance, TaskGuidanceChange};
use caudra_agent::workflow::WorkflowHandle;
use caudra_agent::{
    AgentMode, AnswerBroker, CancelMap, Envelope, EventSender, History, McpConfigErrors, McpHandle,
    McpSnapshotReader, SessionMailbox, SharedHistory,
};
use caudra_automation::request::{AutomationError, AutomationRequest, SessionSignal};
use caudra_automation::snapshot::AutomationEvent;
use caudra_config::ResumeInterrupted;
#[cfg(test)]
use caudra_providers::Message;
use caudra_providers::{HistoryItem, Model, ThinkingConfig};
use caudra_storage::id::{ControllerId, SessionId};
use caudra_storage::thinking::StoredThinking;
use caudra_workflow::{WorkflowError, WorkflowRequest, WorkflowState};
use futures_lite::future;
use tracing::{info, warn};

use crate::TabOpener;
use crate::app::automation::{AutomationLink, RemoteAutomations};
use crate::app::session_tasks::TaskRuntime;
use crate::app::{App, ClientStateSink, ImplementHandoff};

pub(crate) use self::peer::{Answer, CopiedRegistration, FollowedPeer};
pub(crate) use self::shared_queue::QueuedMessage;
#[cfg(test)]
pub(crate) use self::turn_tests::tools_preview_source;
pub(crate) use caudra_agent::session::control::SessionSettings as Settings;
pub(crate) use caudra_agent::session::turn::ModelSlot;
pub(crate) use caudra_agent::session::{BtwPrompt, SharedBtwPrompt, ToolsPreviewSource};

pub(crate) type SharedMode = Arc<ArcSwap<AgentMode>>;

const HISTORY_RESTORE_FAILED: &str = "Failed to restore history";
pub(crate) const REOPEN_ABANDONED: &str = "the session stopped opening before it was attached";

/// Numbers every attachment a tab takes up, so a reply that comes after its tab attached anew
/// lands nowhere.
static ATTACHMENTS: AtomicU64 = AtomicU64::new(0);

/// Notes `now` in `said`, answering whether it differs from what `said` held.
fn note<T: Clone + PartialEq>(said: &mut Option<T>, now: &T) -> bool {
    if said.as_ref() == Some(now) {
        return false;
    }
    *said = Some(now.clone());
    true
}

/// What a copy's tab last told its host it holds of the session, so it tells each change once.
/// A tab in process holds the session in place instead.
/// Its readiness for the next turn goes with the last run it heard start: each run the host
/// claims holds the next turn again until every gating controller lets it go.
#[derive(Default)]
struct HostHolds {
    next_turn: Option<(bool, Option<u64>)>,
    automatic_runs: Option<(bool, Option<u64>)>,
    peer: Option<(bool, bool)>,
    submissions: Option<(Option<&'static str>, Option<&'static str>)>,
    automation_delivery: Option<bool>,
}

/// The session's tasks as a tab reads them: its runtime in process, or a copy's of its host's.
fn task_runtime(
    background: Option<BackgroundTasks>,
    copied: Option<&CopiedReads>,
) -> Option<TaskRuntime> {
    background
        .map(TaskRuntime::Local)
        .or_else(|| copied?.tasks.clone().map(TaskRuntime::Remote))
}

/// Whether `selection` announces `pick`.
fn announces(selection: &SessionSelection, pick: &SessionModel) -> bool {
    selection.model == pick.model.spec()
        && selection.thinking == pick.thinking.label_for(&pick.model)
        && selection.fast == pick.fast
}

#[cfg(test)]
pub(crate) fn reserve_background_transition(
    tasks: &BackgroundTasks,
) -> Result<TransitionHold, String> {
    smol::block_on(TransitionHold::hold(Some(tasks), None))
}

/// What a workspace transition holds still of a tab's session: its runtimes in process, or the
/// session on the host that runs it.
pub(crate) enum TransitionSource {
    Local {
        background: Option<BackgroundTasks>,
        workflow: Option<WorkflowHandle>,
    },
    Hosted {
        control: Arc<dyn SessionControl>,
        workflow: bool,
    },
}

impl TransitionSource {
    /// Holds the session's background tasks still, and with `workflow` its workflow runtime,
    /// answered once they are.
    pub(crate) async fn hold(self) -> Result<SessionTransition, String> {
        match self {
            Self::Local {
                background,
                workflow,
            } => Ok(SessionTransition {
                _local: Some(TransitionHold::hold(background.as_ref(), workflow.as_ref()).await?),
                _hosted: None,
            }),
            Self::Hosted { control, workflow } => {
                let (reply, answer) = ControlReply::channel();
                control
                    .request(
                        SessionCommand::HoldTransition {
                            hold: true,
                            workflow,
                            reply,
                        }
                        .into(),
                    )
                    .map_err(|error| error.to_string())?;
                let mut hosted = HostedTransition(Some(control));
                match answer
                    .recv_async()
                    .await
                    .unwrap_or(Err(ControlError::Closed))
                {
                    Ok(()) => Ok(SessionTransition {
                        _local: None,
                        _hosted: Some(hosted),
                    }),
                    Err(error) => {
                        hosted.0 = None;
                        Err(error.to_string())
                    }
                }
            }
        }
    }
}

/// What a tab holds still of its session for a workspace transition, until dropped.
pub(crate) struct SessionTransition {
    _local: Option<TransitionHold>,
    _hosted: Option<HostedTransition>,
}

/// The hold the host keeps on a session a tab joined, let go once dropped. A hold the host
/// takes after this was dropped mid-ask is let go too, as the release reaches it after. A hold
/// the host refused leaves nothing to let go.
struct HostedTransition(Option<Arc<dyn SessionControl>>);

impl Drop for HostedTransition {
    fn drop(&mut self) {
        let Some(control) = self.0.take() else {
            return;
        };
        let release = SessionCommand::HoldTransition {
            hold: false,
            workflow: false,
            reply: ControlReply::ignored(),
        };
        if let Err(error) = control.request(release.into()) {
            warn!(%error, "the host kept a joined tab's transition hold until its link drops");
        }
    }
}

/// A tab's view of the session runtime it attached: the runtime runs the session, and the tab
/// reads it through these handles and steers it through its control.
pub(crate) struct AgentHandles {
    control: Arc<dyn SessionControl>,
    /// The session the tab attached, which stops once closed or dropped.
    session: Mutex<Option<AttachedSession>>,
    shares: SessionShares,
    /// The controller the tab holds the session's next turn as, until the app is ready for it.
    turn_gate: ControllerId,
    pub(crate) runtimes: SessionRuntimes,
    pub(crate) agent_rx: NativeSubscription,
    /// Whether the session may cut the tab's events at their ceiling, for the tab to reload
    /// from the session. On for a remote tab, whose copy reloads from the host's snapshot.
    /// Off for a tab in process until it replays more than one run from its session.
    cut_at_ceiling: bool,
    pub(crate) agent_tx: EnvelopeSender,
    /// The tab's own lane for what its chats render off the loop, which never reaches the
    /// session's events and so stays with the tab wherever the session runs.
    restore_lane: (flume::Sender<Envelope>, flume::Receiver<Envelope>),
    pub(crate) events: SessionEvents,
    pub(crate) answers: Arc<AnswerBroker>,
    pub(crate) history: SharedHistory,
    pub(crate) read_resources: SessionResourceSlot,
    pub(crate) btw_prompt: SharedBtwPrompt,
    pub(crate) context_store: ContextStore,
    tools_preview_source: Arc<ToolsPreviewSource>,
    pub(crate) model_slot: Arc<ArcSwap<ModelSlot>>,
    pub(crate) effective_model_slot: Arc<ArcSwap<ModelSlot>>,
    pub(crate) cancels: Arc<RunCancels>,
    /// Every run the session starts from when the tab attached, whoever started it.
    run_starts: flume::Receiver<InteractiveRun>,
    /// Where the session's runtime reports each run start, the latest of which a copy's
    /// readiness goes with, and where a test reports one as the runtime does.
    pub(crate) run_publisher: RunStarts,
    pub(crate) execution_mode: SharedMode,
    pub(crate) mcp_handle: Option<McpHandle>,
    pub(crate) mcp_config_errors: McpConfigErrors,
    pub(crate) queue: SessionQueue,
    pub(crate) goal: caudra_agent::GoalHandle,
    autopilot: Option<AutopilotHandle>,
    /// Why the app refuses what a person submits, as it last handed it over, which the session
    /// refuses a prompt or a goal with.
    submission_refusal: Arc<Mutex<Option<SubmissionRefusal>>>,
    subagent_cancels: Arc<CancelMap<String>>,
    /// The automation events the session held for the tab since its runtimes started.
    automation_events: Option<flume::Receiver<AutomationEvent>>,
    /// What the previous process left cut off, for the app to take once it has drawn the
    /// transcript.
    pub(crate) restored: RestoredInterruption,
    pub(crate) task_host: Option<Arc<WorkflowHostContext>>,
    /// Whether a `next` delivery may take its turn, as the app last said.
    client_automations: Arc<ClientAutomations>,
    session_id: SessionId,
    /// What the tab's copy keeps current of the host's runtimes, `None` when the session's
    /// runtime runs in the tab's process, where the tab reads what the runtime shares in place
    /// of asking it.
    copied: Option<CopiedReads>,
    background_wake: Option<BackgroundWake>,
    /// The close [`Self::begin_close`] started, which exit joins, and what stands until the
    /// session's runtime has stopped.
    closing: Option<(smol::Task<()>, StopFence)>,
    /// Wakes the tab when another controller queued a person's prompt, naming that controller.
    pub(crate) person_prompts: flume::Receiver<Option<Controller>>,
    /// What the session's runtime left reconciling the record at start, for the tab to take up.
    reconcile_reports: flume::Receiver<ReconcileReport>,
    /// What the session's runtime reports of its delivery saves and its stops.
    delivery_reports: flume::Receiver<DeliveryReport>,
    /// The steering queue each of the session's running tasks reads, when its runtime runs in
    /// the tab's process.
    task_guidance: Option<TaskGuidance>,
    /// Every change to [`Self::task_guidance`] since the tab attached.
    task_guidance_changes: Option<flume::Receiver<TaskGuidanceChange>>,
    /// What the tab last put in force for the runs it prompts, once it did.
    committed_selection: Option<SessionModel>,
    /// Which of the tab's attachments this is, in the process.
    attachment: u64,
    host_holds: Mutex<HostHolds>,
}

impl RunControl for AgentHandles {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        self.control.run_command(command)
    }
}

impl AgentHandles {
    /// The control of the session's runtime, which the tab's other controllers reach it by.
    #[cfg(test)]
    pub(crate) fn runtime_control(&self) -> Arc<dyn SessionControl> {
        Arc::clone(&self.control)
    }

    /// The control that hides the session from the clients of the host serving it, or shows
    /// it again: only a tab joined to a session another host serves has it, as a tab running
    /// its session publishes it itself.
    pub(crate) fn host_privacy(&self) -> Option<Arc<dyn SessionControl>> {
        self.control
            .capabilities()
            .supports(&UnsupportedControl::Privacy)
            .then(|| Arc::clone(&self.control))
    }

    /// The control of a session runtime that keeps the tab's client state in its record. The
    /// tab's own control refuses client state, so only the tab sets it.
    pub(crate) fn client_state_runtime(&self) -> Option<Arc<dyn SessionControl>> {
        self.control
            .capabilities()
            .supports(&UnsupportedControl::ClientState)
            .then(|| Arc::clone(&self.control))
    }

    /// Forks the session on the host that runs it, when that is another process.
    pub(crate) fn fork_on_host(&self, at: Option<HistoryAnchor>) -> Option<HostForking> {
        self.control.fork_on_host(at)
    }

    pub(crate) fn implement_on_host(&self, plan: PlanImplementation) -> Option<HostImplementing> {
        self.control.implement_on_host(plan)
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
    /// Opens the session `open` names on the process's host through `opener`, which runs it
    /// as `tab` asks while the tab reads it. The tab holds its next turn until the app lets
    /// it go, and its runs wait on the app's deliveries.
    pub(crate) fn attach(
        opener: &TabOpener,
        open: Open,
        mut tab: TabParams,
        mcp_config_errors: McpConfigErrors,
    ) -> Result<Self, String> {
        let attaching = Attaching::new(&mut tab, mcp_config_errors);
        attaching.attached(smol::block_on(opener(open, tab))?)
    }
}

/// A remote tab's session while another process opens it for the tab: what the tab takes the
/// attachment up with once it lands. The tab runs no MCP servers of its own for it.
pub(crate) struct RemoteAttach(Attaching);

impl RemoteAttach {
    /// Readies `tab` for the attachment, which [`Self::attached`] takes up.
    pub(crate) fn new(tab: &mut TabParams) -> Self {
        Self(Attaching::new(tab, McpConfigErrors::new(PathBuf::new())))
    }

    pub(crate) fn attached(self, attachment: NativeAttachment) -> Result<AgentHandles, String> {
        self.0.attached(attachment)
    }
}

/// A session a tab opens in place of the one it retires, once that one has stopped: what the
/// open answers, and what the tab takes it up with.
pub(crate) struct Reopening {
    pub(crate) opened: flume::Receiver<Result<NativeAttachment, String>>,
    pub(crate) attach: Box<ReopenAttach>,
}

pub(crate) struct ReopenAttach {
    attaching: Attaching,
    boundary_run_id: u64,
}

/// What a tab hands the session it opens to hear it through, kept until the host attached it.
struct Attaching {
    mcp_handle: Option<McpHandle>,
    mcp_config_errors: McpConfigErrors,
    turn_gate: ControllerId,
    client_automations: Arc<ClientAutomations>,
    submission_refusal: Arc<Mutex<Option<SubmissionRefusal>>>,
    run_starts: flume::Receiver<InteractiveRun>,
    run_publisher: RunStarts,
    person_prompts: flume::Receiver<Option<Controller>>,
    reconcile_reports: flume::Receiver<ReconcileReport>,
    delivery_reports: flume::Receiver<DeliveryReport>,
}

impl Attaching {
    fn new(tab: &mut TabParams, mcp_config_errors: McpConfigErrors) -> Self {
        let mcp_handle = tab.mcp.as_ref().and_then(|mcp| mcp.opened.handle.clone());
        let turn_gate = ControllerId::generate();
        tab.runtime.controller = Some(turn_gate);
        let client_automations = Arc::<ClientAutomations>::default();
        tab.runtime.client_automations = Some(Arc::clone(&client_automations));
        let submission_refusal = Arc::<Mutex<Option<SubmissionRefusal>>>::default();
        tab.runtime.submission_refusal = Some({
            let current = Arc::clone(&submission_refusal);
            Arc::new(move |submitting| current.lock().ok()?.as_ref()?(submitting))
        });
        tab.runtime.run_starts = RunStarts::default();
        let run_starts = tab.runtime.run_starts.subscribe();
        let run_publisher = tab.runtime.run_starts.clone();
        tab.runtime.person_prompts = Broadcast::default();
        let person_prompts = tab.runtime.person_prompts.subscribe();
        tab.runtime.reconcile_reports = Broadcast::default();
        let reconcile_reports = tab.runtime.reconcile_reports.subscribe();
        tab.runtime.delivery_reports = Broadcast::default();
        let delivery_reports = tab.runtime.delivery_reports.subscribe();
        tab.runtime.guidance_end = GuidanceEnd::Withdraw;
        Self {
            mcp_handle,
            mcp_config_errors,
            turn_gate,
            client_automations,
            submission_refusal,
            run_starts,
            run_publisher,
            person_prompts,
            reconcile_reports,
            delivery_reports,
        }
    }

    /// The handles of the session the host attached.
    fn attached(self, attachment: NativeAttachment) -> Result<AgentHandles, String> {
        let Self {
            mcp_handle,
            mcp_config_errors,
            turn_gate,
            client_automations,
            submission_refusal,
            run_starts,
            run_publisher,
            person_prompts,
            reconcile_reports,
            delivery_reports,
        } = self;
        let NativeAttachment {
            control,
            events: mut agent_rx,
            reads,
            session,
        } = attachment;
        let NativeReads {
            events,
            queue,
            cancels,
            subagent_cancels,
            answers,
            goal,
            autopilot,
            context,
            btw_prompt,
            tools_preview,
            runtimes,
            automation_events,
            restored,
            resources,
            shares,
            copied,
            task_guidance,
            ..
        } = reads;
        events.hear_boundaries(&mut agent_rx);
        let session_id = agent_rx
            .snapshot
            .session_id
            .ok_or("the host attached no session")?;
        let background_wake = task_runtime(resources.load().background.clone(), copied.as_ref())
            .map(BackgroundWake::new);
        let handles = AgentHandles {
            control,
            session: Mutex::new(session),
            turn_gate,
            runtimes,
            agent_tx: events.sender(0).raw_tx().clone(),
            agent_rx,
            cut_at_ceiling: copied.is_some(),
            restore_lane: flume::unbounded(),
            events,
            answers,
            history: Arc::clone(&shares.history),
            read_resources: resources,
            btw_prompt,
            context_store: context,
            tools_preview_source: tools_preview,
            model_slot: Arc::clone(&shares.model_slot),
            effective_model_slot: Arc::clone(&shares.effective_model_slot),
            cancels,
            run_starts,
            run_publisher,
            execution_mode: Arc::clone(&shares.execution_mode),
            mcp_handle,
            mcp_config_errors,
            queue,
            goal,
            autopilot,
            submission_refusal,
            subagent_cancels,
            automation_events: automation_events
                .take()
                .or_else(|| Some(copied.as_ref()?.automations.events.clone())),
            restored,
            task_host: shares.task_host.clone(),
            shares,
            client_automations,
            session_id,
            copied,
            background_wake,
            closing: None,
            person_prompts,
            reconcile_reports,
            delivery_reports,
            task_guidance_changes: task_guidance.as_ref().map(TaskGuidance::changes),
            task_guidance,
            committed_selection: None,
            attachment: ATTACHMENTS.fetch_add(1, Ordering::Relaxed),
            host_holds: Mutex::default(),
        };
        handles.allow_next_turn(true);
        handles.bound(&TAB_BACKLOG);
        Ok(handles)
    }
}

impl AgentHandles {
    /// Holds the tab's events to `limits`, and to no ceiling unless [`Self::cut_at_ceiling`].
    pub(crate) fn bound(&self, limits: &BacklogLimits) {
        self.agent_rx.bound(&BacklogLimits {
            escalation: limits.escalation,
            ceiling: if self.cut_at_ceiling {
                limits.ceiling
            } else {
                usize::MAX
            },
        });
    }

    /// Holds the tab's events to `limits`, ceiling included, as a tab the session may cut is.
    #[cfg(test)]
    pub(crate) fn bound_with_cut(&self, limits: &BacklogLimits) {
        self.agent_rx.bound(limits);
    }

    pub(crate) fn workflow_handle(&self) -> Option<WorkflowHandle> {
        self.runtimes.workflow()
    }

    pub(crate) fn automations(&self) -> Option<Arc<SessionAutomations>> {
        self.runtimes.automations()
    }

    /// The session's background tasks, as the runtime last started them.
    pub(crate) fn background(&self) -> Option<BackgroundTasks> {
        self.read_resources.load().background.clone()
    }

    /// What a workspace transition holds still of the session, its workflow runtime only with
    /// `workflow`: a joined tab's host holds it for the tab.
    pub(crate) fn transition_source(&self, workflow: bool) -> TransitionSource {
        match self.copied {
            Some(_) => TransitionSource::Hosted {
                control: Arc::clone(&self.control),
                workflow,
            },
            None => TransitionSource::Local {
                background: self.background(),
                workflow: workflow.then(|| self.workflow_handle()).flatten(),
            },
        }
    }

    fn task_runtime(&self) -> Option<TaskRuntime> {
        task_runtime(self.background(), self.copied.as_ref())
    }

    /// Hands `app` once what the session's reopening found cut off, as its runtime found it or as
    /// the host of a copied session shows it, then drops the resume `app` offers once another
    /// tab resumed it. `configured` and `max_age_hours` are `[agent] resume_interrupted` and
    /// `resume_max_age_hours`. Whether `app` changed.
    pub(crate) fn restore_interruption(
        &self,
        app: &mut App,
        configured: ResumeInterrupted,
        max_age_hours: u64,
    ) -> bool {
        let found = self.restored.take();
        let copied = self
            .copied
            .as_ref()
            .and_then(|copied| copied.reopened.take());
        let handed_over = found.is_some() || copied.is_some();
        if let Some((work, dangling)) = found {
            app.restore_interruption(work, dangling, configured, max_age_hours);
        }
        if let Some(reopened) = copied {
            app.restore_reopened(reopened);
        }
        app.sync_interrupted() || handed_over
    }

    /// What the copy of a session another host runs tells the tab of the host's queue.
    pub(crate) fn queue_notices(&self) -> Option<&flume::Receiver<QueueNotice>> {
        Some(self.copied.as_ref()?.queue.notices())
    }

    pub(crate) fn task_guidance_changes(&self) -> Option<&flume::Receiver<TaskGuidanceChange>> {
        self.task_guidance_changes.as_ref()
    }

    /// The path locks the session's tools write files under.
    pub(crate) fn path_locks(&self) -> &Arc<caudra_agent::tools::PathLocks> {
        &self.shares.path_locks
    }

    /// Which of the tab's attachments these handles are.
    pub(crate) fn attachment(&self) -> u64 {
        self.attachment
    }

    /// Tells the host of a copy `now`, which `said` keeps, as `hold`, unless the tab said it last.
    /// A drop leaves it untold: the host lets go of a dropped link's holds.
    fn tell_host<T: Clone + PartialEq>(
        &self,
        said: fn(&mut HostHolds) -> &mut Option<T>,
        now: T,
        hold: impl FnOnce(T) -> ControllerHold,
    ) {
        let mut holds = self
            .host_holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !note(said(&mut holds), &now) {
            return;
        }
        drop(holds);
        let told = self.control.request(
            SessionCommand::Queue(QueueRequest::ControllerHold {
                controller: self.turn_gate,
                generation: self.attachment,
                change: HoldChange::Set(hold(now)),
                reply: ControlReply::ignored(),
            })
            .into(),
        );
        if let Err(error) = told {
            warn!(%error, session = %self.session_id, "the host never heard the tab's hold");
        }
    }

    /// Lets the session's next turn go once `ready`, or holds it.
    pub(crate) fn allow_next_turn(&self, ready: bool) {
        match self.copied {
            Some(_) => self.tell_host(
                |holds| &mut holds.next_turn,
                (ready, self.run_publisher.latest().map(|run| run.run_id)),
                |(ready, _)| ControllerHold::NextTurn(ready),
            ),
            None => self.queue.allow_next_turn(self.turn_gate, ready),
        }
    }

    /// Lets the session's runs nobody prompted go once `app` may take one in, as of the last
    /// run it heard start, or holds them.
    pub(crate) fn allow_automatic_runs(&self, app: &App) {
        let (ready, heard) = (app.automatic_runs_ready(Instant::now()), app.last_run_start);
        match self.copied {
            Some(_) => self.tell_host(
                |holds| &mut holds.automatic_runs,
                (ready, heard),
                |(ready, heard)| ControllerHold::AutomaticRuns { ready, heard },
            ),
            None => self
                .queue
                .allow_automatic_runs(self.turn_gate, ready, heard),
        }
    }

    /// Holds what the session's peer takes in: `blocked` holds what peers send, `paused` only
    /// the turns they start. In process the tab's `hold` is the session's own.
    pub(crate) fn hold_peer(&self, hold: &PeerHold, blocked: bool, paused: bool) {
        match self.copied {
            Some(_) => self.tell_host(
                |holds| &mut holds.peer,
                (blocked, paused),
                |(blocked, paused)| ControllerHold::Peer { blocked, paused },
            ),
            None => hold.set(blocked, paused),
        }
    }

    /// Tells a copy's host why `app` refuses a person's prompt or goal now, which a session in
    /// process reads from `app` itself.
    pub(crate) fn refuse_submissions(&self, app: &App) {
        if self.copied.is_none() {
            return;
        }
        let refusal = app.submission_refusal();
        self.tell_host(
            |holds| &mut holds.submissions,
            (refusal(Submitting::Prompt), refusal(Submitting::Goal)),
            |(prompt, goal)| ControllerHold::Submissions {
                prompt: prompt.map(String::from),
                goal: goal.map(String::from),
            },
        );
    }

    /// Lets the session start the turn its next `next` delivery asks for once `ready`, or holds
    /// it.
    pub(crate) fn allow_automation_delivery(&self, ready: bool) {
        match self.copied {
            Some(_) => self.tell_host(
                |holds| &mut holds.automation_delivery,
                ready,
                ControllerHold::AutomationDelivery,
            ),
            None => self.client_automations.set_ready(ready),
        }
    }

    #[cfg(test)]
    pub(crate) fn automation_delivery_allowed(&self) -> bool {
        match self.copied {
            Some(_) => {
                self.host_holds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .automation_delivery
                    == Some(true)
            }
            None => self.client_automations.ready(),
        }
    }

    /// Holds the runs the session starts on its own account while a removal decides whether
    /// the tab leaves, and answers whether the session already had a run current or picked that
    /// the tab may not have heard of yet: at once, or once the runtime lets go of its dispatch
    /// lock when it holds it. It never waits for the runtime. A copy's host holds them for the
    /// removal of `worktree`, and may refuse to, while the copy's queue holds as the tab reads
    /// it.
    pub(crate) fn begin_vacate(
        &self,
        worktree: &Path,
    ) -> flume::Receiver<Result<bool, ControlError>> {
        let (reply, busy) = ControlReply::channel();
        if self.copied.is_none() {
            self.queue.begin_vacate(reply);
            return busy;
        }
        self.queue.begin_vacate(ControlReply::ignored());
        self.forward(SessionCommand::HoldForRemoval {
            worktree: Some(worktree.to_owned()),
            reply,
        });
        busy
    }

    /// Lets the runs [`Self::begin_vacate`] held go, the tab staying.
    pub(crate) fn end_vacate(&self) {
        self.queue.end_vacate();
        if self.copied.is_some() {
            self.forward(SessionCommand::HoldForRemoval {
                worktree: None,
                reply: ControlReply::ignored(),
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn vacating(&self) -> bool {
        self.queue.vacating()
    }

    /// The session's registration with its peers, which its runtime keeps.
    pub(crate) fn peer(&self) -> &PeerSlot {
        &self.shares.peer
    }

    /// The registration the tab follows: the session's own in process, else its host's as the
    /// tab's copy last had it. `None` while the session has none.
    pub(crate) fn followed_peer(&self) -> Option<FollowedPeer> {
        match &self.copied {
            Some(copied) => copied.peer.current().map(|state| {
                FollowedPeer::Copied(CopiedRegistration {
                    peer: copied.peer.clone(),
                    state,
                    control: Arc::clone(&self.control),
                })
            }),
            None => self.shares.peer.current().map(FollowedPeer::Live),
        }
    }

    /// Settings the session's next turn starts with.
    #[cfg(test)]
    pub(crate) fn publish_settings(&mut self, settings: Settings) {
        self.adopt_mcp(settings.mcp.as_ref());
        self.shares.publish_settings(settings);
    }

    /// Takes up the MCP servers `mcp` names while the tab has none.
    pub(crate) fn adopt_mcp(&mut self, mcp: Option<&McpHandle>) {
        if self.mcp_handle.is_none() {
            self.mcp_handle = mcp.cloned();
        }
    }

    /// Hands `command` to the session's runtime, which answers its caller.
    pub(crate) fn forward(&self, command: SessionCommand) {
        if let Err(error) = self.control.request(command.into()) {
            warn!(%error, session = %self.session_id, "the session's runtime took no command");
        }
    }

    /// Puts the model, thinking and speed the tab selected in force for the runs it prompts
    /// next, once they changed. The runtime takes them as they stand, before the tab can send
    /// anything after them, and tells every controller.
    pub(crate) fn commit_selection(
        &mut self,
        model: &Model,
        thinking: &ThinkingConfig,
        fast: bool,
    ) {
        if self.committed_selection.as_ref().is_some_and(|committed| {
            committed.model.id == model.id
                && committed.model.provider == model.provider
                && committed.thinking == *thinking
                && committed.fast == fast
        }) {
            return;
        }
        let selection = SessionModel {
            model: model.clone(),
            thinking: thinking.clone(),
            fast,
        };
        let (reply, _) = ControlReply::channel();
        self.forward(SessionCommand::CommitSelection {
            selection: Box::new(selection.clone()),
            reply,
        });
        self.committed_selection = Some(selection);
    }

    /// The pick `selection` announces once it is not `shown`, the one the tab shows: another
    /// controller's. It becomes the tab's last commit, so the tab never commits the pick it
    /// showed before back over it.
    pub(crate) fn adopt_selection(
        &mut self,
        selection: &SessionSelection,
        shown: SessionModel,
    ) -> Option<SessionModel> {
        if announces(selection, &shown) {
            return None;
        }
        let thinking = selection
            .thinking
            .as_deref()
            .and_then(|label| StoredThinking::parse_setting(label).ok())
            .map_or(shown.thinking, ThinkingConfig::from);
        let picked = SessionModel {
            model: self.model_slot.load().model.clone(),
            thinking,
            fast: selection.fast,
        };
        self.committed_selection = Some(picked.clone());
        Some(picked)
    }

    /// Stops the session's automations and workflow runtime ahead of the save that retires it,
    /// keeping the session attached: a boundary starts them again should it stay.
    pub(crate) fn quiesce(&self) {
        smol::block_on(async {
            self.runtimes.retire_workflow().await;
            self.runtimes.stop_automations().await;
        });
    }

    /// Drops the session's workflow runtime unclosed, as a shutdown that timed out does.
    #[cfg(test)]
    pub(crate) fn abandon_workflow(&self) {
        self.runtimes.abandon_workflow();
    }

    /// Stops the session, in the order headless closes one, and waits until it has.
    #[cfg(test)]
    pub(crate) fn close(&mut self) {
        self.automation_events = None;
        if let Some(session) = self.take_session() {
            smol::block_on(session.close());
        }
    }

    /// Starts stopping the session, which [`Self::into_task_and_events`] hands exit to join.
    pub(crate) fn begin_close(&mut self) {
        self.automation_events = None;
        if let Some(session) = self.take_session() {
            let fence = session.fence();
            self.closing = Some((smol::spawn(session.close()), fence));
        }
    }

    /// Takes the session to stop it, which takes no work from then on, answering as a stopped
    /// session does.
    fn take_session(&mut self) -> Option<AttachedSession> {
        self.queue.fence_for_stop();
        self.session
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Follows the background tasks the session runs now, which a boundary may have started.
    pub(crate) fn follow_background(&mut self) {
        let current = self.task_runtime();
        let followed = match (&self.background_wake, &current) {
            (Some(wake), Some(tasks)) => wake.tasks.same(tasks),
            (None, None) => true,
            _ => false,
        };
        if !followed {
            self.background_wake = current.map(BackgroundWake::new);
        }
    }

    /// Wakes whenever the session's background tasks change.
    pub(crate) fn background_wake(&self) -> Option<&flume::Receiver<()>> {
        self.background_wake.as_ref().map(|wake| &wake.rx)
    }

    pub(crate) fn automation_events(&self) -> Option<&flume::Receiver<AutomationEvent>> {
        self.automation_events.as_ref()
    }

    pub(crate) fn mailbox_wake_pending(&self) -> bool {
        self.shares
            .mailbox
            .as_ref()
            .is_some_and(SessionMailbox::wake_pending)
    }

    /// The MCP servers the tab's session runs on, which for a copied session are its host's.
    pub(crate) fn mcp_reader(&self) -> McpSnapshotReader {
        match (&self.copied, &self.mcp_handle) {
            (Some(copied), _) => copied.mcp.reader(),
            (None, Some(mcp)) => mcp.reader(),
            (None, None) => McpSnapshotReader::empty(),
        }
    }

    /// [`Self::apply_to_app`] for handles just attached. A runtime that holds autopilot checks
    /// the engagement it resumes, so the app owes that one no check of its own. The session
    /// numbers its runs on after the app's, as the app numbers the runs it starts, except for a
    /// run it already started on its own, such as the resume of a turn a shutdown cut off.
    pub(crate) fn attach_app(&self, app: &mut App) {
        self.cancels.retire_unstarted_below(app.run_id + 1);
        self.apply_to_app(app);
        if self.autopilot.is_some() {
            app.leave_resumed_check_to_runtime();
        }
        if let Ok(report) = self.reconcile_reports.try_recv() {
            app.adopt_reconciled(report);
        }
    }

    pub(crate) fn apply_to_app(&self, app: &mut App) {
        let sandbox = app
            .state
            .session
            .workspace_binding()
            .and_then(|binding| binding.sandbox_record());
        let gate = app.sandbox_live.network_gate.clone();
        let stop_latch = Arc::clone(&self.shares.stop_latch);
        self.queue.sender().set_dispatch_guard(Arc::new(move || {
            !crate::sandbox::transfer::active()
                && stop_latch.refusal().is_none()
                && sandbox.is_none_or(|id| gate.lock().is_ok_and(|gate| gate.blocker(id).is_none()))
        }));
        let state = self.events.snapshot().state;
        app.session_selection = state.selection;
        app.runtime_wakes = state.wakes;
        app.run_control = Some(Arc::clone(&self.control) as Arc<dyn RunControl>);
        app.run_starts = Some(self.run_starts.clone());
        app.session_reminder = Some(self.restored.clone());
        app.last_run_start = None;
        app.shared_history = Some(Arc::clone(&self.history));
        app.agent_rewrite_generation = self.history.load().rewrite_generation;
        app.agent_first_run_id = app.run_id;
        app.forget_merged_history();
        let in_process = self.copied.is_none();
        app.runtime_in_process = in_process;
        app.answers = in_process.then(|| Arc::clone(&self.answers));
        app.btw_prompt = in_process.then(|| Arc::clone(&self.btw_prompt));
        app.task_guidance = self.task_guidance.clone();
        app.record_writer = None;
        app.client_state_sink = self.client_state_runtime().map(ClientStateSink::new);
        app.subagent_history = in_process.then(|| self.shares.subagent_history.clone());
        app.learner = Some(Arc::clone(&self.shares.learner));
        app.context_store = in_process.then(|| self.context_store.clone());
        app.main_context_pending = self.context_store.latest(&ContextKey::Main).is_none();
        app.tools_preview_source = in_process.then(|| Arc::clone(&self.tools_preview_source));
        if in_process
            && app
                .execution_mode
                .as_ref()
                .is_none_or(|mode| !Arc::ptr_eq(mode, &self.execution_mode))
        {
            self.execution_mode
                .store(Arc::new(app.execution_agent_mode()));
        }
        app.execution_mode = Some(Arc::clone(&self.execution_mode));
        if !in_process {
            app.follow_host_plan();
        }
        self.queue
            .sender()
            .set_execution_mode(AgentMode::clone(&self.execution_mode.load()));
        app.effective_model_slot = Some(Arc::clone(&self.effective_model_slot));
        app.main_control = Some(self.cancels.control().clone());
        app.run_cancels = Some(Arc::clone(&self.cancels));
        app.queue.set_shared(self.queue.clone());
        app.queue.remote = self.copied.as_ref().map(|copied| copied.queue.clone());
        if in_process && self.goal.status().is_none() {
            self.goal.adopt(&app.state.goal);
        }
        app.state.goal = self.goal.clone();
        let (queue, controller) = (self.queue.clone(), self.turn_gate);
        app.implement_handoff = in_process.then(|| {
            Arc::new(move |decided| queue.decide_implement(controller, decided)) as ImplementHandoff
        });
        if let Some(autopilot) = &self.autopilot {
            app.state.autopilot = autopilot.clone();
        }
        match &self.copied {
            Some(copied) => app.workflow.set_remote(
                copied.workflows.load_full(),
                Arc::clone(&self.control) as Arc<dyn WorkflowControl>,
            ),
            None => app.workflow.set_handle(self.workflow_handle()),
        }
        app.background = self.background();
        app.remote_tasks = self.copied.as_ref().and_then(|copied| copied.tasks.clone());
        app.task_host = self.task_host.clone();
        app.session_runtime = Some(Arc::clone(&self.control));
        app.background_delivery.invalidate();
        app.background_delivery.stop_latch = Arc::clone(&self.shares.stop_latch);
        *self
            .submission_refusal
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(app.submission_refusal());
        match &self.copied {
            Some(copied) => {
                let remote = RemoteAutomations {
                    session_id: self.session_id,
                    state: Arc::clone(&copied.automations.state),
                    control: Arc::clone(&self.control) as Arc<dyn AutomationControl>,
                };
                if !app.automation.serves_remote(&remote) {
                    app.automation = AutomationLink::remote(remote);
                }
            }
            None => {
                let current = self.automations();
                if !app.automation.serves(current.as_ref()) {
                    app.automation =
                        current.map_or_else(AutomationLink::default, AutomationLink::new);
                }
            }
        }
        let restore_tx = EventSender::new(self.restore_lane.0.clone(), crate::app::RESTORE_RUN_ID);
        app.restore_event_tx = Some(restore_tx.clone());
        app.session_event_tx = Some(EventSender::new(
            self.agent_tx.clone(),
            crate::app::RESTORE_RUN_ID,
        ));
        for chat in &mut app.chats {
            chat.set_restore_channel(Some(restore_tx.clone()));
        }
    }

    /// Cancels every run, and lets the session stop off the caller's thread.
    pub(crate) fn cancel(self) {
        self.queue.fence_for_stop();
        let _ = self.run_command(AgentCommand::CancelAll);
    }

    /// Lets go of a remote tab's copy. The session and its runs go on where the host runs them.
    /// What comes back ends once the channel to the host has ended.
    pub(crate) fn detach(mut self) -> impl Future<Output = ()> + Send + 'static {
        let session = self.take_session();
        async move {
            if let Some(session) = session {
                session.close().await;
            }
        }
    }

    /// Cancels every run and stops the session for another process to open, letting go of
    /// everything else the tab reads it through now. What comes back ends once the session has
    /// stopped and let go of its share of the lease.
    pub(crate) fn release(mut self) -> impl Future<Output = ()> + Send + 'static {
        let session = self.take_session();
        let _ = self.run_command(AgentCommand::CancelAll);
        async move {
            if let Some(session) = session {
                session.release().await;
            }
        }
    }

    /// Background subagents plus the workflow runs in progress: both keep
    /// working after the turn that started them, and both must be over before
    /// the session counts as quiescent.
    pub(crate) fn active_background_tasks(&self) -> usize {
        self.subagent_cancels.active_count()
            + self.active_workflow_runs()
            + self
                .task_runtime()
                .map_or(0, |tasks| tasks.view().active_count())
    }

    /// [`Self::active_background_tasks`] the tab's process must see settle before it exits: a
    /// copy's host keeps running its own.
    pub(crate) fn background_tasks_to_settle(&self) -> usize {
        match self.copied {
            Some(_) => 0,
            None => self.active_background_tasks(),
        }
    }

    /// Runs whose script is executing right now, which no agent turn owns.
    pub(crate) fn active_workflow_runs(&self) -> usize {
        match &self.copied {
            Some(copied) => copied
                .workflows
                .load()
                .as_deref()
                .map_or(0, WorkflowState::active_count),
            None => self
                .workflow_handle()
                .map_or(0, |workflow| workflow.active_count()),
        }
    }

    pub(crate) fn runs_session(&self, id: SessionId) -> bool {
        self.session_id == id
    }

    #[cfg(test)]
    pub(crate) fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// The cell the session's runtime holds its revert in, which the host's pump watches.
    #[cfg(test)]
    pub(crate) fn revert_pending(&self) -> &Arc<RevertPending> {
        &self.shares.revert_pending
    }

    /// Takes up `history` in place, as the session saved it.
    pub(crate) fn restore(
        &mut self,
        history: Vec<HistoryItem>,
        rewrite_generation: u64,
        model: Option<Arc<ModelSlot>>,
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
        self.open_boundary(Swap::History { history, model }, rewrite_generation, app)
    }

    /// Hands `swap` to the session to take up between runs. The queue, the
    /// questions waiting, the session's work and every link carry over.
    pub(crate) fn transition(
        &mut self,
        swap: Swap,
        app: &mut App,
    ) -> Result<TransitionReceipt, ControlError> {
        let rewrite_generation = self.history.load().rewrite_generation;
        self.open_boundary(swap, rewrite_generation, app)
    }

    /// Ends the app's runs at a new boundary and has the app follow it at
    /// once, never waiting for the session: it takes `swap` up before it starts
    /// another run, and its Boundary event follows in the session's events.
    fn open_boundary(
        &mut self,
        swap: Swap,
        rewrite_generation: u64,
        app: &mut App,
    ) -> Result<TransitionReceipt, ControlError> {
        self.cancels.issue(app.run_id);
        let boundary = self.cancels.open_boundary();
        self.shares.swaps.send(BoundarySwap {
            boundary,
            swap,
            changes: app.change_recorder.load_full().as_deref().cloned(),
            runtimes: None,
        })?;
        let receipt = TransitionReceipt {
            boundary_run_id: boundary,
            rewrite_generation,
        };
        self.follow_boundary(&receipt, app);
        Ok(receipt)
    }

    /// [`Self::transition`] in process. A copy's host takes `on_host` up instead, as it
    /// resolves it, and the app follows the boundary once the host opened it.
    pub(crate) fn transition_or_ask_host(
        &mut self,
        swap: Swap,
        on_host: Transition,
        app: &mut App,
    ) -> Result<TransitionReceipt, ControlError> {
        if self.copied.is_none() {
            return self.transition(swap, app);
        }
        let receipt = self
            .request_transition(on_host, app)?
            .recv()
            .unwrap_or(Err(ControlError::Closed))?;
        self.follow_boundary(&receipt, app);
        Ok(receipt)
    }

    /// Has the session's runtime move it to `target`, reserving its work and recording the
    /// move itself. The boundary the move opens comes on the receiver.
    pub(crate) fn request_rebind(
        &self,
        target: WorkspaceRebindTarget,
        app: &App,
    ) -> Result<flume::Receiver<Result<TransitionReceipt, ControlError>>, ControlError> {
        self.request_transition(Transition::Rebind(Box::new(target)), app)
    }

    fn request_transition(
        &self,
        transition: Transition,
        app: &App,
    ) -> Result<flume::Receiver<Result<TransitionReceipt, ControlError>>, ControlError> {
        self.cancels.issue(app.run_id);
        let (reply, response) = ControlReply::channel();
        self.control
            .request(SessionCommand::Transition { transition, reply }.into())?;
        Ok(response)
    }

    /// Puts `wrap` between the tab and its session's runtime.
    #[cfg(test)]
    pub(crate) fn wrap_control(
        &mut self,
        wrap: impl FnOnce(Arc<dyn SessionControl>) -> Arc<dyn SessionControl>,
    ) {
        self.control = wrap(Arc::clone(&self.control));
    }

    /// What the tab's chats rendered off the loop, for the tab alone.
    pub(crate) fn restore_lane(&self) -> &flume::Receiver<Envelope> {
        &self.restore_lane.1
    }

    pub(crate) fn delivery_reports(&self) -> &flume::Receiver<DeliveryReport> {
        &self.delivery_reports
    }

    /// The boundary the session's runtime last opened, which a restore it ran opens.
    pub(crate) fn runtime_boundary(&self) -> TransitionReceipt {
        TransitionReceipt {
            boundary_run_id: self.cancels.boundary(),
            rewrite_generation: self.history.load().rewrite_generation,
        }
    }

    /// Has the app follow the boundary `receipt` names at once.
    pub(crate) fn follow_boundary(&self, receipt: &TransitionReceipt, app: &mut App) {
        self.queue.move_past_running();
        app.execution_mode = Some(Arc::clone(&self.execution_mode));
        self.apply_to_app(app);
        app.refresh_workflow_cards();
        app.mirror_boundary(receipt);
    }

    /// Runs the session the app now holds on a fresh runtime in this slot,
    /// which the tab attaches as `tab` asks once the session it retires has stopped.
    #[cfg(test)]
    pub(crate) fn open_session(
        &mut self,
        opener: &TabOpener,
        open: Open,
        tab: TabParams,
        app: &mut App,
    ) -> Result<TransitionReceipt, String> {
        let reopening = self.begin_open_session(opener, open, tab, app);
        let opened = reopening
            .opened
            .recv()
            .unwrap_or(Err(REOPEN_ABANDONED.into()));
        self.finish_open_session(*reopening.attach, opened, app)
    }

    /// [`Self::open_session`] up to the open, which waits for the session it retires to stop
    /// and then opens off the caller's thread. [`Self::finish_open_session`] takes up what the
    /// returned receiver answers.
    pub(crate) fn begin_open_session(
        &mut self,
        opener: &TabOpener,
        open: Open,
        mut tab: TabParams,
        app: &mut App,
    ) -> Reopening {
        self.automation_events = None;
        let retiring = self.take_session();
        app.automation = AutomationLink::default();
        self.cancels.issue(app.run_id);
        let boundary_run_id = self.cancels.open_boundary();
        tab.runtime.first_run_id = boundary_run_id;
        let attaching = Attaching::new(&mut tab, self.mcp_config_errors.clone());
        let provider = Arc::clone(&self.model_slot.load().provider);
        let opener = Arc::clone(opener);
        let (answer, opened) = flume::bounded(1);
        smol::spawn(async move {
            if let Some(session) = retiring {
                session.close().await;
            }
            if let Err(error) = provider.reload_auth().await {
                warn!(%error, "failed to reload auth, continuing with existing credentials");
            }
            let _ = answer.send(opener(open, tab).await);
        })
        .detach();
        Reopening {
            opened,
            attach: Box::new(ReopenAttach {
                attaching,
                boundary_run_id,
            }),
        }
    }

    /// Takes up the session [`Self::begin_open_session`] opened in this slot.
    pub(crate) fn finish_open_session(
        &mut self,
        ReopenAttach {
            attaching,
            boundary_run_id,
        }: ReopenAttach,
        opened: Result<NativeAttachment, String>,
        app: &mut App,
    ) -> Result<TransitionReceipt, String> {
        *self = attaching.attached(opened?)?;
        self.cancels.retire_below(boundary_run_id);
        let receipt = TransitionReceipt {
            boundary_run_id,
            rewrite_generation: app.state.session.meta.rewrite_generation,
        };
        // The tab numbers runs on from the session it retired, so readers drop what it sent.
        self.events.reset(
            Some(self.session_id),
            boundary_run_id,
            receipt.rewrite_generation,
        );
        self.attach_app(app);
        app.mirror_boundary(&receipt);
        app.refresh_workflow_cards();
        app.flush_restored_queue();
        Ok(receipt)
    }

    /// Subscribes again in place of the subscription the session cut at its ceiling, and
    /// hands back the snapshot the tab reloads from.
    pub(crate) fn resubscribe(&mut self) -> &SessionSnapshot {
        self.agent_rx = self.events.resubscribe(&self.agent_rx);
        &self.agent_rx.snapshot
    }

    /// Whether the session stopped publishing, its runtime gone.
    pub(crate) fn is_finished(&self) -> bool {
        self.agent_rx.is_disconnected()
    }

    /// Hands exit the close [`Self::begin_close`] started, and what the session still sends
    /// once it has stopped: exit awaits every tab's at once via [`join_all`] instead of paying
    /// a serial timeout per tab, then applies the sessions' last events. The fence stands until
    /// the session's runtime has stopped, however long that outlasts the close.
    pub(crate) fn into_task_and_events(
        mut self,
    ) -> (smol::Task<()>, Option<StopFence>, NativeSubscription) {
        self.begin_close();
        let (closing, fence) = match self.closing.take() {
            Some((closing, fence)) => (closing, Some(fence)),
            None => (smol::spawn(async {}), None),
        };
        (closing, fence, self.agent_rx)
    }
}

/// Wait for every session's close under one shared timeout, not one per session. A close still
/// running by then stops on in the background rather than being cut off mid-stop.
pub(crate) fn join_all(mut tasks: Vec<smol::Task<()>>, timeout: Duration) -> bool {
    info!(
        count = tasks.len(),
        "waiting for agents to finish (timeout {timeout:?})"
    );
    let finished = smol::block_on(future::or(
        async {
            for task in &mut tasks {
                task.await;
            }
            true
        },
        async {
            smol::Timer::after(timeout).await;
            false
        },
    ));
    if !finished {
        warn!("agents did not finish within {timeout:?}, leaving their stops running");
        tasks.into_iter().for_each(smol::Task::detach);
    }
    finished
}

/// Wakes the app whenever `tasks` change.
struct BackgroundWake {
    tasks: TaskRuntime,
    rx: flume::Receiver<()>,
    _notifier: smol::Task<()>,
}

impl BackgroundWake {
    fn new(tasks: TaskRuntime) -> Self {
        let (wake_tx, rx) = flume::bounded(1);
        let watched = tasks.clone();
        let notifier = smol::spawn(async move {
            loop {
                let changed = watched.listen();
                if wake_tx.send_async(()).await.is_err() {
                    break;
                }
                changed.await;
            }
        });
        Self {
            tasks,
            rx,
            _notifier: notifier,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::thread;
    use std::time::Instant;

    use caudra_acp::still_stopping_notice;
    use caudra_agent::automation::manager::GOAL_ACTIVE;
    use caudra_agent::automation::store::AutomationStore;
    use caudra_agent::automation::testing::{AutomationFixture, BootHold};
    use caudra_agent::automation::workflows::NO_WORKFLOWS;
    use caudra_agent::headless::{Refusable, Refuse};
    use caudra_agent::prompt::profile::{PROFILE_DIR, PROFILE_EXTENSION, PromptProfileCatalog};
    use caudra_agent::prompt::{
        CONFIGURATION_CHANGED_MARKER, CONFIGURATION_RESTORED_PROMPT, ENVIRONMENT_MARKER,
        INSTRUCTIONS_CHANGED_MARKER, INSTRUCTIONS_RESTORED_PROMPT, MEMORY_UPDATED_MARKER,
    };
    use caudra_agent::restart::{StopCause, nudge};
    use caudra_agent::session::SessionEvent;
    use caudra_agent::session::StartContextHold;
    use caudra_agent::session::control::{Controller, QueueLane};
    use caudra_agent::tools::native::plan::PlanTarget;
    use caudra_agent::tools::profile_policy::PLAN_TOOL_NAME;
    use caudra_agent::tools::test_support::NamedMock;
    use caudra_agent::tools::{TODOWRITE_TOOL_NAME, ToolAudience, ToolRegistry};
    use caudra_agent::types::CompactOutcome;
    use caudra_agent::{
        AgentConfig, AgentEvent, AgentInput, HistorySnapshot, McpPromptRef, PromptAdmission,
        QueueDelivery, QueueItemId,
    };
    use caudra_automation::event::StartedBy;
    use caudra_automation::host::{Failure, FailureKind};
    use caudra_automation::request::{AutomationRequest, AutomationResponse, ProfileArming};
    use caudra_automation::snapshot::{ActionRow, ActionStatus, AutomationEvent, AutomationState};
    use caudra_config::{Feature, FeatureFlags};
    use caudra_providers::Model;
    use caudra_providers::provider::{BoxFuture, Provider};
    use caudra_providers::{
        AgentError, CacheKey, ContentBlock, ModelInfo, ProviderEvent, RequestOptions, Role,
        StopReason, StreamResponse,
    };
    use caudra_storage::StateDir;
    use caudra_storage::sessions::{
        PermissionMode, SessionLease, SessionMeta, StoredQueuedPrompt, hold_lease_catalog,
    };
    use caudra_workflow::{LaunchRequest, WorkflowRequest, WorkflowResponse};
    use caudra_workspace::PlanRef;
    use futures_lite::future;
    use serde_json::Value;
    use smol::Timer;
    use tempfile::TempDir;
    use test_case::test_case;

    use crate::app::tests::{PendingProvider, test_app};
    use crate::app::{Mode, PlanState};
    use crate::components::Action;
    use crate::test_host::{
        Tab, app_session, attaching, lease, runtime_automations, runtime_context,
        runtime_model_route, runtime_queue, runtime_session_goal, runtime_workflow, stop_barrier,
    };
    #[cfg(unix)]
    use crate::test_host::{host_tab_on, remote_opener, serving_host};
    use crate::{AppSession, SessionTab, await_stops};

    use super::shared_queue::{QueueItem, QueuedMessage};

    use super::*;
    use caudra_storage::id::MessageId;

    const LONG_TIMEOUT: Duration = Duration::from_secs(60);
    const HOLD_RETOLD: &str = "a copy's tab must tell its host each change of a hold once";
    const SHORT_TIMEOUT: Duration = Duration::from_millis(50);
    const EXECUTOR_DEADLINE: Duration = Duration::from_secs(10);
    const LEASE_POLL: Duration = Duration::from_millis(10);
    const EXECUTOR_STALLED: &str = "letting go of the lease stalled the executor";
    const BOUNDARY_NOT_TAKEN_UP: &str = "the loop never took up the transition";
    const LEASE_KEPT: &str = "the agent task never let go of the session lease";
    const PROBE_TEXT: &str = "probe-through-old-sender";
    const SUBSCRIBER_STALLED: &str = "native subscriber lost the respawn probe";
    const PROBE_CROSSED_SESSIONS: &str =
        "a sender of the session the tab left must not reach the session it switched to";
    const RESTORED_TEXT: &str = "restored-queued-message";
    const RESUMED_HISTORY_TEXT: &str = "resumed-conversation";
    const PLAN_PATH: &str = ".caudra/plans/runtime-mode.md";
    const PLAN_REF: &str = "plan-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const COMMITTED_MODEL: &str = "committed-model";
    const SELECTED_MODEL: &str = "pending-model";
    const ROUTE_REQUEST_MISSING: &str = "runtime did not request the expected model route";
    const CONTINUE_STARTED_NO_RUN: &str = "/continue started no run";
    const REVIEW_WORKFLOW: &str = "review-changes";
    const WORKFLOW_BUDGET: u32 = 1;
    const STARTER: &str = "starter";
    const ATTACH_WAITED_ON_BOOT: &str = "the tab must attach while its automations still boot";
    const ATTACH_WAITED_ON_CONTEXT: &str = "the tab must attach while its context is still counted";
    const CONTEXT_NEVER_LANDED: &str = "the counted context must land once the count goes on";
    const STARTER_FIELDS: &str = r#"triggers: [{ kind: "armed" }], workflows: ["review-changes"]"#;
    const START_BODY: &str =
        r#"await start_workflow("review-changes", { scope: "main" }, { agent_budget: 1 });"#;
    const WATCHER: &str = "watcher";
    const WATCHER_FIELDS: &str = r#"triggers: [{ kind: "workflow_finished", workflows: ["review-changes"], statuses: ["interrupted"] }]"#;
    const WATCHER_BODY: &str = r#"await notify("interrupted");"#;
    const FIRING_LIMIT: usize = 16;
    const AUTOMATIONS_STARTED: &str = "the automation runtime started";
    const AUTOMATION_EVENTS_STOPPED: &str = "the automation runtime stopped publishing";
    const ONE_ACTION: &str = "the firing made one call";
    const RUN_REACHED: &str = "the start reached the session's workflow runtime";
    const EMPTY_TAB_STORED: &str = "an arming must store the empty session it binds to";
    const NO_FIRING_FOR_TEARDOWN: &str =
        "a run interrupted by the shutdown must not reach automations that are going away";
    const PLAN_KEEPS_WORK: &str = "a TUI session entering plan must keep its workflow runs going";
    const ANSWER_TEXT: &str = "answered";
    const NO_REQUEST: &str = "the turn never reached the provider";
    const PLAN_UNNAMED: &str = "a run in a plan must be offered the plan tool";
    const PLAN_KEPT_AFTER_HANDOFF: &str =
        "a run the tab prompted without a plan must not work in the one it handed off";
    /// The run a fresh session's first prompt queues under.
    const FIRST_RUN: u64 = 0;
    const PROFILE_NAME: &str = "review";
    const SYSTEM_PROMPT_COMMAND: &str = "/system-prompt";
    const EDIT_DIVERGED: &str =
        "a remote tab must note an edit to its host's profile as the host's own tab does";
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
    const COURIER: &str = "courier";
    const COURIER_MESSAGE: &str = "check CI";
    const GOALS: &str = "goals";
    const GOAL: &str = "the tests pass";
    const OTHER_GOAL: &str = "the build is green";
    const ARMED_FIELDS: &str = r#"triggers: [{ kind: "armed" }]"#;
    const DELIVERED_AS_AUTOMATION: &str =
        "the tab's runtime must start a delivery's turn with its message once the tab lets it";
    const REFUSAL_REACHED_TAB: &str =
        "a goal delivery the active goal refuses must reach the tab as the runtime's notice";
    const STOP_NEVER_REACHED: &str = "the session's stop never reached its runtime's guard";
    const STOPPED_EARLY: &str = "the close must still run once the UI's deadline passed";
    const SECOND_RUNTIME: &str = "a tab reopened beside the runtime still stopping its session";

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

    #[test]
    fn a_hold_said_again_goes_untold() {
        let mut said = None;
        let told: Vec<bool> = [true, true, false, false, true]
            .iter()
            .map(|now| note(&mut said, now))
            .collect();

        assert_eq!(told, [true, false, true, false, true], "{HOLD_RETOLD}");
    }

    /// Opens a session other than `app`'s, holding `history`, so the next respawn switches
    /// the tab to `app`'s.
    fn open_elsewhere(tab: &Tab, app: &App, history: &[Message]) -> AgentHandles {
        open_elsewhere_with(tab, app, history, opening_config(FeatureFlags::NONE))
    }

    /// [`open_elsewhere`], under `config` from the start.
    fn open_elsewhere_with(
        tab: &Tab,
        app: &App,
        history: &[Message],
        config: AgentConfig,
    ) -> AgentHandles {
        let mut session = AppSession::new(&app.state.session.model, &app.state.session.cwd);
        session.append_history(&HistorySnapshot::new(crate::history_items(history)), 0);
        let lease = Arc::new(SessionLease::acquire(&app.storage, session.id).unwrap());
        tab.attach(session, lease, app, config)
    }

    /// The settings a tab's first session opens with.
    fn opening_config(features: FeatureFlags) -> AgentConfig {
        AgentConfig {
            features,
            summarize_memory: false,
            generate_titles: false,
            ..Default::default()
        }
    }

    /// A test app and its tab, whose sessions run on `provider`.
    fn tab_on(provider: Arc<dyn Provider>) -> (App, Tab) {
        let app = test_app();
        let tab = Tab::new(&app.storage, &app, provider);
        (app, tab)
    }

    fn stub_tab() -> (App, Tab) {
        tab_on(Arc::new(StubProvider(None)))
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

    /// Takes `run` for the next run, moving it on as the app does for each run it starts.
    fn next_run(run: &mut u64) -> u64 {
        let taken = *run;
        *run += 1;
        taken
    }

    /// Queues a prompt under the next of `runs` and returns the request it sent.
    fn ask(handles: &AgentHandles, received: &flume::Receiver<Request>, runs: &mut u64) -> Request {
        ask_in(handles, received, runs, None)
    }

    /// [`ask`], with the prompt naming `plan` as the tab names the plan it works in.
    fn ask_in(
        handles: &AgentHandles,
        received: &flume::Receiver<Request>,
        runs: &mut u64,
        plan: Option<PlanTarget>,
    ) -> Request {
        handles.queue.sender().push(QueueItem::Message {
            text: PROBE_TEXT.into(),
            prepared: false,
            image_count: 0,
            paste_ranges: Vec::new(),
            input: Box::new(AgentInput {
                message: PROBE_TEXT.into(),
                mode: AgentMode::Build,
                plan,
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
            run_id: next_run(runs),
            admission: PromptAdmission::Queue,
            displayed: true,
            controller: None,
        });
        received.recv_timeout(LONG_TIMEOUT).expect(NO_REQUEST)
    }

    /// Once a Clear-and-Implement hands the plan to another session, the tab's next prompt
    /// names none, and its run must not take the one an earlier run worked in.
    #[test]
    fn a_plan_the_tab_handed_off_stays_out_of_its_next_run() {
        crate::components::register_native_tools();
        let (requests, received) = flume::unbounded();
        let (app, tab) = tab_on(Arc::new(PrefixRecorder(requests)));
        let handles = open_elsewhere(&tab, &app, &[]);
        let plan = PathBuf::from(&app.state.session.cwd).join(PLAN_PATH);
        let mut runs = FIRST_RUN;
        let offers_plan = |request: &Request| {
            tool_names(&request.tools)
                .iter()
                .any(|name| name == PLAN_TOOL_NAME)
        };

        let planned = ask_in(
            &handles,
            &received,
            &mut runs,
            Some(PlanTarget::Local(plan)),
        );
        let next = ask(&handles, &received, &mut runs);

        assert!(offers_plan(&planned), "{PLAN_UNNAMED}");
        assert!(!offers_plan(&next), "{PLAN_KEPT_AFTER_HANDOFF}");
        handles.cancel();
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
        let (app, tab) = tab_on(Arc::new(PrefixRecorder(requests)));
        let handles = open_elsewhere(&tab, &app, &[]);
        let prompt = McpPromptRef {
            qualified_name: BATCH_PROMPT.into(),
            arguments: Default::default(),
        };
        let expected = smol::block_on(caudra_agent::mcp::prompt_preamble(None, &prompt, false))
            .unwrap_err()
            .user_message();
        let queue = runtime_queue(&handles);
        queue.sender().set_paused(true);
        queue.sender().set_delivery(QueueDelivery::TogetherNextTurn);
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
            queue.sender().push(QueueItem::Message {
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
        handles.allow_next_turn(true);
        queue.sender().set_paused(false);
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
                let (app, tab) =
                    tab_on(Arc::new(ControlledCompactionProvider { requests, replies }));
                let handles = Box::new(open_elsewhere_with(
                    &tab,
                    &app,
                    &[Message::user(RESUMED_HISTORY_TEXT.into())],
                    turns_only(),
                ));
                let message_id = MessageId::generate();
                let id = runtime_queue(&handles).sender().push(QueueItem::Compact {
                    run_id: FIRST_RUN,
                    message_id: Some(message_id),
                    controller: Some(Controller {
                        id: ControllerId::generate(),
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
                    CompactOutcome::Cancelled => {}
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
                            if expected == CompactOutcome::Cancelled {
                                handles
                                    .run_command(AgentCommand::Cancel {
                                        run_id: envelope.run_id,
                                    })
                                    .unwrap();
                            }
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
        let (app, tab) = tab_on(Arc::new(PrefixRecorder(requests)));
        let mut handles = open_elsewhere(&tab, &app, &initial);
        handles.publish_settings(Settings {
            config: AgentConfig {
                disabled_tools: [TODOWRITE_TOOL_NAME.to_owned()].into_iter().collect(),
                ..turns_only()
            },
            prompt_profiles: Arc::default(),
            mcp: None,
        });
        let mut runs = FIRST_RUN;
        handles
            .queue
            .sender()
            .push(QueueItem::compact(next_run(&mut runs)));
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
            caudra_agent::prompt::MEMORY_REFRESHED_PROMPT,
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

        let next = ask(&handles, &received, &mut runs);
        let next_events = finished_events(&handles);
        assert_eq!(next.system, before.system);
        assert_eq!(next.tools, before.tools.to_string());
        assert!(next_events.iter().all(|event| !matches!(event,
            AgentEvent::Injected { text, .. }
                if [ENVIRONMENT_MARKER, INSTRUCTIONS_CHANGED_MARKER, MEMORY_UPDATED_MARKER, CONFIGURATION_CHANGED_MARKER]
                    .iter().any(|marker| text.contains(marker))
        )));
        assert!(received.is_empty());
        handles.close();
    }

    #[test]
    fn a_configuration_change_keeps_the_cached_prefix_until_a_rebuild() {
        crate::components::register_native_tools();
        let (requests, received) = flume::unbounded();
        let (app, tab) = tab_on(Arc::new(PrefixRecorder(requests)));
        let mut handles = open_elsewhere(&tab, &app, &[]);
        let model_slot = &tab.model_slot;
        let mut runs = FIRST_RUN;
        let first = ask(&handles, &received, &mut runs);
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
        let kept = ask(&handles, &received, &mut runs);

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
        let rebuilt = ask(&handles, &received, &mut runs);

        assert!(!tool_names(&rebuilt.tools).contains(&TODOWRITE_TOOL_NAME.to_owned()));
        assert!(
            rebuilt
                .conversation
                .contains(CONFIGURATION_RESTORED_PROMPT.trim())
        );
        handles.close();
    }

    #[test]
    fn the_shared_sidecars_publish_the_prefix_a_turn_sends() {
        let (requests, received) = flume::unbounded();
        let (app, tab) = tab_on(Arc::new(PrefixRecorder(requests)));
        let mut handles = open_elsewhere(&tab, &app, &[]);
        let mut runs = FIRST_RUN;
        let sent = ask(&handles, &received, &mut runs);
        let published = handles.btw_prompt.load_full();
        assert_eq!(published.system, sent.system);
        assert_eq!(published.tools.to_string(), sent.tools);
        handles.close();
    }

    #[test]
    fn a_respawned_loop_declares_the_tools_of_the_injected_registry() {
        const SESSION_TOOL: &str = "session_scoped";
        const INJECTED_IGNORED: &str = "the turn declared tools from another registry";
        let (requests, received) = flume::unbounded();
        let (mut app, mut tab) = tab_on(Arc::new(PrefixRecorder(requests)));
        let mut handles = open_elsewhere(&tab, &app, &[]);
        let registry = Arc::new(ToolRegistry::new());
        registry
            .register(
                Arc::new(NamedMock::new(SESSION_TOOL, ToolAudience::MAIN)),
                NamedMock::source(),
            )
            .unwrap();
        tab.registry = registry;
        respawn(&mut handles, &tab, &mut app);

        let request = ask(&handles, &received, &mut app.run_id);
        assert_eq!(
            tool_names(&request.tools),
            [SESSION_TOOL],
            "{INJECTED_IGNORED}"
        );
        assert!(!ToolRegistry::global().has(SESSION_TOOL));
        handles.close();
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
    fn reload_profiles(
        handles: &mut AgentHandles,
        tab: &mut Tab,
        app: &mut App,
        catalog: PromptProfileCatalog,
    ) {
        let catalog = Arc::new(catalog);
        app.adopt_prompt_profiles(&catalog);
        tab.prompt_profiles = Arc::clone(&catalog);
        handles.publish_settings(Settings {
            config: turns_only(),
            prompt_profiles: catalog,
            mcp: None,
        });
    }

    /// A tab whose agent runs the `review` profile as first saved, and records
    /// each request it sends.
    fn running_loaded_profile(dir: &TempDir) -> (AgentHandles, Tab, App, flume::Receiver<Request>) {
        crate::components::register_native_tools();
        let (requests, received) = flume::unbounded();
        let (mut app, mut tab) = tab_on(Arc::new(PrefixRecorder(requests)));
        let mut handles = open_elsewhere(&tab, &app, &[]);
        let loaded = reread_profiles(dir, Some(LOADED_PROFILE));
        app.state.system_prompt_profile = loaded.get(PROFILE_NAME);
        app.state.system_prompt_profile_name = PROFILE_NAME.into();
        reload_profiles(&mut handles, &mut tab, &mut app, loaded);
        respawn(&mut handles, &tab, &mut app);
        (handles, tab, app, received)
    }

    #[test]
    fn manual_compaction_rebuilds_the_profile_for_the_effective_conversation_model() {
        let dir = TempDir::new().unwrap();
        let (mut handles, mut tab, mut app, received) = running_loaded_profile(&dir);
        let model_slot = Arc::clone(&tab.model_slot);
        let first = ask(&handles, &received, &mut app.run_id);
        finished_events(&handles);
        assert!(first.system.contains(LOADED_PROFILE));
        reload_profiles(
            &mut handles,
            &mut tab,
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
        handles
            .queue
            .sender()
            .push(QueueItem::compact(next_run(&mut app.run_id)));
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
        let next = ask(&handles, &received, &mut app.run_id);
        finished_events(&handles);
        assert_eq!(next.system, prompt.system);
        assert_eq!(next.tools, prompt.tools.to_string());
        handles.close();
    }

    /// `/new` and `/cd` respawn the agent from the profile the tab holds, and a
    /// respawn drops the settings the old agent had yet to adopt.
    #[test]
    fn a_respawned_agent_builds_from_the_profile_as_last_reloaded() {
        let dir = TempDir::new().unwrap();
        let (mut handles, mut tab, mut app, received) = running_loaded_profile(&dir);
        let loaded = ask(&handles, &received, &mut app.run_id);
        assert!(loaded.system.contains(LOADED_PROFILE));

        reload_profiles(
            &mut handles,
            &mut tab,
            &mut app,
            reread_profiles(&dir, Some(EDITED_PROFILE)),
        );
        respawn(&mut handles, &tab, &mut app);

        let respawned = ask(&handles, &received, &mut app.run_id);
        assert!(respawned.system.contains(EDITED_PROFILE), "{STALE_PROFILE}");
        assert!(
            !respawned.system.contains(LOADED_PROFILE),
            "{STALE_PROFILE}"
        );
        handles.close();
    }

    /// Each turn checks that the session's profile resolves, so profiles read
    /// again without it must stop neither the session nor the agent `/new`
    /// respawns.
    #[test_case(None ; "deleted")]
    #[test_case(Some(BROKEN_PROFILE) ; "broken")]
    fn a_session_runs_on_the_profile_it_loaded_once_the_file_is_lost(saved: Option<&str>) {
        let dir = TempDir::new().unwrap();
        let (mut handles, mut tab, mut app, received) = running_loaded_profile(&dir);
        ask(&handles, &received, &mut app.run_id);

        reload_profiles(
            &mut handles,
            &mut tab,
            &mut app,
            reread_profiles(&dir, saved),
        );
        let adopted = ask(&handles, &received, &mut app.run_id);
        respawn(&mut handles, &tab, &mut app);
        let respawned = ask(&handles, &received, &mut app.run_id);

        assert!(adopted.system.contains(LOADED_PROFILE), "{PROFILE_DROPPED}");
        assert!(
            respawned.system.contains(LOADED_PROFILE),
            "{PROFILE_DROPPED}"
        );
        handles.close();
    }

    /// `/system-prompt` notes an edit by weighing the profile the bound prompt
    /// was built from against the tab's, so the prompt keeps naming the old
    /// profile for as long as it carries the old text.
    #[test]
    fn a_bound_prompt_names_its_profile_until_a_rebuild() {
        let dir = TempDir::new().unwrap();
        let (mut handles, mut tab, mut app, received) = running_loaded_profile(&dir);
        let model_slot = Arc::clone(&tab.model_slot);
        ask(&handles, &received, &mut app.run_id);
        reload_profiles(
            &mut handles,
            &mut tab,
            &mut app,
            reread_profiles(&dir, Some(EDITED_PROFILE)),
        );
        let outdated = || {
            handles
                .btw_prompt
                .load()
                .outdated_by(app.state.system_prompt_profile.as_deref())
        };

        let kept = ask(&handles, &received, &mut app.run_id);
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
        let rebuilt = ask(&handles, &received, &mut app.run_id);

        assert!(rebuilt.system.contains(EDITED_PROFILE));
        assert!(!outdated(), "{EDIT_UNNOTED}");
        handles.close();
    }

    #[test]
    fn agent_task_holds_the_session_lease_until_termination() {
        let temp = tempfile::TempDir::new().unwrap();
        let state_dir = caudra_storage::StateDir::from_path(temp.path().to_path_buf());
        let (_tab, mut handles, id, lease) = leased_session(&state_dir);
        drop(lease);

        assert!(matches!(
            SessionLease::acquire(&state_dir, id),
            Err(caudra_storage::sessions::SessionError::SessionInUse { .. })
        ));

        handles.close();
        assert!(lease_freed(&state_dir, id), "{LEASE_KEPT}");
    }

    /// An agent task holding the last share of its session's lease lets go
    /// of it off the executor, so a process keeping the lock every lease
    /// shares stalls no other task, and the lease still comes free after.
    #[test]
    fn a_cancelled_agent_lets_go_of_its_lease_off_the_executor() {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let (_tab, handles, id, lease) = leased_session(&state_dir);
        drop(lease);
        let catalog = hold_lease_catalog(&state_dir).unwrap();

        let executor_ran = smol::block_on(future::or(
            async {
                let (closing, _, _events) = handles.into_task_and_events();
                closing.await;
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

    /// A tab over `state_dir`, a session it opened there, and the test's share of its lease.
    fn leased_session(state_dir: &StateDir) -> (Tab, AgentHandles, SessionId, Arc<SessionLease>) {
        let app = test_app();
        let tab = Tab::new(state_dir, &app, Arc::new(StubProvider(None)));
        let session = AppSession::new(&app.state.session.model, &app.state.session.cwd);
        let id = session.id;
        let lease = Arc::new(SessionLease::acquire(state_dir, id).unwrap());
        let handles = tab.attach(
            session,
            Arc::clone(&lease),
            &app,
            opening_config(FeatureFlags::NONE),
        );
        (tab, handles, id, lease)
    }

    /// Whether `id`'s lease comes free within [`LONG_TIMEOUT`], since the
    /// last share is let go of on a thread of its own.
    fn lease_freed(state_dir: &StateDir, id: SessionId) -> bool {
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

    /// Takes up `app`'s session as the event loop's restore does: in place when the tab runs it
    /// already, else on a session the tab opens for it.
    /// Whether `/system-prompt` notes an edit to the profile the bound prompt was built from,
    /// once the reads it asked for landed.
    fn notes_an_edit(app: &mut App) -> bool {
        app.run_cmdline(SYSTEM_PROMPT_COMMAND, 0).unwrap();
        for landing in app.take_pending_answers() {
            smol::block_on(landing)(app);
        }
        app.run_cmdline(SYSTEM_PROMPT_COMMAND, 0).unwrap();
        app.system_prompt_modal.edited()
    }

    /// A remote tab learns from its host whether the profile its host's prompt was built from
    /// was edited since, as the host's own tab reads it from the profile it holds.
    #[cfg(unix)]
    #[test_case(EDITED_PROFILE => true ; "edited")]
    #[test_case(LOADED_PROFILE => false ; "saved_unchanged")]
    fn a_remote_tab_notes_an_edited_profile_as_the_hosts_tab_does(saved: &str) -> bool {
        let dir = TempDir::new().unwrap();
        crate::components::register_native_tools();
        let (requests, received) = flume::unbounded();
        let (mut app, mut tab) = tab_on(Arc::new(PrefixRecorder(requests)));
        let host = serving_host(app.storage.clone(), crate::components::test_model());
        tab.opener = host_tab_on(&host);
        let mut handles = open_elsewhere(&tab, &app, &[]);
        let loaded = reread_profiles(&dir, Some(LOADED_PROFILE));
        app.state.system_prompt_profile = loaded.get(PROFILE_NAME);
        app.state.system_prompt_profile_name = PROFILE_NAME.into();
        reload_profiles(&mut handles, &mut tab, &mut app, loaded);
        respawn(&mut handles, &tab, &mut app);
        ask(&handles, &received, &mut app.run_id);
        reload_profiles(
            &mut handles,
            &mut tab,
            &mut app,
            reread_profiles(&dir, Some(saved)),
        );
        let session = app.state.session.id;
        let publication =
            smol::block_on(host.publisher().publish(session, AgentMode::Build)).unwrap();
        let mut remote_app = test_app();
        let mut remote = AgentHandles::attach(
            &remote_opener(&host),
            Open::Running { session },
            tab.params(&remote_app, turns_only(), Arc::default()),
            McpConfigErrors::new(PathBuf::new()),
        )
        .unwrap();
        remote.attach_app(&mut remote_app);

        let noted_locally = notes_an_edit(&mut app);
        let noted_remotely = notes_an_edit(&mut remote_app);
        remote.close();
        drop(publication);
        handles.close();

        assert_eq!(noted_remotely, noted_locally, "{EDIT_DIVERGED}");
        noted_locally
    }

    /// A remote tab's copy reloads from its host's snapshot when its events pass their ceiling,
    /// and a tab in process keeps every event until it replays more than one run.
    #[test]
    fn only_a_remote_tab_cuts_its_events_at_their_ceiling() {
        let (app, mut tab) = tab_on(Arc::new(PendingProvider));
        let host = serving_host(app.storage.clone(), crate::components::test_model());
        tab.opener = host_tab_on(&host);
        let mut local = tab.open_app(&app, turns_only());
        let session = app.state.session.id;
        let publication =
            smol::block_on(host.publisher().publish(session, AgentMode::Build)).unwrap();
        let mut remote = AgentHandles::attach(
            &remote_opener(&host),
            Open::Running { session },
            tab.params(&test_app(), turns_only(), Arc::default()),
            McpConfigErrors::new(PathBuf::new()),
        )
        .unwrap();

        let cuts = (local.cut_at_ceiling, remote.cut_at_ceiling);
        remote.close();
        drop(publication);
        local.close();

        assert_eq!(cuts, (false, true));
    }

    fn respawn(handles: &mut AgentHandles, tab: &Tab, app: &mut App) {
        if handles.runs_session(app.state.session.id) {
            let events = handles.events.subscribe();
            let rewrite_generation = app.state.session.meta.rewrite_generation;
            let receipt = handles
                .restore(Vec::new(), rewrite_generation, None, app)
                .unwrap();
            await_boundary(&events, receipt.boundary_run_id);
            return;
        }
        let open = attaching(app_session(app), lease(app), app);
        let params = tab.params(app, turns_only(), Arc::clone(handles.path_locks()));
        handles
            .open_session(&tab.opener, open, params, app)
            .unwrap();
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
    /// still deliver, and restored queue items must land in the freshly wired
    /// queue, not the one that just died. What the senders send reaches the
    /// tab while it runs their session, and never the session it switched to.
    #[test_case(true; "same_session")]
    #[test_case(false; "next_session")]
    fn respawn_twice_keeps_channel_and_delivers_restored_queue(same_session: bool) {
        let (mut app, tab) = stub_tab();
        let mut handles = if same_session {
            tab.open_app(&app, opening_config(FeatureFlags::NONE))
        } else {
            open_elsewhere(&tab, &app, &[])
        };
        let pre_gen1_sender =
            caudra_agent::EventSender::new(handles.agent_tx.clone(), crate::app::RESTORE_RUN_ID);

        let run_id_before = app.run_id;
        respawn(&mut handles, &tab, &mut app);
        assert_eq!(app.run_id, run_id_before + 1);

        app.state.session_mut().meta.queued_messages =
            vec![caudra_storage::sessions::StoredQueuedPrompt {
                text: RESTORED_TEXT.into(),
                mode: None,
                images: Vec::new(),
                paste_ranges: Vec::new(),
            }];
        respawn(&mut handles, &tab, &mut app);
        assert_eq!(
            app.run_id,
            run_id_before + 2,
            "each respawn must bump run_id exactly once"
        );
        app.flush_restored_queue();

        let delivered = pre_gen1_sender.send(AgentEvent::TextDelta {
            text: PROBE_TEXT.into(),
        });
        if same_session {
            delivered.expect("pre-generation-1 sender must still deliver after two respawns");
        } else {
            assert!(delivered.is_err(), "{PROBE_CROSSED_SESSIONS}");
        }

        // The respawned loop claims the restored item as soon as the flush
        // wakes it, so reading the queue here races that claim. Count what
        // the loop reports instead: `claim_idle` removes an item before
        // `QueueItemConsumed` announces it, so the queue has settled by the
        // time the event lands and a second copy would still be sitting in
        // it.
        let mut probe_seen = false;
        let mut consumed = Vec::new();
        while !((probe_seen || !same_session) && !consumed.is_empty()) {
            let envelope = handles
                .agent_rx
                .recv_timeout(LONG_TIMEOUT)
                .expect("probe or restored queue item never reached the tab channel");
            match envelope.event {
                ref event if is_probe(event) => probe_seen = true,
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

    fn held_ids(handles: &AgentHandles) -> Vec<QueueItemId> {
        handles
            .queue
            .entries()
            .into_iter()
            .filter(|entry| entry.lane == QueueLane::Held)
            .map(|entry| entry.id)
            .collect()
    }

    #[test]
    fn a_live_respawn_keeps_each_held_prompt_once_under_its_id() {
        const HELD_ONCE: &str =
            "a live respawn holds what the tab held, once and under the same id";
        let (mut app, tab) = stub_tab();
        let mut handles = open_elsewhere(&tab, &app, &[]);
        handles.attach_app(&mut app);
        let held = StoredQueuedPrompt {
            text: RESTORED_TEXT.into(),
            mode: None,
            images: Vec::new(),
            paste_ranges: Vec::new(),
        };
        handles.queue.restore(&SessionMeta {
            held_queued_messages: vec![held.clone()],
            ..SessionMeta::default()
        });
        let ids = held_ids(&handles);
        let meta = &mut app.state.session_mut().meta;
        meta.held_queued_messages = vec![held];
        meta.queued_messages = vec![StoredQueuedPrompt {
            text: PROBE_TEXT.into(),
            mode: None,
            images: Vec::new(),
            paste_ranges: Vec::new(),
        }];

        respawn(&mut handles, &tab, &mut app);

        assert_eq!(held_ids(&handles), ids, "{HELD_ONCE}");
        assert_eq!(app.queue.held_prompts().count(), 1, "{HELD_ONCE}");
    }

    fn is_probe(event: &AgentEvent) -> bool {
        matches!(event, AgentEvent::TextDelta { text } if text == PROBE_TEXT)
    }

    /// The loop being replaced may still be finishing a write when the new one
    /// starts its own, so both have to queue on the same locks.
    #[test]
    fn respawn_keeps_the_lock_domain() {
        let (mut app, tab) = stub_tab();
        let mut handles = open_elsewhere(&tab, &app, &[]);
        let before = Arc::clone(handles.path_locks());
        respawn(&mut handles, &tab, &mut app);
        assert!(Arc::ptr_eq(handles.path_locks(), &before));
    }

    #[test]
    fn native_subscriber_survives_respawn_with_the_same_run_fence() {
        let (mut app, tab) = stub_tab();
        let mut handles = tab.open_app(&app, opening_config(FeatureFlags::NONE));
        let subscriber = handles.events.subscribe();
        let sender = handles.agent_tx.clone();
        respawn(&mut handles, &tab, &mut app);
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
        let (mut app, tab) = stub_tab();
        let mut handles = if same_session {
            tab.open_app(&app, opening_config(FeatureFlags::NONE))
        } else {
            open_elsewhere(&tab, &app, &[])
        };
        handles.apply_to_app(&mut app);
        app.state.session_mut().meta.rewrite_generation = stored;
        handles.history.store(Arc::new(HistorySnapshot {
            rewrite_generation: mirrored,
            ..HistorySnapshot::new(Vec::new())
        }));
        if reloaded {
            app.shared_history = None;
        }
        respawn(&mut handles, &tab, &mut app);
        assert_eq!(handles.history.load().rewrite_generation, expected);
        assert_eq!(app.agent_rewrite_generation, expected);
    }

    #[test_case(AgentMode::Build; "build")]
    #[test_case(AgentMode::ReadOnly; "read_only")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()); "plan")]
    fn task_host_without_workflows_tracks_live_session_and_respawn(mode: AgentMode) {
        let (mut app, tab) = stub_tab();
        let mut handles = open_elsewhere(&tab, &app, &[]);
        let model_slot = &tab.model_slot;
        handles.apply_to_app(&mut app);
        let host = Arc::clone(handles.task_host.as_ref().unwrap());
        assert!(handles.workflow_handle().is_none());
        assert!(Arc::ptr_eq(app.task_host.as_ref().unwrap(), &host));
        assert!(Arc::ptr_eq(&host.permissions, &tab.permissions));
        assert!(Arc::ptr_eq(&host.path_locks, handles.path_locks()));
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

        respawn(&mut handles, &tab, &mut app);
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
        let (mut app, tab) = stub_tab();
        app.state.mode = if planning { Mode::Build } else { Mode::Plan };
        app.state.applied_mode = if planning { Mode::Plan } else { Mode::Build };
        app.state.plan = PlanState::Drafting(PLAN_PATH.into());
        let handles = open_elsewhere(&tab, &app, &[]);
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
        let (mut app, tab) = stub_tab();
        let mut handles = tab.open_app(&app, opening_config(FeatureFlags::NONE));
        let model_slot = &tab.model_slot;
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

        respawn(&mut handles, &tab, &mut app);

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
        let (mut app, tab) = stub_tab();
        let mut handles = open_elsewhere(&tab, &app, &[]);
        let old_mode = Arc::clone(&handles.execution_mode);
        let old_route = Arc::clone(&handles.effective_model_slot);
        app.state.mode = if planning { Mode::Plan } else { Mode::Build };
        app.state.applied_mode = app.state.mode;
        app.state.plan = PlanState::Drafting(PLAN_PATH.into());
        let expected = app.execution_agent_mode();

        respawn(&mut handles, &tab, &mut app);

        assert!(!Arc::ptr_eq(&handles.execution_mode, &old_mode));
        assert!(!Arc::ptr_eq(&handles.effective_model_slot, &old_route));
        assert_eq!(app.execution_agent_mode(), expected);
    }

    #[test]
    fn a_workflow_question_stays_answerable_after_the_main_loop_respawns() {
        let (mut app, tab) = stub_tab();
        Arc::make_mut(&mut app.state.session)
            .save(&app.storage)
            .unwrap();
        let mut handles = tab.open_app(
            &app,
            opening_config(FeatureFlags::NONE.with(Feature::Workflows)),
        );
        let broker = Arc::clone(&handles.answers);
        let question = smol::block_on(broker.ask(
            &caudra_agent::EventSender::new(flume::unbounded().0, 0),
            caudra_agent::types::QuestionEvent::default(),
        ));

        respawn(&mut handles, &tab, &mut app);

        assert!(
            app.answers
                .as_ref()
                .unwrap()
                .answer(question.request_id(), PROBE_TEXT.into())
        );
        assert_eq!(question.try_recv().unwrap(), PROBE_TEXT);
        handles.close();
    }

    /// Opens `tab` in `mode` on a committed model with another one selected but not yet in
    /// force, and reads the model each request names.
    fn open_with_pending_model(
        app: &mut App,
        tab: &Tab,
        features: FeatureFlags,
        mode: &AgentMode,
    ) -> (AgentHandles, flume::Receiver<String>) {
        let mut handles = tab.open_app(app, opening_config(features));
        handles.apply_to_app(app);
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
        tab.model_slot.store(Arc::new(ModelSlot {
            model: selected_model,
            provider,
            home: None,
        }));
        respawn(&mut handles, tab, app);
        (handles, received)
    }

    #[test_case(AgentMode::Build; "build")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()); "plan")]
    fn a_continue_resumes_the_cut_off_turn_in_its_route(mode: AgentMode) {
        let (mut app, tab) = stub_tab();
        let (mut handles, received) =
            open_with_pending_model(&mut app, &tab, FeatureFlags::NONE, &mode);
        let reminder = nudge(StopCause::Shutdown, false, &[PROBE_TEXT.into()], None).unwrap();

        let actions = app.start_mailbox_run(vec![Message::synthetic(reminder)], StartedBy::Resume);
        let [Action::SendMessage(input)] = actions.as_slice() else {
            panic!("{CONTINUE_STARTED_NO_RUN}");
        };
        handles.queue.sender().push(QueueItem::Message {
            text: String::new(),
            prepared: false,
            image_count: 0,
            paste_ranges: Vec::new(),
            input: input.clone(),
            run_id: app.run_id,
            admission: PromptAdmission::Queue,
            displayed: true,
            controller: None,
        });

        assert_eq!(
            received
                .recv_timeout(LONG_TIMEOUT)
                .expect(ROUTE_REQUEST_MISSING),
            COMMITTED_MODEL
        );
        assert_eq!(app.execution_agent_mode(), mode);
        handles.close();
    }

    #[test_case(AgentMode::Build, false; "explicit_input_uses_selected_route")]
    #[test_case(AgentMode::Build, true; "workflow_keeps_committed_route")]
    #[test_case(AgentMode::Plan(PLAN_PATH.into()), true; "plan_workflow_keeps_committed_route")]
    fn respawned_runtime_selects_route_at_admission(mode: AgentMode, workflow: bool) {
        let (mut app, tab) = stub_tab();
        if workflow {
            Arc::make_mut(&mut app.state.session)
                .save(&app.storage)
                .unwrap();
        }
        let features = if workflow {
            FeatureFlags::NONE.with(Feature::Workflows)
        } else {
            FeatureFlags::NONE
        };
        let (mut handles, received) = open_with_pending_model(&mut app, &tab, features, &mode);
        if workflow {
            tab.permissions.set_session_mode(Some(PermissionMode::Yolo));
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
            handles.queue.sender().push(QueueItem::Message {
                text: PROBE_TEXT.into(),
                prepared: false,
                image_count: 0,
                paste_ranges: Vec::new(),
                input: Box::new(AgentInput {
                    message: PROBE_TEXT.into(),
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
            if workflow {
                COMMITTED_MODEL
            } else {
                SELECTED_MODEL
            }
        );
        assert_eq!(app.execution_agent_mode(), mode);
        handles.close();
    }

    /// If the seeded empty snapshot ever outlived `spawn`, the next checkpoint
    /// would adopt it and wipe a resumed conversation from disk.
    #[test]
    fn spawn_publishes_the_resumed_history_before_the_handles_escape() {
        let (app, tab) = stub_tab();
        let handles = open_elsewhere(&tab, &app, &[Message::user(RESUMED_HISTORY_TEXT.into())]);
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
        let (mut app, tab) = stub_tab();
        let mut handles = open_elsewhere(&tab, &app, &[]);
        Arc::make_mut(&mut app.state.session).append_history(
            &HistorySnapshot::new(crate::history_items(&[Message::user(
                RESUMED_HISTORY_TEXT.into(),
            )])),
            0,
        );
        respawn(&mut handles, &tab, &mut app);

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
        let (app, mut tab) = stub_tab();
        let mut app = Box::new(app);
        Arc::make_mut(&mut app.state.session)
            .save(&app.storage)
            .unwrap();
        tab.without_background = false;
        let refused = Refuse::next(Refusable::Background);
        let mut handles = Box::new(tab.open_app(&app, opening_config(FeatureFlags::NONE)));
        drop(refused);
        let reader = handles.read_resources.clone();
        let events = handles.events.subscribe();
        assert!(reader.load().background.is_none());
        respawn(&mut handles, &tab, &mut app);
        assert!(matches!(
            events.try_recv_event().unwrap(),
            SessionEvent::Boundary(_)
        ));
        let recovered = reader.load().background.clone().unwrap();
        assert!(recovered.same_runtime(handles.background().as_ref().unwrap()));
        respawn(&mut handles, &tab, &mut app);
        assert!(recovered.same_runtime(reader.load().background.as_ref().unwrap()));
        smol::block_on(recovered.shutdown()).unwrap();
        handles.cancel();
    }

    /// An app with automations and workflows on, whose session has its record,
    /// and its tab.
    fn automated_session() -> (App, Tab, AutomationFixture) {
        let (mut app, tab) = stub_tab();
        app.features = FeatureFlags::all();
        Arc::make_mut(&mut app.state.session)
            .save(&app.storage)
            .unwrap();
        tab.permissions.set_session_mode(Some(PermissionMode::Yolo));
        (app, tab, AutomationFixture::default())
    }

    /// Opens the app's session with the automations its tab starts, arming `script` from
    /// the command line, with the fixture's user scripts in place of the user's, and a
    /// workflow runtime unless `workflows` is false.
    fn start_automations_with(
        app: &mut App,
        tab: &mut Tab,
        fixture: &AutomationFixture,
        script: &str,
        workflows: bool,
    ) -> AgentHandles {
        tab.automations.armings = vec![ProfileArming {
            name: script.to_owned(),
            args: None,
        }];
        tab.automations.user_config_dir = fixture.deps(app.state.session.id, &[]).user_config_dir;
        let refused = (!workflows).then(|| Refuse::next(Refusable::Workflows));
        let features = FeatureFlags::NONE
            .with(Feature::Automations)
            .with(Feature::Workflows);
        let handles = tab.open_app(app, opening_config(features));
        drop(refused);
        assert!(
            runtime_automations(&handles).is_some(),
            "{AUTOMATIONS_STARTED}"
        );
        handles
    }

    /// Reads the session's own event feed, which a second receiver would split.
    fn automations_until(
        handles: &AgentHandles,
        ready: impl Fn(&AutomationState) -> bool,
    ) -> Arc<AutomationState> {
        let automations = runtime_automations(handles).expect(AUTOMATIONS_STARTED);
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
        let automations = runtime_automations(handles).expect(AUTOMATIONS_STARTED);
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
        let (mut app, mut tab, fixture) = automated_session();
        fixture.script(&fixture.user_scripts(), STARTER, STARTER_FIELDS, START_BODY);

        let mut handles = start_automations_with(&mut app, &mut tab, &fixture, STARTER, true);
        let action = only_action(&handles, STARTER);

        assert_eq!(action.status, ActionStatus::Done, "{:?}", action.error);
        let run_id = action.target.expect(RUN_REACHED);
        assert!(
            runtime_workflow(&handles)
                .expect(RUN_REACHED)
                .state()
                .runs
                .iter()
                .any(|run| run.run_id == run_id),
            "{RUN_REACHED}"
        );
        handles.close();
    }

    /// A tab writes nothing for a session with nothing in it, so the arming it opens with asks
    /// for the row, and the session's runtime stores it before the arming fires.
    #[test]
    fn an_empty_tabs_arming_fires_once_its_runtime_stored_the_session() {
        let (mut app, mut tab) = stub_tab();
        app.features = FeatureFlags::all();
        tab.permissions.set_session_mode(Some(PermissionMode::Yolo));
        let fixture = AutomationFixture::default();
        fixture.script(&fixture.user_scripts(), STARTER, STARTER_FIELDS, START_BODY);

        let mut handles = start_automations_with(&mut app, &mut tab, &fixture, STARTER, true);
        only_action(&handles, STARTER);

        assert!(
            AppSession::load(app.state.session.id, &app.storage).is_ok(),
            "{EMPTY_TAB_STORED}"
        );
        handles.close();
    }

    #[test]
    fn a_tab_attaches_while_its_automations_boot() {
        let (mut app, mut tab, fixture) = automated_session();
        fixture.script(&fixture.user_scripts(), STARTER, STARTER_FIELDS, START_BODY);
        let hold = BootHold::of(app.state.session.id);
        let (attached_tx, attached) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let entered = hold.entered(LONG_TIMEOUT);
            let attached_while_held = attached.recv_timeout(LONG_TIMEOUT).is_ok();
            drop(hold);
            entered && attached_while_held
        });

        let mut handles = start_automations_with(&mut app, &mut tab, &fixture, STARTER, true);
        let _ = attached_tx.send(());

        assert!(watchdog.join().unwrap(), "{ATTACH_WAITED_ON_BOOT}");
        let action = only_action(&handles, STARTER);
        assert_eq!(action.status, ActionStatus::Done, "{:?}", action.error);
        handles.close();
    }

    #[test]
    fn a_tab_attaches_while_its_context_is_counted() {
        let (app, tab) = stub_tab();
        let hold = StartContextHold::of(app.state.session.id);
        let (attached_tx, attached) = flume::bounded(1);
        let watchdog = thread::spawn(move || {
            let entered = hold.entered(LONG_TIMEOUT);
            let attached_while_held = attached.recv_timeout(LONG_TIMEOUT).is_ok();
            drop(hold);
            entered && attached_while_held
        });

        let mut handles = tab.open_app(&app, opening_config(FeatureFlags::NONE));
        let _ = attached_tx.send(());

        assert!(watchdog.join().unwrap(), "{ATTACH_WAITED_ON_CONTEXT}");
        let context = runtime_context(&handles);
        let landed = smol::block_on(future::or(
            async {
                while context.latest(&ContextKey::Main).is_none() {
                    future::yield_now().await;
                }
                true
            },
            async {
                Timer::after(LONG_TIMEOUT).await;
                false
            },
        ));
        assert!(landed, "{CONTEXT_NEVER_LANDED}");
        handles.close();
    }

    #[test]
    fn without_a_workflow_runtime_a_start_is_unavailable() {
        let (mut app, mut tab, fixture) = automated_session();
        fixture.script(&fixture.user_scripts(), STARTER, STARTER_FIELDS, START_BODY);

        let mut handles = start_automations_with(&mut app, &mut tab, &fixture, STARTER, false);
        let action = only_action(&handles, STARTER);

        assert_eq!(
            (action.status, action.error),
            (
                ActionStatus::Failed,
                Some(Failure::new(FailureKind::Unavailable, NO_WORKFLOWS).to_string())
            )
        );
        handles.close();
    }

    /// The runs a shutdown interrupts settle as it closes the workflow
    /// runtime, so a watcher that still ran would record a firing for each.
    #[test]
    fn automations_stop_before_the_shutdown_interrupts_their_runs() {
        let (mut app, mut tab, fixture) = automated_session();
        fixture.script(
            &fixture.user_scripts(),
            WATCHER,
            WATCHER_FIELDS,
            WATCHER_BODY,
        );
        let mut handles = start_automations_with(&mut app, &mut tab, &fixture, WATCHER, true);
        let (requests, received) = flume::unbounded();
        runtime_model_route(&handles).store(Arc::new(ModelSlot {
            model: crate::components::test_model(),
            provider: Arc::new(StubProvider(Some(requests))),
            home: None,
        }));
        automations_until(&handles, |state| {
            state
                .find(WATCHER)
                .is_some_and(|watcher| watcher.armed.is_some())
        });
        let response = smol::block_on(runtime_workflow(&handles).unwrap().request(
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

        handles.close();

        let store = AutomationStore::spawn(app.storage.clone(), app.state.session.id).unwrap();
        let firings = smol::block_on(store.load_firings(Some(WATCHER.into()), FIRING_LIMIT));
        smol::block_on(store.shutdown());
        assert_eq!(firings.unwrap(), [], "{NO_FIRING_FOR_TEARDOWN}");
    }

    /// The TUI's session work enters plan as `PlanEntry::Keep` says, where headless drains it.
    #[test]
    fn entering_plan_keeps_the_sessions_running_workflow() {
        let (mut app, tab, _fixture) = automated_session();
        let mut handles = tab.open_app(
            &app,
            opening_config(FeatureFlags::NONE.with(Feature::Workflows)),
        );
        let (requests, received) = flume::unbounded();
        runtime_model_route(&handles).store(Arc::new(ModelSlot {
            model: crate::components::test_model(),
            provider: Arc::new(StubProvider(Some(requests))),
            home: None,
        }));
        let workflow = tab.runtime_workflow(&handles).unwrap();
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
        let entered = smol::block_on(tab.session_runtimes(&handles).enter_plan());

        assert_eq!((entered, app.state.mode), (Ok(()), Mode::Plan));
        assert_eq!(workflow.active_count(), 1, "{PLAN_KEEPS_WORK}");
        handles.close();
    }

    /// Opens the app's session with `script` armed from the command line, its `body` run as it
    /// is armed, on `provider`, linked to the app as a tab links it, once the app saw it settle
    /// with the script's item waiting. The fixture holds the script, and the tab the host the
    /// session runs in, which comes first so it drops last, as the TUI's host stops after its
    /// tabs.
    fn deliver_from(
        script: &str,
        body: &str,
        provider: Arc<dyn Provider>,
    ) -> (Tab, AgentHandles, AutomationFixture) {
        let (mut app, mut tab) = tab_on(provider);
        app.features = FeatureFlags::all();
        Arc::make_mut(&mut app.state.session)
            .save(&app.storage)
            .unwrap();
        tab.permissions.set_session_mode(Some(PermissionMode::Yolo));
        let fixture = AutomationFixture::default();
        fixture.script(&fixture.user_scripts(), script, ARMED_FIELDS, body);
        let handles = start_automations_with(&mut app, &mut tab, &fixture, script, false);
        handles.attach_app(&mut app);
        automations_until(&handles, |state| !state.outbox.is_empty());
        app.observe_automations(false, None, Vec::new());
        (tab, handles, fixture)
    }

    #[test]
    fn a_delivery_takes_its_turn_once_the_tab_lets_it() {
        let (sent, requests) = flume::unbounded();
        let (_tab, mut handles, _fixture) = deliver_from(
            COURIER,
            &format!(r#"await message("{COURIER_MESSAGE}");"#),
            Arc::new(PrefixRecorder(sent)),
        );

        handles.allow_automation_delivery(true);
        let request = requests.recv_timeout(LONG_TIMEOUT).expect(NO_REQUEST);
        let started: Vec<_> = handles
            .run_starts
            .try_iter()
            .map(|run| run.started_by)
            .collect();

        assert!(
            request.conversation.contains(COURIER_MESSAGE),
            "{DELIVERED_AS_AUTOMATION}"
        );
        assert!(
            matches!(
                &started[..],
                [Some(StartedBy::Automation { automation, .. })] if automation == COURIER
            ),
            "{DELIVERED_AS_AUTOMATION}: {started:?}"
        );
        handles.close();
    }

    #[test]
    fn a_goal_delivery_the_active_goal_refuses_reaches_the_tab_as_a_notice() {
        let (_tab, mut handles, _fixture) = deliver_from(
            GOALS,
            &format!(r#"await set_goal("{GOAL}", {{ replace: false }});"#),
            Arc::new(StubProvider(None)),
        );
        let goal = runtime_session_goal(&handles);
        goal.set(OTHER_GOAL).unwrap();

        handles.allow_automation_delivery(true);
        let events = handles.automation_events().expect(AUTOMATIONS_STARTED);
        let refusal = loop {
            match events
                .recv_timeout(LONG_TIMEOUT)
                .expect(REFUSAL_REACHED_TAB)
            {
                AutomationEvent::Notice {
                    automation, text, ..
                } => break (automation, text),
                _ => continue,
            }
        };

        assert_eq!(
            refusal,
            (GOALS.to_owned(), GOAL_ACTIVE.to_owned()),
            "{REFUSAL_REACHED_TAB}"
        );
        assert_eq!(
            goal.active_condition().as_deref(),
            Some(OTHER_GOAL),
            "{REFUSAL_REACHED_TAB}"
        );
        handles.close();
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

    /// `app`'s session, saved, as exit hands it to the restart pass once its stop outlasted the
    /// UI's deadline, its host gone. The stop waits at a barrier until the returned sender drops.
    fn handed_mid_stop(app: &mut App) -> (SessionTab, flume::Sender<()>) {
        Arc::make_mut(&mut app.state.session)
            .save(&app.storage)
            .unwrap();
        let (guards, reached, lift) = stop_barrier();
        let mut tab = Tab::new(&app.storage, app, Arc::new(StubProvider(None)));
        tab.stop_guards = Some(guards);
        let lease = lease(app);
        let handles = tab.attach(
            app_session(app),
            Arc::clone(&lease),
            app,
            opening_config(FeatureFlags::NONE),
        );
        let (closing, stopping, _events) = handles.into_task_and_events();
        reached
            .recv_timeout(LONG_TIMEOUT)
            .expect(STOP_NEVER_REACHED);
        assert!(!join_all(vec![closing], Duration::ZERO), "{STOPPED_EARLY}");
        let handed = SessionTab {
            link_private: false,
            session: app_session(app),
            lease,
            cursor: None,
            stopping,
        };
        (handed, lift)
    }

    /// Opens what the restart pass kept on a host of its own, as the next UI does.
    fn reopen(app: &App, tabs: Vec<SessionTab>) -> Vec<AgentHandles> {
        let tab = Tab::new(&app.storage, app, Arc::new(StubProvider(None)));
        tabs.into_iter()
            .map(|kept| {
                tab.attach(
                    kept.session,
                    kept.lease,
                    app,
                    opening_config(FeatureFlags::NONE),
                )
            })
            .collect()
    }

    #[test]
    fn a_restart_never_runs_a_second_runtime_beside_one_still_stopping() {
        let mut app = test_app();
        let (handed, lift) = handed_mid_stop(&mut app);
        let mut tabs = vec![handed];

        await_stops(&mut tabs, &mut 0, Instant::now());
        let reopened = reopen(&app, tabs);
        let second_runtimes = reopened.len();
        drop(lift);
        reopened.into_iter().for_each(|mut handles| handles.close());

        assert_eq!(second_runtimes, 0, "{SECOND_RUNTIME}");
    }

    #[test]
    fn a_tab_whose_runtime_stops_in_time_reopens_without_a_warning() {
        let mut app = test_app();
        let (handed, lift) = handed_mid_stop(&mut app);
        let id = handed.session.id;
        let mut tabs = vec![handed];

        drop(lift);
        let warnings = await_stops(&mut tabs, &mut 0, Instant::now() + LONG_TIMEOUT);
        let reopened = reopen(&app, tabs);
        let ids: Vec<_> = reopened.iter().map(|handles| handles.session_id).collect();
        reopened.into_iter().for_each(|mut handles| handles.close());

        assert_eq!(warnings, Vec::<String>::new());
        assert_eq!(ids, [id]);
    }

    #[test]
    fn a_tab_still_stopping_at_the_deadline_is_left_out_and_stays_saved() {
        let mut app = test_app();
        let (handed, lift) = handed_mid_stop(&mut app);
        let id = handed.session.id;
        let mut tabs = vec![handed];

        let warnings = await_stops(&mut tabs, &mut 0, Instant::now());
        let saved = AppSession::load(id, &app.storage).map(|session| session.id);
        drop(lift);

        assert!(tabs.is_empty(), "{SECOND_RUNTIME}");
        assert_eq!(warnings, [still_stopping_notice(id)]);
        assert_eq!(saved.ok(), Some(id));
    }
}
