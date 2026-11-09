use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::autopilot::AutopilotHandle;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::context::ContextStore;
use caudra_agent::headless::{InteractiveHandle, Live, SessionRun, SessionShares, SharedSession};
use caudra_agent::mcp::McpHandle;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::restart::RestoredInterruption;
use caudra_agent::session::control::{
    AgentCommand, AutomationControl, AutomationFuture, ControlCapabilities, ControlError,
    ControlReply, ForkedSession, QueuedMessage, RestoreOutcome, RunControl, SessionCommand,
    SessionControl, SessionRequest, TaskControl, TaskFuture, TaskGuideReceipt, TaskOperation,
    TaskTarget, WorkflowControl, WorkflowFuture,
};
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::session::{
    HeldAutomationEvents, NativeSubscription, RunCancels, SessionEvents, SessionResourceSlot,
    SessionRuntimes, SessionSnapshot, SharedBtwPrompt, ToolsPreviewSource,
};
use caudra_agent::session_fork::BeforePrompt;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::workflow::WorkflowHandle;
use caudra_agent::{
    AgentConfig, AgentMode, AnswerBroker, CancelMap, GoalHandle, HistorySnapshot, SharedHistory,
};
use caudra_automation::request::{AutomationError, AutomationRequest, SessionSignal};
use caudra_providers::{Model, ThinkingConfig};
use caudra_storage::StateDir;
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::sessions::SessionLease;
use caudra_workflow::{WorkflowError, WorkflowRequest};
use caudra_workspace::WorkspaceSession;
use flume::{Receiver, WeakSender};
use serde_json::json;
use smol::{Task, Timer, future};

use crate::claims::ClaimedRoots;
use crate::errors::{control_error, invalid_request};
use crate::lifecycle::{LeaseRelease, close_attached};
use crate::locked;
use crate::outbound::Outbound;
use crate::server::Incoming;
use crate::session::SessionState;
use crate::{AcpRuntime, AcpRuntimeGuard};

const REWIND_NOT_APPLIED: &str = "the session did not rewind";
const WITHDRAWN: &str = "withdrawn";

pub(crate) type OwnerFuture<T> = Pin<Box<dyn Future<Output = Result<T, AcpError>> + Send>>;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdoptError {
    #[error("the ACP host has stopped")]
    Closed,
    #[error("the ACP host already has this session")]
    AlreadyHosted,
    #[error("the session's event hub names a different session")]
    WrongSession,
}

/// Keeps an external session registered. Dropping it withdraws ACP access,
/// without stopping the session or taking over its persistence: every
/// attached client is told the session closed, and hears nothing published
/// after the drop.
pub struct Adoption {
    pub(crate) session: SessionId,
    pub(crate) outbound: Outbound,
    pub(crate) events: WeakSender<Incoming>,
}

/// Registers native sessions without keeping their ACP host alive.
#[derive(Clone)]
pub struct Adopter {
    pub(crate) events: WeakSender<Incoming>,
    pub(crate) claimed: ClaimedRoots,
}

impl Adopter {
    /// Whether a removal holds the worktree `cwd` is in, so no session may
    /// start there. Resolves `cwd` on the caller's thread.
    pub fn being_removed(&self, cwd: &Path) -> bool {
        self.claimed.hold(cwd)
    }

    pub fn adopt(
        &self,
        session: AdoptedSession,
    ) -> impl Future<Output = Result<Adoption, AdoptError>> + Send + use<> {
        let (reply, answer) = flume::bounded(1);
        let sent = self.events.upgrade().is_some_and(|events| {
            events
                .send(Incoming::Adopt(Box::new(session), reply))
                .is_ok()
        });
        async move {
            if !sent {
                return Err(AdoptError::Closed);
            }
            answer.recv_async().await.unwrap_or(Err(AdoptError::Closed))
        }
    }
}

impl Adoption {
    /// Withdraws ACP access for a removal of `worktree`, which each attached
    /// client hears as the reason the session closed.
    pub fn vacate(self, worktree: &Path) {
        self.outbound.close(json!({
            "sessionId": self.session,
            "worktree": worktree.to_string_lossy(),
        }));
    }
}

impl Drop for Adoption {
    fn drop(&mut self) {
        self.outbound
            .close(json!({ "sessionId": self.session, "reason": WITHDRAWN }));
        if let Some(events) = self.events.upgrade() {
            let _ = events.send(Incoming::Withdraw {
                session: self.session.clone(),
                outbound: self.outbound.clone(),
            });
        }
    }
}

/// An externally owned session exposed through ACP. The owner keeps its lease,
/// persists its history, and decides when its runtime stops.
pub struct AdoptedSession {
    pub control: Arc<dyn SessionControl>,
    pub events: SessionEvents,
    pub resources: SessionResources,
    pub cwd: PathBuf,
    pub remote: bool,
    pub model: Model,
    pub mode: AgentMode,
    pub thinking: ThinkingConfig,
    pub fast: bool,
    pub mcp: Option<McpHandle>,
    pub runtime: SessionView,
    pub fork: Option<ForkHandoff>,
}

pub type ForkFuture = Pin<Box<dyn Future<Output = Result<AdoptedSession, String>> + Send>>;
/// The owner opens the child and retains the receiver. ACP sends its adoption
/// guard after the callback returns the child's resources.
pub type ForkHandoff = Arc<dyn Fn(ForkedSession, Receiver<Adoption>) -> ForkFuture + Send + Sync>;

/// ACP's view of a session's tools and workspace, without its shutdown guard or lease.
#[derive(Default)]
pub struct SessionView {
    pub config: AgentConfig,
    pub registry: Arc<ToolRegistry>,
    pub workspace_session: Option<WorkspaceSession>,
    pub local_documents: Option<Arc<LocalDocumentStore>>,
}

impl From<&AcpRuntime> for SessionView {
    fn from(runtime: &AcpRuntime) -> Self {
        Self {
            config: runtime.config.clone(),
            registry: Arc::clone(&runtime.registry),
            workspace_session: runtime.workspace_session.clone(),
            local_documents: runtime.local_documents.clone(),
        }
    }
}

/// Read-side resources shared with ACP, not ownership of the session runtime.
pub struct SessionResources {
    pub session: SessionRef,
    pub live: SessionResourceSlot,
    pub storage: StateDir,
    pub permissions: Arc<PermissionManager>,
}

pub(crate) struct LiveReplay {
    pub(crate) events: NativeSubscription,
    pub(crate) history: Arc<HistorySnapshot>,
    pub(crate) replayed_groups: HashSet<CaudraId>,
}

impl LiveReplay {
    pub(crate) fn read(
        subscription: NativeSubscription,
        events: &SessionEvents,
        history: &SharedHistory,
    ) -> Result<Self, Box<SessionSnapshot>> {
        let history = history.load_full();
        let current = events.snapshot();
        if subscription.snapshot.history_revision != history.rewrite_generation
            || current.history_revision != history.rewrite_generation
            || current.epoch != subscription.snapshot.epoch
            || current.first_run_id != subscription.snapshot.first_run_id
            || current.session_id != subscription.snapshot.session_id
        {
            return Err(Box::new(current));
        }
        let replayed_groups = history.messages.iter().map(|item| item.group_id).collect();
        Ok(Self {
            events: subscription,
            history,
            replayed_groups,
        })
    }

    #[cfg(test)]
    pub(crate) fn echoes(&self, group: CaudraId) -> bool {
        !self.replayed_groups.contains(&group)
    }

    pub(crate) fn current(&self, events: &SessionEvents) -> bool {
        let current = events.snapshot();
        let captured = &self.events.snapshot;
        current.history_revision == captured.history_revision
            && current.epoch == captured.epoch
            && current.first_run_id == captured.first_run_id
            && current.session_id == captured.session_id
    }
}

/// A session the host spawned for a native client: its control, every event from the first
/// one the session published, and what the client reads of it besides.
pub struct NativeAttachment {
    /// Reaches the session directly, never through the host's loop.
    pub control: Arc<dyn SessionControl>,
    pub events: NativeSubscription,
    pub reads: NativeReads,
    /// The session a tab attached, which the host does not run: `None` for one it does.
    pub session: Option<AttachedSession>,
}

impl NativeAttachment {
    /// Hands a tab the session it attached, which no pump reads: the tab takes the subscription
    /// taken before the session started, and with it every event the session published. A
    /// session the host did not spawn, or whose first subscription is gone, comes back.
    pub(crate) fn attached(mut state: SessionState) -> Result<Self, Box<SessionState>> {
        let Owner::Spawned {
            handle,
            first_events,
            ..
        } = &mut state.owner
        else {
            return Err(Box::new(state));
        };
        let Some(events) = first_events.take() else {
            return Err(Box::new(state));
        };
        let control = Arc::new(NativeControl(Arc::downgrade(handle)));
        let reads = NativeReads::from(handle.as_ref());
        Ok(Self {
            control,
            events,
            reads,
            session: Some(AttachedSession::new(state)),
        })
    }
}

/// What stops a tab's session, letting go of the session's share of its lease as told.
type CloseAttached =
    Box<dyn FnOnce(LeaseRelease) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// A tab's own session, which only this keeps running. Dropping it stops the session without
/// waiting; [`Self::close`] and [`Self::release`] wait.
///
/// It holds the session only as the close that stops it. The `dyn` keeps the session's types
/// out of every `Send` a client proves for what carries this.
pub struct AttachedSession {
    close: Option<CloseAttached>,
    stopped: Receiver<()>,
}

impl AttachedSession {
    fn new(mut state: SessionState) -> Self {
        let (in_flight, stopped) = flume::bounded(0);
        state.stop_fence = Some(in_flight);
        Self {
            close: Some(Box::new(|release| Box::pin(close_attached(state, release)))),
            stopped,
        }
    }

    /// A tab's session the host runs in a slot under the tab's lease, which closing asks the
    /// host to close.
    pub(crate) fn slot(state: &mut SessionState, events: WeakSender<Incoming>) -> Self {
        let (in_flight, stopped) = flume::bounded(0);
        state.stop_fence = Some(in_flight);
        let (session, outbound) = (state.id(), state.outbound.clone());
        let close = move |release| -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async move {
                let (closed, ended) = flume::bounded(0);
                let sent = events.upgrade().is_some_and(|events| {
                    events
                        .send(Incoming::CloseTab {
                            session,
                            outbound,
                            release,
                            closed,
                        })
                        .is_ok()
                });
                if sent {
                    let _ = ended.recv_async().await;
                }
            })
        };
        Self {
            close: Some(Box::new(close)),
            stopped,
        }
    }

    /// What tells when the session's runtime has stopped, which may be long after
    /// [`Self::close`] ended.
    pub fn fence(&self) -> StopFence {
        StopFence(self.stopped.clone())
    }

    /// Stops the session, and waits until it has.
    pub async fn close(self) {
        self.stop(LeaseRelease::Detached).await;
    }

    /// Stops the session for another process to open, and waits until it has and has let go
    /// of its share of the lease, so the session is free once the tab let go of its own.
    pub async fn release(self) {
        self.stop(LeaseRelease::Awaited).await;
    }

    async fn stop(mut self, release: LeaseRelease) {
        if let Some(close) = self.close.take() {
            close(release).await;
        }
    }
}

impl Drop for AttachedSession {
    fn drop(&mut self) {
        if let Some(close) = self.close.take() {
            smol::spawn(close(LeaseRelease::Detached)).detach();
        }
    }
}

/// Stands until the runtime of a tab's session has stopped, so nothing opens the session again
/// beside it.
pub struct StopFence(Receiver<()>);

impl StopFence {
    /// Whether the runtime stopped by `deadline`.
    pub async fn stopped_by(&self, deadline: Instant) -> bool {
        future::or(async { self.0.recv_async().await.is_err() }, async {
            Timer::at(deadline).await;
            false
        })
        .await
    }
}

/// The live handles a native client reads a session through besides its events. A native
/// client holds no other handle of the session.
pub struct NativeReads {
    /// Where the session publishes, for what the client announces in its stead.
    pub events: SessionEvents,
    pub queue: SessionQueue,
    pub cancels: Arc<RunCancels>,
    /// The session's subagents by task id, which outlive the run that started them.
    pub subagent_cancels: Arc<CancelMap<String>>,
    pub answers: Arc<AnswerBroker>,
    pub permissions: Arc<PermissionManager>,
    pub goal: GoalHandle,
    pub autopilot: Option<AutopilotHandle>,
    pub context: ContextStore,
    pub btw_prompt: SharedBtwPrompt,
    pub tools_preview: Arc<ToolsPreviewSource>,
    pub background: Option<BackgroundTasks>,
    pub workflow: Option<WorkflowHandle>,
    /// The session's workflow and automation runtimes, which the session alone starts.
    pub runtimes: SessionRuntimes,
    /// Every automation event since the runtimes started, which a tab that schedules the
    /// session's runs takes once.
    pub automation_events: HeldAutomationEvents,
    pub mcp: Live<McpHandle>,
    /// The work the session restored cut off and the calls it closed, which the first reader
    /// takes.
    pub restored: RestoredInterruption,
    /// Where the session's history, answers and runtimes are found, from incarnation to
    /// incarnation.
    pub resources: SessionResourceSlot,
    /// What the session's loop shares with its turns: its history, models, mode, learner,
    /// subagent histories, path locks, mailbox and task host, and where its swaps and settings
    /// go.
    pub shares: SessionShares,
}

impl From<&InteractiveHandle> for NativeReads {
    fn from(handle: &InteractiveHandle) -> Self {
        Self {
            events: handle.events.clone(),
            queue: handle.queue.clone(),
            cancels: Arc::clone(&handle.cancels),
            subagent_cancels: Arc::clone(&handle.subagent_cancels),
            answers: Arc::clone(&handle.answers),
            permissions: Arc::clone(&handle.permissions),
            goal: handle.goal.clone(),
            autopilot: handle.autopilot.clone(),
            context: handle.context_store().clone(),
            btw_prompt: handle.btw_prompt(),
            tools_preview: Arc::clone(handle.tools_preview()),
            background: handle.background.clone(),
            workflow: handle.workflow(),
            runtimes: handle.runtimes(),
            automation_events: handle.automation_feed.clone(),
            mcp: handle.mcp.clone(),
            restored: handle.restored.clone(),
            resources: handle.resources.clone(),
            shares: handle.shares(),
        }
    }
}

/// A native client's control of a session the host spawned. It keeps nothing of the session
/// alive, so once the host stopped the session every request is refused as closed.
struct NativeControl(Weak<InteractiveHandle>);

impl NativeControl {
    fn session(&self) -> Result<Arc<InteractiveHandle>, ControlError> {
        self.0.upgrade().ok_or(ControlError::Closed)
    }
}

impl RunControl for NativeControl {
    fn run_command(&self, command: AgentCommand) -> Result<(), ControlError> {
        self.session()?.run_command(command)
    }
}

impl TaskControl for NativeControl {
    fn task_control(&self, target: TaskTarget, operation: TaskOperation) -> TaskFuture {
        match self.session() {
            Ok(session) => session.task_control(target, operation),
            Err(error) => Box::pin(async { Err(error) }),
        }
    }
}

impl WorkflowControl for NativeControl {
    fn workflow_control(&self, request: WorkflowRequest) -> WorkflowFuture {
        match self.session() {
            Ok(session) => session.workflow_control(request),
            Err(_) => Box::pin(async { Err(WorkflowError::Unavailable) }),
        }
    }
}

impl AutomationControl for NativeControl {
    fn automation_control(&self, request: AutomationRequest) -> AutomationFuture {
        match self.session() {
            Ok(session) => session.automation_control(request),
            Err(_) => Box::pin(async { Err(AutomationError::Unavailable) }),
        }
    }

    fn automation_signal(&self, signal: SessionSignal) {
        if let Ok(session) = self.session() {
            session.automation_signal(signal);
        }
    }
}

impl SessionControl for NativeControl {
    fn capabilities(&self) -> ControlCapabilities {
        self.session().map_or_else(
            |_| ControlCapabilities::matching(|_| false),
            |session| session.capabilities(),
        )
    }

    fn request(&self, request: SessionRequest) -> Result<(), ControlError> {
        self.session()?.request(request)
    }
}

pub(crate) enum Owner {
    Spawned {
        handle: Arc<InteractiveHandle>,
        run: SessionRun,
        /// The subscription taken before the session started, until its pump takes it.
        first_events: Option<NativeSubscription>,
        guard: Option<Box<dyn AcpRuntimeGuard>>,
    },
    Adopted {
        control: Arc<dyn SessionControl>,
        events: SessionEvents,
        resources: Box<SessionResources>,
        operations: Operations,
        pump: Option<Task<()>>,
        fork: Option<ForkHandoff>,
    },
}

#[derive(Default)]
pub(crate) struct Operations {
    last: Mutex<Option<Receiver<()>>>,
}

impl Operations {
    fn dispatch(&self, operation: impl Future<Output = ()> + Send + 'static) {
        let (done, after) = flume::bounded(1);
        let before = locked(&self.last).replace(after);
        smol::spawn(async move {
            if let Some(before) = before {
                let _ = before.recv_async().await;
            }
            operation.await;
            drop(done);
        })
        .detach();
    }
}

impl Owner {
    pub(crate) fn sharing(handle: InteractiveHandle) -> Self {
        let SharedSession {
            handle,
            events,
            run,
        } = handle.share();
        Self::Spawned {
            handle,
            run,
            first_events: Some(events),
            guard: None,
        }
    }

    /// The subscription the session's pump reads, boundaries included: one taken before a
    /// spawned session started, so the pump misses nothing it published, not even a boundary
    /// opened before the pump started, else one taken now.
    pub(crate) fn pump_events(&mut self) -> NativeSubscription {
        match self {
            Self::Spawned {
                handle,
                first_events,
                ..
            } => match first_events.take() {
                Some(mut first) => {
                    handle.events.catch_up_on_boundaries(&mut first);
                    first
                }
                None => handle.events.subscribe(),
            },
            Self::Adopted { events, .. } => events.subscribe(),
        }
    }

    /// Attaches a native client to a session the host spawned, whose pump has not started yet,
    /// so the client gets every event the session published from the first one.
    pub(crate) fn attach_native(&mut self) -> Option<NativeAttachment> {
        let Self::Spawned {
            handle,
            first_events: Some(first),
            ..
        } = self
        else {
            return None;
        };
        Some(NativeAttachment {
            control: Arc::new(NativeControl(Arc::downgrade(handle))),
            events: handle.events.subscribe_beside(first),
            reads: NativeReads::from(handle.as_ref()),
            session: None,
        })
    }

    pub(crate) fn adopted(
        control: Arc<dyn SessionControl>,
        events: SessionEvents,
        resources: SessionResources,
        fork: Option<ForkHandoff>,
    ) -> Self {
        Self::Adopted {
            control,
            events,
            resources: Box::new(resources),
            operations: Operations::default(),
            pump: None,
            fork,
        }
    }

    pub(crate) fn dispatch(&self, operation: impl Future<Output = ()> + Send + 'static) {
        match self {
            Self::Spawned { .. } => smol::spawn(operation).detach(),
            Self::Adopted { operations, .. } => operations.dispatch(operation),
        }
    }

    pub(crate) async fn stop(
        self,
    ) -> Option<(Arc<SessionLease>, Option<Box<dyn AcpRuntimeGuard>>)> {
        let Self::Spawned {
            handle, run, guard, ..
        } = self
        else {
            return None;
        };
        let _ = handle.cancel_tx.try_send(());
        let session_lease = Arc::clone(&handle.session_lease);
        drop(handle);
        run.finish().await;
        Some((session_lease, guard))
    }

    pub(crate) fn guide_task(
        &self,
        task_id: String,
        text: String,
        interrupt: bool,
    ) -> OwnerFuture<TaskGuideReceipt> {
        let message = QueuedMessage {
            text,
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        match self {
            Self::Spawned { handle, .. } => {
                let guiding = handle.guide_task(task_id, message, interrupt);
                Box::pin(async move { guiding.await.map_err(crate::tasks::refusal) })
            }
            Self::Adopted { .. } => {
                let guiding = self.command(move |reply| SessionCommand::GuideTask {
                    task_id,
                    message,
                    interrupt,
                    reply,
                });
                Box::pin(async move { guiding.await.map_err(control_error) })
            }
        }
    }

    pub(crate) fn set_title(&self, title: String) -> OwnerFuture<()> {
        match self {
            Self::Spawned { handle, .. } => {
                let naming = handle.set_title(title);
                Box::pin(
                    async move { naming.await.map_err(|error| crate::rename::refusal(&error)) },
                )
            }
            Self::Adopted { .. } => {
                let naming = self.command(move |reply| SessionCommand::SetTitle { title, reply });
                Box::pin(async move { naming.await.map_err(control_error) })
            }
        }
    }

    pub(crate) fn rewind(&self, message: Option<CaudraId>) -> OwnerFuture<BeforePrompt> {
        match self {
            Self::Spawned { handle, .. } => {
                let rewinding = handle.rewind(message);
                Box::pin(async move {
                    rewinding
                        .await
                        .map_err(|error| crate::rewind::refusal(&error))
                })
            }
            Self::Adopted { .. } => {
                let rewinding =
                    self.command(move |reply| SessionCommand::Rewind { message, reply });
                Box::pin(async move {
                    match rewinding.await.map_err(control_error)? {
                        RestoreOutcome::Rewound(prompt) => Ok(*prompt),
                        RestoreOutcome::Applied
                        | RestoreOutcome::Preview
                        | RestoreOutcome::Unchanged
                        | RestoreOutcome::Refused(_) => Err(invalid_request(REWIND_NOT_APPLIED)),
                    }
                })
            }
        }
    }

    pub(crate) fn command<T: Send + 'static, C: FnOnce(ControlReply<T>) -> SessionCommand>(
        &self,
        command: C,
    ) -> impl Future<Output = Result<T, ControlError>> + Send + use<T, C> {
        self.request(move |reply| command(reply).into())
    }

    pub(crate) fn request<T: Send + 'static, C: FnOnce(ControlReply<T>) -> SessionRequest>(
        &self,
        request: C,
    ) -> impl Future<Output = Result<T, ControlError>> + Send + use<T, C> {
        let (reply, response) = ControlReply::channel();
        let request = request(reply);
        let admission = match self {
            Self::Spawned { .. } => self.control().request(request).map(|()| None),
            Self::Adopted { control, .. } => Ok(Some((Arc::clone(control), request))),
        };
        async move {
            if let Some((control, request)) = admission? {
                control.request(request)?;
            }
            response
                .recv_async()
                .await
                .map_err(|_| ControlError::Closed)?
        }
    }

    pub(crate) fn spawned(&self) -> Option<&InteractiveHandle> {
        match self {
            Self::Spawned { handle, .. } => Some(handle),
            Self::Adopted { .. } => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn spawned_mut(&mut self) -> &mut InteractiveHandle {
        match self {
            Self::Spawned { handle, .. } => {
                Arc::get_mut(handle).expect("nothing else holds the fixture's session")
            }
            Self::Adopted { .. } => panic!("the fixture owns a spawned session"),
        }
    }

    #[cfg(test)]
    pub(crate) fn run_mut(&mut self) -> &mut SessionRun {
        match self {
            Self::Spawned { run, .. } => run,
            Self::Adopted { .. } => panic!("the fixture owns a spawned session"),
        }
    }

    #[cfg(test)]
    pub(crate) fn first_events_mut(&mut self) -> &mut Option<NativeSubscription> {
        match self {
            Self::Spawned { first_events, .. } => first_events,
            Self::Adopted { .. } => panic!("the fixture owns a spawned session"),
        }
    }

    #[cfg(test)]
    pub(crate) fn guard_mut(&mut self) -> &mut Option<Box<dyn AcpRuntimeGuard>> {
        match self {
            Self::Spawned { guard, .. } => guard,
            Self::Adopted { .. } => panic!("the fixture owns a spawned session"),
        }
    }

    #[cfg(test)]
    pub(crate) fn has_guard(&self) -> bool {
        matches!(self, Self::Spawned { guard: Some(_), .. })
    }

    pub(crate) fn control(&self) -> &dyn SessionControl {
        match self {
            Self::Spawned { handle, .. } => handle.as_ref(),
            Self::Adopted { control, .. } => control.as_ref(),
        }
    }

    pub(crate) fn events(&self) -> &SessionEvents {
        match self {
            Self::Spawned { handle, .. } => &handle.events,
            Self::Adopted { events, .. } => events,
        }
    }

    pub(crate) fn session(&self) -> &SessionRef {
        match self {
            Self::Spawned { handle, .. } => &handle.session_id,
            Self::Adopted { resources, .. } => &resources.session,
        }
    }

    pub(crate) fn storage(&self) -> &StateDir {
        match self {
            Self::Spawned { handle, .. } => &handle.state_dir,
            Self::Adopted { resources, .. } => &resources.storage,
        }
    }

    pub(crate) fn permissions(&self) -> &Arc<PermissionManager> {
        match self {
            Self::Spawned { handle, .. } => &handle.permissions,
            Self::Adopted { resources, .. } => &resources.permissions,
        }
    }

    pub(crate) fn answers(&self) -> Arc<AnswerBroker> {
        match self {
            Self::Spawned { handle, .. } => Arc::clone(&handle.answers),
            Self::Adopted { resources, .. } => Arc::clone(&resources.live.load().answers),
        }
    }

    pub(crate) fn background(&self) -> Option<BackgroundTasks> {
        match self {
            Self::Spawned { handle, .. } => handle.background.clone(),
            Self::Adopted { resources, .. } => resources.live.load().background.clone(),
        }
    }

    pub(crate) fn workflow(&self) -> Option<WorkflowHandle> {
        match self {
            Self::Spawned { handle, .. } => handle.workflow(),
            Self::Adopted { resources, .. } => resources.live.load().workflow.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_client_protocol_schema::v1::SessionUpdate;
    use caudra_agent::session::{SessionEvent, SessionEvents, SessionSnapshot};
    use caudra_agent::{AgentEvent, Envelope, History, Message, SharedHistory};
    use caudra_storage::id::CaudraId;
    use smol::{Timer, future};
    use test_case::test_case;

    use super::{LiveReplay, Operations};
    use crate::translate;

    const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
    const FIRST_REPLY: &str = "first";
    const SECOND_REPLY: &str = "second";
    const PROMPT: &str = "same prompt text";
    const PROJECT: &str = "/project";
    const RUN_ID: u64 = 7;
    const NEXT_RUN_ID: u64 = 8;
    const NEXT_REVISION: u64 = 1;
    const EVENT_MISSING: &str = "the admitted prompt was not published";

    fn admit(history: &mut History, events: &SessionEvents, group_id: CaudraId) {
        history.push_in(Message::user(PROMPT.to_owned()), group_id);
        events
            .publish(Envelope {
                event: AgentEvent::UserExchangeAdmitted { group_id },
                run_id: RUN_ID,
                subagent: None,
                workflow: None,
                task: None,
            })
            .unwrap();
    }

    #[test_case(true; "admitted_between_subscribe_and_read")]
    #[test_case(false; "admitted_after_read")]
    fn replay_suppresses_only_user_echoes_already_in_the_snapshot(during_read: bool) {
        smol::block_on(async {
            let mirror: SharedHistory = Arc::default();
            let mut history = History::default().with_mirror(Arc::clone(&mirror));
            let events = SessionEvents::new(SessionSnapshot::default());
            let subscription = events.subscribe();
            let before = subscription.snapshot.sequence;
            let group = CaudraId::generate();
            if during_read {
                admit(&mut history, &events, group);
            }
            let replay = LiveReplay::read(subscription, &events, &mirror).unwrap();
            let restored = History::restored(replay.history.messages.as_ref().clone()).unwrap();
            let replayed = translate::replay_history(
                &Default::default(),
                &restored,
                Path::new(PROJECT),
                None,
                None,
            )
            .iter()
            .filter(|update| matches!(update, SessionUpdate::UserMessageChunk(_)))
            .count();
            if !during_read {
                admit(&mut history, &events, group);
            }
            let event = future::race(replay.events.recv_event_async(), async {
                Timer::after(REPLY_TIMEOUT).await;
                panic!("{EVENT_MISSING}");
            })
            .await
            .unwrap();
            let SessionEvent::Envelope(event) = event else {
                panic!("{EVENT_MISSING}");
            };
            assert!(event.sequence > before);
            assert!(
                matches!(event.envelope.event, AgentEvent::UserExchangeAdmitted { group_id } if group_id == group)
            );
            assert_eq!(replayed + usize::from(replay.echoes(group)), 1);

            let later = CaudraId::generate();
            admit(&mut history, &events, later);
            assert!(replay.echoes(later));
            assert_eq!(replay.history.messages.len(), usize::from(during_read));
        });
    }

    #[test_case(true; "history_rewritten_before_boundary_publish")]
    #[test_case(false; "respawn_without_history_rewrite")]
    fn a_changed_history_or_owner_requires_a_new_subscription(history_changed: bool) {
        let mirror: SharedHistory = Arc::default();
        let history = History::default().with_mirror(Arc::clone(&mirror));
        let events = SessionEvents::new(SessionSnapshot::default());
        let subscription = events.subscribe();
        if history_changed {
            let _ = history
                .with_rewrite_generation(NEXT_REVISION)
                .with_mirror(Arc::clone(&mirror));
        } else {
            events.reset(None, NEXT_RUN_ID, 0);
        }
        assert!(LiveReplay::read(subscription, &events, &mirror).is_err());
    }

    #[test_case(false; "first_admission_finishes")]
    #[test_case(true; "first_admission_channel_closes")]
    fn a_later_ready_reply_waits_for_the_earlier_admission(closed: bool) {
        let operations = Operations::default();
        let (admitted, admission) = flume::bounded(1);
        let (written, replies) = flume::unbounded();
        let first = written.clone();
        operations.dispatch(async move {
            let _ = admission.recv_async().await;
            first.send(FIRST_REPLY).unwrap();
        });
        operations.dispatch(async move {
            written.send(SECOND_REPLY).unwrap();
        });
        if !closed {
            admitted.send(()).unwrap();
        }
        drop(admitted);
        assert_eq!(replies.recv_timeout(REPLY_TIMEOUT).unwrap(), FIRST_REPLY);
        assert_eq!(replies.recv_timeout(REPLY_TIMEOUT).unwrap(), SECOND_REPLY);
    }
}
