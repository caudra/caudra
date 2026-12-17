use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::time::Instant;

use agent_client_protocol_schema::v1::Error as AcpError;
use arc_swap::ArcSwap;
use caudra_agent::autopilot::AutopilotHandle;
use caudra_agent::background::BackgroundTasks;
use caudra_agent::command::CustomCommand;
use caudra_agent::context::ContextStore;
use caudra_agent::headless::{InteractiveHandle, Live, SessionRun, SessionShares, SharedSession};
use caudra_agent::library::Library;
use caudra_agent::mcp::McpHandle;
use caudra_agent::native::{CopiedReads, TabReportChannels};
use caudra_agent::permissions::PermissionManager;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::restart::RestoredInterruption;
use caudra_agent::session::control::{
    AgentCommand, ControlCapabilities, ControlError, ControlReply, HookControl, HookFuture,
    QueuedMessage, RunControl, SessionCommand, SessionControl, SessionRequest, TaskControl,
    TaskFuture, TaskGuideReceipt, TaskOperation, TaskTarget,
};
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::session::{
    HeldHookEvents, NativeSubscription, RunCancels, SelectedMode, SessionEvents,
    SessionResourceSlot, SessionRuntimes, SharedBtwPrompt, ToolsPreviewSource,
};
use caudra_agent::session_fork::BeforePrompt;
use caudra_agent::task_guidance::TaskGuidance;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::{AgentConfig, AnswerBroker, CancelMap, GoalHandle};
use caudra_hooks::request::{HookError, HookRequest, SessionSignal};
use caudra_storage::StateDir;
use caudra_storage::id::{ControllerId, MessageId, SessionRef};
use caudra_storage::sessions::SessionLease;
use flume::{Receiver, WeakSender};
use smol::{Task, Timer, future};

use crate::lifecycle::LeaseRelease;
use crate::native::{HostLua, NodeIntents};
use crate::server::Incoming;
use crate::session::SessionState;
use crate::{AcpRuntime, AcpRuntimeGuard};

pub(crate) type OwnerFuture<T> = Pin<Box<dyn Future<Output = Result<T, AcpError>> + Send>>;

/// The profiles a session resolves selections from, which a change to its library replaces
/// for everyone holding them.
pub type LiveProfiles = Arc<ArcSwap<PromptProfileCatalog>>;

/// ACP's view of a session's tools and workspace, without its shutdown guard or lease.
#[derive(Default)]
pub struct SessionView {
    pub config: AgentConfig,
    pub registry: Arc<ToolRegistry>,
    pub prompt_profiles: LiveProfiles,
    /// Runs what only the host's own Lua runs for a controller across a link.
    pub host_lua: Option<Arc<dyn HostLua>>,
    pub custom_commands: Arc<[CustomCommand]>,
    /// Where the session reads its skills, profiles and commands again when they change:
    /// `None` keeps what it opened with.
    pub library: Option<Library>,
}

impl From<&AcpRuntime> for SessionView {
    fn from(runtime: &AcpRuntime) -> Self {
        Self {
            config: runtime.config.clone(),
            registry: Arc::clone(&runtime.registry),
            prompt_profiles: Arc::new(ArcSwap::new(Arc::clone(&runtime.prompt_profiles))),
            host_lua: runtime.host_lua.clone(),
            custom_commands: Arc::clone(&runtime.custom_commands),
            library: runtime.library.clone(),
        }
    }
}

/// A session the host spawned for a native client: its control, every event from the first
/// one the session published, and what the client reads of it besides.
pub struct NativeAttachment {
    /// Reaches the session directly, never through the host's loop.
    pub control: Arc<dyn SessionControl>,
    pub events: NativeSubscription,
    pub reads: NativeReads,
    /// The slot of the session a tab attached, which closing closes: `None` for a session the
    /// client opened otherwise.
    pub session: Option<AttachedSession>,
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

    /// A session a host runs for a tab across a native channel, which closing lets go of: it
    /// stops what `following` the channel does, then waits until `ending` ended it. The host's
    /// session runs on.
    pub(crate) fn channel<const N: usize>(following: [Task<()>; N], ending: Task<()>) -> Self {
        let (in_flight, stopped) = flume::bounded::<()>(0);
        let close = move |_| -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async move {
                for task in following {
                    task.cancel().await;
                }
                ending.await;
                drop(in_flight);
            })
        };
        Self {
            close: Some(Box::new(close)),
            stopped,
        }
    }

    /// A tab's session the host runs in `slot`, which the tab reaches across `channel`: closing
    /// lets go of the channel, waits until `served`, the host's end of it, took up everything
    /// the channel carried, then closes the slot as told.
    #[cfg(debug_assertions)]
    pub fn across(
        channel: Self,
        served: impl Future<Output = ()> + Send + 'static,
        slot: Self,
    ) -> Self {
        let stopped = slot.stopped.clone();
        let close = move |release| -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async move {
                channel.close().await;
                served.await;
                slot.stop(release).await;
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
    /// The session's hook runtime, which the session alone starts.
    pub runtimes: SessionRuntimes,
    /// Every hook event since the runtimes started, which a tab that schedules the
    /// session's runs takes once.
    pub hook_events: HeldHookEvents,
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
    /// How the host resolves what a controller across a link asks by intent: `None` for a
    /// front end's copy of a session another host runs, which only that host serves.
    pub intents: Option<NodeIntents>,
    /// Where the session's runtime reports to the tab that shows it.
    pub tab_reports: TabReportChannels,
    /// What a front end's copy keeps current of the host's runtimes: `None` in process, where
    /// the runtimes are read in place.
    pub copied: Option<CopiedReads>,
    /// The steering queue each running task's guidance reaches: `None` across a link, where
    /// guidance goes to the host as a request.
    pub task_guidance: Option<TaskGuidance>,
}

impl NativeReads {
    fn of(handle: &InteractiveHandle, intents: NodeIntents) -> Self {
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
            runtimes: handle.runtimes(),
            hook_events: handle.hook_feed.clone(),
            mcp: handle.mcp.clone(),
            restored: handle.restored.clone(),
            resources: handle.resources.clone(),
            shares: handle.shares(),
            intents: Some(intents),
            tab_reports: handle.tab_reports().clone(),
            copied: None,
            task_guidance: Some(handle.task_guidance.clone()),
        }
    }
}

/// A native client's control of a session the host spawned. It keeps nothing of the session
/// alive, so once the host stopped the session every request is refused as closed.
struct NativeControl {
    handle: Weak<InteractiveHandle>,
    _viewer: Option<Arc<()>>,
}

impl NativeControl {
    fn session(&self) -> Result<Arc<InteractiveHandle>, ControlError> {
        self.handle.upgrade().ok_or(ControlError::Closed)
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

impl HookControl for NativeControl {
    fn hook_control(&self, request: HookRequest) -> HookFuture {
        match self.session() {
            Ok(session) => session.hook_control(request),
            Err(_) => Box::pin(async { Err(HookError::Unavailable) }),
        }
    }

    fn hook_signal(&self, signal: SessionSignal) {
        if let Ok(session) = self.session() {
            session.hook_signal(signal);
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

/// Joins a native client to a session the host runs, whose pump already took its first
/// subscription.
pub(crate) struct Joiner(NativeControl, NodeIntents);

impl Joiner {
    /// Subscribes at the session's current sequence, then builds what the client reads of it
    /// on the host. The client hands nothing in, so it holds no lease and claims no records.
    /// `None` once the session stopped.
    pub(crate) fn join(self) -> Option<NativeAttachment> {
        let handle = self.0.handle.upgrade()?;
        let events = handle.events.subscribe();
        Some(NativeAttachment {
            control: Arc::new(self.0),
            events,
            reads: NativeReads::of(handle.as_ref(), self.1),
            session: None,
        })
    }
}

/// The session the host spawned, which it runs until it stops it.
pub(crate) struct Owner {
    handle: Arc<InteractiveHandle>,
    viewers: Arc<()>,
    operations: Arc<()>,
    run: SessionRun,
    /// The subscription taken before the session started, until its pump takes it.
    first_events: Option<NativeSubscription>,
    guard: Option<Box<dyn AcpRuntimeGuard>>,
}

impl Owner {
    pub(crate) fn sharing(handle: InteractiveHandle) -> Self {
        let SharedSession {
            handle,
            events,
            run,
        } = handle.share();
        Self {
            handle,
            viewers: Arc::default(),
            operations: Arc::default(),
            run,
            first_events: Some(events),
            guard: None,
        }
    }

    /// The subscription the session's pump reads, boundaries included: the one taken before the
    /// session started, so the pump misses nothing it published, not even a boundary opened
    /// before the pump started, else one taken now.
    pub(crate) fn pump_events(&mut self) -> NativeSubscription {
        match self.first_events.take() {
            Some(mut first) => {
                self.handle.events.catch_up_on_boundaries(&mut first);
                first
            }
            None => self.handle.events.subscribe(),
        }
    }

    /// The mode in force while a move into plan waited as the session started, which its pump
    /// follows from there.
    pub(crate) fn first_in_force(&self) -> Option<&SelectedMode> {
        self.first_events
            .as_ref()?
            .snapshot
            .state
            .selection
            .in_force
            .as_ref()
    }

    /// Attaches a native client to the session, whose pump has not started yet, so the client
    /// gets every event the session published from the first one.
    pub(crate) fn attach_native(&mut self, intents: NodeIntents) -> Option<NativeAttachment> {
        let control = self.viewer();
        let first = self.first_events.as_mut()?;
        Some(NativeAttachment {
            control: Arc::new(control),
            events: self.handle.events.subscribe_beside(first),
            reads: NativeReads::of(self.handle.as_ref(), intents),
            session: None,
        })
    }

    /// What joins one more native client to the running session, without keeping it alive.
    pub(crate) fn joiner(&self, intents: NodeIntents) -> Joiner {
        Joiner(self.viewer(), intents)
    }

    fn viewer(&self) -> NativeControl {
        NativeControl {
            handle: Arc::downgrade(&self.handle),
            _viewer: Some(Arc::clone(&self.viewers)),
        }
    }

    pub(crate) fn native_viewers(&self) -> usize {
        Arc::strong_count(&self.viewers) - 1
    }

    pub(crate) fn dispatching(&self) -> bool {
        Arc::strong_count(&self.operations) > 1
    }

    /// Runs `operation` off the host's loop.
    pub(crate) fn dispatch(&self, operation: impl Future<Output = ()> + Send + 'static) {
        let pending = Arc::clone(&self.operations);
        smol::spawn(async move {
            operation.await;
            drop(pending);
        })
        .detach();
    }

    /// Stops the session, then ends every subscription to it, so a client still joined, whose
    /// reads keep the session's publisher, hears it ended. The queue is fenced before the
    /// cancel, so a prompt waiting behind the turn the cancel ends stays queued for the
    /// session's next open rather than starting as it closes.
    pub(crate) async fn stop(self) -> (Arc<SessionLease>, Option<Box<dyn AcpRuntimeGuard>>) {
        let Self {
            handle, run, guard, ..
        } = self;
        handle.queue.fence_for_stop();
        let _ = handle.stop_work();
        let session_lease = Arc::clone(&handle.session_lease);
        let events = handle.events.clone();
        drop(handle);
        run.finish().await;
        events.close();
        (session_lease, guard)
    }

    pub(crate) fn guide_task(
        &self,
        task_id: String,
        text: String,
        interrupt: bool,
        author: ControllerId,
    ) -> OwnerFuture<TaskGuideReceipt> {
        let message = QueuedMessage {
            text,
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        };
        let guiding = self
            .handle
            .guide_task(task_id, message, interrupt, Some(author));
        Box::pin(async move { guiding.await.map_err(crate::tasks::refusal) })
    }

    pub(crate) fn task_guidance(&self) -> &TaskGuidance {
        &self.handle.task_guidance
    }

    pub(crate) fn set_title(&self, title: String) -> OwnerFuture<()> {
        let naming = self.handle.set_title(title);
        Box::pin(async move { naming.await.map_err(|error| crate::rename::refusal(&error)) })
    }

    pub(crate) fn rewind(&self, message: Option<MessageId>) -> OwnerFuture<BeforePrompt> {
        let rewinding = self.handle.rewind(message);
        Box::pin(async move {
            rewinding
                .await
                .map_err(|error| crate::rewind::refusal(&error))
        })
    }

    pub(crate) fn command<T: Send + 'static, C: FnOnce(ControlReply<T>) -> SessionCommand>(
        &self,
        command: C,
    ) -> impl Future<Output = Result<T, ControlError>> + Send + use<T, C> {
        tell(self.control(), command)
    }

    pub(crate) fn handle(&self) -> &InteractiveHandle {
        &self.handle
    }

    #[cfg(test)]
    pub(crate) fn handle_mut(&mut self) -> &mut InteractiveHandle {
        Arc::get_mut(&mut self.handle).expect("nothing else holds the fixture's session")
    }

    pub(crate) fn guard_mut(&mut self) -> &mut Option<Box<dyn AcpRuntimeGuard>> {
        &mut self.guard
    }

    #[cfg(test)]
    pub(crate) fn run_mut(&mut self) -> &mut SessionRun {
        &mut self.run
    }

    #[cfg(test)]
    pub(crate) fn first_events_mut(&mut self) -> &mut Option<NativeSubscription> {
        &mut self.first_events
    }

    #[cfg(test)]
    pub(crate) fn has_guard(&self) -> bool {
        self.guard.is_some()
    }

    pub(crate) fn control(&self) -> &dyn SessionControl {
        self.handle.as_ref()
    }

    /// Reaches the session from work that outlives this borrow, without keeping it running.
    pub(crate) fn detached_control(&self) -> Arc<dyn SessionControl> {
        Arc::new(NativeControl {
            handle: Arc::downgrade(&self.handle),
            _viewer: None,
        })
    }

    pub(crate) fn events(&self) -> &SessionEvents {
        &self.handle.events
    }

    pub(crate) fn session(&self) -> &SessionRef {
        &self.handle.session_id
    }

    pub(crate) fn storage(&self) -> &StateDir {
        &self.handle.state_dir
    }

    pub(crate) fn lease(&self) -> Arc<SessionLease> {
        Arc::clone(&self.handle.session_lease)
    }

    pub(crate) fn permissions(&self) -> &Arc<PermissionManager> {
        &self.handle.permissions
    }

    pub(crate) fn answers(&self) -> Arc<AnswerBroker> {
        Arc::clone(&self.handle.answers)
    }

    /// The session's background tasks, which a boundary may have replaced.
    pub(crate) fn background(&self) -> Option<BackgroundTasks> {
        self.handle.resources.load().background.clone()
    }
}

/// Has `control` run what `command` makes, as [`ask`] asks.
pub(crate) fn tell<T: Send + 'static, C: FnOnce(ControlReply<T>) -> SessionCommand>(
    control: &dyn SessionControl,
    command: C,
) -> impl Future<Output = Result<T, ControlError>> + Send + use<T, C> {
    ask(control, move |reply| command(reply).into())
}

/// Asks `control` for what `request` replies, refused at once when `control` will not take it.
pub(crate) fn ask<T: Send + 'static, C: FnOnce(ControlReply<T>) -> SessionRequest>(
    control: &dyn SessionControl,
    request: C,
) -> impl Future<Output = Result<T, ControlError>> + Send + use<T, C> {
    let (reply, response) = ControlReply::channel();
    let admitted = control.request(request(reply));
    async move {
        admitted?;
        response
            .recv_async()
            .await
            .map_err(|_| ControlError::Closed)?
    }
}
