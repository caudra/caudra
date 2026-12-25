use std::any::Any;
use std::future::Future;
use std::io;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use agent_client_protocol_schema::v1::{
    AgentResponse, CloseSessionResponse, DeleteSessionResponse, Error as AcpError,
    ForkSessionRequest, ForkSessionResponse, McpServer, Meta, NewSessionRequest, RequestId,
    ResumeSessionResponse, SessionId, SessionInfoUpdate, SessionUpdate,
};
use caudra_agent::headless::{
    self, AutopilotParams, HandedSession, HookParams, InteractiveHandle, InteractiveParams,
    PreparedInteractive, TabRuntime,
};
use caudra_agent::hooks::clock::SystemClock;
use caudra_agent::hooks::entry::Frontend;
use caudra_agent::mcp::elicitor::{ElicitorFactory, QuestionForms};
use caudra_agent::prompt::ResolvedSlots;
use caudra_agent::prompt::profile::SystemPromptProfile;
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::control::{ForkInto, ForkPlace, ModeModel, SessionCommand};
use caudra_agent::session::restore_guard::{RestoreGuard, SiblingHold};
use caudra_agent::session_fork::{
    ForkTarget, SessionForkError, fork_stored_session, fork_stored_session_at,
};
use caudra_agent::tools::LocalTools;
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::{History, StoredSession, open_stored_session, spaces};
use caudra_config::spaces::SpaceContext;
use caudra_config::{ModelPolicy, ResumeInterrupted};
use caudra_otel::emit;
use caudra_providers::model::Model;
use caudra_providers::{HistoryItem, ThinkingConfig};
use caudra_storage::id::{SessionId as CaudraSessionId, SessionRef, SpaceId};
use caudra_storage::permission_state::PermissionRuleRecord;
use caudra_storage::prefs::SelectionPrefs;
use caudra_storage::sessions::{
    PermissionMode, SessionError, SessionLease, StoredMode, private_sessions,
};
use caudra_storage::{StateDir, StorageError};
use flume::{SendError, Sender, WeakSender};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use smol::{Task, Timer, future};
use tracing::error;

use crate::agent_open::{self, AgentOpen, AgentRevision};
use crate::asks::ClientProfile;
use crate::btw::Btw;
use crate::child_work::Children;
use crate::claims::{ClaimedRoot, resolved_holder};
use crate::compose::Composing;
use crate::dispatch::ext_response;
use crate::errors::{
    SHUTTING_DOWN, START_FAILED, agent_failure, auth_required, being_removed, control_error,
    internal, invalid_params, json_str, not_entered, request_cancelled, still_replaying,
    still_stopping, unknown_session,
};
use crate::fork::WriteFork;
use crate::mcp_servers::{preflight_mcp, start_mcp};
use crate::outbound::{Caller, Outbound, PendingState, ReservedReplay};
use crate::owner::{Owner, SessionView};
use crate::policy::ConnectionPolicy;
use crate::restore::{
    Restored, StartRead, allowed_default, open_for_start, replay, restored, restored_cost,
    restored_mode, restored_plan, restored_usage, stored_bytes, stored_logs, stored_model,
    stored_spans, walked,
};
use crate::server::{Incoming, SharedMcp, TabMcp, TabParams};
use crate::session::{LiveMode, SessionState, selected_mode_id};
use crate::transcript::{ReplayExtent, Showing, Transcript};
use crate::translate::META_NAMESPACE;
use crate::{
    AcpParams, AcpRuntime, AcpRuntimeGuard, AcpRuntimeResolver, locked, methods, structured,
};

const SESSION_IN_USE_ERROR_CODE: i32 = -32001;
const START_THREAD: &str = "acp-start";
/// The stack a session start runs on: Rust's own default, pinned so the
/// guard in `e2e::start_stack` measures against a known size.
pub(crate) const START_STACK_BYTES: usize = 2 << 20;
const UNKNOWN_PANIC: &str = "unknown panic";
/// How long a closing session gets to stop before it counts as still
/// stopping, so a hung agent or MCP server leaves no load waiting on it and
/// no removal waiting for it.
pub const STOP_WITHIN: Duration = Duration::from_secs(30);
pub(crate) const STOPPING_AT_SHUTDOWN: &str =
    "the session was still stopping as the server stopped";
pub(crate) const META_INTERRUPTED: &str = "interrupted";
/// `_meta.caudra.leaveInterrupted` on a `session/resume` that opens a session
/// for another client to attach to, which should be the one told what was
/// cut off.
pub(crate) const META_LEAVE_INTERRUPTED: &str = "leaveInterrupted";
/// `_meta.caudra.interruptionOpen` on a `session/load` or `session/resume`
/// answer while no run has started since the session opened on work Caudra
/// stopping cut off.
pub(crate) const META_INTERRUPTION_OPEN: &str = "interruptionOpen";
/// `_meta.caudra.model` on a `session/new`: the spec of the model it opens on.
pub(crate) const META_MODEL: &str = "model";
/// The directory a loaded session works in, under `_meta.caudra`.
pub(crate) const META_CWD: &str = "cwd";
pub(crate) const MODEL_NOT_A_SPEC: &str = "_meta.caudra.model must be a model spec string";
/// `_meta.caudra.space`: the id of the space a `session/new` works in, a `session/list` asks
/// for, or a listed session works in.
pub(crate) const META_SPACE: &str = "space";
pub(crate) const SPACE_NOT_AN_ID: &str = "_meta.caudra.space must be the id of a space";
/// `_meta.caudra.mode` on a `session/new`: the mode it opens in.
pub(crate) const META_MODE: &str = "mode";
pub(crate) const MODE_NOT_KNOWN: &str = "_meta.caudra.mode must be \"plan\" or \"build\"";
pub(crate) const RUNTIME_SHUTDOWN_FAILED: &str = "Session runtime did not shut down; its lease is retained. Restart the ACP server before loading this session again.";
pub(crate) const NO_DIRECTORY: &str = "does not exist";

/// A runtime that would not stop. It stays alive, lease and all, and only
/// the session it served is refused until the server restarts.
pub(crate) struct FailedRuntime {
    pub(crate) session: SessionId,
    pub(crate) error: String,
    _guard: Stranded,
}

/// The guard of a runtime that would not stop, `None` for a session still
/// stopping, which keeps its runtime. Dropping a guard may block, so it is
/// dropped off the executor, wherever its failure ends up.
struct Stranded(Option<Box<dyn AcpRuntimeGuard>>);

impl Drop for Stranded {
    fn drop(&mut self) {
        if let Some(guard) = self.0.take() {
            smol::unblock(move || drop(guard)).detach();
        }
    }
}

impl FailedRuntime {
    /// A runtime whose guard would not shut down.
    #[cfg(test)]
    pub(crate) fn failed(session: SessionId, guard: Box<dyn AcpRuntimeGuard>) -> Self {
        Self {
            session,
            error: String::new(),
            _guard: Stranded(Some(guard)),
        }
    }

    pub(crate) fn refusal(&self) -> AcpError {
        internal(&format!("{RUNTIME_SHUTDOWN_FAILED} {}", self.error))
    }

    /// A session the server stopped with while it was still stopping, which
    /// keeps its runtime and stops on in the background.
    pub(crate) fn still_stopping(session: SessionId) -> Self {
        Self {
            session,
            error: STOPPING_AT_SHUTDOWN.to_owned(),
            _guard: Stranded(None),
        }
    }

    /// Logs a runtime that would not stop, which no server keeps to refuse
    /// its session with, and lets it go.
    fn lost(self) {
        error!(session = %self.session, error = %self.error, "ACP runtime would not shut down, and no server refuses its session for it");
    }
}

/// The guard of the runtime a start resolved, kept where the start's panic
/// cannot drop it, until the start ends: a started session takes it back,
/// and a failed start shuts it down.
type Resolved = Option<Box<dyn AcpRuntimeGuard>>;
/// Builds the answer to a request that opened a stored session, for a client that keeps task
/// guidance queues or not.
type OpenedResponse = fn(&mut SessionState, &[String], &ClientProfile) -> AgentResponse;

/// A guard whose shutdown panics would not stop either.
fn shut_down(session: SessionId, mut guard: Box<dyn AcpRuntimeGuard>) -> Option<FailedRuntime> {
    let stopped = panic::catch_unwind(AssertUnwindSafe(|| guard.shutdown()))
        .unwrap_or_else(|panic| Err(panic_detail(panic.as_ref()).to_owned()));
    stopped.err().map(|error| FailedRuntime {
        session,
        error,
        _guard: Stranded(Some(guard)),
    })
}

/// How a close went: the session stopped, its runtime with it or not, or it
/// was still stopping once its time ran out, and stops on in the task held
/// here, its lease held until it has.
pub(crate) enum Closed {
    Stopped(Option<FailedRuntime>),
    StillStopping(Task<Option<FailedRuntime>>),
}

#[cfg(test)]
impl Closed {
    /// How the close went for a session that stopped in time.
    pub(crate) fn stopped(self) -> Option<FailedRuntime> {
        match self {
            Self::Stopped(failure) => failure,
            Self::StillStopping(_) => panic!("the session stops in time"),
        }
    }
}

/// Stops `state` and the runtime it ran on, which may take a while, so off
/// the executor the server and its connections share, for up to `within`. A session whose
/// tab holds its lease lets its stop fence go only once the stop has ended, however long it
/// outlasts `within`.
pub(crate) async fn close_session(state: SessionState, within: Duration) -> Closed {
    let release = match state.stop_fence {
        Some(_) => LeaseRelease::Detached,
        None => LeaseRelease::Awaited,
    };
    close_releasing(state, within, release).await
}

/// Stops `state` as [`close_session`] does, letting go of its lease as `release` says.
pub(crate) async fn close_releasing(
    mut state: SessionState,
    within: Duration,
    release: LeaseRelease,
) -> Closed {
    let in_flight = state.stop_fence.take();
    let mut stopping = smol::spawn(async move {
        let failure = stop_session(state.id(), state, release).await;
        drop(in_flight);
        failure
    });
    let stopped = future::or(async { Some((&mut stopping).await) }, async {
        Timer::after(within).await;
        None
    })
    .await;
    match stopped {
        Some(failure) => Closed::Stopped(failure),
        None => Closed::StillStopping(stopping),
    }
}

/// How a stopped session lets go of its lease, which waits on the lock every lease takes.
pub(crate) enum LeaseRelease {
    /// The close ends once the lease is free, so no other process resumes the session meanwhile.
    Awaited,
    /// The close ends without waiting, for a native tab that never waits on another process.
    Detached,
}

/// Tells the server's loop how the close `of` a session went. One still
/// stopping is told so at once, and that it stopped once it has, holding
/// the loop only weakly meanwhile, so a stop that never ends keeps no loop
/// running. A runtime that would not stop, which no loop takes any more,
/// is let go.
async fn report_closed(events: Sender<Incoming>, of: CloseOf, closed: Closed) {
    let (events, failure) = match closed {
        Closed::Stopped(failure) => (events, failure),
        Closed::StillStopping(stopping) => {
            let _ = events.send(Incoming::StillStopping(of.clone()));
            let waiting = events.downgrade();
            drop(events);
            let failure = stopping.await;
            let Some(events) = waiting.upgrade() else {
                return let_go(failure);
            };
            (events, failure)
        }
    };
    let outcome = CloseOutcome { of, failure };
    if let Err(SendError(Incoming::Closed(unheard))) =
        events.send(Incoming::Closed(Box::new(outcome)))
    {
        let_go(unheard.failure);
    }
}

/// Lets a runtime that would not stop go, once no server refuses its
/// session for it.
fn let_go(failure: Option<FailedRuntime>) {
    if let Some(failure) = failure {
        failure.lost();
    }
}

/// Lets a session the server stopped with stop on in the background.
pub(crate) fn stop_on(stopping: Task<Option<FailedRuntime>>) {
    smol::spawn(async move { let_go(stopping.await) }).detach();
}

/// Stops the session, then its runtime, holding the session's lease until
/// both have, so no other process resumes it meanwhile, and lets go of the
/// lease off the executor. Whoever is told what it does then hears it ended,
/// and nothing of it after.
async fn stop_session(
    session: SessionId,
    state: SessionState,
    release: LeaseRelease,
) -> Option<FailedRuntime> {
    let outbound = state.outbound.clone();
    state.composing.stop_all();
    let (lease, guard) = state.stop().await;
    let failure = match guard {
        Some(guard) => smol::unblock(move || shut_down(session, guard)).await,
        None => None,
    };
    let letting_go = smol::unblock(move || drop(lease));
    match release {
        LeaseRelease::Awaited => letting_go.await,
        LeaseRelease::Detached => letting_go.detach(),
    }
    outbound.end_activity();
    failure
}

/// Stops a started session no server runs.
pub(crate) async fn close_unrun(state: SessionState) {
    settle(close_session(state, STOP_WITHIN).await);
}

/// Stops the session a tab's slot runs, letting go of its lease as `release` says, and tells
/// the server how it went. `closed` goes once the server was told the slot closed, or, unless
/// the close awaits the lease, once `within` passed while it still stops.
pub(crate) fn spawn_tab_close(
    events: Sender<Incoming>,
    state: SessionState,
    within: Duration,
    release: LeaseRelease,
    incarnation: Incarnation,
    closed: Sender<()>,
) {
    let awaited = matches!(release, LeaseRelease::Awaited);
    smol::spawn(async move {
        let of = CloseOf {
            session: state.id(),
            incarnation,
        };
        match close_releasing(state, within, release).await {
            outcome @ Closed::StillStopping(_) if !awaited => {
                drop(closed);
                report_closed(events, of, outcome).await;
            }
            outcome => {
                report_closed(events, of, outcome).await;
                drop(closed);
            }
        }
    })
    .detach();
}

fn settle(closed: Closed) {
    match closed {
        Closed::Stopped(failure) => let_go(failure),
        Closed::StillStopping(stopping) => stop_on(stopping),
    }
}

/// What a start needs from the server, owned so it can run off the main loop.
pub(crate) struct StartContext {
    pub(crate) params: Arc<AcpParams>,
    pub(crate) client: ClientProfile,
    /// The connection that asked, which hears the stored conversation.
    pub(crate) connection: Outbound,
    pub(crate) storage: StateDir,
    pub(crate) model_specs: Vec<String>,
    pub(crate) default_model: Model,
    pub(crate) events: Sender<Incoming>,
    /// The worktrees claimed as the start registered, which its directory
    /// is judged against once its symlinks are resolved.
    pub(crate) claimed: Vec<ClaimedRoot>,
    /// What the connection may start, when it is a hub's.
    pub(crate) policy: Option<Arc<ConnectionPolicy>>,
    /// What the native tab the start is for asks of the session; `None` for an ACP client.
    pub(crate) tab: Option<TabParams>,
    /// The agent the session runs as, when an agent host opens it.
    pub(crate) agent: Option<AgentOpen>,
}

impl StartContext {
    /// What resolves the directories the session opens in: its tab's resolver, else the host's.
    fn runtime_resolver(&self) -> &AcpRuntimeResolver {
        self.tab
            .as_ref()
            .and_then(|tab| tab.resolver.as_ref())
            .unwrap_or(&self.params.runtime_resolver)
    }
}

/// How a stored session comes back. Only a load shows the client what it
/// already said; a fork is a new session that resumes its copy.
#[derive(Clone, Copy)]
pub(crate) enum Reopen {
    Load,
    Resume,
}

pub(crate) enum StartRequest {
    New(NewSessionRequest),
    /// A load, whose replay the connection counts from its admission.
    Load {
        cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
        replay: ReservedReplay,
        extent: ReplayExtent,
    },
    Resume {
        cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
        leaves_notice: bool,
    },
    Fork {
        source: SessionRef,
        request: ForkSessionRequest,
        /// How far the fork reaches; `None` forks the whole conversation.
        at: Option<HistoryAnchor>,
    },
    LiveFork(Box<LiveFork>),
    /// The conversation an agent host opens for a persistent agent: resumed when stored,
    /// else created, after the agent is bound to it.
    Agent(Box<AgentOpen>),
    /// A tab's own session as the tab holds it, under the lease the tab holds, planning in the
    /// tab's plan.
    Attach {
        cwd: PathBuf,
        lease: Arc<SessionLease>,
        session: Box<StoredSession>,
        plan: Option<PlanTarget>,
    },
}

/// A fork of a session this server runs, which the source's runtime writes
/// from the conversation as it holds it.
pub(crate) struct LiveFork {
    pub(crate) source: SessionId,
    /// The source's model, whose credentials the fork needs.
    pub(crate) model: Model,
    /// The directory the source runs in.
    pub(crate) cwd: PathBuf,
    pub(crate) request: ForkSessionRequest,
    pub(crate) at: Option<HistoryAnchor>,
}

/// What a fork is written from: a session this server runs, which writes it
/// from the conversation as it holds it, or a stored one.
enum ForkSource {
    Running { id: SessionId, cwd: PathBuf },
    Stored(Box<StoredSession>),
}

impl ForkSource {
    /// The directory the source runs, or is stored, in.
    fn cwd(&self) -> &Path {
        match self {
            Self::Running { cwd, .. } => cwd,
            Self::Stored(stored) => Path::new(&stored.cwd),
        }
    }
}

impl StartRequest {
    /// The directory the started session runs in.
    pub(crate) fn cwd(&self) -> &Path {
        match self {
            Self::New(request) => &request.cwd,
            Self::Load { cwd, .. } | Self::Resume { cwd, .. } | Self::Attach { cwd, .. } => cwd,
            Self::Fork { request, .. } => &request.cwd,
            Self::LiveFork(fork) => &fork.request.cwd,
            Self::Agent(open) => &open.revision.cwd,
        }
    }
}

pub(crate) struct Started {
    pub(crate) state: SessionState,
    pub(crate) response: AgentResponse,
    pub(crate) initial_cost: Option<f64>,
    /// The session's name, which the client learns right after the response
    /// and, where connections attach later, each one attaching learns too.
    pub(crate) info: Option<SessionInfoUpdate>,
    /// What else the client learns about the session after its name.
    pub(crate) updates: Vec<SessionUpdate>,
}

pub(crate) struct StartOutcome {
    pub(crate) caller: Caller,
    pub(crate) session: SessionId,
    pub(crate) result: Result<Started, AcpError>,
    pub(crate) failure: Option<FailedRuntime>,
}

/// Starts the session off the main loop, on a thread of its own rather than
/// the executor the loop and every connection share, or the blocking pool
/// the start's own calls go to: a start waits on storage, reads whole
/// conversations and prepares its agent, and none of that may hold up
/// another request or another start. Each session resolves its own runtime
/// and tools, so starts run side by side. A start that gets no thread, or
/// panics, is answered as failed, and what its request held is let go with
/// it. A panicked start shuts the runtime it resolved down as a failed one does.
pub(crate) fn spawn_start(
    ctx: StartContext,
    caller: Caller,
    session: SessionRef,
    request: StartRequest,
) {
    let report = StartReport {
        events: ctx.events.clone(),
        caller,
        session: SessionId::from(session.to_string()),
    };
    let threaded = may_spawn(&ctx.params);
    let stack = start_stack(&ctx.params);
    let ending = report.clone();
    let run = move || {
        let mut resolved = None;
        // The locks a start shares with the loop shrug off a panic's
        // poisoning, and what the start held drops as it unwinds.
        let started =
            AssertUnwindSafe(|| smol::block_on(start(ctx, session, request, &mut resolved)));
        let result = panic::catch_unwind(started).unwrap_or_else(|panic| {
            let detail = panic_detail(panic.as_ref());
            error!(session = %ending.session, panic = detail, "ACP session start panicked");
            Err(internal(START_FAILED))
        });
        ending.send(result, resolved);
    };
    let spawned = threaded.and_then(|()| {
        thread::Builder::new()
            .name(START_THREAD.into())
            .stack_size(stack)
            .spawn(run)
    });
    if let Err(error) = spawned {
        error!(session = %report.session, %error, "ACP session start got no thread");
        report.send(Err(internal(&error)), None);
    }
}

#[cfg(test)]
fn may_spawn(params: &AcpParams) -> io::Result<()> {
    params
        .start_threads
        .as_ref()
        .map_or(Ok(()), |spawning| spawning())
}

#[cfg(not(test))]
fn may_spawn(_: &AcpParams) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
fn start_stack(params: &AcpParams) -> usize {
    params.start_stack.unwrap_or(START_STACK_BYTES)
}

#[cfg(not(test))]
fn start_stack(_: &AcpParams) -> usize {
    START_STACK_BYTES
}

fn panic_detail(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or(UNKNOWN_PANIC)
}

/// Who hears how a start ended.
#[derive(Clone)]
struct StartReport {
    events: Sender<Incoming>,
    caller: Caller,
    session: SessionId,
}

impl StartReport {
    /// Hands the runtime `resolved` guards to the session that started, or
    /// shuts it down for the start that failed.
    fn send(self, mut result: Result<Started, AcpError>, resolved: Resolved) {
        let failure = match &mut result {
            Ok(started) => {
                *started.state.owner.guard_mut() = resolved;
                None
            }
            Err(_) => resolved.and_then(|guard| shut_down(self.session.clone(), guard)),
        };
        let outcome = StartOutcome {
            caller: self.caller,
            session: self.session,
            result,
            failure,
        };
        // A server that stopped listening never runs the session, so it is
        // stopped here rather than left running with its lease, nor keeps a
        // runtime that would not stop, which is logged here instead.
        let Err(SendError(Incoming::Started(outcome))) =
            self.events.send(Incoming::Started(Box::new(outcome)))
        else {
            return;
        };
        match outcome.result {
            Ok(started) => smol::block_on(close_unrun(started.state)),
            Err(_) => {
                if let Some(failure) = outcome.failure {
                    failure.lost();
                }
            }
        }
    }
}

async fn start(
    mut ctx: StartContext,
    session: SessionRef,
    request: StartRequest,
    resolved: &mut Resolved,
) -> Result<Started, AcpError> {
    if let StartRequest::Agent(open) = &request {
        ctx.agent = Some(open.as_ref().clone());
    }
    if let Some(policy) = &ctx.policy {
        policy.admit(&request)?;
    }
    if let Some(claimed) = resolved_holder(&ctx.claimed, request.cwd()) {
        return Err(being_removed(claimed.root()));
    }
    let mut starter = Starter {
        ctx: &ctx,
        resolved,
    };
    match request {
        StartRequest::New(request) => starter.new_session(&session, request, None).await,
        StartRequest::Load {
            cwd,
            mcp_servers,
            replay,
            extent,
        } => {
            let load = Restoring::Load(replay, extent);
            starter.reopen(&session, load, cwd, mcp_servers).await
        }
        StartRequest::Resume {
            cwd,
            mcp_servers,
            leaves_notice,
        } => {
            starter
                .reopen(
                    &session,
                    Restoring::Resume { leaves_notice },
                    cwd,
                    mcp_servers,
                )
                .await
        }
        StartRequest::Fork {
            source,
            request,
            at,
        } => starter.fork(&session, &source, request, at).await,
        StartRequest::LiveFork(fork) => Box::pin(starter.live_fork(&session, *fork)).await,
        StartRequest::Agent(open) => Box::pin(starter.open_agent(&session, *open)).await,
        StartRequest::Attach {
            cwd,
            lease,
            session: prepared,
            plan,
        } => Box::pin(starter.attach(&session, prepared, lease, cwd, plan)).await,
    }
}

pub(crate) enum Closing {
    Close,
    Delete,
}

pub type FinishDelete = Box<dyn FnOnce() -> Result<(), String>>;
pub type PrepareDelete = Arc<dyn Fn(CaudraSessionId) -> Result<FinishDelete, String> + Send + Sync>;

/// What a close needs from the server, owned so it can run off the main loop.
pub(crate) struct CloseContext {
    pub(crate) prepare_delete: Option<PrepareDelete>,
    /// The connection that asked, which hears the answer.
    pub(crate) connection: Outbound,
    pub(crate) storage: StateDir,
    pub(crate) events: Sender<Incoming>,
    pub(crate) stop_within: Duration,
    pub(crate) incarnation: Incarnation,
}

/// Counts the closes the server began, so an outcome tells the close it
/// reports from any later one of the same session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Incarnation(u64);

impl Incarnation {
    /// This one, counting on to the next.
    pub(crate) fn take(&mut self) -> Self {
        let taken = *self;
        self.0 = self.0.wrapping_add(1);
        taken
    }
}

/// One close of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CloseOf {
    pub(crate) session: SessionId,
    pub(crate) incarnation: Incarnation,
}

pub(crate) struct CloseOutcome {
    pub(crate) of: CloseOf,
    pub(crate) failure: Option<FailedRuntime>,
}

/// Stops `state` if the server runs it, which answers its owed prompt as
/// cancelled first, then deletes the stored session when asked to. The
/// response waits on all of it.
pub(crate) fn spawn_close(
    ctx: CloseContext,
    request_id: RequestId,
    session: SessionRef,
    state: Option<SessionState>,
    closing: Closing,
) {
    smol::spawn(async move {
        let sid = SessionId::from(session.to_string());
        let closed = match state {
            Some(state) => close_session(state, ctx.stop_within).await,
            None => Closed::Stopped(None),
        };
        let result = match (&closed, closing) {
            (Closed::StillStopping(_), _) => Err(still_stopping(&sid)),
            (Closed::Stopped(Some(failure)), _) => Err(failure.refusal()),
            (Closed::Stopped(None), Closing::Close) => Ok(AgentResponse::CloseSessionResponse(
                CloseSessionResponse::new(),
            )),
            (Closed::Stopped(None), Closing::Delete) => {
                let (storage, deleted) = (ctx.storage, session);
                smol::unblock(move || {
                    let finish = ctx
                        .prepare_delete
                        .map(|prepare| prepare(deleted.id()))
                        .transpose()
                        .map_err(|error| internal(&error))?;
                    delete_stored(&storage, &deleted)?;
                    if let Some(finish) = finish {
                        finish().map_err(|error| internal(&error))?;
                    }
                    Ok(AgentResponse::DeleteSessionResponse(
                        DeleteSessionResponse::new(),
                    ))
                })
                .await
            }
        };
        ctx.connection.respond(request_id, result);
        let of = CloseOf {
            session: sid,
            incarnation: ctx.incarnation,
        };
        report_closed(ctx.events, of, closed).await;
    })
    .detach();
}

/// Stops `state` for the server itself, which no client asked for, so only
/// the server hears it closed.
pub(crate) fn spawn_quiet_close(
    events: Sender<Incoming>,
    state: SessionState,
    within: Duration,
    incarnation: Incarnation,
) {
    smol::spawn(async move {
        let of = CloseOf {
            session: state.id(),
            incarnation,
        };
        let closed = close_session(state, within).await;
        report_closed(events, of, closed).await;
    })
    .detach();
}

/// Deletes under the session's lease, as the TUI does, so no other process
/// writes the session back meanwhile.
fn delete_stored(storage: &StateDir, session: &SessionRef) -> Result<(), AcpError> {
    let _lease = acquire_session_lease(storage, session.id())?;
    StoredSession::delete(session.id(), storage).map_err(|error| match error {
        SessionError::Storage(StorageError::NotFound(_)) => {
            unknown_session(&SessionId::from(session.to_string()))
        }
        error => internal(&error),
    })
}

fn open_source(storage: &StateDir, source: &SessionRef) -> Result<StoredSession, AcpError> {
    require_public(storage, source.id())?;
    open_stored_session(source.id(), storage).map_err(|error| {
        AcpError::resource_not_found(Some(source.to_string())).data(json_str(&error))
    })
}

/// Has the server ask the running `source` to write its fork as `into`
/// says, and waits until it has.
async fn write_fork(
    ctx: &StartContext,
    source: SessionId,
    at: Option<HistoryAnchor>,
    into: ForkInto,
) -> Result<(), AcpError> {
    let (reply, written) = flume::bounded(1);
    let write = WriteFork {
        source,
        at,
        into,
        reply,
    };
    ctx.events
        .send(Incoming::WriteFork(Box::new(write)))
        .map_err(|_| internal(SHUTTING_DOWN))?;
    written
        .recv_async()
        .await
        .map_err(|_| request_cancelled())?
}

/// Writes the fork of `stored` that `target` will resume, all of it or only
/// as far as `at` reaches.
fn create_fork(
    storage: &StateDir,
    stored: &StoredSession,
    target: ForkTarget<'_>,
    at: Option<&HistoryAnchor>,
) -> Result<(), AcpError> {
    let target = ForkTarget {
        permission_mode: target
            .permission_mode
            .or_else(|| stored.meta.permission_mode.clone()),
        ..target
    };
    let forked = match at {
        Some(at) => fork_stored_session_at(storage, stored, target, at),
        None => fork_stored_session(storage, stored, target),
    };
    forked.map(drop).map_err(|error| match error {
        SessionForkError::UnknownPrompt(_) | SessionForkError::Anchor(_) => invalid_params(&error),
        error => internal(&error),
    })
}

struct Starter<'a> {
    ctx: &'a StartContext,
    resolved: &'a mut Resolved,
}

struct Launch {
    session: SessionRef,
    space: SpaceContext,
    lease: Arc<SessionLease>,
    cwd: PathBuf,
    mcp_servers: Vec<McpServer>,
    runtime: AcpRuntime,
    stored_profile: Option<String>,
    model: Model,
    /// The level as asked, which the launch fits to `model`.
    thinking: ThinkingConfig,
    fast: bool,
    expected_write_version: Option<i64>,
    history: Vec<HistoryItem>,
    /// What the session starts from in place of reading storage.
    handed: Option<HandedSession>,
    permissions: (Vec<PermissionRuleRecord>, Option<PermissionMode>),
}

struct SessionStart {
    cwd: PathBuf,
    session: SessionRef,
    space: SpaceContext,
    lease: Arc<SessionLease>,
    model: Model,
    thinking: ThinkingConfig,
    fast: bool,
    mode: LiveMode,
    expected_write_version: Option<i64>,
    history: Vec<HistoryItem>,
    handed: Option<HandedSession>,
    permissions: (Vec<PermissionRuleRecord>, Option<PermissionMode>),
    profile: (String, Option<Arc<SystemPromptProfile>>),
}

/// A stored session read back, or one a tab holds, and its runtime resolved, ready to launch.
struct Restore {
    space: SpaceContext,
    lease: Arc<SessionLease>,
    model: Model,
    restored: Restored,
    history: History,
    runtime: AcpRuntime,
    cwd: PathBuf,
    mcp_servers: Vec<McpServer>,
    handed: Option<HandedSession>,
    /// The items of the transcript a load replays the tail of, none where it replays the whole
    /// history.
    transcript: Option<Vec<HistoryItem>>,
}

enum Restoring {
    Load(ReservedReplay, ReplayExtent),
    Resume { leaves_notice: bool },
    Fork,
    Attach(Option<PlanTarget>),
}

/// Where a start tells a test it got to.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StartStep {
    /// About to open storage, before anything it reads or leases.
    Opening,
    /// About to read what a stored conversation holds as stored.
    SizingStored,
    /// About to read a stored conversation.
    ReadingHistory,
    /// About to launch the agent on the runtime it resolved.
    Launching,
    RecordedOpen,
}

/// Runs on the thread of the start, as it reaches a [`StartStep`] of the
/// session it opens.
#[cfg(test)]
pub(crate) type StartHook = Arc<dyn Fn(CaudraSessionId, StartStep) + Send + Sync>;

/// Runs on the loop as a start is about to get its thread, which it gets
/// only if this succeeds.
#[cfg(test)]
pub(crate) type ThreadHook = Arc<dyn Fn() -> io::Result<()> + Send + Sync>;

pub(crate) fn opening_thinking(
    params: &AcpParams,
    storage: &StateDir,
    model: &Model,
) -> ThinkingConfig {
    thinking_on_open(params, || Some(SelectionPrefs::shared(storage)), model)
}

/// The level a session that stored none opens on: the one configured, else the one
/// `remembered` last chose for `model`, as the TUI opens a session.
pub(crate) fn thinking_on_open(
    params: &AcpParams,
    remembered: impl FnOnce() -> Option<Arc<SelectionPrefs>>,
    model: &Model,
) -> ThinkingConfig {
    params
        .thinking
        .clone()
        .or_else(|| {
            remembered()?
                .thinking(&model.spec())
                .filter(|_| model.supports_thinking())
                .map(ThinkingConfig::from)
        })
        .unwrap_or_default()
}

#[cfg(test)]
fn reached(ctx: &StartContext, session: &SessionRef, step: StartStep) {
    if let Some(hook) = &ctx.params.start_steps {
        hook(session.id(), step);
    }
}

impl Starter<'_> {
    /// Binds the agent before anything opens, then resumes its stored
    /// conversation or creates it under the revision, answering the open
    /// rather than the start.
    async fn open_agent(
        &mut self,
        session: &SessionRef,
        open: AgentOpen,
    ) -> Result<Started, AcpError> {
        open.bind(&self.ctx.storage, session)?;
        let resumed = agent_open::stored(&self.ctx.storage, session)?;
        let AgentRevision {
            cwd,
            model,
            profile,
            ..
        } = open.revision.clone();
        let mut started = if resumed {
            let restoring = Restoring::Resume {
                leaves_notice: false,
            };
            Box::pin(self.reopen(session, restoring, cwd, Vec::new())).await?
        } else {
            let mut request = NewSessionRequest::new(cwd);
            let mut meta = json!({ META_SPACE: open.space });
            if let Some(model) = model {
                meta[META_MODEL] = json!(model);
            }
            request.meta = Some(Meta::from_iter([(META_NAMESPACE.to_owned(), meta)]));
            self.new_session(session, request, profile).await?
        };
        started.response = ext_response(&open.opened(session, resumed))?;
        Ok(started)
    }

    async fn new_session(
        &mut self,
        session: &SessionRef,
        request: NewSessionRequest,
        profile: Option<String>,
    ) -> Result<Started, AcpError> {
        let ctx = self.ctx;
        #[cfg(test)]
        reached(ctx, session, StartStep::Opening);
        let meta = request.meta.as_ref();
        let asked = requested_space(meta)?;
        let mut space = entered(&ctx.storage, session.id(), asked, &request.cwd)?;
        if let Some(agent) = &ctx.agent {
            space = agent.limited(&space)?;
        }
        let policy = ctx.params.model_policy.within(&space);
        let model = requested_model(&policy, &ctx.default_model, meta)?;
        let mode = match requested_mode(request.meta.as_ref())? {
            Some(mode) => mode,
            None if ctx.agent.is_some() => StoredMode::Build,
            None => default_mode(&ctx.client, request.cwd.clone()).await,
        };
        let mode_model = match caudra_meta(request.meta.as_ref(), META_MODEL) {
            Some(_) => ModeModel::Kept,
            None => ModeModel::Remembered,
        };
        require_credentials(ctx, &model).await?;
        let lease = acquire_session_lease(&ctx.storage, session.id())?;
        let runtime =
            resolve_runtime(ctx.runtime_resolver(), request.cwd.clone(), self.resolved).await?;
        let mut state = self
            .launch(Launch {
                session: session.clone(),
                space,
                lease,
                cwd: request.cwd,
                mcp_servers: request.mcp_servers,
                runtime,
                stored_profile: profile,
                thinking: opening_thinking(&ctx.params, &ctx.storage, &model),
                model,
                fast: false,
                expected_write_version: None,
                history: Vec::new(),
                handed: None,
                permissions: (Vec::new(), None),
            })
            .await?;
        if mode == StoredMode::Plan {
            let selecting = state.owner.command(move |reply| SessionCommand::SetMode {
                mode,
                plan: None,
                model: mode_model,
                reply,
            });
            match selecting.await {
                Ok(selected) => state.adopt_mode(selected),
                Err(error) => {
                    close_unrun(state).await;
                    return Err(control_error(error));
                }
            }
        }
        emit::session_started(emit::START_FRESH, Some(session.as_str()));
        let response = methods::new_session_response(session.as_str())
            .modes(state.hand_over_mode())
            .meta(methods::session_meta(&state, None, &ctx.client))
            .config_options(state.hand_over_options(&ctx.model_specs));
        Ok(Started {
            state,
            response: AgentResponse::NewSessionResponse(response),
            initial_cost: None,
            info: None,
            updates: Vec::new(),
        })
    }

    /// A load is counted as what its conversation holds as stored before it
    /// reads it, and as the conversation it read before its runtime is
    /// resolved, so one past what its connection may still be sent is asked
    /// to try again without reading it where storage can say at once, and
    /// without a runtime to stop. A connection that cannot refuse it reads
    /// no stored size.
    async fn reopen(
        &mut self,
        session: &SessionRef,
        restoring: Restoring,
        cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
    ) -> Result<Started, AcpError> {
        #[cfg(test)]
        reached(self.ctx, session, StartStep::Opening);
        let lease = acquire_session_lease(&self.ctx.storage, session.id())?;
        Box::pin(self.reopen_leased(session, lease, restoring, cwd, mcp_servers, None)).await
    }

    /// Reopens `session` from what storage holds, or from what its tab holds when it hands
    /// the session over `prepared`.
    async fn reopen_leased(
        &mut self,
        session: &SessionRef,
        lease: Arc<SessionLease>,
        restoring: Restoring,
        cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
        prepared: Option<Box<StoredSession>>,
    ) -> Result<Started, AcpError> {
        let ctx = self.ctx;
        let restoring = match restoring {
            Restoring::Load(replay, extent) if replay.refusable() => {
                #[cfg(test)]
                reached(ctx, session, StartStep::SizingStored);
                let counted = match stored_bytes(&ctx.storage, session.id()) {
                    Some(stored) => replay.recount(stored).ok_or_else(still_replaying)?,
                    None => replay,
                };
                Restoring::Load(counted, extent)
            }
            other => other,
        };
        let tail = matches!(restoring, Restoring::Load(_, ReplayExtent::Tail));
        let (mut restored, transcript, handed) = match prepared {
            Some(prepared) => {
                let (decisions, notices) = stored_logs(&ctx.storage, session.id());
                let restored = restored(
                    &prepared,
                    &walked(&prepared),
                    decisions,
                    notices,
                    stored_spans(&ctx.storage, session.id()),
                )?;
                let handed = HandedSession::Prepared {
                    session: prepared,
                    storage: ctx.storage.clone(),
                };
                (restored, None, Some(handed))
            }
            None => {
                #[cfg(test)]
                reached(ctx, session, StartStep::ReadingHistory);
                let read = open_for_start(&ctx.storage, session.id(), tail)?;
                (read.restored, read.transcript, read.handed)
            }
        };
        let restoring = match restoring {
            Restoring::Load(replay, extent) => {
                let read = replay.recount(restored.history_bytes()?);
                Restoring::Load(read.ok_or_else(still_replaying)?, extent)
            }
            other => other,
        };
        let held = handed.as_ref().and_then(HandedSession::space);
        let space = match &ctx.agent {
            Some(agent) => {
                let space = entered(&ctx.storage, session.id(), Some(agent.space), &cwd)?;
                agent.limited(&space)?
            }
            None => reentered(&ctx.storage, session.id(), held, &cwd)?,
        };
        let policy = ctx.params.model_policy.within(&space);
        let model = stored_model(&policy, &restored.model, &ctx.default_model);
        require_credentials(ctx, &model).await?;
        let history =
            History::restored(mem::take(&mut restored.history)).map_err(|e| internal(&e))?;
        let runtime = resolve_runtime(ctx.runtime_resolver(), cwd.clone(), self.resolved).await?;
        let restore = Restore {
            space,
            lease,
            model,
            restored,
            history,
            runtime,
            cwd,
            mcp_servers,
            handed,
            transcript,
        };
        Box::pin(self.restore(session, restore, restoring)).await
    }

    /// Opens a tab's own session under the lease the tab holds, as a resume does, from what
    /// the tab holds rather than what storage does.
    async fn attach(
        &mut self,
        session: &SessionRef,
        prepared: Box<StoredSession>,
        lease: Arc<SessionLease>,
        cwd: PathBuf,
        plan: Option<PlanTarget>,
    ) -> Result<Started, AcpError> {
        let attach = Restoring::Attach(plan);
        Box::pin(self.reopen_leased(session, lease, attach, cwd, Vec::new(), Some(prepared))).await
    }

    /// Forks into `session` on the request's cwd, then resumes the fork.
    async fn fork(
        &mut self,
        session: &SessionRef,
        source: &SessionRef,
        request: ForkSessionRequest,
        at: Option<HistoryAnchor>,
    ) -> Result<Started, AcpError> {
        let ctx = self.ctx;
        #[cfg(test)]
        reached(ctx, session, StartStep::Opening);
        let stored = open_source(&ctx.storage, source)?;
        let cwd = Path::new(&stored.cwd);
        let space = reentered(&ctx.storage, stored.id, stored.space(), cwd)?;
        let policy = ctx.params.model_policy.within(&space);
        let model = stored_model(&policy, &stored.model, &ctx.default_model);
        require_credentials(ctx, &model).await?;
        let lease = acquire_session_lease(&ctx.storage, session.id())?;
        let source = ForkSource::Stored(Box::new(stored));
        Box::pin(self.place_fork(session, lease, source, request, at)).await
    }

    /// Has the running source write its fork into `session`, then resumes
    /// it. Nothing is written before the fork's credentials hold.
    async fn live_fork(
        &mut self,
        session: &SessionRef,
        fork: LiveFork,
    ) -> Result<Started, AcpError> {
        let ctx = self.ctx;
        #[cfg(test)]
        reached(ctx, session, StartStep::Opening);
        let LiveFork {
            source,
            model,
            cwd,
            request,
            at,
        } = fork;
        require_credentials(ctx, &model).await?;
        let lease = acquire_session_lease(&ctx.storage, session.id())?;
        let source = ForkSource::Running { id: source, cwd };
        Box::pin(self.place_fork(session, lease, source, request, at)).await
    }

    /// Writes the fork of `source` into `session` and resumes it. A fork for
    /// a tab with a workspace of its own is stored on that workspace. Else a
    /// fork in its source's directory keeps the source's workspace and
    /// reopens as a load does; one elsewhere is stored there, on the
    /// workspace a new session there gets.
    async fn place_fork(
        &mut self,
        session: &SessionRef,
        lease: Arc<SessionLease>,
        source: ForkSource,
        request: ForkSessionRequest,
        at: Option<HistoryAnchor>,
    ) -> Result<Started, AcpError> {
        let ctx = self.ctx;
        let runtime = if request.cwd == source.cwd() {
            None
        } else {
            let resolver = ctx.runtime_resolver();
            let cwd = request.cwd.clone();
            Some(resolve_runtime(resolver, cwd, self.resolved).await?)
        };
        let place = runtime.as_ref().map(|_| ForkPlace {
            cwd: request.cwd.to_string_lossy().into_owned(),
        });
        match source {
            ForkSource::Running { id, .. } => {
                let into = ForkInto {
                    session: session.clone(),
                    lease: Arc::clone(&lease),
                    place,
                };
                write_fork(ctx, id, at, into).await?;
            }
            ForkSource::Stored(stored) => {
                let target = ForkTarget::placed(session, &stored, place.as_ref(), None);
                create_fork(&ctx.storage, &stored, target, at.as_ref())?;
            }
        }
        match runtime {
            Some(runtime) => Box::pin(self.resume_fork(session, lease, runtime, request)).await,
            None => {
                let (cwd, mcp_servers) = (request.cwd, request.mcp_servers);
                let fork = Restoring::Fork;
                Box::pin(self.reopen_leased(session, lease, fork, cwd, mcp_servers, None)).await
            }
        }
    }

    /// Resumes the fork written into `session` on the runtime resolved for it.
    async fn resume_fork(
        &mut self,
        session: &SessionRef,
        lease: Arc<SessionLease>,
        runtime: AcpRuntime,
        request: ForkSessionRequest,
    ) -> Result<Started, AcpError> {
        let ctx = self.ctx;
        #[cfg(test)]
        reached(ctx, session, StartStep::ReadingHistory);
        let StartRead {
            mut restored,
            handed,
            ..
        } = open_for_start(&ctx.storage, session.id(), false)?;
        let space = reentered(&ctx.storage, session.id(), None, &request.cwd)?;
        let policy = ctx.params.model_policy.within(&space);
        let model = stored_model(&policy, &restored.model, &ctx.default_model);
        let history =
            History::restored(mem::take(&mut restored.history)).map_err(|e| internal(&e))?;
        let restore = Restore {
            space,
            lease,
            model,
            restored,
            history,
            runtime,
            cwd: request.cwd,
            mcp_servers: request.mcp_servers,
            handed,
            transcript: None,
        };
        Box::pin(self.restore(session, restore, Restoring::Fork)).await
    }

    /// A load holds its replay, counted as what it sends, while its agent
    /// starts.
    async fn restore(
        &self,
        session: &SessionRef,
        restore: Restore,
        restoring: Restoring,
    ) -> Result<Started, AcpError> {
        let ctx = self.ctx;
        let Restore {
            space,
            lease,
            model,
            mut restored,
            history,
            mut runtime,
            cwd,
            mcp_servers,
            handed,
            transcript,
        } = restore;
        // What a resume leaves for the next client stays open for that client to resume.
        if matches!(
            restoring,
            Restoring::Resume {
                leaves_notice: true
            }
        ) && runtime.config.resume_interrupted == ResumeInterrupted::Auto
        {
            runtime.config.resume_interrupted = ResumeInterrupted::Ask;
        }
        let mut tab_plan = None;
        let attached = matches!(restoring, Restoring::Attach(_));
        let mut span = None;
        let (replayed, start, response): (_, _, OpenedResponse) = match restoring {
            Restoring::Load(mut replayed, _) => {
                let shown_cwd = restored.cwd.as_deref().unwrap_or(&cwd);
                let updates = match &transcript {
                    Some(items) => {
                        let tail = Transcript::new(items.iter().collect()).tail(&Showing {
                            registry: &runtime.registry,
                            cwd: shown_cwd,
                            storage: &ctx.storage,
                            kept: restored.kept(),
                            media: replayed.media(),
                        })?;
                        span = Some(tail.span);
                        tail.updates
                    }
                    None => replay(
                        &runtime.registry,
                        &history,
                        shown_cwd,
                        &ctx.storage,
                        &restored.kept(),
                        replayed.media(),
                    ),
                };
                replayed.hold(&SessionId::from(session.to_string()), updates);
                (Some(replayed), emit::START_RESUME, load_response)
            }
            Restoring::Resume { leaves_notice } => {
                (None, emit::START_RESUME, resume_for(leaves_notice))
            }
            Restoring::Fork => (None, emit::START_FORK, fork_response),
            Restoring::Attach(plan) => {
                tab_plan = Some(plan);
                (None, emit::START_RESUME, resume_for(false))
            }
        };
        let initial_cost = restored_cost(&mut restored, &ctx.default_model);
        let usage = restored_usage(&history, &model, initial_cost);
        let mut state = self
            .launch(Launch {
                session: session.clone(),
                space,
                lease,
                cwd,
                mcp_servers,
                runtime,
                stored_profile: restored.system_prompt_profile.clone(),
                thinking: restored.thinking.take().map_or_else(
                    || opening_thinking(&ctx.params, &ctx.storage, &model),
                    ThinkingConfig::from,
                ),
                model,
                fast: restored.fast,
                expected_write_version: restored.write_version,
                history: history.into_items(),
                handed,
                permissions: (
                    mem::take(&mut restored.structured_permission_rules),
                    restored.permission_mode.clone(),
                ),
            })
            .await?;
        state
            .outbound
            .todos_restored(&restored.outputs, restored.todos.as_deref());
        if let Some(replayed) = replayed {
            replayed.send();
        }
        emit::session_started(start, Some(session.as_str()));
        state.plan = tab_plan.unwrap_or_else(|| {
            restored_plan(restored.plan_target.as_ref(), restored.plan_path.as_deref())
        });
        state
            .current_mode
            .set(restored_mode(restored.mode, state.plan.as_ref()));
        if attached {
            let executed = restored.execution_mode.or(restored.mode);
            state
                .owner
                .handle()
                .shares()
                .execution_mode
                .store(Arc::new(restored_mode(executed, state.plan.as_ref())));
        }
        let mut response = response(&mut state, &ctx.model_specs, &ctx.client);
        if let Some(span) = &span {
            span.tell(&mut response);
        }
        Ok(Started {
            response,
            initial_cost,
            info: restored.info(),
            updates: vec![usage],
            state,
        })
    }

    async fn launch(&self, launch: Launch) -> Result<SessionState, AcpError> {
        #[cfg(test)]
        reached(self.ctx, &launch.session, StartStep::Launching);
        let params = &self.ctx.params;
        let runtime = launch.runtime;
        let profile = resolve_prompt_profile(
            params,
            &runtime,
            launch.stored_profile.as_deref(),
            &launch.space,
        )?;
        let shared = self.ctx.tab.as_ref().and_then(|tab| tab.mcp.clone());
        // A tab that hands over its MCP servers settled their trust itself.
        if shared.is_none() {
            preflight_mcp(&launch.cwd, &launch.mcp_servers, &launch.space).await?;
        }
        let cwd = launch.cwd.clone();
        let pending = PendingState::default();
        let outbound = self.ctx.connection.session();
        let model = launch.model.clone();
        let space = launch.space;
        let model_policy = Arc::new(params.model_policy.within(&space));
        let mode = LiveMode::default();
        let interactive = interactive_params(
            self.ctx,
            &runtime,
            &outbound,
            &pending,
            SessionStart {
                cwd: cwd.clone(),
                session: launch.session,
                space: space.clone(),
                lease: launch.lease,
                model: launch.model,
                thinking: launch.thinking.clone(),
                fast: launch.fast,
                mode: mode.clone(),
                expected_write_version: launch.expected_write_version,
                history: launch.history,
                handed: launch.handed,
                permissions: launch.permissions,
                profile,
            },
        );
        let prepared = headless::prepare_interactive(interactive)
            .await
            .map_err(|e| agent_failure(&e.to_string()));
        #[cfg(debug_assertions)]
        let prepared = prepared.map(|mut prepared| {
            if let Some(provider) = &runtime.provider {
                prepared.set_provider(Arc::clone(provider));
            }
            prepared
        });
        let shares_mcp = shared.is_some();
        let handle = spawn_agent(prepared?, &cwd, launch.mcp_servers, &space, shared).await?;
        let mcp = handle.mcp.clone();
        let show_decisions = structured::ui_config(&cwd).show_decisions;
        let mut state = SessionState {
            goal_changes: Default::default(),
            cwd,
            owner: Owner::sharing(handle),
            mcp,
            shares_mcp,
            tab: self.ctx.tab.is_some(),
            native_questions: self.ctx.client.native_questions,
            published: false,
            private: false,
            stop_fence: None,
            current_mode: mode,
            told_mode: methods::MODE_BUILD,
            in_force: None,
            told_in_force: None,
            plan: None,
            model,
            thinking: launch.thinking,
            fast: launch.fast,
            boolean_options: self.ctx.client.boolean_options,
            show_decisions,
            updates: self.ctx.client.updates.clone(),
            children: Children::default(),
            announced: Vec::new(),
            commands: Vec::new(),
            pending,
            outbound,
            runtime: SessionView {
                host_lua: self
                    .ctx
                    .tab
                    .as_ref()
                    .and_then(|tab| tab.host_lua.clone())
                    .or_else(|| runtime.host_lua.clone()),
                ..SessionView::from(&runtime)
            },
            space,
            model_policy,
            btw: Btw::default(),
            composing: Composing::default(),
        };
        state.in_force = state.owner.first_in_force().map(selected_mode_id);
        state.fit_reasoning();
        if let Some(policy) = &self.ctx.policy {
            policy.cap(state.owner.permissions());
        }
        Ok(state)
    }
}

/// A load names the local directory the session works in now, so a client
/// that reloads follows a move whose boundary notice it never heard.
pub(crate) fn load_response(
    state: &mut SessionState,
    model_specs: &[String],
    client: &ClientProfile,
) -> AgentResponse {
    let mut meta =
        methods::session_meta(state, interrupted_meta(state.owner.handle(), true), client);
    meta.entry(META_NAMESPACE.to_owned())
        .or_insert_with(|| json!({}))[META_CWD] = json!(state.cwd);
    AgentResponse::LoadSessionResponse(
        methods::load_session_response()
            .modes(state.hand_over_mode())
            .config_options(state.hand_over_options(model_specs))
            .meta(meta),
    )
}

pub(crate) fn resume_response(
    state: &mut SessionState,
    model_specs: &[String],
    client: &ClientProfile,
) -> AgentResponse {
    resume(state, model_specs, true, client)
}

/// The answer to a `session/resume`, which leaves what was cut off for the
/// next client to load or resume the session when it `leaves_notice`.
pub(crate) fn resume_for(leaves_notice: bool) -> OpenedResponse {
    if leaves_notice {
        resume_leaving_notice
    } else {
        resume_response
    }
}

fn resume_leaving_notice(
    state: &mut SessionState,
    model_specs: &[String],
    client: &ClientProfile,
) -> AgentResponse {
    resume(state, model_specs, false, client)
}

fn resume(
    state: &mut SessionState,
    model_specs: &[String],
    tells: bool,
    client: &ClientProfile,
) -> AgentResponse {
    AgentResponse::ResumeSessionResponse(
        ResumeSessionResponse::new()
            .modes(state.hand_over_mode())
            .config_options(state.hand_over_options(model_specs))
            .meta(methods::session_meta(
                state,
                interrupted_meta(state.owner.handle(), tells),
                client,
            )),
    )
}

/// Whether a `session/resume` carrying `meta` asks to leave what was cut off
/// for the client that attaches next.
pub(crate) fn asks_to_leave_notice(meta: Option<&Meta>) -> bool {
    meta.and_then(|meta| meta.get(META_NAMESPACE))
        .and_then(|caudra| caudra.get(META_LEAVE_INTERRUPTED))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// `_meta.caudra` for a session that opened on work Caudra stopping cut off,
/// until a run starts: `interruptionOpen`, and the first time a client `tells`
/// is asked for, `interrupted`, so it can offer to resume what was not.
fn interrupted_meta(handle: &InteractiveHandle, tells: bool) -> Option<Meta> {
    let (open, notice) = handle.interrupted.read(tells);
    let mut caudra = Map::new();
    if let Some(notice) = notice {
        caudra.insert(META_INTERRUPTED.to_owned(), json!(notice));
    }
    if open {
        caudra.insert(META_INTERRUPTION_OPEN.to_owned(), Value::Bool(true));
    }
    (!caudra.is_empty()).then(|| Meta::from_iter([(META_NAMESPACE.to_owned(), caudra.into())]))
}

fn fork_response(
    state: &mut SessionState,
    model_specs: &[String],
    client: &ClientProfile,
) -> AgentResponse {
    AgentResponse::ForkSessionResponse(
        ForkSessionResponse::new(state.id())
            .meta(methods::session_meta(state, None, client))
            .modes(state.hand_over_mode())
            .config_options(state.hand_over_options(model_specs)),
    )
}

/// Starts the prepared agent and its MCP servers, and has a local cd start the servers of where
/// it moves to, or runs on the servers a tab `shared` instead. Every runtime value it needs was
/// copied into `prepared`, so nothing borrowed is held across the awaits.
async fn spawn_agent(
    mut prepared: PreparedInteractive,
    cwd: &Path,
    mcp_servers: Vec<McpServer>,
    space: &SpaceContext,
    shared: Option<TabMcp>,
) -> Result<InteractiveHandle, AcpError> {
    match shared {
        Some(TabMcp { opened, start }) => {
            let held = Arc::new(Mutex::new(opened.hold));
            prepared.set_mcp(
                opened.handle,
                Arc::new(move |cwd| {
                    let started = start(cwd);
                    let held = Arc::clone(&held);
                    Box::pin(async move {
                        let SharedMcp { handle, hold } = started.await;
                        // A root without servers leaves the session on the ones it holds.
                        if handle.is_some() {
                            *locked(&held) = hold;
                        }
                        handle
                    })
                }),
            );
        }
        None => {
            let mcp = start_mcp(cwd, &mcp_servers, space).await;
            let mcp_servers = Arc::new(mcp_servers);
            let space = space.clone();
            prepared.set_mcp(
                mcp,
                Arc::new(move |cwd| {
                    let (mcp_servers, space) = (Arc::clone(&mcp_servers), space.clone());
                    Box::pin(async move { start_mcp(&cwd, &mcp_servers, &space).await })
                }),
            );
        }
    }
    headless::spawn_prepared_persistent_interactive(prepared)
        .await
        .map_err(|e| agent_failure(&e.to_string()))
}

/// Holds the sessions the host runs in a session's workspace still while it restores.
struct WorkspaceSiblings {
    events: WeakSender<Incoming>,
    session: SessionId,
}

impl RestoreGuard for WorkspaceSiblings {
    fn hold_siblings(&self) -> Pin<Box<dyn Future<Output = Option<SiblingHold>> + Send + '_>> {
        Box::pin(async move {
            let (reply, held) = flume::bounded(1);
            self.events
                .upgrade()?
                .send_async(Incoming::HoldSiblings {
                    session: self.session.clone(),
                    reply,
                })
                .await
                .ok()?;
            held.recv_async().await.ok().flatten()
        })
    }
}

fn interactive_params(
    ctx: &StartContext,
    runtime: &AcpRuntime,
    outbound: &Outbound,
    pending: &PendingState,
    start: SessionStart,
) -> InteractiveParams {
    let params = &ctx.params;
    // A native tab asks its questions itself, so the session keeps its own question tools.
    let (excluded_tools, local_tools, mcp_elicitors, tab_runtime) = match &ctx.tab {
        Some(tab) => (
            Vec::new(),
            LocalTools::default(),
            Some(Arc::new(QuestionForms) as Arc<dyn ElicitorFactory>),
            TabRuntime {
                shares_mcp: tab.mcp.is_some(),
                ..tab.runtime.clone()
            },
        ),
        None => {
            let (excluded_tools, local_tools) = ctx.client.question_tools(outbound, pending);
            let elicitors = ctx.client.mcp_elicitors(outbound, pending);
            (
                excluded_tools,
                local_tools,
                elicitors,
                TabRuntime {
                    task_host: true,
                    restore_guard: Some(Arc::new(WorkspaceSiblings {
                        events: ctx.events.downgrade(),
                        session: SessionId::from(start.session.to_string()),
                    })),
                    #[cfg(test)]
                    pick_hold: params.pick_hold.clone(),
                    ..TabRuntime::default()
                },
            )
        }
    };
    let (structured_permission_rules, session_permission_mode) = start.permissions;
    let (system_prompt_profile_name, system_prompt_profile) = start.profile;
    let fast = start.fast && start.model.supports_fast();
    let mode = start.mode.resolver();
    let tab = ctx.tab.as_ref();
    let seed_mode = start
        .space
        .default_mode()
        .or_else(|| runtime.seed_permission_mode.clone());
    InteractiveParams {
        space: start.space,
        model: start.model,
        config: runtime.config.clone(),
        permissions_config: runtime.permissions_config.clone(),
        decisions_config: runtime.decisions_config.clone(),
        snapshots: runtime.snapshots,
        change_stores: tab
            .and_then(|tab| tab.change_stores.clone())
            .unwrap_or_else(|| runtime.change_stores.clone()),
        timeouts: params.timeouts,
        prompt_slots: tab
            .and_then(|tab| tab.prompt_slots.clone())
            .or_else(|| runtime.prompt_slots.clone())
            .unwrap_or_else(|| Arc::new(ResolvedSlots::default())),
        session_hooks: tab
            .and_then(|tab| tab.session_hooks.clone())
            .or_else(|| runtime.session_hooks.clone()),
        thinking: start.thinking,
        fast,
        system_prompt_profile,
        system_prompt_profile_name: Some(system_prompt_profile_name),
        prompt_profiles: Arc::clone(&runtime.prompt_profiles),
        excluded_tools,
        registry: Arc::clone(&runtime.registry),
        mcp_handle: None,
        mcp_start: None,
        initial_wd: start.cwd,
        session_id: start.session,
        session_lease: start.lease,
        expected_write_version: start.expected_write_version,
        initial_history: start.history,
        prepared_session: start.handed,
        seed_permission_mode: match &ctx.agent {
            Some(open) => open.seed_mode(seed_mode),
            None => seed_mode,
        },
        structured_permission_rules,
        session_permission_mode: {
            let mode = params.permission_mode.clone().or(session_permission_mode);
            match &ctx.agent {
                Some(open) => open.session_mode(mode),
                None => mode,
            }
        },
        system_prompt_override: None,
        append_system_prompt: None,
        model_policy: Arc::clone(&params.model_policy),
        plugin_rules: Arc::clone(&runtime.plugin_rules),
        local_tools,
        mcp_elicitors,
        hooks: Some(HookParams {
            mode: Arc::clone(&mode),
            fast,
            config: tab
                .and_then(|tab| tab.hooks.clone())
                .unwrap_or_else(|| runtime.hooks.clone()),
            clock: Arc::new(SystemClock::new()),
            frontend: tab
                .and_then(|tab| tab.hook_frontend)
                .unwrap_or(Frontend::Sdk),
        }),
        // Engaged only when a client asks; until then the client answers every prompt.
        autopilot: Some(AutopilotParams {
            limits: tab
                .and_then(|tab| tab.autopilot.clone())
                .unwrap_or_else(|| runtime.autopilot.clone()),
            mode,
            fast,
        }),
        peer_host: tab
            .and_then(|tab| tab.peer_host.clone())
            .or_else(|| runtime.peer_host.clone()),
        peer_agent: ctx.agent.as_ref().map(AgentOpen::peer),
        tab: tab_runtime,
    }
}

fn resolve_prompt_profile(
    params: &AcpParams,
    runtime: &AcpRuntime,
    stored_name: Option<&str>,
    space: &SpaceContext,
) -> Result<(String, Option<Arc<SystemPromptProfile>>), AcpError> {
    let chosen = params
        .system_prompt_profile_override
        .as_deref()
        .or(stored_name);
    let name = runtime.prompt_profiles.starting(
        chosen,
        runtime.config.system_prompt_profile.as_deref(),
        space.shown().limits(),
    );
    let profile = runtime
        .prompt_profiles
        .resolve(Some(name))
        .map_err(|e| internal(&e))?;
    Ok((name.to_owned(), profile))
}

/// The space a new session works in, `asked` for or its folder's.
pub(crate) fn entered(
    storage: &StateDir,
    session: CaudraSessionId,
    asked: Option<SpaceId>,
    cwd: &Path,
) -> Result<SpaceContext, AcpError> {
    spaces::enter(storage, Some(session), asked, cwd).map_err(|error| not_entered(&error))
}

/// [`spaces::reenter`] for a request.
fn reentered(
    storage: &StateDir,
    session: CaudraSessionId,
    held: Option<SpaceId>,
    cwd: &Path,
) -> Result<SpaceContext, AcpError> {
    spaces::reenter(storage, session, held, cwd).map_err(|error| not_entered(&error))
}

/// `_meta.caudra.space` on a request, the space its client chose, if it chose one.
pub(crate) fn requested_space(meta: Option<&Meta>) -> Result<Option<SpaceId>, AcpError> {
    caudra_meta(meta, META_SPACE)
        .map(|requested| {
            SpaceId::deserialize(requested).map_err(|_| invalid_params(SPACE_NOT_AN_ID))
        })
        .transpose()
}

/// `_meta.caudra.model` on a `session/new`, so a session opens on the model its client chose
/// rather than on the `default`, which `policy` may refuse or no provider account serve.
pub(crate) fn requested_model(
    policy: &ModelPolicy,
    default: &Model,
    meta: Option<&Meta>,
) -> Result<Model, AcpError> {
    let Some(requested) = caudra_meta(meta, META_MODEL) else {
        return Ok(allowed_default(policy, default));
    };
    let spec = requested
        .as_str()
        .ok_or_else(|| invalid_params(MODEL_NOT_A_SPEC))?;
    policy
        .check(spec)
        .map_err(|refusal| invalid_params(&refusal))?;
    Model::from_spec(spec).map_err(|error| invalid_params(&error))
}

/// `_meta.caudra.<field>` on a request.
fn caudra_meta<'a>(meta: Option<&'a Meta>, field: &str) -> Option<&'a Value> {
    meta.and_then(|meta| meta.get(META_NAMESPACE))
        .and_then(|caudra| caudra.get(field))
}

/// `_meta.caudra.mode` on a `session/new`, the mode its client chose, if it chose one.
pub(crate) fn requested_mode(meta: Option<&Meta>) -> Result<Option<StoredMode>, AcpError> {
    caudra_meta(meta, META_MODE)
        .map(|requested| match requested.as_str() {
            Some(methods::MODE_PLAN) => Ok(StoredMode::Plan),
            Some(methods::MODE_BUILD) => Ok(StoredMode::Build),
            _ => Err(invalid_params(MODE_NOT_KNOWN)),
        })
        .transpose()
}

/// The mode a session `client` starts in `cwd` without naming one opens in: `ui.default_mode`
/// for a client that announced `caudra/defaultMode`, else Build, as other ACP editors expect.
pub(crate) async fn default_mode(client: &ClientProfile, cwd: PathBuf) -> StoredMode {
    if !client.default_mode {
        return StoredMode::Build;
    }
    smol::unblock(move || structured::ui_config(&cwd).default_mode).await
}

/// Refuses a start whose model no provider account can serve before anything is
/// started for it, so the client is asked to sign in up front rather than
/// failing the first prompt. A tab that hands over its model is never refused: the session
/// runs on that model's provider, whatever provider account `model` would need.
pub(crate) async fn require_credentials(ctx: &StartContext, model: &Model) -> Result<(), AcpError> {
    if ctx
        .tab
        .as_ref()
        .is_some_and(|tab| tab.runtime.model.is_some())
    {
        return Ok(());
    }
    let provider_accounts = Arc::clone(&ctx.params.provider_accounts);
    let model = model.clone();
    smol::unblock(move || provider_accounts.check(&model))
        .await
        .map_err(|text| auth_required(&text))
}

fn acquire_session_lease(
    storage: &StateDir,
    id: CaudraSessionId,
) -> Result<Arc<SessionLease>, AcpError> {
    require_public(storage, id)?;
    SessionLease::acquire(storage, id)
        .map(Arc::new)
        .map_err(session_lease_error)
}

fn require_public(storage: &StateDir, id: CaudraSessionId) -> Result<(), AcpError> {
    if private_sessions(storage)
        .map_err(|error| internal(&error))?
        .contains(&id)
    {
        return Err(unknown_session(&SessionId::from(
            SessionRef::from_id(id).to_string(),
        )));
    }
    Ok(())
}

fn session_lease_error(error: SessionError) -> AcpError {
    match error {
        SessionError::SessionInUse { .. } => {
            AcpError::new(SESSION_IN_USE_ERROR_CODE, error.to_string())
        }
        _ => internal(&error),
    }
}

fn no_directory(cwd: &Path) -> AcpError {
    invalid_params(&format!("the directory {} {NO_DIRECTORY}", cwd.display()))
}

/// Parks the resolved runtime's guard in `resolved` before anything else
/// can fail, so the start shuts down whatever it resolved. The runtime runs
/// in `cwd`, so one whose `cwd` is gone is refused naming it, as is a
/// resolution that failed for it.
async fn resolve_runtime(
    resolver: &AcpRuntimeResolver,
    cwd: PathBuf,
    resolved: &mut Resolved,
) -> Result<AcpRuntime, AcpError> {
    let resolver = Arc::clone(resolver);
    let resolving = cwd.clone();
    let mut runtime = smol::unblock(move || resolver(resolving))
        .await
        .map_err(|error| {
            if cwd.is_dir() {
                invalid_params(&error)
            } else {
                no_directory(&cwd)
            }
        })?;
    *resolved = runtime.guard.take();
    if !cwd.is_dir() {
        return Err(no_directory(&cwd));
    }
    Ok(runtime)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agent_client_protocol_schema::v1::ErrorCode;
    use caudra_providers::Message;
    use flume::Receiver;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use caudra_agent::session_fork::ForkStart;

    use crate::errors::TRY_AGAIN_ERROR_CODE;
    use crate::outbound::{ConnectionId, LOAD_ADMITTED_BYTES};
    use crate::policy::NEW_SESSIONS_OFF;
    use crate::restore::load_history_from;
    use crate::server::SessionSlot;
    use crate::test_support::{
        CountingGuard, FRAME_TIMEOUT, GUARD_REFUSED, OFFLINE_SPEC, PROMPT_ID, RefusingGuard,
        TestServer, caller, history_items, logged, state_dir,
    };

    const GONE_DIRECTORY: &str = "gone";
    const NO_RUNTIME: &str = "this test resolves no runtime";
    const FORK_CWD: &str = "/project";
    const FORK_PROMPT: &str = "rename foo to bar";
    /// A budget two loads are admitted under side by side.
    const LOAD_BUDGET: usize = 2 * LOAD_ADMITTED_BYTES;
    const PAST_THE_LOAD_BUDGET: usize = LOAD_BUDGET + 1;
    const NEVER_STOPPED: &str = "the runtime never began to stop";
    const EXECUTOR_HELD: &str = "a runtime stopping must not hold up the executor";
    const LEASE_FREED_EARLY: &str = "a session must keep its lease until its runtime has stopped";

    fn data_of(result: Result<AcpRuntime, AcpError>) -> Option<Value> {
        result.err().and_then(|error| error.data)
    }

    /// A runtime would run in a directory that is gone, so its start is
    /// refused naming it, keeping what it resolved to stop.
    #[test]
    fn a_directory_that_is_gone_is_refused() {
        let temp = TempDir::new().unwrap();
        let gone = temp.path().join(GONE_DIRECTORY);
        let resolver: AcpRuntimeResolver = Arc::new(move |_| {
            Ok(AcpRuntime {
                guard: Some(Box::new(RefusingGuard)),
                ..Default::default()
            })
        });
        let mut resolved = None;

        let result = smol::block_on(resolve_runtime(&resolver, gone.clone(), &mut resolved));

        let refusal = format!("the directory {} {NO_DIRECTORY}", gone.display());
        assert_eq!(data_of(result), Some(json_str(&refusal)));
        assert!(
            resolved.is_some(),
            "the start keeps what it resolved to stop"
        );
    }

    /// A resolution that failed in a directory that is gone names the
    /// directory, and any other says why it failed.
    #[test_case(true ; "in_a_directory_that_is_gone_names_it")]
    #[test_case(false ; "in_a_directory_says_why")]
    fn a_failed_resolution_names_a_directory_that_is_gone(gone: bool) {
        let temp = TempDir::new().unwrap();
        let cwd = if gone {
            temp.path().join(GONE_DIRECTORY)
        } else {
            temp.path().to_path_buf()
        };
        let resolver: AcpRuntimeResolver = Arc::new(|_| Err(NO_RUNTIME.into()));

        let result = smol::block_on(resolve_runtime(&resolver, cwd.clone(), &mut None));

        let refusal = format!("the directory {} {NO_DIRECTORY}", cwd.display());
        let expected = if gone { refusal.as_str() } else { NO_RUNTIME };
        assert_eq!(data_of(result), Some(json_str(expected)));
    }

    #[test]
    fn closing_a_session_waits_for_its_agent_and_releases_its_lease() {
        let mut test = TestServer::with_session();
        let Some(SessionSlot::Active(mut state)) = test.server.sessions.remove(&test.sid) else {
            panic!("the test session is active");
        };
        let lease = Arc::downgrade(&state.headless().session_lease);
        let (finished, observed) = flume::bounded(1);
        state.owner.run_mut().task = smol::spawn(async move {
            finished.send_async(()).await.unwrap();
        });
        let failure = smol::block_on(close_session(*state, STOP_WITHIN)).stopped();
        assert!(failure.is_none());
        assert_eq!(observed.try_recv(), Ok(()));
        assert!(lease.upgrade().is_none());
    }

    #[test]
    fn session_in_use_has_a_distinct_server_error() {
        let id = CaudraSessionId::generate();

        let error = session_lease_error(SessionError::SessionInUse { id });

        assert_eq!(error.code, ErrorCode::Other(SESSION_IN_USE_ERROR_CODE));
        assert!(error.message.contains(&id.to_string()));
    }

    #[test_case(false; "public_again")]
    #[test_case(true; "closed")]
    fn a_private_lease_refuses_load_fork_and_delete_as_unknown(closed: bool) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let mut source = StoredSession::new(OFFLINE_SPEC, FORK_CWD);
        source.save(&storage).unwrap();
        let session = SessionRef::from_id(source.id);
        let lease = SessionLease::acquire_private(&storage, source.id, true).unwrap();
        let expected = unknown_session(&SessionId::from(session.to_string()));
        for error in [
            acquire_session_lease(&storage, source.id).unwrap_err(),
            open_source(&storage, &session).unwrap_err(),
            delete_stored(&storage, &session).unwrap_err(),
        ] {
            assert_eq!(
                serde_json::to_value(error).unwrap(),
                serde_json::to_value(&expected).unwrap()
            );
        }
        if closed {
            drop(lease);
            assert!(acquire_session_lease(&storage, source.id).is_ok());
        } else {
            lease.set_private(false).unwrap();
            assert_eq!(
                acquire_session_lease(&storage, source.id).unwrap_err().code,
                ErrorCode::Other(SESSION_IN_USE_ERROR_CODE)
            );
            drop(lease);
        }
        assert!(open_source(&storage, &session).is_ok());
        delete_stored(&storage, &session).unwrap();
    }

    #[test_case(None, PermissionMode::Yolo ; "stored_source_keeps_its_mode")]
    #[test_case(Some(PermissionMode::Auto), PermissionMode::Auto ; "live_source_passes_its_mode")]
    fn a_fork_copies_history_into_a_new_session_and_leaves_the_source(
        live: Option<PermissionMode>,
        expected: PermissionMode,
    ) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().join("state"));
        let mut source = StoredSession::new(OFFLINE_SPEC, FORK_CWD);
        source.meta.permission_mode = Some(PermissionMode::Yolo);
        source.replace_messages(history_items(&[Message::user(FORK_PROMPT.into())]));
        source.save(&storage).unwrap();
        let source_ref = SessionRef::from(source.id);
        let target = SessionRef::generate();

        create_fork(
            &storage,
            &open_source(&storage, &source_ref).unwrap(),
            ForkTarget {
                id: &target,
                cwd: FORK_CWD,
                permission_mode: live,
                start: ForkStart::default(),
            },
            None,
        )
        .unwrap();

        let fork = load_history_from(&storage, target.id()).unwrap();
        let original = load_history_from(&storage, source.id).unwrap();
        assert_ne!(target.id(), source.id);
        assert_eq!(fork.permission_mode, Some(expected));
        assert_eq!(fork.history.len(), original.history.len());
        assert_eq!(
            serde_json::to_value(History::restored(fork.history).unwrap().into_vec()).unwrap(),
            serde_json::to_value(History::restored(original.history).unwrap().into_vec()).unwrap()
        );
        assert_eq!(original.permission_mode, Some(PermissionMode::Yolo));
    }

    #[test]
    fn forking_a_missing_source_is_resource_not_found() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().join("state"));

        let error = open_source(&storage, &SessionRef::generate()).unwrap_err();

        assert_eq!(error.code, ErrorCode::ResourceNotFound);
    }

    /// A failed start whose server stopped listening logs the runtime it
    /// could not stop, which no server keeps.
    #[test]
    fn a_failed_start_its_server_no_longer_hears_logs_the_runtime_it_could_not_stop() {
        let report = StartReport {
            events: flume::unbounded().0,
            caller: caller(PROMPT_ID),
            session: SessionId::from(SessionRef::generate().to_string()),
        };

        let logs = logged(|| {
            report.send(Err(internal(START_FAILED)), Some(Box::new(RefusingGuard)));
        });

        assert!(logs.contains(GUARD_REFUSED), "{logs}");
    }

    fn runtime(stops: &Arc<AtomicUsize>) -> AcpRuntime {
        AcpRuntime {
            guard: Some(Box::new(CountingGuard(Arc::clone(stops)))),
            ..Default::default()
        }
    }

    #[test]
    fn closing_a_session_stops_only_its_own_runtime() {
        let stops = Arc::new(AtomicUsize::new(0));
        let mut test = TestServer::with_session();
        let other = test.add_session();
        *test.session_mut().owner.guard_mut() = runtime(&stops).guard;
        let Some(SessionSlot::Active(state)) = test.server.sessions.remove(&test.sid) else {
            panic!("the test session is active");
        };
        let Some(SessionSlot::Active(other_state)) = test.server.sessions.get_mut(&other) else {
            panic!("the other session is active");
        };
        *other_state.owner.guard_mut() = runtime(&stops).guard;

        let failure = smol::block_on(close_session(*state, STOP_WITHIN)).stopped();

        assert!(failure.is_none());
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(test.active(&other).owner.has_guard());
    }

    /// Says it began to stop, then stops once released.
    struct StopsOnRelease {
        began: Sender<()>,
        released: Receiver<()>,
    }

    impl AcpRuntimeGuard for StopsOnRelease {
        fn shutdown(&mut self) -> Result<(), String> {
            let _ = self.began.send(());
            let _ = self.released.recv();
            Ok(())
        }
    }

    /// A runtime slow to stop holds up no task on the executor the server
    /// and its connections share, however many sessions a removal closes.
    #[test]
    fn a_runtime_slow_to_stop_leaves_the_executor_free() {
        let mut test = TestServer::with_session();
        let (began, stopping) = flume::unbounded();
        let (release, released) = flume::unbounded();
        let Some(SessionSlot::Active(mut state)) = test.server.sessions.remove(&test.sid) else {
            panic!("the test session is active");
        };
        *state.owner.guard_mut() = Some(Box::new(StopsOnRelease { began, released }));

        let closing =
            smol::spawn(async move { close_session(*state, STOP_WITHIN).await.stopped() });
        stopping.recv_timeout(FRAME_TIMEOUT).expect(NEVER_STOPPED);
        let (ran, running) = flume::bounded(1);
        smol::spawn(async move { ran.send(()) }).detach();
        let free = running.recv_timeout(FRAME_TIMEOUT).is_ok();
        let _ = release.send(());

        assert!(smol::block_on(closing).is_none());
        assert!(free, "{EXECUTOR_HELD}");
    }

    /// A closing session keeps its lease until its runtime has stopped, so
    /// no other process resumes it while that runtime still runs.
    #[test]
    fn a_closing_session_keeps_its_lease_until_its_runtime_stops() {
        let mut test = TestServer::with_session();
        let (began, stopping) = flume::unbounded();
        let (release, released) = flume::unbounded();
        let Some(SessionSlot::Active(mut state)) = test.server.sessions.remove(&test.sid) else {
            panic!("the test session is active");
        };
        *state.owner.guard_mut() = Some(Box::new(StopsOnRelease { began, released }));
        let id = state.headless().session_lease.id();

        let closing =
            smol::spawn(async move { close_session(*state, STOP_WITHIN).await.stopped() });
        stopping.recv_timeout(FRAME_TIMEOUT).expect(NEVER_STOPPED);
        let taken = SessionLease::acquire(&state_dir(), id).is_ok();
        let _ = release.send(());
        let failure = smol::block_on(closing);

        assert!(!taken, "{LEASE_FREED_EARLY}");
        assert!(failure.is_none());
        assert!(SessionLease::acquire(&state_dir(), id).is_ok());
    }

    /// A load admitted beside one that then read a conversation past their
    /// connection's budget is asked to try again once it reads its own,
    /// before its runtime is resolved, so a runtime that would not stop is
    /// never left behind to refuse the session, and the load counts no
    /// more.
    #[test]
    fn a_load_past_its_connections_budget_is_refused_before_its_runtime_resolves() {
        let mut test = TestServer::initialized();
        let resolved = Arc::new(AtomicUsize::new(0));
        let resolving = Arc::clone(&resolved);
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        params.runtime_resolver = Arc::new(move |_| {
            resolving.fetch_add(1, Ordering::SeqCst);
            Ok(AcpRuntime {
                guard: Some(Box::new(RefusingGuard)),
                ..Default::default()
            })
        });
        let mut stored = StoredSession::new(OFFLINE_SPEC, FORK_CWD);
        stored.replace_messages(history_items(&[Message::user(FORK_PROMPT.into())]));
        stored.save(&test.server.storage).unwrap();
        let (connection, frames) =
            Outbound::connection(ConnectionId::next(), LOAD_BUDGET, usize::MAX);
        let beside = connection.reserve_load().unwrap();
        let load = connection.reserve_load().unwrap();
        let _read_past_the_budget = beside.recount(PAST_THE_LOAD_BUDGET).unwrap();
        let ctx = StartContext {
            params: Arc::clone(&test.server.params),
            client: ClientProfile::default(),
            connection,
            storage: test.server.storage.clone(),
            model_specs: Vec::new(),
            default_model: test.server.default_model.clone(),
            events: flume::unbounded().0,
            claimed: Vec::new(),
            policy: None,
            tab: None,
            agent: None,
        };
        let mut starter = Starter {
            ctx: &ctx,
            resolved: &mut None,
        };

        let refused = smol::block_on(starter.reopen(
            &SessionRef::from(stored.id),
            Restoring::Load(load, ReplayExtent::Active),
            PathBuf::from(FORK_CWD),
            Vec::new(),
        ))
        .err()
        .map(|error| error.code);

        assert_eq!(refused, Some(ErrorCode::Other(TRY_AGAIN_ERROR_CODE)));
        assert_eq!(resolved.load(Ordering::SeqCst), 0);
        assert_eq!(frames.queued(), PAST_THE_LOAD_BUDGET);
    }

    #[test]
    fn a_hub_held_from_new_sessions_is_refused_before_a_runtime_resolves() {
        let mut test = TestServer::initialized();
        let resolved = Arc::new(AtomicUsize::new(0));
        let resolving = Arc::clone(&resolved);
        let params = Arc::get_mut(&mut test.server.params).expect("the server's own params");
        params.runtime_resolver = Arc::new(move |_| {
            resolving.fetch_add(1, Ordering::SeqCst);
            Err(NO_RUNTIME.into())
        });
        let root = TempDir::new().unwrap();
        let ctx = StartContext {
            params: Arc::clone(&test.server.params),
            client: ClientProfile::default(),
            connection: Outbound::connection(ConnectionId::next(), LOAD_BUDGET, usize::MAX).0,
            storage: test.server.storage.clone(),
            model_specs: Vec::new(),
            default_model: test.server.default_model.clone(),
            events: flume::unbounded().0,
            claimed: Vec::new(),
            policy: Some(Arc::new(ConnectionPolicy {
                allow_new_sessions: false,
                roots: vec![root.path().canonicalize().unwrap()],
                max_permission_mode: PermissionMode::Auto,
            })),
            tab: None,
            agent: None,
        };

        let refused = smol::block_on(start(
            ctx,
            SessionRef::generate(),
            StartRequest::New(NewSessionRequest::new(root.path())),
            &mut None,
        ))
        .err()
        .map(|error| error.message);

        assert_eq!(refused.as_deref(), Some(NEW_SESSIONS_OFF));
        assert_eq!(resolved.load(Ordering::SeqCst), 0);
    }
}
