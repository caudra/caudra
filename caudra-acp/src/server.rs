use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::io;
use std::mem;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, ForkSessionRequest, NewSessionRequest, RequestId, SessionId,
};
use caudra_agent::automation::catalog::Frontend;
use caudra_agent::headless::{InteractiveHandle, RemoteEnvironment, TabRuntime};
use caudra_agent::mcp::McpHandle;
use caudra_agent::mcp::transport::BoxFuture;
use caudra_agent::peers::PeerHost;
use caudra_agent::remote_project_context::RemoteProjectContext;
use caudra_agent::session::changes::ChangeStores;
use caudra_agent::session::control::{ControlError, Departed, Leave, SessionCommand};
use caudra_agent::session::persist::SessionWriter;
use caudra_agent::session::restore_guard::SiblingHold;
use caudra_agent::session::turn::PromptSlotSource;
use caudra_agent::tools::native::plan::PlanTarget;
use caudra_agent::{AgentMode, StoredSession};
use caudra_automation::request::ProfileArming;
use caudra_config::{AutomationsConfig, AutopilotConfig, ModelPolicy};
use caudra_providers::model::Model;
use caudra_providers::provider::fetch_all_models;
use caudra_storage::StateDir;
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::sessions::{OpenSession, SessionLease};
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_workspace::WorkspaceSession;
use color_eyre::eyre::{Context, eyre};
use flume::{Receiver, SendError, Sender, WeakSender};
use serde_json::{Value, json};
use smol::io::{AsyncBufRead, AsyncWrite, BufReader};
use smol::{Task, Timer, Unblock, future};
use tracing::{debug, error, info, warn};

use crate::activity::ActivitySink;
use crate::adopting::{Created, NewSessionHandoff, SessionOwnership};
use crate::asks::{ClientProfile, ClientUpdates};
use crate::auth::AuthOutcome;
use crate::catalog::ModelSpecs;
use crate::child_work::ChildTier;
use crate::claims::{
    Activity, Agreement, ClaimedRoot, ClaimedRoots, Claims, IdleClose, Left, SESSION_CLOSED_METHOD,
    Vacated, WorktreeClaim, asked_activity,
};
use crate::dispatch::{Replayed, Replaying, SettingsSelected};
use crate::errors::{
    LINE_TOO_LONG, SHUTTING_DOWN, START_FAILED, internal, invalid_request, request_cancelled,
    source_settling, still_stopping,
};
use crate::fork::{Forked, WriteFork};
use crate::lifecycle::{
    CloseOf, CloseOutcome, Closed, FailedRuntime, Incarnation, LeaseRelease, LiveFork, STOP_WITHIN,
    StartContext, StartOutcome, StartRequest, Started, close_session, close_unrun,
    spawn_quiet_close, spawn_start, spawn_tab_close, stop_on,
};
use crate::outbound::{Caller, ConnectionId, Frames, Outbound};
use crate::owner::{
    AdoptError, AdoptedSession, Adopter, Adoption, AttachedSession, NativeAttachment, Owner,
};
use crate::policy::{ConnectionPolicy, PolicySource, RemotePolicy};
use crate::session::SessionState;
use crate::tabs::{Publication, PublishError, Publisher, TabChannel, TabOpened};
use crate::transport::{
    Inbound, MAX_LINE_BYTES, UNLIMITED_LINE_BYTES, read_messages, write_frames,
};
use crate::{AcpParams, AcpRuntime, AcpRuntimeResolver};

/// What a host connection may queue that its client has not read yet, on
/// top of the stored conversations it asked to load. A client further
/// behind is cut off.
pub(crate) const CONNECTION_BUDGET_BYTES: usize = 128 * 1024 * 1024;
/// Stdio never cuts its one client off, however far behind it reads.
const STDIO_BUDGET_BYTES: usize = usize::MAX;
const CUT_OFF: &str = "cut off an ACP connection that fell behind reading";
/// How long a stopping host waits for its clients to read what it still owes them.
const HANG_UP_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const ALREADY_OPEN: &str = "the host already runs this session";
pub(crate) const FOREIGN_LEASE: &str = "the lease handed over is another session's";

type Input = Box<dyn AsyncBufRead + Unpin + Send>;
type Output = Box<dyn AsyncWrite + Unpin + Send>;

pub(crate) enum Incoming {
    Adopt(Box<AdoptedSession>, Sender<Result<Adoption, AdoptError>>),
    OpenNative(Box<NativeOpen>),
    Forked(Box<Forked>),
    WriteFork(Box<WriteFork>),
    Created(Box<Created>),
    Withdraw {
        session: SessionId,
        outbound: Outbound,
    },
    /// A tab shows the session it runs in a slot to the host's clients, running their prompts
    /// in the tab's mode.
    Publish(
        SessionId,
        AgentMode,
        Sender<Result<Publication, PublishError>>,
    ),
    /// The tab publishing the session `outbound` serves switched to `mode`.
    TabMode {
        session: SessionId,
        outbound: Outbound,
        mode: AgentMode,
    },
    /// A tab dropped the publication of the session `outbound` serves.
    Unpublish {
        session: SessionId,
        outbound: Outbound,
    },
    /// A tab closed the session `outbound` serves, letting go of its lease as `release` says,
    /// waiting until `closed` goes.
    CloseTab {
        session: SessionId,
        outbound: Outbound,
        release: LeaseRelease,
        closed: Sender<()>,
    },
    TabOpened(Box<TabOpened>),
    /// A client the host serves from now on, which takes lines of at most
    /// `max_line` bytes, held by whom its hub names and to that hub's policy
    /// when it is one.
    Connected {
        connection: ConnectionId,
        streams: Box<(Input, Output)>,
        max_line: usize,
        controller: Option<String>,
        policy: Option<PolicySource>,
    },
    Inbound(ConnectionId, Inbound),
    /// The connection's input ended.
    Disconnected(ConnectionId),
    /// The connection stopped taking frames.
    OutputClosed(ConnectionId, io::Error),
    Models(Vec<String>),
    /// The models the accounts offer, read off the loop.
    ModelsRead(Vec<String>),
    /// The favorite models as storage holds them now.
    Favorites(Vec<String>),
    /// The agent moved the session's conversation onto another model.
    ModelRerouted {
        session: SessionId,
        spec: String,
    },
    /// The skills or MCP prompts a session offers may have changed.
    CommandsChanged(SessionId),
    /// The owner moved the session to work in `cwd`.
    Relocated {
        session: SessionId,
        cwd: PathBuf,
    },
    Authenticated(Box<AuthOutcome>),
    /// A default with an account, resolved after the one named by `replaces`
    /// turned out to have none.
    DefaultFound {
        replaces: String,
        model: Box<Model>,
    },
    Started(Box<StartOutcome>),
    Replayed(Box<Replayed>),
    SettingsSelected(Box<SettingsSelected>),
    ReplayReleased {
        session: SessionId,
        outbound: Outbound,
        opener: ConnectionId,
    },
    Closed(Box<CloseOutcome>),
    /// A closing session did not stop in time, and stops on in the
    /// background until it reports [`Self::Closed`].
    StillStopping(CloseOf),
    /// Asks which sessions the host has open or is starting.
    Sessions(Sender<Vec<OpenSession>>),
    /// Asks what each of `sessions` the host has open is doing.
    Activity {
        sessions: Vec<SessionId>,
        reply: Sender<Vec<(CaudraId, Activity)>>,
    },
    /// Refuses every start inside a worktree from now on.
    Claim(ClaimedRoot, Sender<WorktreeClaim>),
    /// Lets the claim with this ID go.
    Unclaim(u64),
    /// Closes `sessions` for the removal holding `claim`, unless one is busy,
    /// the owners of adopted ones agreeing by `agree_by`.
    CloseIdle {
        claim: u64,
        sessions: Vec<SessionId>,
        destination: Option<PathBuf>,
        agree_by: Instant,
        reply: Sender<IdleClose>,
    },
    /// The owners of a removal's adopted sessions answered whether they
    /// agree to leave.
    Vacated(Box<Vacated>),
    /// The owners told to leave for a removal answered whether they left.
    Left(Box<Left>),
    /// Closes `session` while it is idle and unclaimed since `opener` opened
    /// it, answering whether it does.
    CloseUnclaimed {
        session: SessionId,
        opener: ConnectionId,
        reply: Sender<bool>,
    },
    /// Holds the other sessions sharing `session`'s workspace still for its restore, answering
    /// `None` while one of them starts or works.
    HoldSiblings {
        session: SessionId,
        reply: Sender<Option<SiblingHold>>,
    },
    /// The host's owner stopped it.
    Shutdown,
}

#[cfg(test)]
impl SessionSlot {
    pub(crate) fn starting() -> Self {
        Self::Starting {
            cwd: PathBuf::new(),
            queued: Vec::new(),
            opener: ConnectionId::TEST,
            closes_unclaimed: false,
        }
    }
}

impl SessionSlot {
    /// Whether closing the session now would cut short work in progress: it
    /// is starting, runs a turn, or waits on its client.
    fn busy(&self) -> bool {
        match self {
            Self::Starting { .. } => true,
            Self::Active(state) => state.busy(),
            Self::Closing { .. } | Self::Stopping { .. } => false,
        }
    }

    fn stopping(&self) -> bool {
        matches!(self, Self::Stopping { .. })
    }

    /// Which close the session is in, while it closes or stops.
    fn incarnation(&self) -> Option<Incarnation> {
        match self {
            Self::Closing { incarnation, .. } | Self::Stopping { incarnation, .. } => {
                Some(*incarnation)
            }
            Self::Starting { .. } | Self::Active(_) => None,
        }
    }

    fn activity(&self) -> Activity {
        match self {
            Self::Closing { .. } | Self::Stopping { .. } => Activity::Stopping,
            slot if slot.busy() => Activity::Working,
            _ => Activity::Idle,
        }
    }
}

pub(crate) struct Queued {
    pub(crate) from: ConnectionId,
    pub(crate) message: Value,
}

pub(crate) enum SessionSlot {
    /// A session starting in `cwd` for `opener`, and the requests that
    /// arrived meanwhile, handled once it settles. It closes once started
    /// if `closes_unclaimed`, should nobody besides `opener` attach.
    Starting {
        cwd: PathBuf,
        queued: Vec<Queued>,
        opener: ConnectionId,
        closes_unclaimed: bool,
    },
    Active(Box<SessionState>),
    /// Requests that arrived while the session closed, handled once it is
    /// gone, the directory it ran in when this host ran it, and which close
    /// it is, which only that close's outcome settles.
    Closing {
        cwd: Option<PathBuf>,
        queued: Vec<Queued>,
        incarnation: Incarnation,
    },
    /// A session closed whose stop outlasted its time. It still runs in
    /// `cwd` and holds its lease, so it holds its worktree, and refuses
    /// every request until its stop ends.
    Stopping {
        cwd: Option<PathBuf>,
        incarnation: Incarnation,
    },
}

pub(crate) struct Connection {
    pub(crate) outbound: Outbound,
    /// `None` until the client calls `initialize`.
    pub(crate) client: Option<ClientProfile>,
    /// What reads and writes a host connection, cancelled with it. The stdio
    /// connection's belong to its loop.
    pub(crate) io: Option<Io>,
    pub(crate) replaying: Option<Replaying>,
    /// What a hub's connection may do; `None` holds it to nothing more.
    pub(crate) policy: Option<Arc<ConnectionPolicy>>,
    pub(crate) policy_source: Option<PolicySource>,
}

pub(crate) struct Io {
    reader: Task<()>,
    writer: Task<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hosting {
    /// The one connection `caudra acp` serves on stdio. Its sessions run until
    /// the loop ends, which stops them with their prompts answered.
    Single,
    /// Connections that come and go until the host shuts down, each queueing
    /// at most `budget` bytes its client has not read besides the replays it
    /// asked for. Sessions outlive the connections attached to them.
    Shared { budget: usize },
}

/// Why the loop stopped before its input ran out.
pub(crate) enum Stop {
    OutputClosed(io::Error),
    Shutdown,
}

/// The main loop's state. Only the loop touches it, so nothing here locks;
/// work that waits runs in its own task and reports back as [`Incoming`].
pub(crate) struct Server {
    pub(crate) connections: HashMap<ConnectionId, Connection>,
    pub(crate) hosting: Hosting,
    pub(crate) ownership: SessionOwnership,
    pub(crate) params: Arc<AcpParams>,
    pub(crate) storage: StateDir,
    pub(crate) model_specs: ModelSpecs,
    /// The models starred in the TUI or by a client, as last read.
    pub(crate) favorites: Vec<String>,
    /// What a new session opens on: the startup model, until a sign-in
    /// resolves it again.
    pub(crate) default_model: Model,
    pub(crate) sessions: HashMap<SessionId, SessionSlot>,
    /// Runtimes that would not stop, kept against the session they served.
    pub(crate) failed: HashMap<SessionId, FailedRuntime>,
    /// Runtimes that would not stop for a close their session is no longer
    /// in, which no session is refused for but the stop still counts.
    pub(crate) stranded: Vec<FailedRuntime>,
    /// The worktrees no session starts in.
    pub(crate) claims: Claims,
    /// Weak, so the loop ends once every input and every start have finished.
    pub(crate) events: WeakSender<Incoming>,
    /// The loop stopped: the starts and closes still running settle, and
    /// every new request is refused.
    pub(crate) stopping: bool,
    /// How long a closing session gets to stop.
    pub(crate) stop_within: Duration,
    /// What the next close is counted as.
    pub(crate) incarnation: Incarnation,
    /// Runs once the stopping loop handled what it had received.
    #[cfg(test)]
    pub(crate) drained: Option<Box<dyn FnOnce() + Send>>,
    /// Told what each shared session does, for a host that shows it.
    pub(crate) activity: Option<ActivitySink>,
    /// Where each session starting for a native client is handed over.
    pub(crate) native_opens: HashMap<SessionId, NativeReply>,
    /// The sessions tabs attached, which the host hands over and never runs, while each runs.
    pub(crate) attached: HashMap<SessionId, Weak<InteractiveHandle>>,
}

/// What a native client opens a session from.
pub enum Open {
    /// A new session working in `cwd`.
    New { cwd: PathBuf },
    /// The stored `session`, working in `cwd`.
    Load { session: CaudraId, cwd: PathBuf },
    /// A new session forked from `source`, which the host may run or have stored, working in
    /// `cwd`. It holds what came before the prompt `item_id`, or the whole conversation.
    Fork {
        source: CaudraId,
        item_id: Option<CaudraId>,
        cwd: PathBuf,
    },
    /// The tab's own `session`, stored or not yet, working in `cwd` under the `lease` the tab
    /// holds. The session starts from what the tab holds, prepared for its runtime with its
    /// workspace resumed, never from what storage holds; a tab with a sandbox hands over the
    /// workspace it resumed it in. The host hands the session over and never runs it, so the
    /// tab alone keeps it running and registers it for ACP clients itself. The session plans in
    /// the tab's `plan`, and the host never looks for a stored one.
    Attach {
        session: Box<StoredSession>,
        lease: Arc<SessionLease>,
        cwd: PathBuf,
        plan: Option<PlanTarget>,
    },
}

/// What a native tab asks of the session the host opens for it, beyond what an ACP client gets.
/// Each input it sets takes the place of the one the host's runtime resolves for the session.
#[derive(Clone, Default)]
pub struct TabParams {
    /// Its `shares_mcp` follows whether `mcp` is set.
    pub runtime: TabRuntime,
    /// Collected again for every turn, so a change reaches the next prompt the session builds.
    pub prompt_slots: Option<Arc<dyn PromptSlotSource>>,
    pub mcp: Option<TabMcp>,
    pub change_stores: Option<ChangeStores>,
    pub automations: Option<AutomationsConfig>,
    pub automation_launch: TabAutomations,
    pub autopilot: Option<AutopilotConfig>,
    pub peer_host: Option<Arc<PeerHost>>,
    pub workspace: Option<TabWorkspace>,
    /// Resolves the directories the tab's sessions open in, in place of the host's resolver,
    /// which may serve the host's own clients differently or not at all.
    pub resolver: Option<AcpRuntimeResolver>,
}

/// How a tab's automations start. The default starts them as an ACP client's: as an SDK
/// session's, armed only by the session's profile, from the real config directory.
#[derive(Clone)]
pub struct TabAutomations {
    /// Where the tab runs, which decides the triggers and capabilities its scripts may use.
    pub frontend: Frontend,
    /// What the tab's command line arms at launch, beside what the session's profile arms.
    pub armings: Vec<ProfileArming>,
    /// Holds the user's `automations/`; `None` reads the real config directory.
    pub user_config_dir: Option<PathBuf>,
}

impl Default for TabAutomations {
    fn default() -> Self {
        Self {
            frontend: Frontend::Sdk,
            armings: Vec::new(),
            user_config_dir: None,
        }
    }
}

/// The sandbox workspace a tab's session works in, in place of whatever the host resolves for
/// its directory. Its parts come as one, so a session never runs with some of them from the tab
/// and the rest from the host.
#[derive(Clone)]
pub struct TabWorkspace {
    pub session: WorkspaceSession,
    pub project_context: Arc<RemoteProjectContext>,
    /// What the session is stored against, naming `session`'s workspace and cursor.
    pub binding: StoredWorkspaceBinding,
    /// The directory and platform inside the sandbox, which the session's `{cwd}` names.
    pub environment: RemoteEnvironment,
    /// The directory Caudra itself runs in, whose instruction files the session also reads.
    pub host_cwd: PathBuf,
}

impl TabWorkspace {
    /// Hands `runtime` this workspace in place of its own.
    pub(crate) fn apply(&self, runtime: &mut AcpRuntime) {
        runtime.workspace_session = Some(self.session.clone());
        runtime.remote_project_context = Some(Arc::clone(&self.project_context));
        runtime.workspace_binding = Some(self.binding.clone());
        runtime.remote_environment = Some(self.environment.clone());
    }
}

/// MCP servers a front end shares among the tabs open in one root. The session runs with
/// `handle`, holds `hold` while it does, and never shuts the servers down.
#[derive(Clone)]
pub struct SharedMcp {
    pub handle: Option<McpHandle>,
    pub hold: Arc<dyn Any + Send + Sync>,
}

/// Hands over the shared servers of the root a local cd moves the session to.
pub type SharedMcpStart = Arc<dyn Fn(PathBuf) -> BoxFuture<'static, SharedMcp> + Send + Sync>;

/// The MCP servers a tab's session runs with, in place of ones it starts for itself.
#[derive(Clone)]
pub struct TabMcp {
    /// The servers of the root the session opens in.
    pub opened: SharedMcp,
    pub start: SharedMcpStart,
}

pub(crate) struct NativeOpen {
    open: Open,
    tab: TabParams,
    reply: Sender<Result<NativeAttachment, AcpError>>,
}

/// Where a session starting for a native client is handed over, and whether the client
/// attached a session of its own.
pub(crate) struct NativeReply {
    pub(crate) reply: Sender<Result<NativeAttachment, AcpError>>,
    pub(crate) attaches: bool,
}

pub async fn serve(params: AcpParams) -> color_eyre::Result<()> {
    let storage = StateDir::resolve().context("resolve state dir")?;
    serve_on(
        params,
        storage,
        BufReader::new(Unblock::new(std::io::stdin())),
        Unblock::new(std::io::stdout()),
        Discovery::Live,
    )
    .await
}

/// Whether the server lists models from the start, reading the accounts'
/// models and listing them over the wire in the background.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Discovery {
    Live,
    Off,
}

/// The loop over one connection's byte streams: requests in on `input`,
/// frames out on `output`.
pub(crate) async fn serve_on(
    params: AcpParams,
    storage: StateDir,
    input: impl AsyncBufRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin + Send + 'static,
    discovery: Discovery,
) -> color_eyre::Result<()> {
    let (events, inbox) = flume::unbounded::<Incoming>();
    let connection = ConnectionId::next();
    let (outbound, frames) =
        Outbound::connection(connection, STDIO_BUDGET_BYTES, UNLIMITED_LINE_BYTES);
    let writer = spawn_writer(connection, frames, output, events.downgrade());
    let reader = smol::spawn(read_from(connection, input, events.clone()));
    let mut server = Server::new(params, storage, events.downgrade(), Hosting::Single);
    server.list_models_now(discovery);
    server.connections.insert(
        connection,
        Connection {
            outbound,
            client: None,
            io: None,
            replaying: None,
            policy: None,
            policy_source: None,
        },
    );
    drop(events);

    let (stop, failures) = server.serve(inbox).await;
    let shut_down = shutdown_result(&failures);
    match stop {
        Some(Stop::OutputClosed(error)) if error.kind() != io::ErrorKind::BrokenPipe => {
            return Err(error).context("write stdout");
        }
        Some(Stop::OutputClosed(error)) => {
            warn!(%error, "ACP client stopped reading; shutting down");
        }
        Some(Stop::Shutdown) | None => {
            writer.await;
            reader.await.context("read stdin")?;
        }
    }
    shut_down
}

/// Serves ACP to any number of connections over one set of sessions, which
/// run on after every connection detached, for one that attaches again.
///
/// A connection attaches to a session by opening or loading it, then sees
/// every update. Only a connection attached to a session the host runs may
/// prompt, cancel, configure, close, or delete it, or stop its subagents and
/// tasks; from any other, such a request names an unknown session. A stored
/// session the host does not run, any connection may load or delete. Each
/// session keeps the client profile of the connection that opened it, so
/// which updates it sends and which questions its agent may ask do not change
/// as connections come and go; a question goes only to the attached
/// connections that said they render it, and the first answer settles it.
/// Caudra calls no client file system or terminal method, since tools run on
/// this host, so connections cannot disagree on those.
///
/// Dropping the host stops it as [`AcpHost::shutdown`] does, without waiting.
pub struct AcpHost {
    events: Sender<Incoming>,
    claimed: ClaimedRoots,
    /// `None` once it stopped.
    served: Option<Task<(Option<Stop>, Vec<FailedRuntime>)>>,
    /// Runs as a claim resolves its worktree's path.
    #[cfg(debug_assertions)]
    pub(crate) resolving: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// A host that discovers models in the background and serves connections
/// until [`AcpHost::shutdown`], telling `activity` what each of its sessions
/// does as that changes.
pub fn host(params: AcpParams, storage: StateDir, activity: Option<ActivitySink>) -> AcpHost {
    AcpHost::start(
        params,
        storage,
        Discovery::Live,
        CONNECTION_BUDGET_BYTES,
        STOP_WITHIN,
        activity,
    )
}

impl AcpHost {
    /// Serves only sessions registered by their owner. Stored sessions cannot
    /// be opened, and new sessions are handed back to the owner, never spawned here.
    /// It runs no model discovery of its own: the owner hands it what its own
    /// discovery finds through [`AcpHost::models_listed`].
    pub fn adopting(
        params: AcpParams,
        storage: StateDir,
        activity: Option<ActivitySink>,
        new_session: Option<NewSessionHandoff>,
    ) -> Self {
        Self::start_as(
            params,
            storage,
            Discovery::Off,
            CONNECTION_BUDGET_BYTES,
            STOP_WITHIN,
            activity,
            SessionOwnership::Adopted(new_session),
        )
    }

    /// Serves the sessions of a front end's tabs, each in a slot the tab opens with
    /// [`Open::Attach`], which clients see only while the tab publishes it. New sessions and
    /// forks open as tabs through `tabs`. Stored sessions cannot be opened, and it runs no model
    /// discovery of its own, as [`AcpHost::adopting`].
    pub fn for_tabs(
        params: AcpParams,
        storage: StateDir,
        activity: Option<ActivitySink>,
        tabs: Option<TabChannel>,
    ) -> Self {
        Self::start_as(
            params,
            storage,
            Discovery::Off,
            CONNECTION_BUDGET_BYTES,
            STOP_WITHIN,
            activity,
            SessionOwnership::Tabs(tabs),
        )
    }

    #[cfg(debug_assertions)]
    pub fn without_discovery(params: AcpParams, storage: StateDir) -> Self {
        Self::start(
            params,
            storage,
            Discovery::Off,
            CONNECTION_BUDGET_BYTES,
            STOP_WITHIN,
            None,
        )
    }

    pub(crate) fn start(
        params: AcpParams,
        storage: StateDir,
        discovery: Discovery,
        budget: usize,
        stop_within: Duration,
        activity: Option<ActivitySink>,
    ) -> Self {
        Self::start_as(
            params,
            storage,
            discovery,
            budget,
            stop_within,
            activity,
            SessionOwnership::Spawned,
        )
    }

    fn start_as(
        params: AcpParams,
        storage: StateDir,
        discovery: Discovery,
        budget: usize,
        stop_within: Duration,
        activity: Option<ActivitySink>,
        ownership: SessionOwnership,
    ) -> Self {
        let (events, inbox) = flume::unbounded();
        let mut server = Server::new(
            params,
            storage,
            events.downgrade(),
            Hosting::Shared { budget },
        );
        server.list_models_now(discovery);
        server.stop_within = stop_within;
        server.activity = activity;
        server.ownership = ownership;
        Self {
            events,
            claimed: server.claims.published(),
            served: Some(smol::spawn(server.serve(inbox))),
            #[cfg(debug_assertions)]
            resolving: None,
        }
    }

    /// Runs `resolving` as each claim resolves its worktree's path, so a
    /// test can hold a claim there.
    #[cfg(debug_assertions)]
    pub fn resolving_claims(&mut self, resolving: impl Fn() + Send + Sync + 'static) {
        self.resolving = Some(Arc::new(resolving));
    }

    /// Serves one more client: requests in on `input`, frames out on
    /// `output`, each a line of at most `max_line` bytes. A message longer
    /// than that is shown in less: its text split across more lines, or
    /// what it shows cut short with a notice, as `outbound::shape` says.
    pub fn connect(
        &self,
        input: impl AsyncBufRead + Unpin + Send + 'static,
        output: impl AsyncWrite + Unpin + Send + 'static,
        max_line: usize,
    ) -> ConnectionId {
        self.attach(Box::new(input), Box::new(output), max_line, None, None)
    }

    /// Serves a hub's client across a link as [`AcpHost::connect`] does,
    /// held to `policy`: the sessions it may start and the permission mode
    /// they may run in.
    pub fn connect_under(
        &self,
        input: impl AsyncBufRead + Unpin + Send + 'static,
        output: impl AsyncWrite + Unpin + Send + 'static,
        max_line: usize,
        policy: ConnectionPolicy,
    ) -> ConnectionId {
        self.attach(
            Box::new(input),
            Box::new(output),
            max_line,
            None,
            Some(Arc::new(move || RemotePolicy {
                connection: policy.clone(),
                paused: false,
                enabled: true,
            })),
        )
    }

    /// Serves a hub's client as [`AcpHost::connect`] does, held by the
    /// `controller` the hub names, in memory only, and to `policy` when the
    /// hub is across a link.
    pub fn connect_for(
        &self,
        input: impl AsyncBufRead + Unpin + Send + 'static,
        output: impl AsyncWrite + Unpin + Send + 'static,
        max_line: usize,
        controller: Option<String>,
        policy: Option<PolicySource>,
    ) -> ConnectionId {
        self.attach(
            Box::new(input),
            Box::new(output),
            max_line,
            controller,
            policy,
        )
    }

    fn attach(
        &self,
        input: Input,
        output: Output,
        max_line: usize,
        controller: Option<String>,
        policy: Option<PolicySource>,
    ) -> ConnectionId {
        let connection = ConnectionId::next();
        let _ = self.events.send(Incoming::Connected {
            connection,
            streams: Box::new((input, output)),
            max_line,
            controller,
            policy,
        });
        connection
    }

    /// Registers a session run by another owner until the returned handle is dropped.
    pub fn adopt(
        &self,
        session: AdoptedSession,
    ) -> impl Future<Output = Result<Adoption, AdoptError>> + Send + use<> {
        self.adopter().adopt(session)
    }

    /// Starts a session for a native client, which ACP clients may attach to as to any session
    /// the host runs. The attachment's events start at the first event the session published,
    /// and its control reaches the session without passing through the host's loop.
    pub fn open_native(
        &self,
        open: Open,
        tab: TabParams,
    ) -> impl Future<Output = Result<NativeAttachment, AcpError>> + Send + use<> {
        let (reply, answer) = flume::bounded(1);
        let sent = self
            .events
            .send(Incoming::OpenNative(Box::new(NativeOpen {
                open,
                tab,
                reply,
            })))
            .is_ok();
        async move {
            if !sent {
                return Err(internal(SHUTTING_DOWN));
            }
            answer
                .recv_async()
                .await
                .unwrap_or_else(|_| Err(internal(SHUTTING_DOWN)))
        }
    }

    /// Where a process that discovers models itself tells the host what each
    /// listing found, for its clients to pick from. Calls once the host
    /// stopped do nothing.
    pub fn models_listed(&self) -> impl Fn(Vec<String>) + Send + Sync + 'static {
        let events = self.events.downgrade();
        move |specs| {
            if let Some(events) = events.upgrade() {
                let _ = events.send(Incoming::Models(specs));
            }
        }
    }

    pub fn publisher(&self) -> Publisher {
        Publisher {
            events: self.events.downgrade(),
            claimed: self.claimed.clone(),
        }
    }

    pub fn adopter(&self) -> Adopter {
        Adopter {
            events: self.events.downgrade(),
            claimed: self.claimed.clone(),
        }
    }

    /// Every session hosted here: those it is starting,
    /// running, or closing, each with the directory it runs in, and a stored
    /// session it is deleting, with none. Empty once the host stopped.
    pub fn sessions(&self) -> impl Future<Output = Vec<OpenSession>> + Send + 'static {
        let (reply, answer) = flume::bounded(1);
        let _ = self.events.send(Incoming::Sessions(reply));
        async move { answer.recv_async().await.unwrap_or_default() }
    }

    /// Closes `session` if `opener` opened it, it is idle, and no other
    /// connection ever attached to it; one `opener` is still starting closes
    /// so once started. Whether it closed now; `false` once the host
    /// stopped.
    pub fn close_unclaimed(
        &self,
        session: CaudraId,
        opener: ConnectionId,
    ) -> impl Future<Output = bool> + Send + use<> {
        let (reply, answer) = flume::bounded(1);
        let session = SessionId::from(session.to_string());
        let _ = self.events.send(Incoming::CloseUnclaimed {
            session,
            opener,
            reply,
        });
        async move { answer.recv_async().await.unwrap_or_default() }
    }

    /// What each of `sessions` the host has open is doing, as
    /// [`WorktreeClaim::activity`] tells it.
    pub fn activity(
        &self,
        sessions: &[CaudraId],
    ) -> impl Future<Output = Option<Vec<(CaudraId, Activity)>>> + Send + use<> {
        asked_activity(Some(self.events.clone()), sessions)
    }

    /// Refuses every start inside the worktree at `root`, however either
    /// path is written, until the claim is dropped. A start the host took
    /// before it is listed by [`Self::sessions`] meanwhile. `None` once the
    /// host is stopping. The claim is made, and `root` resolved, once the
    /// answer is awaited, so the caller may hold this host meanwhile.
    pub fn claim(&self, root: &Path) -> impl Future<Output = Option<WorktreeClaim>> + Send + use<> {
        let root = root.to_path_buf();
        let events = self.events.clone();
        #[cfg(debug_assertions)]
        let resolving = self.resolving.clone();
        async move {
            #[cfg(debug_assertions)]
            if let Some(resolving) = resolving {
                resolving();
            }
            let (reply, answer) = flume::bounded(1);
            events
                .send(Incoming::Claim(ClaimedRoot::new(&root), reply))
                .ok()?;
            answer.recv_async().await.ok()
        }
    }

    /// Stops every session, answering its prompts, waits for the clients to
    /// read what they are owed, and reports runtimes that would not stop.
    /// Dropped before it finishes, the host still stops, as when dropped.
    pub async fn shutdown(mut self) -> color_eyre::Result<()> {
        let _ = self.events.send(Incoming::Shutdown);
        let Some(served) = self.served.as_mut() else {
            return Ok(());
        };
        let (_, failures) = served.await;
        self.served = None;
        shutdown_result(&failures)
    }
}

impl Drop for AcpHost {
    fn drop(&mut self) {
        let Some(served) = self.served.take() else {
            return;
        };
        let _ = self.events.send(Incoming::Shutdown);
        smol::spawn(async move {
            let (_, failures) = served.await;
            let _ = shutdown_result(&failures);
        })
        .detach();
    }
}

/// What ACP clients that attach to a native client's session are sent, as for a session the
/// host adopted: everything a client may render.
fn native_profile() -> ClientProfile {
    ClientProfile {
        boolean_options: true,
        updates: ClientUpdates {
            compaction: true,
            notices: true,
        },
        child_tier: ChildTier::Vendor,
        ..ClientProfile::default()
    }
}

fn spawn_writer(
    connection: ConnectionId,
    frames: Frames,
    output: impl AsyncWrite + Unpin + Send + 'static,
    events: WeakSender<Incoming>,
) -> Task<()> {
    smol::spawn(async move {
        if let Err(error) = write_frames(frames, output).await
            && let Some(events) = events.upgrade()
        {
            let _ = events.send(Incoming::OutputClosed(connection, error));
        }
    })
}

async fn read_from(
    connection: ConnectionId,
    input: impl AsyncBufRead + Unpin + Send + 'static,
    events: Sender<Incoming>,
) -> io::Result<()> {
    let read = read_messages(input, MAX_LINE_BYTES, |inbound| {
        events.send(Incoming::Inbound(connection, inbound)).is_ok()
    })
    .await;
    let _ = events.send(Incoming::Disconnected(connection));
    read
}

fn shutdown_result(failures: &[FailedRuntime]) -> color_eyre::Result<()> {
    for failure in failures {
        error!(session = %failure.session, error = %failure.error, "ACP runtime shutdown failed");
    }
    if failures.is_empty() {
        return Ok(());
    }
    Err(eyre!(
        "ACP runtime shutdown failed for {} session(s)",
        failures.len()
    ))
}

/// Static manifests miss providers that only list their models over the wire
/// (OpenRouter and friends), so the same discovery the TUI runs happens here,
/// in the background. Each batch leaves the moment it lands: the slowest source
/// is a provider model listing, and a provider the client could already pick from
/// should not wait behind it.
fn discover_models(policy: Arc<ModelPolicy>, events: WeakSender<Incoming>) {
    smol::spawn(async move {
        fetch_all_models(
            &policy,
            |batch| {
                if let Some(events) = events.upgrade() {
                    let _ = events.send(Incoming::Models(batch.models));
                }
            },
            None,
        )
        .await;
    })
    .detach();
}

/// MCP servers connect after the session opens, and their prompts become
/// commands once they have.
fn announce_when_ready(mcp: McpHandle, session: SessionId, events: WeakSender<Incoming>) {
    smol::spawn(async move {
        mcp.ready().await;
        if let Some(events) = events.upgrade() {
            let _ = events.send(Incoming::CommandsChanged(session));
        }
    })
    .detach();
}

impl Server {
    pub(crate) fn new(
        params: AcpParams,
        storage: StateDir,
        events: WeakSender<Incoming>,
        hosting: Hosting,
    ) -> Self {
        let server = Self {
            connections: HashMap::new(),
            hosting,
            ownership: SessionOwnership::Spawned,
            model_specs: ModelSpecs::default(),
            favorites: Vec::new(),
            default_model: params.model.clone(),
            params: Arc::new(params),
            storage,
            sessions: HashMap::new(),
            failed: HashMap::new(),
            stranded: Vec::new(),
            claims: Claims::default(),
            events,
            stopping: false,
            stop_within: STOP_WITHIN,
            incarnation: Incarnation::default(),
            #[cfg(test)]
            drained: None,
            activity: None,
            native_opens: HashMap::new(),
            attached: HashMap::new(),
        };
        server.reread_favorites();
        server
    }

    /// Runs the loop until its input runs out or it stops, settles the
    /// starts and closes still running, stops every session, lets each
    /// client read what it is still owed, then waits for what the sessions
    /// handed the storage writer, one still stopping included, to be on disk.
    async fn serve(mut self, inbox: Receiver<Incoming>) -> (Option<Stop>, Vec<FailedRuntime>) {
        let mut stop = None;
        while let Ok(incoming) = inbox.recv_async().await {
            if let ControlFlow::Break(stopped) = self.handle_incoming(incoming) {
                stop = Some(stopped);
                break;
            }
        }
        self.begin_stopping();
        self.settle_in_flight(&inbox).await;
        drop(inbox);
        let writer = SessionWriter::running(&self.storage);
        let failures = self.close_all().await;
        self.hang_up().await;
        if let Some(writer) = writer
            && let Err(error) = smol::unblock(move || writer.settle_before_exit()).await
        {
            warn!(%error, "storage writer did not settle before the ACP host stopped");
        }
        (stop, failures)
    }

    /// Refuses every request from now on, those waiting for the models
    /// too, and tells each removal the host is stopping, so none closes a
    /// session or claims a worktree.
    fn begin_stopping(&mut self) {
        self.stopping = true;
        self.claims.stop();
        for queued in self.model_specs.take_waiting() {
            self.handle_message(queued.from, queued.message);
        }
    }

    /// A process that serves clients reads its models and lists them over
    /// the wire from the start, so both are usually done before the first
    /// client asks.
    fn list_models_now(&mut self, discovery: Discovery) {
        if discovery == Discovery::Live {
            discover_models(Arc::clone(&self.params.model_policy), self.events.clone());
            self.read_models();
        }
    }

    /// Waits for every start and close still running: a session that starts
    /// now is stopped with the rest, and its lease and runtime with it, and
    /// one that closes past its time counts as still stopping. What was
    /// received by then is handled too, so each request is refused.
    async fn settle_in_flight(&mut self, inbox: &Receiver<Incoming>) {
        while self.sessions.values().any(|slot| {
            matches!(
                slot,
                SessionSlot::Starting { .. } | SessionSlot::Closing { .. }
            )
        }) {
            let Ok(incoming) = inbox.recv_async().await else {
                return;
            };
            self.settle(incoming);
        }
        for incoming in inbox.drain() {
            self.settle(incoming);
        }
        #[cfg(test)]
        if let Some(drained) = self.drained.take() {
            drained();
        }
    }

    fn settle(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Adopt(_, reply) => {
                let _ = reply.send(Err(AdoptError::Closed));
            }
            Incoming::Withdraw { session, outbound } => self.withdraw(session, &outbound),
            Incoming::Publish(_, _, reply) => {
                let _ = reply.send(Err(PublishError::Closed));
            }
            Incoming::TabOpened(outcome) => self.settle_tab_opened(*outcome),
            Incoming::Started(outcome) => self.settle_start(*outcome),
            Incoming::Replayed(outcome) => self.settle_replay(*outcome),
            Incoming::SettingsSelected(outcome) => self.settle_settings(*outcome),
            Incoming::Forked(outcome) => self.settle_fork(*outcome),
            Incoming::WriteFork(write) => {
                let _ = write.reply.send(Err(request_cancelled()));
            }
            Incoming::Created(outcome) => self.settle_created(*outcome),
            Incoming::Closed(outcome) => self.settle_close(*outcome),
            Incoming::StillStopping(of) => self.settle_still_stopping(of),
            Incoming::Inbound(from, Inbound::Message(raw)) => self.handle_message(from, raw),
            Incoming::Sessions(reply) => self.answer_sessions(&reply),
            _ => {}
        }
    }

    /// Stops each writer once what is queued is written, and cancels each
    /// reader. A host's writers get a bounded wait; a client that does not
    /// read by then loses the rest.
    async fn hang_up(&mut self) {
        let writers: Vec<Task<()>> = self
            .connections
            .drain()
            .filter_map(|(_, connection)| {
                connection.outbound.end();
                connection.io.map(|Io { reader, writer }| {
                    drop(reader);
                    writer
                })
            })
            .collect();
        let written = async {
            for writer in writers {
                writer.await;
            }
        };
        let timeout = async {
            Timer::after(HANG_UP_TIMEOUT).await;
            warn!("ACP clients did not read everything before the host stopped");
        };
        future::or(written, timeout).await;
    }

    pub(crate) fn handle_incoming(&mut self, incoming: Incoming) -> ControlFlow<Stop> {
        match incoming {
            Incoming::Adopt(session, reply) => {
                let _ = reply.send(self.adopt(*session));
            }
            Incoming::OpenNative(open) => self.open_native(*open),
            Incoming::Forked(outcome) => self.settle_fork(*outcome),
            Incoming::WriteFork(write) => self.write_fork(*write),
            Incoming::Created(outcome) => self.settle_created(*outcome),
            Incoming::Withdraw { session, outbound } => self.withdraw(session, &outbound),
            Incoming::Publish(session, mode, reply) => {
                let _ = reply.send(self.publish(&session, mode));
            }
            Incoming::TabMode {
                session,
                outbound,
                mode,
            } => self.follow_tab_mode(&session, &outbound, mode),
            Incoming::Unpublish { session, outbound } => self.unpublish(&session, &outbound),
            Incoming::CloseTab {
                session,
                outbound,
                release,
                closed,
            } => self.close_tab(session, &outbound, release, closed),
            Incoming::TabOpened(outcome) => self.settle_tab_opened(*outcome),
            Incoming::Connected {
                connection,
                streams,
                max_line,
                controller,
                policy,
            } => self.connect(connection, *streams, max_line, controller, policy),
            Incoming::Inbound(from, Inbound::Message(raw)) => self.handle_message(from, raw),
            Incoming::Inbound(from, Inbound::Oversized(request)) => self.respond(
                Caller {
                    connection: from,
                    request,
                },
                Err(invalid_request(LINE_TOO_LONG)),
            ),
            Incoming::Disconnected(connection) => self.disconnect(connection),
            Incoming::OutputClosed(connection, error) => match self.hosting {
                Hosting::Single => return ControlFlow::Break(Stop::OutputClosed(error)),
                Hosting::Shared { .. } => {
                    debug!(%connection, %error, "ACP connection stopped reading");
                    self.disconnect(connection);
                }
            },
            Incoming::Models(specs) => self.refresh_models(specs),
            Incoming::ModelsRead(specs) => self.settle_models(specs),
            Incoming::Favorites(favorites) => self.follow_favorites(favorites),
            Incoming::ModelRerouted { session, spec } => self.follow_reroute(&session, &spec),
            Incoming::CommandsChanged(session) => {
                if let Some(SessionSlot::Active(state)) = self.sessions.get_mut(&session) {
                    state.announce_commands();
                }
            }
            Incoming::Relocated { session, cwd } => {
                if let Some(SessionSlot::Active(state)) = self.sessions.get_mut(&session) {
                    state.cwd = cwd;
                }
            }
            Incoming::Authenticated(outcome) => self.settle_authenticate(*outcome),
            Incoming::DefaultFound { replaces, model } => self.adopt_default(&replaces, *model),
            Incoming::Started(outcome) => self.settle_start(*outcome),
            Incoming::Replayed(outcome) => self.settle_replay(*outcome),
            Incoming::SettingsSelected(outcome) => self.settle_settings(*outcome),
            Incoming::ReplayReleased {
                session,
                outbound,
                opener,
            } => {
                if matches!(self.sessions.get(&session), Some(SessionSlot::Active(state)) if state.outbound.same_as(&outbound))
                {
                    self.close_unclaimed(session, opener);
                }
            }
            Incoming::Closed(outcome) => self.settle_close(*outcome),
            Incoming::StillStopping(of) => self.settle_still_stopping(of),
            Incoming::Sessions(reply) => self.answer_sessions(&reply),
            Incoming::Activity { sessions, reply } => self.answer_activity(&sessions, &reply),
            Incoming::HoldSiblings { session, reply } => {
                let _ = reply.send(self.hold_siblings(&session));
            }
            Incoming::Claim(root, reply) => {
                let _ = reply.send(self.claims.insert(root, self.events.clone()));
            }
            Incoming::Unclaim(id) => self.claims.remove(id),
            Incoming::CloseIdle {
                claim,
                sessions,
                destination,
                agree_by,
                reply,
            } => self.close_idle(claim, sessions, destination, agree_by, reply),
            Incoming::Vacated(vacated) => self.settle_vacated(*vacated),
            Incoming::Left(left) => self.settle_left(*left),
            Incoming::CloseUnclaimed {
                session,
                opener,
                reply,
            } => {
                let _ = reply.send(self.close_unclaimed(session, opener));
            }
            Incoming::Shutdown => return ControlFlow::Break(Stop::Shutdown),
        }
        ControlFlow::Continue(())
    }

    pub(crate) fn adopt(&mut self, session: AdoptedSession) -> Result<Adoption, AdoptError> {
        if self.stopping {
            return Err(AdoptError::Closed);
        }
        let id = SessionId::from(session.resources.session.id().to_string());
        if self.sessions.contains_key(&id) || self.failed.contains_key(&id) {
            return Err(AdoptError::AlreadyHosted);
        }
        if session.events.snapshot().session_id != Some(session.resources.session.id()) {
            return Err(AdoptError::WrongSession);
        }
        let mut state = SessionState::adopted(session, Arc::clone(&self.params.model_policy));
        let outbound = state.outbound.clone();
        if let Some(activity) = &self.activity {
            state.outbound.report_activity(&id, Arc::clone(activity));
        }
        state.start_pump(self.events.clone(), None);
        self.sessions
            .insert(id.clone(), SessionSlot::Active(Box::new(state)));
        Ok(Adoption {
            session: id,
            outbound,
            events: self.events.clone(),
        })
    }

    /// Starts the session a native client opens as an ACP client's start would, refusing one
    /// the host already runs. The client hears how it went once it settles.
    fn open_native(&mut self, NativeOpen { open, tab, reply }: NativeOpen) {
        let attaches = matches!(open, Open::Attach { .. });
        let opened = match open {
            Open::New { cwd } => Ok((
                SessionRef::generate(),
                StartRequest::New(NewSessionRequest::new(cwd)),
            )),
            Open::Load { session, cwd } => Ok((
                SessionRef::from_id(session),
                StartRequest::Resume {
                    cwd,
                    mcp_servers: Vec::new(),
                    leaves_notice: false,
                },
            )),
            Open::Fork {
                source,
                item_id,
                cwd,
            } => self
                .native_fork(source, item_id, cwd)
                .map(|request| (SessionRef::generate(), request)),
            Open::Attach {
                session,
                lease,
                cwd,
                plan,
            } if lease.id() == session.id => Ok((
                SessionRef::from_id(session.id),
                StartRequest::Attach {
                    cwd,
                    lease,
                    session,
                    plan,
                },
            )),
            Open::Attach { .. } => Err(invalid_request(FOREIGN_LEASE)),
        };
        let admitted = opened.and_then(|(session, request)| {
            let sid = SessionId::from(session.to_string());
            match self.events.upgrade().filter(|_| !self.stopping) {
                None => Err(internal(SHUTTING_DOWN)),
                Some(_) if self.runs(&sid) => Err(invalid_request(ALREADY_OPEN)),
                Some(events) => self
                    .admit_start(request.cwd())
                    .map(|()| (events, sid, session, request)),
            }
        });
        let (events, sid, session, request) = match admitted {
            Ok(admitted) => admitted,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let opener = ConnectionId::next();
        let ctx = StartContext {
            params: Arc::clone(&self.params),
            client: native_profile(),
            connection: Outbound::unattached(),
            storage: self.storage.clone(),
            model_specs: self.model_specs.get().to_vec(),
            default_model: self.default_model.clone(),
            events,
            claimed: self.claims.roots(),
            policy: None,
            tab: Some(tab),
        };
        self.sessions.insert(
            sid.clone(),
            SessionSlot::Starting {
                cwd: request.cwd().to_path_buf(),
                queued: Vec::new(),
                opener,
                closes_unclaimed: false,
            },
        );
        self.native_opens
            .insert(sid, NativeReply { reply, attaches });
        let caller = Caller {
            connection: opener,
            request: RequestId::Null,
        };
        spawn_start(ctx, caller, session, request);
    }

    /// Whether the host runs `session`, or hands it to the tab that attached it while it runs.
    fn runs(&self, session: &SessionId) -> bool {
        self.sessions.contains_key(session)
            || self.failed.contains_key(session)
            || self
                .attached
                .get(session)
                .is_some_and(|handle| handle.strong_count() > 0)
    }

    /// The start of a fork of `source`, which a session this host runs writes from its
    /// conversation as it holds it, and a stored one from what it saved, as an ACP client's
    /// fork does. A source still starting or closing is refused for now.
    fn native_fork(
        &self,
        source: CaudraId,
        before: Option<CaudraId>,
        cwd: PathBuf,
    ) -> Result<StartRequest, AcpError> {
        let source = SessionRef::from_id(source);
        let sid = SessionId::from(source.to_string());
        if let Some(failure) = self.failed.get(&sid) {
            return Err(failure.refusal());
        }
        let request = ForkSessionRequest::new(sid.clone(), cwd);
        match self.sessions.get(&sid) {
            None => Ok(StartRequest::Fork {
                source,
                request,
                before,
            }),
            Some(SessionSlot::Active(state)) => Ok(StartRequest::LiveFork(Box::new(LiveFork {
                source: sid,
                model: state.model.clone(),
                cwd: state.cwd.clone(),
                request,
                before,
            }))),
            Some(SessionSlot::Stopping { .. }) => Err(still_stopping(&sid)),
            Some(SessionSlot::Starting { .. } | SessionSlot::Closing { .. }) => {
                Err(source_settling())
            }
        }
    }

    fn withdraw(&mut self, session: SessionId, outbound: &Outbound) {
        if !matches!(self.sessions.get(&session), Some(SessionSlot::Active(state))
            if matches!(state.owner, Owner::Adopted { .. }) && state.outbound.same_as(outbound))
        {
            return;
        }
        if let Some(SessionSlot::Active(state)) = self.sessions.remove(&session) {
            smol::spawn(async move {
                state.stop().await;
            })
            .detach();
            self.claims.closed(&session);
        }
    }

    /// Starts reading and writing a host connection, which the server owns
    /// from now on.
    fn connect(
        &mut self,
        connection: ConnectionId,
        (input, output): (Input, Output),
        max_line: usize,
        controller: Option<String>,
        policy: Option<PolicySource>,
    ) {
        let (Hosting::Shared { budget }, Some(events)) = (self.hosting, self.events.upgrade())
        else {
            return;
        };
        let (outbound, frames) = Outbound::connection(connection, budget, max_line);
        if let Some(label) = controller {
            outbound.attribute(label);
        }
        let writer = spawn_writer(connection, frames, output, self.events.clone());
        let reader = smol::spawn(async move {
            if let Err(error) = read_from(connection, input, events).await {
                warn!(%connection, %error, "ACP connection input failed");
            }
        });
        self.connections.insert(
            connection,
            Connection {
                outbound,
                client: None,
                io: Some(Io { reader, writer }),
                replaying: None,
                policy: policy.as_ref().map(|source| Arc::new(source().connection)),
                policy_source: policy,
            },
        );
    }

    /// Reaches `connection` alone, while it is connected.
    pub(crate) fn reach(&self, connection: ConnectionId) -> Option<&Outbound> {
        let reached = self.connections.get(&connection).map(|c| &c.outbound);
        if reached.is_none() {
            debug!(%connection, "dropped a frame for a closed connection");
        }
        reached
    }

    pub(crate) fn respond(&self, caller: Caller, result: Result<AgentResponse, AcpError>) {
        if let Some(outbound) = self.reach(caller.connection) {
            outbound.respond(caller.request, result);
        }
    }

    /// A host drops the connection, cancelling its reader and writer, and
    /// detaches it from every session, which runs on. The single connection
    /// keeps its sessions until the loop ends.
    pub(crate) fn disconnect(&mut self, connection: ConnectionId) {
        if self.hosting == Hosting::Single {
            return;
        }
        let Some(gone) = self.connections.remove(&connection) else {
            return;
        };
        self.model_specs.forget(connection);
        if let Some(queued_bytes) = gone.outbound.fell_behind() {
            let sessions: Vec<&SessionId> = self
                .sessions
                .iter()
                .filter(|(_, slot)| {
                    matches!(slot, SessionSlot::Active(state) if state.outbound.attached(connection))
                })
                .map(|(session, _)| session)
                .collect();
            warn!(%connection, ?sessions, queued_bytes, "{CUT_OFF}");
        }
        for slot in self.sessions.values() {
            if let SessionSlot::Active(state) = slot {
                state.detach(connection);
            }
        }
    }

    /// Discovery lands in batches after the client built its selector from the
    /// offline list, so every batch that adds something announces the fuller
    /// list, to each session and, once initialized, as the model catalog.
    /// A listing can also bring the first model with an account, so the
    /// default is looked at again.
    pub(crate) fn refresh_models(&mut self, batch: Vec<String>) {
        // Merged even with no session yet, since session/new builds its selector from this list.
        if !self.model_specs.merge(batch) {
            return;
        }
        for slot in self.sessions.values_mut() {
            if let SessionSlot::Active(session) = slot {
                session.announce_options(self.model_specs.get());
            }
        }
        self.announce_catalog();
        self.revisit_default();
    }

    /// The agent already runs the new model, so the session only follows it
    /// and tells the client.
    pub(crate) fn follow_reroute(&mut self, session: &SessionId, spec: &str) {
        let Some(SessionSlot::Active(state)) = self.sessions.get_mut(session) else {
            return;
        };
        match Model::from_spec(spec) {
            Ok(model) => {
                state.follow_model(model);
                state.announce_options(self.model_specs.get());
            }
            Err(error) => warn!(%session, spec, %error, "rerouted model does not resolve"),
        }
    }

    /// The caller hears how the start went, ahead of everything a started
    /// session sends. Only a session still starting settles: a start
    /// reported for any other keeps the runtime it could not stop, and stops
    /// the session it started rather than leave it running unseen.
    pub(crate) fn settle_start(&mut self, outcome: StartOutcome) {
        let StartOutcome {
            caller,
            session,
            result,
            failure,
        } = outcome;
        if let Some(failure) = failure {
            self.retain_failed(failure);
        }
        let native = self.native_opens.remove(&session);
        let Some(SessionSlot::Starting {
            queued,
            opener,
            closes_unclaimed,
            ..
        }) = self.sessions.get_mut(&session)
        else {
            error!(%session, "ACP start settled for a session that is not starting");
            if let Ok(started) = result {
                smol::spawn(close_unrun(started.state)).detach();
            }
            return;
        };
        let (queued, opener, closes_unclaimed) = (mem::take(queued), *opener, *closes_unclaimed);
        self.sessions.remove(&session);
        match (result, native) {
            (Ok(started), native) => self.activate(&session, caller, started, native),
            (Err(error), Some(native)) => {
                let _ = native.reply.send(Err(error));
            }
            (Err(error), None) => self.respond(caller, Err(error)),
        }
        for Queued { from, message } in queued {
            self.handle_message(from, message);
        }
        if closes_unclaimed && self.close_unclaimed(session.clone(), opener) {
            info!(%session, "closed a session no page attached to once it started");
        }
    }

    /// Runs the started session, answering `native` with its attachment when a native client
    /// opened it, else the ACP client that asked.
    fn activate(
        &mut self,
        session: &SessionId,
        caller: Caller,
        started: Started,
        native: Option<NativeReply>,
    ) {
        let (native, leased) = match native {
            Some(NativeReply {
                reply,
                attaches: true,
            }) if !self.serves_tabs() => return self.hand_over(session, started.state, &reply),
            Some(NativeReply { reply, attaches }) => (Some(reply), attaches),
            None => (None, false),
        };
        let Started {
            mut state,
            response,
            initial_cost,
            info,
            updates,
        } = started;
        if native.is_none() {
            // Its own write, so the client reads it ahead of anything the session sends.
            state.outbound.respond_flushed(caller.request, Ok(response));
        }
        if let Hosting::Shared { .. } = self.hosting {
            if let Some(handle) = state.owner.spawned() {
                state.outbound.keep_runs(handle.saved_run.clone());
            }
            if let Some(activity) = self.activity.as_ref().filter(|_| !self.serves_tabs()) {
                state
                    .outbound
                    .report_activity(session, Arc::clone(activity));
            }
            // The caller may have gone while the session started.
            state
                .outbound
                .detach(|id| !self.connections.contains_key(&id));
        } else if let Some(handle) = state.owner.spawned() {
            state.outbound.keep_run_output(handle.saved_run.clone());
        }
        state.announce_commands();
        if let Some(info) = info {
            state.outbound.session_info(session, info, None);
        }
        for update in updates {
            state.outbound.session_update(session, update);
        }
        if let Some(mcp) = state.mcp.current() {
            announce_when_ready(mcp, session.clone(), self.events.clone());
        }
        // Before the pump takes the first subscription, so the client's starts beside it.
        let deserted = native.is_some_and(|native| {
            let attachment = state.owner.attach_native().map(|mut attachment| {
                if leased {
                    attachment.session =
                        Some(AttachedSession::slot(&mut state, self.events.clone()));
                }
                attachment
            });
            attachment.is_none_or(|attachment| native.send(Ok(attachment)).is_err())
        });
        state.start_pump(self.events.clone(), initial_cost);
        if deserted && let Some(events) = self.events.upgrade() {
            warn!(%session, "closing a session whose native client left while it started");
            return self.close_quietly(session.clone(), state, events);
        }
        self.sessions
            .insert(session.clone(), SessionSlot::Active(Box::new(state)));
    }

    /// Hands a tab the session it attached, which the host keeps no slot of. One the tab left
    /// while it started stops.
    fn hand_over(
        &mut self,
        session: &SessionId,
        state: SessionState,
        reply: &Sender<Result<NativeAttachment, AcpError>>,
    ) {
        let running = match &state.owner {
            Owner::Spawned { handle, .. } => Arc::downgrade(handle),
            Owner::Adopted { .. } => Weak::new(),
        };
        match NativeAttachment::attached(state) {
            Ok(attachment) => {
                self.attached.retain(|_, handle| handle.strong_count() > 0);
                self.attached.insert(session.clone(), running);
                if let Err(SendError(Ok(attachment))) = reply.send(Ok(attachment)) {
                    warn!(%session, "stopping a session whose tab left while it attached");
                    drop(attachment);
                }
            }
            Err(state) => {
                error!(%session, "an attached session started without its first events");
                let _ = reply.send(Err(internal(START_FAILED)));
                smol::spawn(close_unrun(*state)).detach();
            }
        }
    }

    /// The session is gone by now, so what waited on it sees that, and one
    /// that was still stopping opens again. The outcome of a close the
    /// session is no longer in changes nothing, but a runtime that would not
    /// stop still fails the host's stop.
    pub(crate) fn settle_close(&mut self, outcome: CloseOutcome) {
        let CloseOutcome {
            of: CloseOf {
                session,
                incarnation,
            },
            failure,
        } = outcome;
        let current = self
            .sessions
            .get(&session)
            .and_then(SessionSlot::incarnation);
        if current != Some(incarnation) {
            warn!(%session, ?incarnation, ?current, "ACP close ended for a close the session is no longer in");
            self.stranded.extend(failure);
            return;
        }
        let queued = match self.sessions.remove(&session) {
            Some(SessionSlot::Closing { queued, .. }) => queued,
            #[cfg(test)]
            Some(SessionSlot::Stopping { .. }) if let Some(stopped) = &self.params.stopped => {
                let _ = stopped.send(session.clone());
                Vec::new()
            }
            _ => Vec::new(),
        };
        if let Some(failure) = failure {
            self.retain_failed(failure);
        }
        self.claims.closed(&session);
        for Queued { from, message } in queued {
            self.handle_message(from, message);
        }
    }

    /// `session` did not stop in time and stops on: it keeps its directory,
    /// so it holds its worktree, and refuses what was queued behind it, and
    /// all that comes, until its stop ends. A removal waiting on it hears it
    /// still runs there.
    fn settle_still_stopping(
        &mut self,
        CloseOf {
            session,
            incarnation,
        }: CloseOf,
    ) {
        let Some(SessionSlot::Closing {
            cwd,
            queued,
            incarnation: closing,
        }) = self.sessions.get_mut(&session)
        else {
            return error!(%session, "ACP stop outlasted its time for a session that is not closing");
        };
        if *closing != incarnation {
            return warn!(%session, ?incarnation, current = ?closing, "ACP stop outlasted its time for a close the session is no longer in");
        }
        let slot = SessionSlot::Stopping {
            cwd: cwd.take(),
            incarnation,
        };
        let queued = mem::take(queued);
        self.sessions.insert(session.clone(), slot);
        warn!(%session, within = ?self.stop_within, "session did not stop in time; it stops on in the background");
        self.claims.stopping(&session);
        for Queued { from, message } in queued {
            self.handle_message(from, message);
        }
    }

    /// Has each of `sessions` leave the worktree the removal holding `claim`
    /// takes, so no prompt it has not taken yet runs there, or none of them
    /// when one is busy or still stopping, which the removal hears instead.
    /// The owner of each adopted one is asked first, to agree by
    /// `agree_by`, as [`Self::settle_vacated`] says, and moves its tab to
    /// `destination` when it can. Those this host runs close in one step,
    /// each connection
    /// attached to one hearing why. The removal hears back once each has
    /// left, or one is still stopping, and not at all once its claim is
    /// gone.
    fn close_idle(
        &mut self,
        claim: u64,
        sessions: Vec<SessionId>,
        destination: Option<PathBuf>,
        agree_by: Instant,
        reply: Sender<IdleClose>,
    ) {
        let (Some(claimed), Some(events)) = (self.claims.get(claim), self.events.upgrade()) else {
            return;
        };
        let root = claimed.root().to_path_buf();
        if let Some(busy) = self.busy_among(&sessions) {
            let _ = reply.send(busy);
            return;
        }
        let (answered, answering) = flume::unbounded();
        for session in &sessions {
            let Some(SessionSlot::Active(state)) = self.sessions.get(session) else {
                continue;
            };
            if !state.owner_leaves() {
                continue;
            }
            let (order, leave) = Leave::pair();
            let root = root.clone();
            let destination = destination.clone();
            let agreeing = state.owner.command(move |reply| SessionCommand::Vacate {
                root,
                destination,
                deadline: agree_by,
                leave,
                reply,
            });
            let answered = answered.clone();
            let session = session.clone();
            state.owner.dispatch(async move {
                let answer = agreeing.await;
                let _ = answered.send(Agreement {
                    session,
                    order,
                    answer,
                });
            });
        }
        drop(answered);
        if answering.is_disconnected() {
            let closing = self.close_spawned(&root, sessions, &events);
            self.claims.wait(claim, closing, Vec::new(), reply);
            return;
        }
        let events = self.events.clone();
        smol::spawn(async move {
            let mut agreements = Vec::new();
            while let Ok(agreement) = answering.recv_async().await {
                agreements.push(agreement);
            }
            if let Some(events) = events.upgrade() {
                let _ = events.send(Incoming::Vacated(Box::new(Vacated {
                    claim,
                    sessions,
                    agreements,
                    reply,
                })));
            }
        })
        .detach();
    }

    /// What a removal hears when any of `sessions` still runs: busy, or
    /// closed but still stopping.
    fn busy_among(&self, sessions: &[SessionId]) -> Option<IdleClose> {
        let held = |holding: fn(&SessionSlot) -> bool| -> Option<Vec<CaudraId>> {
            let mut held = sessions
                .iter()
                .filter(|session| self.sessions.get(session).is_some_and(holding))
                .peekable();
            held.peek()?;
            Some(held.filter_map(|session| session.0.parse().ok()).collect())
        };
        let (working, stopping) = (held(SessionSlot::busy), held(SessionSlot::stopping));
        (working.is_some() || stopping.is_some()).then(|| IdleClose::Busy {
            working: working.unwrap_or_default(),
            stopping: stopping.unwrap_or_default(),
        })
    }

    /// Closes each of `sessions` this host runs, told to leave `root`
    /// first, and returns those of them still closing, an adopted one among
    /// them until its owner withdraws it.
    fn close_spawned(
        &mut self,
        root: &Path,
        sessions: Vec<SessionId>,
        events: &Sender<Incoming>,
    ) -> HashSet<SessionId> {
        let mut closing = HashSet::new();
        for session in sessions {
            if let Some(SessionSlot::Active(state)) = self.sessions.get(&session)
                && !state.owner_leaves()
            {
                // The owner this host runs takes the command at once and is
                // told to go with it, so it takes no prompt until it stops.
                // Its agreement is never read, so nothing waits on it.
                let (order, leave) = Leave::pair();
                let left = root.to_path_buf();
                drop(state.owner.command(|reply| SessionCommand::Vacate {
                    root: left,
                    destination: None,
                    deadline: Instant::now(),
                    leave,
                    reply,
                }));
                drop(order.go());
                self.close_left(&session, root, events);
            }
            if self.sessions.contains_key(&session) {
                closing.insert(session);
            }
        }
        closing
    }

    /// Closes `session`, which left `root` for a removal, each connection attached to it
    /// hearing why.
    fn close_left(&mut self, session: &SessionId, root: &Path, events: &Sender<Incoming>) {
        if let Some(SessionSlot::Active(state)) = self.sessions.remove(session) {
            let notice = json!({"sessionId": session, "worktree": root.to_string_lossy()});
            state.outbound.notify_ext(SESSION_CLOSED_METHOD, notice);
            self.close_quietly(session.clone(), *state, events.clone());
        }
    }

    /// Goes on with a removal once the owners of its adopted sessions have
    /// answered. Should one say it is busy or leaving for another removal,
    /// or one this host runs have become busy meanwhile, the removal hears
    /// the session works there, nothing closes, and each owner that agreed
    /// stays, its order dropped. Otherwise those this host runs close, and
    /// each owner is told to go, as [`Self::settle_left`] goes on.
    fn settle_vacated(&mut self, vacated: Vacated) {
        let Vacated {
            claim,
            sessions,
            agreements,
            reply,
        } = vacated;
        let (Some(claimed), Some(events)) = (self.claims.get(claim), self.events.upgrade()) else {
            return;
        };
        let root = claimed.root().to_path_buf();
        let mut orders = Vec::new();
        let mut working = Vec::new();
        let mut refused = false;
        for Agreement {
            session,
            order,
            answer,
        } in agreements
        {
            match answer {
                Ok(()) => orders.push((session, order)),
                Err(ControlError::Closed) => {}
                Err(ControlError::Busy { session_id }) => {
                    refused = true;
                    working.push(session_id);
                }
                Err(_) => {
                    refused = true;
                    working.extend(session.0.parse::<CaudraId>().ok());
                }
            }
        }
        if refused {
            let _ = reply.send(IdleClose::Busy {
                working,
                stopping: Vec::new(),
            });
            return;
        }
        if let Some(busy) = self.busy_among(&sessions) {
            let _ = reply.send(busy);
            return;
        }
        let closing = self.close_spawned(&root, sessions, &events);
        let going: Vec<_> = orders
            .into_iter()
            .map(|(session, order)| (session, order.go()))
            .collect();
        let events = self.events.clone();
        smol::spawn(async move {
            let mut answers = Vec::new();
            for (session, gone) in going {
                answers.push((session, gone.await));
            }
            if let Some(events) = events.upgrade() {
                let _ = events.send(Incoming::Left(Box::new(Left {
                    claim,
                    closing,
                    answers,
                    reply,
                })));
            }
        })
        .detach();
    }

    /// The removal holding `claim` hears that a session works there when
    /// its owner, told to go, could not, and otherwise waits for the
    /// sessions still closing. One its owner moved out in place works on
    /// here from where it moved to, and the removal hears it moved. One
    /// that left closed and still runs here, as a tab session whose front
    /// end let it go, closes.
    fn settle_left(&mut self, left: Left) {
        let Left {
            claim,
            mut closing,
            answers,
            reply,
        } = left;
        let (Some(claimed), Some(events)) = (self.claims.get(claim), self.events.upgrade()) else {
            return;
        };
        let root = claimed.root().to_path_buf();
        let mut failed = Vec::new();
        let mut moved = Vec::new();
        for (session, answer) in answers {
            match answer {
                Ok(Departed::Moved(cwd)) => {
                    closing.remove(&session);
                    if let Some(SessionSlot::Active(state)) = self.sessions.get_mut(&session) {
                        state.cwd = cwd;
                    }
                    moved.extend(session.0.parse::<CaudraId>().ok());
                }
                Ok(Departed::Closed) => {
                    self.close_left(&session, &root, &events);
                    if self.sessions.contains_key(&session) {
                        closing.insert(session);
                    }
                }
                Err(ControlError::Closed) => {}
                Err(_) => failed.push(session),
            }
        }
        if !failed.is_empty() {
            let working = failed
                .iter()
                .filter_map(|session| session.0.parse().ok())
                .collect();
            let _ = reply.send(IdleClose::Busy {
                working,
                stopping: Vec::new(),
            });
            return;
        }
        closing.retain(|session| self.sessions.contains_key(session));
        self.claims.wait(claim, closing, moved, reply);
    }

    /// Closes `session` if `opener` opened it, it is idle, and no other
    /// connection ever attached to it. One `opener` is still starting
    /// closes so once started. Whether it closed now.
    fn close_unclaimed(&mut self, session: SessionId, opener: ConnectionId) -> bool {
        let unclaimed = match self.sessions.get_mut(&session) {
            Some(SessionSlot::Starting {
                opener: starting_for,
                closes_unclaimed,
                ..
            }) if *starting_for == opener => {
                *closes_unclaimed = true;
                false
            }
            Some(SessionSlot::Active(state)) => {
                state.outbound.expire_unclaimed(opener) && !state.busy()
            }
            _ => false,
        };
        let Some(events) = self.events.upgrade().filter(|_| unclaimed) else {
            return false;
        };
        let Some(SessionSlot::Active(state)) = self.sessions.remove(&session) else {
            return false;
        };
        self.close_quietly(session, *state, events);
        true
    }

    /// Closes `state`, taken out of its slot, without answering anyone, the
    /// session closing meanwhile.
    fn close_quietly(&mut self, session: SessionId, state: SessionState, events: Sender<Incoming>) {
        let incarnation = self.incarnation.take();
        let slot = SessionSlot::Closing {
            cwd: Some(state.cwd.clone()),
            queued: Vec::new(),
            incarnation,
        };
        self.sessions.insert(session, slot);
        spawn_quiet_close(events, state, self.stop_within, incarnation);
    }

    /// Closes the slot of a tab's session as [`Self::close_quietly`] does, letting `closed` go
    /// once the close ended.
    pub(crate) fn close_tab_slot(
        &mut self,
        session: SessionId,
        state: SessionState,
        events: Sender<Incoming>,
        release: LeaseRelease,
        closed: Sender<()>,
    ) {
        let incarnation = self.incarnation.take();
        let slot = SessionSlot::Closing {
            cwd: Some(state.cwd.clone()),
            queued: Vec::new(),
            incarnation,
        };
        self.sessions.insert(session, slot);
        spawn_tab_close(
            events,
            state,
            self.stop_within,
            release,
            incarnation,
            closed,
        );
    }

    fn answer_sessions(&self, reply: &Sender<Vec<OpenSession>>) {
        let _ = reply.send(self.open_sessions());
    }

    /// What each of `sessions` the host has open is doing, leaving out
    /// those it has not.
    fn answer_activity(&self, sessions: &[SessionId], reply: &Sender<Vec<(CaudraId, Activity)>>) {
        let activity = sessions
            .iter()
            .filter_map(|session| {
                let doing = self.sessions.get(session)?.activity();
                Some((session.0.parse().ok()?, doing))
            })
            .collect();
        let _ = reply.send(activity);
    }

    fn hold_siblings(&self, session: &SessionId) -> Option<SiblingHold> {
        let Some(SessionSlot::Active(target)) = self.sessions.get(session) else {
            return None;
        };
        let holds = self
            .sessions
            .iter()
            .filter(|(id, _)| *id != session)
            .filter_map(|(_, slot)| match slot {
                // A session still starting there counts as working.
                SessionSlot::Starting { cwd, .. } => (*cwd == target.cwd).then_some(None),
                SessionSlot::Active(sibling) if target.shares_workspace(sibling) => {
                    Some(sibling.hold_still())
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Box::new(holds))
    }

    /// Every session whose lease this host holds: those starting, running,
    /// closing, or still stopping here, and a stored session being deleted,
    /// which has no directory since it never opened here.
    pub(crate) fn open_sessions(&self) -> Vec<OpenSession> {
        self.sessions
            .iter()
            .filter_map(|(id, slot)| {
                let cwd = match slot {
                    SessionSlot::Starting { cwd, .. } => Some(cwd),
                    SessionSlot::Active(state) if !self.serves(state) => return None,
                    SessionSlot::Active(state) => Some(&state.cwd),
                    SessionSlot::Closing { cwd, .. } | SessionSlot::Stopping { cwd, .. } => {
                        cwd.as_ref()
                    }
                };
                Some(OpenSession {
                    id: id.0.parse().ok()?,
                    cwd: cwd.cloned(),
                })
            })
            .collect()
    }

    pub(crate) fn retain_failed(&mut self, failure: FailedRuntime) {
        error!(
            session = %failure.session,
            error = %failure.error,
            "session runtime did not shut down; refusing that session until restart"
        );
        self.failed.insert(failure.session.clone(), failure);
    }

    /// Cancels every running turn, answers every prompt still owed, and stops
    /// each agent, its MCP servers, and its runtime. Each runtime that would
    /// not stop, earlier or now, fails the stop, as does a session still
    /// stopping by then, or once its time to stop runs out now, which stops
    /// on in the background.
    async fn close_all(&mut self) -> Vec<FailedRuntime> {
        let mut failures: Vec<FailedRuntime> = self
            .failed
            .drain()
            .map(|(_, failure)| failure)
            .chain(self.stranded.drain(..))
            .collect();
        for (session, entry) in self.sessions.drain() {
            match entry {
                SessionSlot::Active(state) => match close_session(*state, self.stop_within).await {
                    Closed::Stopped(failure) => failures.extend(failure),
                    Closed::StillStopping(stopping) => {
                        stop_on(stopping);
                        failures.push(FailedRuntime::still_stopping(session));
                    }
                },
                SessionSlot::Stopping { .. } => {
                    failures.push(FailedRuntime::still_stopping(session))
                }
                SessionSlot::Starting { .. } | SessionSlot::Closing { .. } => {}
            }
        }
        failures
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io;
    use std::mem;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use agent_client_protocol_schema::v1::{AgentResponse, ErrorCode, SessionId};
    use caudra_agent::session::control::{
        ControlCapabilities, ControlError, ControlReply, Departed, Leave, QueueRequest,
        SessionCommand, SessionControl, SessionController, SessionRequest, VacateRequest, Verdict,
    };
    use caudra_agent::session::{
        EnvelopeSender, SessionEvents, SessionReadResources, SessionResourceSlot, SessionSnapshot,
    };
    use caudra_agent::types::AgentEvent;
    use caudra_agent::worktree::CLOSING_WITHIN;
    use caudra_agent::{AgentMode, AnswerBroker, Envelope, StoredSession};
    use caudra_providers::accounts::{Reroute, RerouteReason};
    use caudra_providers::{Message, Model, ThinkingConfig};
    use caudra_storage::id::{CaudraId, SessionRef};
    use caudra_storage::sessions::{OpenSession, SessionLease};
    use flume::Receiver;
    use serde_json::{Value, json};
    use smol::future;
    use test_case::test_case;

    use super::{
        AcpHost, CUT_OFF, Discovery, Hosting, Inbound, Incoming, NativeReply, SessionSlot,
        shutdown_result,
    };
    use crate::activity::ActivityChange;
    use crate::adopting::{NewSessionError, NewSessionHandoff, SessionOwnership};
    use crate::catalog::{MODELS_CHANGED, MODELS_LIST};
    use crate::claims::{
        Activity, Agreement, ClaimedRoot, IdleClose, Left, SESSION_CLOSED_METHOD, Vacated,
        WorktreeClaim,
    };
    use crate::commands::COMPACT_COMMAND;
    use crate::errors::{
        BEING_REMOVED, DATA_DETAILS, SHUTTING_DOWN, SOURCE_SETTLING, START_FAILED, STILL_STOPPING,
        TRY_AGAIN_ERROR_CODE, internal,
    };
    use crate::lifecycle::{
        CloseOf, CloseOutcome, FailedRuntime, Incarnation, STOP_WITHIN, StartOutcome, StartStep,
        Started, close_session,
    };
    use crate::outbound::ConnectionId;
    use crate::owner::{
        AdoptError, AdoptedSession, NativeAttachment, SessionResources, SessionView,
    };
    use crate::session::SessionState;
    use crate::test_support::{
        AVAILABLE_COMMANDS_UPDATE, AgentQueue, CANCELLED, Connected, CountingGuard,
        DISCOVERED_SPEC, FRAME_TIMEOUT, GUARD_REFUSED, HeldStarts, OFFLINE_SPEC, PROMPT_ID,
        RefusingGuard, SECOND_PROMPT_ID, SELECTED_SPEC, StopsInto, TestAccounts, TestServer,
        caller, control_request, history_items, logged, owe, permission_manager, project_dir,
        settled, state_dir, test_params,
    };
    use crate::transport::FELL_BEHIND;
    use crate::{AcpRuntime, AcpRuntimeGuard, locked, methods, translate};

    const START_REQUEST_ID: i64 = 3;
    const REPLAY_RUN: u64 = 1;
    const TITLE: &str = "Rename foo to bar";
    const RESTORED_USED: u32 = 1_200;
    const RESTORED_WINDOW: u32 = 200_000;
    const RESTORED_COST: f64 = 0.5;
    const USAGE_UPDATE: &str = "usage_update";
    const WAITING_TEXT: &str = "sent before the session was announced";
    const CUT_BUDGET: usize = 1024;
    const ACTIVE_DIR: &str = "/projects/active";
    const STARTING_DIR: &str = "/projects/starting";
    const CLOSING_DIR: &str = "/projects/closing";
    const WORKTREE_DIR: &str = "/projects/worktree";
    const MAIN_DIR: &str = "/projects/main";
    const OWNER_REFUSAL: &str = "the owner could not leave the worktree";
    const PROMPT_TEXT: &str = "carry on";
    const UNREADABLE_ID: &str = "not-a-caudra-id";
    const RESOURCE_NOT_FOUND: i64 = -32002;
    const SESSION_PROMPT: &str = "session/prompt";
    const NOT_CLOSING: &str = "an idle session must be closing once the loop took the request";
    const VACATE_EXPECTED: &str = "a removal must ask an adopted session's owner to leave";
    const GO_EXPECTED: &str = "an owner that agreed must be told to go once every owner agreed";
    const STAY_EXPECTED: &str = "an owner that agreed must be told to stay once another refused";
    const SPAWNED_CLOSED: &str =
        "a session this host runs must stay open while a removal is refused";
    const OPENED_WHILE_REMOVED: &str = "no tab may open in a worktree being removed";
    const CLOSED_BESIDE_BUSY: &str = "a busy session must keep the idle ones beside it open";
    const FAILED_HOLDS_LEASE: &str =
        "a runtime that would not stop must not keep the session lease";
    const WAIT_LEFT_BEHIND: &str = "a removal whose claim is gone must leave no wait behind";
    const NEVER_CLOSED: &str = "the close must finish once the session stops";
    const SESSION_LOAD: &str = "session/load";
    const GIVEN_UP_REMOVALS: usize = 3;
    const BEFORE_START: &str = "published before the session started";
    const AFTER_START: &str = "published once the session runs";
    const AGENT_MESSAGE_CHUNK: &str = "agent_message_chunk";
    const NOT_ATTACHED: &str = "the native client is handed its session once it started";
    const SHORT_STOP: Duration = Duration::from_millis(50);
    const NOT_STARTED_AGAIN: &str = "a load must start a session once its stop ended";
    const REPLACED_SLOT_SETTLED: &str =
        "a close's late outcome must leave the slot that replaced it as it is";
    const STOPPED_CLEANLY: &str =
        "a host's stop must fail while it keeps a runtime that would not stop";
    const NEVER_DROPPED: &str = "the late failure's runtime must be let go";
    const EXECUTOR_HELD: &str = "a runtime let go must not hold up the executor";
    const CLOSED_ANOTHER_OPENING: &str =
        "a preload's expiry must leave an opening of the session it did not make";
    const NEVER_FREED: &str = "a preload closed once started must free its lease";

    #[test_case(false; "withdraw")]
    #[test_case(true; "shutdown")]
    fn an_adopted_owner_keeps_running_without_guard_or_lease_transfer(shutdown: bool) {
        smol::block_on(async {
            let storage = state_dir();
            let session = SessionRef::from(CaudraId::generate());
            let lease = SessionLease::acquire(&storage, session.id()).unwrap();
            let stopped = Arc::new(AtomicUsize::new(0));
            let runtime = AcpRuntime {
                guard: Some(Box::new(CountingGuard(Arc::clone(&stopped)))),
                ..AcpRuntime::default()
            };
            let (control, commands) = SessionController::channel(ControlCapabilities::all());
            let control = Arc::new(control);
            let native = smol::spawn(async move {
                while let Ok(request) = commands.recv_async().await {
                    match request {
                        SessionRequest::Command(SessionCommand::SetTitle { reply, .. }) => {
                            reply.send(Ok(()))
                        }
                        _ => panic!("the ACP adapter must not stop the external owner"),
                    }
                }
            });
            let events = SessionEvents::new(SessionSnapshot {
                session_id: Some(session.id()),
                ..SessionSnapshot::default()
            });
            let native_events = events.subscribe();
            let host = AcpHost::start(
                test_params(TestAccounts::new(true)),
                storage.clone(),
                Discovery::Off,
                CUT_BUDGET,
                STOP_WITHIN,
                None,
            );
            let adoption = settled(
                "adopt external session",
                host.adopt(AdoptedSession {
                    control: control.clone(),
                    events: events.clone(),
                    resources: SessionResources {
                        session: session.clone(),
                        live: SessionResourceSlot::new(SessionReadResources {
                            history: Arc::default(),
                            answers: Arc::new(AnswerBroker::default()),
                            background: None,
                            workflow: None,
                        }),
                        storage: storage.clone(),
                        permissions: permission_manager(),
                    },
                    cwd: PathBuf::from(project_dir()),
                    remote: false,
                    model: Model::from_spec(SELECTED_SPEC).unwrap(),
                    mode: AgentMode::Build,
                    thinking: ThinkingConfig::Off,
                    fast: false,
                    mcp: None,
                    runtime: SessionView::from(&runtime),
                    fork: None,
                }),
            )
            .await
            .unwrap();
            assert_eq!(host.sessions().await.len(), 1);
            if shutdown {
                settled("shutdown adopted host", host.shutdown())
                    .await
                    .unwrap();
                drop(adoption);
            } else {
                drop(adoption);
                assert!(host.sessions().await.is_empty());
                settled("shutdown withdrawn host", host.shutdown())
                    .await
                    .unwrap();
            }
            let (reply, answered) = ControlReply::channel();
            control
                .request(
                    SessionCommand::SetTitle {
                        title: TITLE.to_owned(),
                        reply,
                    }
                    .into(),
                )
                .unwrap();
            settled("external owner still answers", answered.recv_async())
                .await
                .unwrap()
                .unwrap();
            events
                .publish(Envelope {
                    event: AgentEvent::TextDelta {
                        text: TITLE.to_owned(),
                    },
                    run_id: REPLAY_RUN,
                    subagent: None,
                    workflow: None,
                    task: None,
                })
                .unwrap();
            assert!(native_events.try_recv_event().is_ok());
            assert!(!native.is_finished());
            assert_eq!(stopped.load(Ordering::SeqCst), 0);
            assert!(SessionLease::acquire(&storage, session.id()).is_err());
            drop(lease);
            drop(native);
        });
    }

    #[test]
    fn a_stopped_host_refuses_adoption_without_touching_the_owner() {
        let mut test = TestServer::with_session();
        test.server.stopping = true;
        let state = test.session();
        let (control, _commands) = SessionController::channel(ControlCapabilities::all());
        let session = AdoptedSession {
            control: Arc::new(control),
            events: state.owner.events().clone(),
            resources: SessionResources {
                session: state.owner.session().clone(),
                live: SessionResourceSlot::new(SessionReadResources {
                    history: Arc::default(),
                    answers: Arc::new(AnswerBroker::default()),
                    background: None,
                    workflow: None,
                }),
                storage: state_dir(),
                permissions: permission_manager(),
            },
            cwd: PathBuf::from(project_dir()),
            remote: false,
            model: state.model.clone(),
            mode: AgentMode::Build,
            thinking: ThinkingConfig::Off,
            fast: false,
            mcp: None,
            runtime: SessionView::default(),
            fork: None,
        };
        assert!(matches!(
            test.server.adopt(session),
            Err(AdoptError::Closed)
        ));
        assert_eq!(test.server.sessions.len(), 1);
    }

    /// A runtime whose guard, once dropped, says so, then waits until
    /// released.
    struct DropsOnRelease {
        dropping: flume::Sender<()>,
        released: flume::Receiver<()>,
    }

    impl AcpRuntimeGuard for DropsOnRelease {
        fn shutdown(&mut self) -> Result<(), String> {
            Ok(())
        }
    }

    impl Drop for DropsOnRelease {
        fn drop(&mut self) {
            let _ = self.dropping.send(());
            let _ = self.released.recv();
        }
    }

    fn hang_up(test: &mut TestServer, connection: ConnectionId) {
        assert!(
            test.server
                .handle_incoming(Incoming::Disconnected(connection))
                .is_continue()
        );
    }

    fn stop_writing(test: &mut TestServer, connection: ConnectionId) {
        let closed = Incoming::OutputClosed(connection, io::Error::other(FELL_BEHIND));
        assert!(test.server.handle_incoming(closed).is_continue());
    }

    /// A connection cut off for falling behind is reported once, with the
    /// sessions it was cut off from, whether its client hung up before its
    /// writer stopped or after.
    #[test_case([hang_up, stop_writing] ; "hung_up_first")]
    #[test_case([stop_writing, hang_up] ; "writer_stopped_first")]
    fn a_cut_off_connection_is_reported_with_its_sessions(
        closes: [fn(&mut TestServer, ConnectionId); 2],
    ) {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: CUT_BUDGET };
        let (connection, _frames) = test.connect_within(CUT_BUDGET);
        let outbound = test.server.reach(connection).unwrap().clone();
        test.session().outbound.join(&outbound);
        let title = TITLE.repeat(CUT_BUDGET);
        test.session()
            .outbound
            .session_info(&test.sid, translate::session_info(title, None), None);

        let logs = logged(|| {
            for close in closes {
                close(&mut test, connection);
            }
        });

        let reports: Vec<&str> = logs.lines().filter(|line| line.contains(CUT_OFF)).collect();
        assert!(
            matches!(reports[..], [report] if report.contains(test.sid.0.as_ref())),
            "{logs}"
        );
    }

    /// What starts, runs, or closes here holds its lease here, and so does a
    /// stored session being deleted, which runs nowhere.
    #[test]
    fn open_sessions_are_those_holding_a_lease_here() {
        let mut test = TestServer::with_session();
        test.session_mut().cwd = PathBuf::from(ACTIVE_DIR);
        let [starting, closing, deleting] = [(); 3].map(|()| CaudraId::generate());
        let slots = [
            (
                starting,
                SessionSlot::Starting {
                    cwd: PathBuf::from(STARTING_DIR),
                    queued: Vec::new(),
                    opener: ConnectionId::TEST,
                    closes_unclaimed: false,
                },
            ),
            (
                closing,
                SessionSlot::Closing {
                    cwd: Some(PathBuf::from(CLOSING_DIR)),
                    queued: Vec::new(),
                    incarnation: Incarnation::default(),
                },
            ),
            (
                deleting,
                SessionSlot::Closing {
                    cwd: None,
                    queued: Vec::new(),
                    incarnation: Incarnation::default(),
                },
            ),
        ];
        for (id, slot) in slots {
            test.server
                .sessions
                .insert(SessionId::from(id.to_string()), slot);
        }

        let mut open = test.server.open_sessions();

        open.sort_by_key(|session| session.id);
        let mut expected = [
            (test.sid.0.parse().unwrap(), Some(ACTIVE_DIR)),
            (starting, Some(STARTING_DIR)),
            (closing, Some(CLOSING_DIR)),
            (deleting, None),
        ]
        .map(|(id, cwd)| OpenSession {
            id,
            cwd: cwd.map(PathBuf::from),
        });
        expected.sort_by_key(|session| session.id);
        assert_eq!(open, expected);
    }

    /// A native fork of a session still starting or closing is refused as one to ask for again
    /// once the source settled.
    #[test_case(true; "starting")]
    #[test_case(false; "closing")]
    fn a_native_fork_of_a_settling_source_is_refused_for_now(starting: bool) {
        let mut test = TestServer::initialized();
        let source = CaudraId::generate();
        let slot = if starting {
            SessionSlot::Starting {
                cwd: PathBuf::from(STARTING_DIR),
                queued: Vec::new(),
                opener: ConnectionId::TEST,
                closes_unclaimed: false,
            }
        } else {
            SessionSlot::Closing {
                cwd: Some(PathBuf::from(CLOSING_DIR)),
                queued: Vec::new(),
                incarnation: Incarnation::default(),
            }
        };
        test.server.sessions.insert(
            SessionId::from(SessionRef::from_id(source).to_string()),
            slot,
        );

        let refused = test
            .server
            .native_fork(source, None, PathBuf::from(ACTIVE_DIR))
            .err()
            .expect("a settling source is refused");

        assert_eq!(refused.code, ErrorCode::Other(TRY_AGAIN_ERROR_CODE));
        assert_eq!(refused.data.unwrap()[DATA_DETAILS], SOURCE_SETTLING);
    }

    /// Claims the worktree the tests close sessions for, as a removal does,
    /// and asks the loop to close `sessions` there.
    fn close_for_removal(
        test: &mut TestServer,
        sessions: &[&SessionId],
    ) -> (WorktreeClaim, impl Future<Output = IdleClose> + use<>) {
        leave_for_removal(test, sessions, None)
    }

    /// [`close_for_removal`], the owners of adopted sessions moving their
    /// tabs to `destination` where they can.
    fn leave_for_removal(
        test: &mut TestServer,
        sessions: &[&SessionId],
        destination: Option<&Path>,
    ) -> (WorktreeClaim, impl Future<Output = IdleClose> + use<>) {
        let events = test.server.events.clone();
        let claim = test
            .server
            .claims
            .insert(ClaimedRoot::new(Path::new(WORKTREE_DIR)), events);
        let ids: Vec<CaudraId> = sessions.iter().map(|sid| sid.0.parse().unwrap()).collect();
        let answer = claim.close_idle(&ids, destination, Instant::now() + CLOSING_WITHIN);
        test.settle_next();
        (claim, answer)
    }

    /// The loop closes an idle session in the step that asks, so a prompt
    /// after it waits for the close and finds no session, and every
    /// connection attached hears why it closed. The removal hears back only
    /// once it has closed.
    #[test]
    fn an_idle_session_closes_for_a_removal_in_one_step() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();

        let (_claim, answer) = close_for_removal(&mut test, &[&sid]);
        let mut answer = Box::pin(answer);
        let closing = matches!(
            test.server.sessions.get(&sid),
            Some(SessionSlot::Closing { .. })
        );
        let notice = test.next_message();
        test.server
            .handle_message(json!({"jsonrpc": "2.0", "id": PROMPT_ID,
            "method": SESSION_PROMPT, "params": {"sessionId": sid, "prompt": []}}));
        let before_closed = future::block_on(future::poll_once(&mut answer));
        test.settle_next();
        let refused = test.next_message();

        assert!(closing, "{NOT_CLOSING}");
        assert_eq!(notice["method"], SESSION_CLOSED_METHOD);
        assert_eq!(
            notice["params"],
            json!({"sessionId": sid, "worktree": WORKTREE_DIR})
        );
        assert_eq!(before_closed, None);
        assert_eq!(refused["id"], PROMPT_ID);
        assert_eq!(refused["error"]["code"], RESOURCE_NOT_FOUND);
        assert!(!test.server.sessions.contains_key(&sid));
        assert_eq!(
            future::block_on(future::poll_once(&mut answer)),
            Some(IdleClose::Closed)
        );
    }

    /// An adopted session's owner is asked to leave the worktree. Busy, or
    /// leaving for another removal, it keeps the session open and the
    /// removal hears it works there.
    #[test_case(true; "busy")]
    #[test_case(false; "being_removed")]
    fn an_adopted_session_whose_owner_stays_holds_the_worktree(busy: bool) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let sid = test.sid.clone();
        let id: CaudraId = sid.0.parse().unwrap();

        let (_claim, answer) = close_for_removal(&mut test, &[&sid]);
        let SessionRequest::Command(SessionCommand::Vacate { root, reply, .. }) =
            control_request(&requests)
        else {
            panic!("{VACATE_EXPECTED}");
        };
        reply.send(Err(if busy {
            ControlError::Busy { session_id: id }
        } else {
            ControlError::BeingRemoved
        }));
        test.settle_next();

        assert_eq!(root, Path::new(WORKTREE_DIR));
        assert!(test.server.sessions.contains_key(&sid));
        assert_eq!(
            future::block_on(answer),
            IdleClose::Busy {
                working: vec![id],
                stopping: Vec::new(),
            }
        );
    }

    /// An adopted session's owner that agreed to leave is told to go once
    /// every owner agreed, and the removal waits for it to withdraw the
    /// session and answer.
    #[test]
    fn an_adopted_session_closes_for_a_removal_once_its_owner_withdrew_it() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let sid = test.sid.clone();

        let (_claim, answer) = close_for_removal(&mut test, &[&sid]);
        let mut answer = Box::pin(answer);
        let SessionRequest::Command(SessionCommand::Vacate { leave, reply, .. }) =
            control_request(&requests)
        else {
            panic!("{VACATE_EXPECTED}");
        };
        reply.send(Ok(()));
        test.settle_next();
        let Verdict::Go(gone) = leave.verdict() else {
            panic!("{GO_EXPECTED}");
        };
        let outbound = test.session().outbound.clone();
        assert!(
            test.server
                .handle_incoming(Incoming::Withdraw {
                    session: sid.clone(),
                    outbound,
                })
                .is_continue()
        );
        let before_gone = future::block_on(future::poll_once(&mut answer));
        gone.send(Ok(Departed::Closed));
        test.settle_next();

        assert_eq!(before_gone, None);
        assert!(!test.server.sessions.contains_key(&sid));
        assert_eq!(
            future::block_on(future::poll_once(&mut answer)),
            Some(IdleClose::Closed)
        );
    }

    /// An owner told to go moves its tab to the main checkout instead of
    /// closing it. The removal hears the session moved, which stays open
    /// working where it moved to, and a prompt from a client attached to it
    /// goes on to its owner.
    #[test]
    fn an_adopted_session_its_owner_moved_works_on_where_it_moved() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let sid = test.sid.clone();
        let id: CaudraId = sid.0.parse().unwrap();

        let (_claim, answer) = leave_for_removal(&mut test, &[&sid], Some(Path::new(MAIN_DIR)));
        let SessionRequest::Command(SessionCommand::Vacate {
            destination,
            leave,
            reply,
            ..
        }) = control_request(&requests)
        else {
            panic!("{VACATE_EXPECTED}");
        };
        reply.send(Ok(()));
        test.settle_next();
        let Verdict::Go(gone) = leave.verdict() else {
            panic!("{GO_EXPECTED}");
        };
        gone.send(Ok(Departed::Moved(PathBuf::from(MAIN_DIR))));
        test.settle_next();
        test.server
            .handle_message(json!({"jsonrpc": "2.0", "id": PROMPT_ID,
            "method": SESSION_PROMPT, "params": {"sessionId": sid,
            "prompt": [{"type": "text", "text": PROMPT_TEXT}]}}));
        let prompted = control_request(&requests);

        assert_eq!(destination.as_deref(), Some(Path::new(MAIN_DIR)));
        assert_eq!(future::block_on(answer), IdleClose::Moved(vec![id]));
        assert_eq!(test.session().cwd, Path::new(MAIN_DIR));
        assert!(matches!(
            prompted,
            SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit { .. }))
        ));
    }

    /// An owner refusing with a session ID that names no Caudra session,
    /// whether asked to agree or told to go, still holds the worktree,
    /// unnamed.
    #[test_case(true; "agreeing")]
    #[test_case(false; "going")]
    fn an_owner_refusing_under_an_unreadable_id_holds_the_worktree_unnamed(agreeing: bool) {
        let mut test = TestServer::with_session();
        let events = test.server.events.clone();
        let claim = test
            .server
            .claims
            .insert(ClaimedRoot::new(Path::new(WORKTREE_DIR)), events);
        let unreadable = SessionId::from(UNREADABLE_ID);
        let refusal = || ControlError::Failed(OWNER_REFUSAL.into());
        let (reply, answer) = flume::bounded(1);

        if agreeing {
            let (order, _leave) = Leave::pair();
            test.server.settle_vacated(Vacated {
                claim: claim.id(),
                sessions: vec![unreadable.clone()],
                agreements: vec![Agreement {
                    session: unreadable,
                    order,
                    answer: Err(refusal()),
                }],
                reply,
            });
        } else {
            test.server.settle_left(Left {
                claim: claim.id(),
                closing: HashSet::new(),
                answers: vec![(unreadable, Err(refusal()))],
                reply,
            });
        }

        assert_eq!(
            answer.try_recv(),
            Ok(IdleClose::Busy {
                working: Vec::new(),
                stopping: Vec::new()
            })
        );
    }

    /// A removal asks the owner of each adopted session first, so one that
    /// is busy refuses it before a session this host runs in the same
    /// worktree closes, and that session stays open.
    #[test]
    fn a_busy_adopted_session_keeps_a_spawned_one_open() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let adopted = test.sid.clone();
        let id: CaudraId = adopted.0.parse().unwrap();
        let spawned = test.add_session();

        let (_claim, answer) = close_for_removal(&mut test, &[&adopted, &spawned]);
        let open_while_asking = matches!(
            test.server.sessions.get(&spawned),
            Some(SessionSlot::Active(_))
        );
        let SessionRequest::Command(SessionCommand::Vacate { reply, .. }) =
            control_request(&requests)
        else {
            panic!("{VACATE_EXPECTED}");
        };
        reply.send(Err(ControlError::Busy { session_id: id }));
        test.settle_next();

        assert!(open_while_asking, "{SPAWNED_CLOSED}");
        assert!(
            matches!(
                test.server.sessions.get(&spawned),
                Some(SessionSlot::Active(_))
            ),
            "{SPAWNED_CLOSED}"
        );
        assert_eq!(
            future::block_on(answer),
            IdleClose::Busy {
                working: vec![id],
                stopping: Vec::new(),
            }
        );
    }

    /// An owner that agreed to leave is told to stay once another owner
    /// refuses the removal, so neither session closes.
    #[test]
    fn an_adopted_owner_that_agreed_stays_when_another_refuses() {
        let mut test = TestServer::with_session();
        let agreeing_requests = test.adopt_session_control();
        let agreeing = test.sid.clone();
        let refusing = test.add_session();
        test.sid = refusing.clone();
        let refusing_requests = test.adopt_session_control();
        let refusing_id: CaudraId = refusing.0.parse().unwrap();

        let (_claim, answer) = close_for_removal(&mut test, &[&agreeing, &refusing]);
        let SessionRequest::Command(SessionCommand::Vacate { leave, reply, .. }) =
            control_request(&agreeing_requests)
        else {
            panic!("{VACATE_EXPECTED}");
        };
        reply.send(Ok(()));
        let SessionRequest::Command(SessionCommand::Vacate { reply, .. }) =
            control_request(&refusing_requests)
        else {
            panic!("{VACATE_EXPECTED}");
        };
        reply.send(Err(ControlError::BeingRemoved));
        test.settle_next();

        assert!(matches!(leave.verdict(), Verdict::Stay), "{STAY_EXPECTED}");
        assert!(test.server.sessions.contains_key(&agreeing));
        assert!(test.server.sessions.contains_key(&refusing));
        assert_eq!(
            future::block_on(answer),
            IdleClose::Busy {
                working: vec![refusing_id],
                stopping: Vec::new(),
            }
        );
    }

    /// A tab session the host runs and the tests' front end decides for.
    fn tab_session(test: &mut TestServer) -> (SessionId, CaudraId, Receiver<VacateRequest>) {
        let (sid, asks) = test.add_tab_session();
        test.sid = sid.clone();
        let id = sid.0.parse().unwrap();
        (sid, id, asks)
    }

    fn asked(asks: &Receiver<VacateRequest>) -> VacateRequest {
        asks.recv_timeout(FRAME_TIMEOUT).expect(VACATE_EXPECTED)
    }

    /// A removal asks a tab's front end to leave the worktree. Busy, or leaving for another
    /// removal, it keeps the session open and the removal hears it works there.
    #[test_case(true; "busy")]
    #[test_case(false; "being_removed")]
    fn a_tab_whose_front_end_stays_holds_the_worktree(busy: bool) {
        let mut test = TestServer::initialized();
        let (sid, id, asks) = tab_session(&mut test);

        let (_claim, answer) = close_for_removal(&mut test, &[&sid]);
        let VacateRequest { root, reply, .. } = asked(&asks);
        reply.send(Err(if busy {
            ControlError::Busy { session_id: id }
        } else {
            ControlError::BeingRemoved
        }));
        test.settle_next();

        assert_eq!(root, Path::new(WORKTREE_DIR));
        assert!(test.server.sessions.contains_key(&sid));
        assert_eq!(
            future::block_on(answer),
            IdleClose::Busy {
                working: vec![id],
                stopping: Vec::new(),
            }
        );
    }

    /// A tab's front end that agreed to leave is told to go once every owner agreed. Let go
    /// rather than moved, the tab session closes, each client hearing why, and the removal
    /// hears back once it closed.
    #[test]
    fn a_tab_session_its_front_end_let_go_closes_for_the_removal() {
        let mut test = TestServer::initialized();
        let (sid, _, asks) = tab_session(&mut test);

        let (_claim, answer) = close_for_removal(&mut test, &[&sid]);
        let mut answer = Box::pin(answer);
        let VacateRequest { leave, reply, .. } = asked(&asks);
        reply.send(Ok(()));
        test.settle_next();
        let Verdict::Go(gone) = leave.verdict() else {
            panic!("{GO_EXPECTED}");
        };
        gone.send(Ok(Departed::Closed));
        test.settle_next();
        let notice = test.next_message();
        let before_closed = future::block_on(future::poll_once(&mut answer));
        test.settle_next();

        assert_eq!(notice["method"], SESSION_CLOSED_METHOD);
        assert_eq!(
            notice["params"],
            json!({"sessionId": sid, "worktree": WORKTREE_DIR})
        );
        assert_eq!(before_closed, None);
        assert!(!test.server.sessions.contains_key(&sid));
        assert_eq!(
            future::block_on(future::poll_once(&mut answer)),
            Some(IdleClose::Closed)
        );
    }

    /// A tab's front end told to go moves the tab to the main checkout instead of closing it.
    /// The removal hears the session moved, which stays open working where it moved to, and a
    /// prompt from a client attached to it reaches its agent.
    #[test]
    fn a_tab_session_its_front_end_moved_works_on_where_it_moved() {
        let mut test = TestServer::initialized();
        let (sid, id, asks) = tab_session(&mut test);
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());

        let (_claim, answer) = leave_for_removal(&mut test, &[&sid], Some(Path::new(MAIN_DIR)));
        let VacateRequest {
            destination,
            leave,
            reply,
            ..
        } = asked(&asks);
        reply.send(Ok(()));
        test.settle_next();
        let Verdict::Go(gone) = leave.verdict() else {
            panic!("{GO_EXPECTED}");
        };
        gone.send(Ok(Departed::Moved(PathBuf::from(MAIN_DIR))));
        test.settle_next();
        test.server
            .handle_message(json!({"jsonrpc": "2.0", "id": PROMPT_ID,
            "method": SESSION_PROMPT, "params": {"sessionId": sid,
            "prompt": [{"type": "text", "text": PROMPT_TEXT}]}}));

        assert_eq!(destination.as_deref(), Some(Path::new(MAIN_DIR)));
        assert_eq!(future::block_on(answer), IdleClose::Moved(vec![id]));
        assert_eq!(test.session().cwd, Path::new(MAIN_DIR));
        assert_eq!(inputs.prompts(), 1);
    }

    /// A removal asks each tab's front end first, so one that is busy refuses it before a
    /// session this host runs on its own in the same worktree closes, and that session stays
    /// open.
    #[test]
    fn a_busy_tab_keeps_a_spawned_session_open() {
        let mut test = TestServer::initialized();
        let (tab, id, asks) = tab_session(&mut test);
        let spawned = test.add_session();

        let (_claim, answer) = close_for_removal(&mut test, &[&tab, &spawned]);
        let open_while_asking = matches!(
            test.server.sessions.get(&spawned),
            Some(SessionSlot::Active(_))
        );
        let VacateRequest { reply, .. } = asked(&asks);
        reply.send(Err(ControlError::Busy { session_id: id }));
        test.settle_next();

        assert!(open_while_asking, "{SPAWNED_CLOSED}");
        assert!(
            matches!(
                test.server.sessions.get(&spawned),
                Some(SessionSlot::Active(_))
            ),
            "{SPAWNED_CLOSED}"
        );
        assert_eq!(
            future::block_on(answer),
            IdleClose::Busy {
                working: vec![id],
                stopping: Vec::new(),
            }
        );
    }

    /// A tab's front end that agreed to leave is told to stay once another refuses the
    /// removal, so neither session closes.
    #[test]
    fn an_owner_that_agreed_stays_when_another_refuses() {
        let mut test = TestServer::initialized();
        let (agreeing, _, agreeing_asks) = tab_session(&mut test);
        let (refusing, refusing_id, refusing_asks) = tab_session(&mut test);

        let (_claim, answer) = close_for_removal(&mut test, &[&agreeing, &refusing]);
        let VacateRequest { leave, reply, .. } = asked(&agreeing_asks);
        reply.send(Ok(()));
        asked(&refusing_asks)
            .reply
            .send(Err(ControlError::BeingRemoved));
        test.settle_next();

        assert!(matches!(leave.verdict(), Verdict::Stay), "{STAY_EXPECTED}");
        assert!(test.server.sessions.contains_key(&agreeing));
        assert!(test.server.sessions.contains_key(&refusing));
        assert_eq!(
            future::block_on(answer),
            IdleClose::Busy {
                working: vec![refusing_id],
                stopping: Vec::new(),
            }
        );
    }

    /// A hub asking an adopting host for a new session inside a worktree a
    /// removal holds is refused as being removed, and its owner never
    /// opens a tab there.
    #[test]
    fn a_new_tab_where_a_removal_holds_never_reaches_the_owner() {
        let mut test = TestServer::initialized();
        let (opened, opening) = flume::bounded(1);
        test.server.ownership = SessionOwnership::Adopted(Some(NewSessionHandoff {
            model: Arc::new(|| Box::pin(async { Ok(Model::from_spec(OFFLINE_SPEC).unwrap()) })),
            open: Arc::new(move |request, _adoption| {
                let _ = opened.send(request.session);
                Box::pin(async { Err(NewSessionError::Failed(OPENED_WHILE_REMOVED.into())) })
            }),
        }));
        let events = test.server.events.clone();
        let _claim = test
            .server
            .claims
            .insert(ClaimedRoot::new(Path::new(project_dir())), events);

        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": "session/new", "params": {
                "cwd": project_dir(), "mcpServers": [],
            }}));
        let response = loop {
            let message = test.awaited_message();
            if message["id"] == PROMPT_ID {
                break message;
            }
        };

        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(message.ends_with(BEING_REMOVED), "{response}");
        assert!(opening.is_empty(), "{OPENED_WHILE_REMOVED}");
        assert!(test.server.sessions.is_empty());
    }

    /// A session opened for a take-over closes once its opener left only
    /// while nobody else ever attached, even one that left since, and it
    /// is idle.
    #[test_case(false, false => true ; "unclaimed")]
    #[test_case(true, false => false ; "attached_and_left")]
    #[test_case(false, true => false ; "busy")]
    fn a_session_closes_unclaimed_only_while_nobody_attached_and_it_is_idle(
        attached: bool,
        busy: bool,
    ) -> bool {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: CUT_BUDGET };
        let sid = test.sid.clone();
        if attached {
            let (page, _frames) = test.connect();
            let outbound = test.server.reach(page).unwrap().clone();
            test.session().outbound.join(&outbound);
            hang_up(&mut test, page);
        }
        if busy {
            owe(&test.session().pending, PROMPT_ID);
        }
        hang_up(&mut test, ConnectionId::TEST);

        let closed = close_unclaimed(&mut test, &sid, ConnectionId::TEST);

        let closing = matches!(
            test.server.sessions.get(&sid),
            Some(SessionSlot::Closing { .. })
        );
        assert_eq!(closed, closing);
        closed
    }

    /// Asks the loop to close `sid` should nobody besides `opener` have
    /// attached to it, as a take-over's preload expiring does.
    fn close_unclaimed(test: &mut TestServer, sid: &SessionId, opener: ConnectionId) -> bool {
        let (reply, answer) = flume::bounded(1);
        let incoming = Incoming::CloseUnclaimed {
            session: sid.clone(),
            opener,
            reply,
        };
        assert!(test.server.handle_incoming(incoming).is_continue());
        answer.try_recv().unwrap()
    }

    /// A session a page opened again once the server's preload of it
    /// closed is not the preload's, so the preload's expiry leaves it open
    /// even once that page left.
    #[test]
    fn a_preload_expiring_leaves_a_later_opening_of_its_session_open() {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: CUT_BUDGET };
        let sid = test.sid.clone();
        let (page, _frames) = test.connect();
        let opened_by_page = test.server.reach(page).unwrap().session();
        test.session_mut().outbound = opened_by_page;
        hang_up(&mut test, page);
        hang_up(&mut test, ConnectionId::TEST);

        let closed = close_unclaimed(&mut test, &sid, ConnectionId::TEST);

        assert!(!closed, "{CLOSED_ANOTHER_OPENING}");
        assert!(running(&test, &sid), "{CLOSED_ANOTHER_OPENING}");
    }

    #[test]
    fn single_host_reload_fences_a_run_saved_while_its_read_is_paused() {
        let mut test = TestServer::with_session();
        assert!(test.server.hosting == Hosting::Single);
        let sid = test.sid.clone();
        let id = test.session().headless().session_id.id();
        let mut stored = StoredSession::new(SELECTED_SPEC, project_dir());
        stored.id = id;
        stored.save(&state_dir()).unwrap();
        let reads = AtomicUsize::new(0);
        let held = HeldStarts::hold(
            Arc::get_mut(&mut test.server.params).unwrap(),
            move |_, step| {
                step == StartStep::ReadingHistory && reads.fetch_add(1, Ordering::SeqCst) == 0
            },
        );
        let Some(SessionSlot::Active(mut state)) = test.server.sessions.remove(&sid) else {
            panic!("active test session")
        };
        let (_events, hub, event_rx) = SessionEvents::channel(Default::default());
        let (_runs, run_rx) = flume::unbounded();
        *state.owner.first_events_mut() = Some(event_rx);
        state.headless_mut().events = hub;
        state.headless_mut().run_rx = run_rx;
        test.server.activate(
            &sid,
            caller(START_REQUEST_ID),
            Started {
                state: *state,
                response: AgentResponse::NewSessionResponse(methods::new_session_response(&sid.0)),
                initial_cost: None,
                info: None,
                updates: Vec::new(),
            },
            None,
        );
        test.frames.drain().for_each(drop);
        load(&mut test, &sid);
        let reading = held.next();
        test.session().outbound.run_update(
            &sid,
            Some(REPLAY_RUN),
            translate::user_text(WAITING_TEXT, TITLE),
            None,
            None,
        );
        let storing = test.session().headless().saved_run.begin();
        stored.replace_messages(history_items(&[Message::user(WAITING_TEXT.to_owned())]));
        stored.save(&state_dir()).unwrap();
        storing.stored(REPLAY_RUN);
        drop(reading);
        test.settle_next();
        let carried: Vec<_> = test.frames.drain().map(|frame| frame.message()).collect();
        assert_eq!(
            carried
                .iter()
                .filter(|frame| frame["params"]["update"]["content"]["text"] == WAITING_TEXT)
                .count(),
            1,
            "{carried:?}"
        );
    }

    enum ReloadEnd {
        Loaded,
        Failed,
        Cancelled,
        Disconnected,
    }

    #[test_case(ReloadEnd::Loaded ; "attached")]
    #[test_case(ReloadEnd::Failed ; "failed_read")]
    #[test_case(ReloadEnd::Cancelled ; "cancelled_request")]
    #[test_case(ReloadEnd::Disconnected ; "disconnected")]
    fn a_preload_expiry_waits_for_an_accepted_reload(end: ReloadEnd) {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: CUT_BUDGET };
        let sid = test.sid.clone();
        if !matches!(end, ReloadEnd::Failed) {
            let mut stored = StoredSession::new(SELECTED_SPEC, project_dir());
            stored.id = test.session().headless().session_id.id();
            stored.save(&state_dir()).unwrap();
        }
        let held = HeldStarts::hold(Arc::get_mut(&mut test.server.params).unwrap(), |_, step| {
            step == StartStep::ReadingHistory
        });
        let (page, frames) = test.connect();
        hang_up(&mut test, ConnectionId::TEST);
        test.server.server.handle_message(page, json!({"jsonrpc":"2.0","id":PROMPT_ID,"method":SESSION_LOAD,"params":{"sessionId":sid,"cwd":project_dir(),"mcpServers":[]}}));
        let reading = held.next();
        assert!(
            !close_unclaimed(&mut test, &sid, ConnectionId::TEST),
            "accepted replay must claim the preload"
        );
        assert!(running(&test, &sid));
        match end {
            ReloadEnd::Loaded | ReloadEnd::Failed => {
                drop(reading);
                test.settle_next();
                let answer = frames
                    .drain()
                    .map(|frame| frame.message())
                    .find(|frame| frame["id"] == PROMPT_ID)
                    .unwrap();
                assert_eq!(
                    answer.get("error").is_some(),
                    matches!(end, ReloadEnd::Failed)
                );
                test.settle_next();
            }
            ReloadEnd::Cancelled | ReloadEnd::Disconnected => {
                if matches!(end, ReloadEnd::Cancelled) {
                    test.server.server.handle_message(page, json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":PROMPT_ID}}));
                } else {
                    hang_up(&mut test, page);
                }
                test.settle_next();
                assert!(matches!(
                    test.server.sessions.get(&sid),
                    Some(SessionSlot::Closing { .. })
                ));
                drop(reading);
            }
        }
        assert_eq!(running(&test, &sid), matches!(end, ReloadEnd::Loaded));
    }

    /// A preload whose time is up while it still starts closes once it has
    /// started, its lease freed, when nobody else attached meanwhile; a
    /// session another connection is starting is left alone.
    #[test_case(true => true ; "its_own_start")]
    #[test_case(false => false ; "another_connections_start")]
    fn a_preload_expiring_while_it_starts_closes_once_started(own: bool) -> bool {
        let mut test = TestServer::initialized();
        let sid = test.add_session();
        let id: CaudraId = sid.0.parse().unwrap();
        let Some(SessionSlot::Active(state)) = test
            .server
            .sessions
            .insert(sid.clone(), SessionSlot::starting())
        else {
            panic!("the session was active");
        };
        let (other, _frames) = test.connect();
        let opener = if own { ConnectionId::TEST } else { other };

        let closed_while_starting = close_unclaimed(&mut test, &sid, opener);
        test.server.settle_start(StartOutcome {
            caller: caller(START_REQUEST_ID),
            session: sid.clone(),
            result: Ok(Started {
                state: *state,
                response: AgentResponse::NewSessionResponse(methods::new_session_response(&sid.0)),
                initial_cost: None,
                info: None,
                updates: Vec::new(),
            }),
            failure: None,
        });

        assert!(!closed_while_starting);
        let closing = matches!(
            test.server.sessions.get(&sid),
            Some(SessionSlot::Closing { .. })
        );
        if closing {
            test.settle_next();
            assert!(
                SessionLease::acquire(&state_dir(), id).is_ok(),
                "{NEVER_FREED}"
            );
        }
        closing
    }

    /// Whoever is told what a hosted session does hears it ended once its
    /// close settles, so nothing is kept of it there.
    #[test]
    fn a_closed_session_is_told_ended() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&told);
        test.session()
            .outbound
            .report_activity(&sid, Arc::new(move |change| locked(&sink).push(change)));

        let (_claim, _answer) = close_for_removal(&mut test, &[&sid]);
        test.settle_next();

        assert_eq!(
            locked(&told).last(),
            Some(&ActivityChange::Ended {
                session: sid.0.to_string()
            })
        );
    }

    enum Busy {
        Turn,
        Ask,
        Starting,
    }

    /// A session running a turn, waiting on its client, or starting keeps
    /// every session the removal asked about open, and is named.
    #[test_case(Busy::Turn ; "running_a_turn")]
    #[test_case(Busy::Ask ; "asking_its_client")]
    #[test_case(Busy::Starting ; "starting")]
    fn a_busy_session_keeps_every_session_open(busy: Busy) {
        let mut test = match busy {
            Busy::Ask => TestServer::with_ask(crate::test_support::elicitation_ask()),
            Busy::Turn | Busy::Starting => TestServer::with_session(),
        };
        let idle = test.add_session();
        let busy = match busy {
            Busy::Turn => {
                owe(&test.session().pending, PROMPT_ID);
                test.sid.clone()
            }
            Busy::Ask => test.sid.clone(),
            Busy::Starting => {
                let starting = SessionId::from(CaudraId::generate().to_string());
                test.server
                    .sessions
                    .insert(starting.clone(), SessionSlot::starting());
                starting
            }
        };

        let (_claim, answer) = close_for_removal(&mut test, &[&idle, &busy]);

        let busy = busy.0.parse().unwrap();
        assert_eq!(
            future::block_on(answer),
            IdleClose::Busy {
                working: vec![busy],
                stopping: Vec::new()
            }
        );
        assert!(
            matches!(
                test.server.sessions.get(&idle),
                Some(SessionSlot::Active(_))
            ),
            "{CLOSED_BESIDE_BUSY}"
        );
    }

    /// The host says what each session asked about is doing, and leaves out
    /// one it has not open.
    #[test]
    fn the_host_says_what_each_session_asked_about_is_doing() {
        let mut test = TestServer::with_session();
        let idle = test.add_session();
        owe(&test.session().pending, PROMPT_ID);
        let stopping = SessionId::from(CaudraId::generate().to_string());
        let slot = SessionSlot::Stopping {
            cwd: None,
            incarnation: Incarnation::default(),
        };
        test.server.sessions.insert(stopping.clone(), slot);
        let unknown = SessionId::from(CaudraId::generate().to_string());
        let (reply, answer) = flume::bounded(1);

        let asked = [&test.sid, &idle, &stopping, &unknown].map(|sid| sid.clone());
        test.server.answer_activity(&asked, &reply);

        let id = |sid: &SessionId| -> CaudraId { sid.0.parse().unwrap() };
        assert_eq!(
            answer.try_recv(),
            Ok(vec![
                (id(&test.sid), Activity::Working),
                (id(&idle), Activity::Idle),
                (id(&stopping), Activity::Stopping),
            ])
        );
    }

    /// A busy session whose ID names no Caudra session still keeps every
    /// session open, unnamed.
    #[test]
    fn a_busy_session_with_an_unreadable_id_keeps_every_session_open() {
        let mut test = TestServer::with_session();
        let idle = test.sid.clone();
        let unreadable = SessionId::from(UNREADABLE_ID);
        test.server
            .sessions
            .insert(unreadable.clone(), SessionSlot::starting());
        let events = test.server.events.clone();
        let claim = test
            .server
            .claims
            .insert(ClaimedRoot::new(Path::new(WORKTREE_DIR)), events);
        let (reply, answer) = flume::bounded(1);

        test.server.close_idle(
            claim.id(),
            vec![idle.clone(), unreadable],
            None,
            Instant::now() + CLOSING_WITHIN,
            reply,
        );

        assert_eq!(
            answer.try_recv(),
            Ok(IdleClose::Busy {
                working: Vec::new(),
                stopping: Vec::new()
            })
        );
        assert!(
            matches!(
                test.server.sessions.get(&idle),
                Some(SessionSlot::Active(_))
            ),
            "{CLOSED_BESIDE_BUSY}"
        );
    }

    /// Once the host begins stopping, a removal waiting on the close it
    /// asked for hears the host is stopping, not that the session closed,
    /// and a claim asked for meanwhile is refused.
    #[test]
    fn a_stopping_host_tells_each_removal_so() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let (_claim, waiting) = close_for_removal(&mut test, &[&sid]);
        let mut waiting = Box::pin(waiting);

        test.server.begin_stopping();
        let (reply, claimed) = flume::bounded(1);
        let root = ClaimedRoot::new(Path::new(WORKTREE_DIR));
        test.server.settle(Incoming::Claim(root, reply));
        let heard = future::block_on(future::poll_once(&mut waiting));
        test.settle_next();

        assert_eq!(heard, Some(IdleClose::Stopping));
        assert!(claimed.recv().is_err());
    }

    /// Holds the test session's agent running past its cancel until the
    /// sender returned is used or dropped, so its close never finishes
    /// meanwhile.
    fn stops_once_released(test: &mut TestServer) -> flume::Sender<()> {
        let (release, released) = flume::bounded::<()>(1);
        test.session_mut().owner.run_mut().task = smol::spawn(async move {
            let _ = released.recv_async().await;
        });
        release
    }

    /// A removal that stops waiting on a close that never finishes, and
    /// lets its claim go, leaves no wait behind, however often it tries
    /// again, and the close still finishes once the session stops.
    #[test]
    fn a_removal_that_gives_up_on_a_close_leaves_no_wait_behind() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let release = stops_once_released(&mut test);

        for _ in 0..GIVEN_UP_REMOVALS {
            let (claim, answer) = close_for_removal(&mut test, &[&sid]);
            drop(answer);
            drop(claim);
            test.settle_next();
        }
        let waiters = test.server.claims.waiters();
        release.send(()).unwrap();
        test.settle_next();

        assert_eq!(waiters, 0, "{WAIT_LEFT_BEHIND}");
        assert!(!test.server.sessions.contains_key(&sid), "{NEVER_CLOSED}");
    }

    fn load(test: &mut TestServer, sid: &SessionId) {
        test.server.handle_message(json!({"jsonrpc": "2.0", "id": PROMPT_ID,
            "method": SESSION_LOAD, "params": {"sessionId": sid, "cwd": project_dir(), "mcpServers": []}}));
    }

    fn refusal(refused: &Value) -> &str {
        refused["error"]["data"][DATA_DETAILS]
            .as_str()
            .unwrap_or_default()
    }

    /// A session that does not stop in time is still stopping: the load
    /// queued behind it, and every request after it, hears so at once, and
    /// a removal hears it still runs in the worktree, which it keeps its
    /// directory in, however often it asks, never that it closed. Its stop
    /// ending frees it, and a load then starts it again.
    #[test]
    fn a_session_still_stopping_is_refused_and_holds_its_worktree_until_its_stop_ends() {
        let mut test = TestServer::with_session();
        test.server.stop_within = SHORT_STOP;
        test.session_mut().cwd = PathBuf::from(WORKTREE_DIR);
        let sid = test.sid.clone();
        let id: CaudraId = sid.0.parse().unwrap();
        let still_stopping = IdleClose::Busy {
            working: Vec::new(),
            stopping: vec![id],
        };
        let release = stops_once_released(&mut test);
        let (_claim, answer) = close_for_removal(&mut test, &[&sid]);
        let _notice = test.next_message();

        load(&mut test, &sid);
        let queued = test.frames.is_empty();
        test.settle_next();
        let refused = test.next_message();
        let heard = future::block_on(answer);
        let listed = test.server.open_sessions();
        let (_again, asked_again) = close_for_removal(&mut test, &[&sid]);
        let waiters = test.server.claims.waiters();
        load(&mut test, &sid);
        let refused_again = test.next_message();
        release.send(()).unwrap();
        test.settle_next();
        load(&mut test, &sid);

        assert!(queued, "the load waits for the close");
        assert!(refusal(&refused).ends_with(STILL_STOPPING), "{refused}");
        assert_eq!(heard, still_stopping);
        assert_eq!(
            listed,
            [OpenSession {
                id,
                cwd: Some(PathBuf::from(WORKTREE_DIR))
            }]
        );
        assert_eq!(future::block_on(asked_again), still_stopping);
        assert_eq!(waiters, 0, "{WAIT_LEFT_BEHIND}");
        assert!(
            refusal(&refused_again).ends_with(STILL_STOPPING),
            "{refused_again}"
        );
        assert!(
            matches!(
                test.server.sessions.get(&sid),
                Some(SessionSlot::Starting { .. })
            ),
            "{NOT_STARTED_AGAIN}"
        );
    }

    /// A session whose stop failed after it outlasted its time is refused
    /// with why, as one that failed in time is, and fails the host's stop,
    /// so the server keeps every sign that it runs.
    #[test]
    fn a_session_whose_late_stop_fails_is_refused_with_why() {
        let mut test = TestServer::with_session();
        test.server.stop_within = SHORT_STOP;
        *test.session_mut().owner.guard_mut() = Some(Box::new(RefusingGuard));
        let sid = test.sid.clone();
        let release = stops_once_released(&mut test);
        let (_claim, _answer) = close_for_removal(&mut test, &[&sid]);
        let _notice = test.next_message();
        test.settle_next();

        release.send(()).unwrap();
        test.settle_next();
        load(&mut test, &sid);
        let refused = test.next_message();
        let failures = smol::block_on(test.server.close_all());

        assert!(refusal(&refused).contains(GUARD_REFUSED), "{refused}");
        assert!(test.server.open_sessions().is_empty());
        let failed: Vec<&SessionId> = failures.iter().map(|failure| &failure.session).collect();
        assert_eq!(failed, [&sid], "{STOPPED_CLEANLY}");
        assert!(shutdown_result(&failures).is_err(), "{STOPPED_CLEANLY}");
    }

    /// The host's stop counts every session still stopping as one that
    /// would not stop.
    #[test]
    fn a_session_still_stopping_fails_the_hosts_stop() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let stopping = SessionSlot::Stopping {
            cwd: None,
            incarnation: Incarnation::default(),
        };
        test.server.sessions.insert(sid.clone(), stopping);

        let failures = smol::block_on(test.server.close_all());

        let failed: Vec<&SessionId> = failures.iter().map(|failure| &failure.session).collect();
        assert_eq!(failed, [&sid]);
    }

    /// What holds a session once the close it was in outlasted its time.
    enum Replacement {
        Starting,
        /// A later close of the session, started again meanwhile.
        Closing,
    }

    /// The slot `replacement` names, a later close counted as the next one.
    fn replacement(test: &mut TestServer, replacement: Replacement) -> SessionSlot {
        match replacement {
            Replacement::Starting => SessionSlot::starting(),
            Replacement::Closing => SessionSlot::Closing {
                cwd: None,
                queued: Vec::new(),
                incarnation: test.server.incarnation.take(),
            },
        }
    }

    /// A close that ends late, once another slot holds its session, leaves
    /// that slot as it is, whether the stop went well or not, and keeps no
    /// runtime of the earlier close against the session. One that would not
    /// stop still fails the host's stop.
    #[test_case(None, Replacement::Starting ; "stopped_once_starting_again")]
    #[test_case(None, Replacement::Closing ; "stopped_once_closing_again")]
    #[test_case(Some(Box::new(RefusingGuard) as Box<dyn AcpRuntimeGuard>), Replacement::Starting ; "failed_once_starting_again")]
    #[test_case(Some(Box::new(RefusingGuard) as Box<dyn AcpRuntimeGuard>), Replacement::Closing ; "failed_once_closing_again")]
    fn a_late_close_leaves_the_slot_that_replaced_it(
        guard: Option<Box<dyn AcpRuntimeGuard>>,
        replaced_by: Replacement,
    ) {
        let mut test = TestServer::with_session();
        test.server.stop_within = SHORT_STOP;
        let fails = guard.is_some();
        *test.session_mut().owner.guard_mut() = guard;
        let sid = test.sid.clone();
        let release = stops_once_released(&mut test);
        let (_claim, _answer) = close_for_removal(&mut test, &[&sid]);
        let _notice = test.next_message();
        test.settle_next();
        let slot = replacement(&mut test, replaced_by);
        let expected = (
            mem::discriminant(&slot),
            slot.incarnation(),
            slot.activity(),
        );
        test.server.sessions.insert(sid.clone(), slot);

        release.send(()).unwrap();
        test.settle_next();

        let kept = test
            .server
            .sessions
            .get(&sid)
            .map(|slot| (mem::discriminant(slot), slot.incarnation(), slot.activity()));
        assert_eq!(kept, Some(expected), "{REPLACED_SLOT_SETTLED}");
        assert!(
            !test.server.failed.contains_key(&sid),
            "{REPLACED_SLOT_SETTLED}"
        );
        let failures = smol::block_on(test.server.close_all());
        assert_eq!(
            shutdown_result(&failures).is_err(),
            fails,
            "{STOPPED_CLEANLY}"
        );
    }

    /// A close that outlasts its time, once a later close holds its
    /// session, leaves that close as it is.
    #[test]
    fn an_earlier_close_outlasting_its_time_leaves_a_later_one_closing() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let earlier = test.server.incarnation.take();
        let later = replacement(&mut test, Replacement::Closing);
        test.server.sessions.insert(sid.clone(), later);

        test.server.settle_still_stopping(CloseOf {
            session: sid.clone(),
            incarnation: earlier,
        });

        assert!(
            matches!(
                test.server.sessions.get(&sid),
                Some(SessionSlot::Closing { incarnation, .. }) if *incarnation != earlier
            ),
            "{REPLACED_SLOT_SETTLED}"
        );
    }

    /// A runtime that would not stop, whose outcome reaches the stopping
    /// loop only after it handled what it had received, is let go off the
    /// executor, however long dropping it takes.
    #[test]
    fn a_failure_left_in_the_stopping_loops_inbox_leaves_the_executor_free() {
        let TestServer {
            server: Connected { mut server, .. },
            ..
        } = TestServer::initialized();
        let (events, inbox) = flume::unbounded();
        server.events = events.downgrade();
        let (dropping, dropped) = flume::bounded(1);
        let (release, released) = flume::bounded::<()>(1);
        let failure = FailedRuntime::failed(
            SessionId::from(CaudraId::generate().to_string()),
            Box::new(DropsOnRelease { dropping, released }),
        );
        let late = events.clone();
        server.drained = Some(Box::new(move || {
            let outcome = CloseOutcome {
                of: CloseOf {
                    session: failure.session.clone(),
                    incarnation: Incarnation::default(),
                },
                failure: Some(failure),
            };
            let _ = late.send(Incoming::Closed(Box::new(outcome)));
        }));
        events.send(Incoming::Shutdown).unwrap();
        drop(events);
        let served = smol::spawn(server.serve(inbox));

        dropped.recv_timeout(FRAME_TIMEOUT).expect(NEVER_DROPPED);
        let (ran, running) = flume::bounded(1);
        smol::spawn(async move { ran.send(()) }).detach();
        let free = running.recv_timeout(FRAME_TIMEOUT).is_ok();
        let _ = release.send(());
        smol::block_on(served);

        assert!(free, "{EXECUTOR_HELD}");
    }

    /// A runtime that would not stop keeps no session lease and no slot, so
    /// a removal moves its session, saved or not, like any closed one, and
    /// the session runs nothing there: the host refuses it until restart.
    #[test]
    fn a_runtime_that_would_not_stop_holds_no_session_open() {
        let mut test = TestServer::with_session();
        *test.session_mut().owner.guard_mut() = Some(Box::new(RefusingGuard));
        let Some(SessionSlot::Active(state)) = test.server.sessions.remove(&test.sid) else {
            panic!("the test session is active");
        };
        let failure = smol::block_on(close_session(*state, STOP_WITHIN)).stopped();
        test.server
            .retain_failed(failure.expect("the refusing runtime fails to stop"));
        let id: CaudraId = test.sid.0.parse().unwrap();

        let listed = test.server.open_sessions();
        let leased = SessionLease::acquire(&state_dir(), id);
        test.server
            .handle_message(json!({"jsonrpc": "2.0", "id": PROMPT_ID,
            "method": SESSION_PROMPT, "params": {"sessionId": test.sid, "prompt": []}}));
        let refused = test.next_message();

        assert!(listed.is_empty(), "{listed:?}");
        assert!(leased.is_ok(), "{FAILED_HOLDS_LEASE}");
        let detail = refused["error"]["data"][DATA_DETAILS]
            .as_str()
            .unwrap_or_default();
        assert!(detail.contains(GUARD_REFUSED), "{refused}");
    }

    #[test]
    fn discovered_models_are_pushed_to_the_client() {
        let mut test = TestServer::with_ask(crate::test_support::elicitation_ask());
        test.server.model_specs.set(vec![OFFLINE_SPEC.to_owned()]);
        let batch = vec![DISCOVERED_SPEC.to_owned()];

        test.server.refresh_models(batch.clone());
        let update = test.next_message();
        let option = &update["params"]["update"]["configOptions"][0];
        assert_eq!(option["id"], methods::MODEL_CONFIG_ID);
        let selectable: Vec<&str> = option["options"]
            .as_array()
            .expect("the option is a grouped select")
            .iter()
            .flat_map(|group| group["options"].as_array().into_iter().flatten())
            .filter_map(|o| o["value"].as_str())
            .collect();
        assert!(
            selectable.contains(&OFFLINE_SPEC) && selectable.contains(&DISCOVERED_SPEC),
            "a batch is merged into the offline list, not swapped for it: {selectable:?}"
        );
        let changed = test.next_message();
        assert_eq!(changed["method"], MODELS_CHANGED);
        let catalog: Vec<&Value> = changed["params"]["models"]
            .as_array()
            .expect("the catalog lists models")
            .iter()
            .map(|model| &model["id"])
            .collect();
        assert!(
            catalog.contains(&&Value::from(DISCOVERED_SPEC)),
            "{changed}"
        );

        test.server.refresh_models(batch);
        assert!(
            test.frames.is_empty(),
            "a batch adding nothing is not announced"
        );
    }

    /// The agent moves first, so the session follows the event rather than
    /// telling the agent to switch again.
    #[test]
    fn a_reroute_moves_the_model_option_to_where_the_agent_went() {
        let mut test = TestServer::with_session();
        let (event_tx, _, events) = SessionEvents::channel(Default::default());
        let server = test.server.events.clone();
        let mut pump = test.session_mut().event_pump(server, None);
        pump.events = events;
        pump.spawn();
        let reroute = Reroute {
            from: SELECTED_SPEC.into(),
            to: OFFLINE_SPEC.into(),
            reason: RerouteReason::Home,
            cached_tokens: 0,
        };
        event_tx
            .send(Envelope {
                event: AgentEvent::ModelRerouted(Box::new(reroute)),
                task: None,
                subagent: None,
                run_id: 0,
                workflow: None,
            })
            .unwrap();

        test.settle_next();

        let update = test.next_message();
        let model = &update["params"]["update"]["configOptions"][0];
        assert_eq!(model["id"], methods::MODEL_CONFIG_ID);
        assert_eq!(model["currentValue"], OFFLINE_SPEC);
        assert_eq!(test.session().model.spec(), OFFLINE_SPEC);
    }

    /// What the agent sent before its session was announced follows the
    /// announcement.
    #[test]
    fn a_started_session_learns_its_commands_title_usage_and_events_after_its_response() {
        let mut test = TestServer::initialized();
        let sid = test.add_session();
        let Some(SessionSlot::Active(mut state)) = test
            .server
            .sessions
            .insert(sid.clone(), SessionSlot::starting())
        else {
            panic!("the session was active");
        };
        let (event_tx, hub, events) = SessionEvents::channel(Default::default());
        *state.owner.first_events_mut() = Some(events);
        state.headless_mut().events = hub;
        event_tx
            .send(Envelope {
                event: AgentEvent::TextDelta {
                    text: WAITING_TEXT.into(),
                },
                task: None,
                subagent: None,
                run_id: 0,
                workflow: None,
            })
            .unwrap();
        test.server.settle_start(StartOutcome {
            caller: caller(START_REQUEST_ID),
            session: sid.clone(),
            result: Ok(Started {
                state: *state,
                response: AgentResponse::NewSessionResponse(methods::new_session_response(&sid.0)),
                initial_cost: None,
                info: Some(translate::session_info(TITLE.into(), None)),
                updates: vec![translate::context_usage(
                    RESTORED_USED,
                    RESTORED_WINDOW,
                    Some(RESTORED_COST),
                )],
            }),
            failure: None,
        });

        assert_eq!(test.next_message()["id"], START_REQUEST_ID);
        let commands = &test.next_message()["params"]["update"];
        assert_eq!(commands["sessionUpdate"], AVAILABLE_COMMANDS_UPDATE);
        assert_eq!(commands["availableCommands"][0]["name"], COMPACT_COMMAND);
        assert_eq!(test.next_message()["params"]["update"]["title"], TITLE);
        let usage = &test.next_message()["params"]["update"];
        assert_eq!(usage["sessionUpdate"], USAGE_UPDATE);
        assert_eq!(usage["used"], RESTORED_USED);
        assert_eq!(usage["size"], RESTORED_WINDOW);
        assert_eq!(usage["cost"]["amount"], RESTORED_COST);
        let waiting = test.frames.recv().unwrap().message();
        assert_eq!(waiting["params"]["update"]["content"]["text"], WAITING_TEXT);
    }

    /// A session `test` built and no longer runs, on a runtime `guard` guards.
    fn unrun(test: &mut TestServer, guard: impl AcpRuntimeGuard + 'static) -> SessionState {
        let sid = test.add_session();
        let Some(SessionSlot::Active(mut state)) = test.server.sessions.remove(&sid) else {
            panic!("the added session is active");
        };
        *state.owner.guard_mut() = Some(Box::new(guard));
        *state
    }

    fn running(test: &TestServer, sid: &SessionId) -> bool {
        matches!(test.server.sessions.get(sid), Some(SessionSlot::Active(_)))
    }

    /// A start reported for a session that already runs leaves it running,
    /// and its caller unanswered, but keeps the runtime it could not stop.
    #[test]
    fn a_start_reported_for_a_running_session_leaves_it_running() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let failure =
            smol::block_on(close_session(unrun(&mut test, RefusingGuard), STOP_WITHIN)).stopped();

        test.server.settle_start(StartOutcome {
            caller: caller(START_REQUEST_ID),
            session: sid.clone(),
            result: Err(internal(START_FAILED)),
            failure,
        });

        assert!(running(&test, &sid), "the session runs on");
        assert!(test.frames.is_empty(), "the caller is not answered");
        let kept: Vec<&str> = test
            .server
            .failed
            .values()
            .map(|failure| failure.error.as_str())
            .collect();
        assert_eq!(kept, [GUARD_REFUSED]);
    }

    /// A start reported for a session that already runs stops the session
    /// it started rather than leave it running unseen.
    #[test]
    fn a_start_reported_for_a_running_session_stops_the_one_it_started() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let (stops, stopped) = flume::unbounded();
        let state = unrun(&mut test, StopsInto(stops));
        let response = methods::new_session_response(&state.id().0);

        test.server.settle_start(StartOutcome {
            caller: caller(START_REQUEST_ID),
            session: sid.clone(),
            result: Ok(Started {
                state,
                response: AgentResponse::NewSessionResponse(response),
                initial_cost: None,
                info: None,
                updates: Vec::new(),
            }),
            failure: None,
        });

        stopped
            .recv_timeout(FRAME_TIMEOUT)
            .expect("the started session's runtime shut down");
        assert!(running(&test, &sid), "the session runs on");
        assert_eq!(
            test.server.sessions.len(),
            1,
            "the started session never runs"
        );
    }

    #[test]
    fn unchanged_commands_are_not_announced_again() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();
        let changed = || Incoming::CommandsChanged(sid.clone());
        assert!(test.server.handle_incoming(changed()).is_continue());
        assert_eq!(
            test.next_message()["params"]["update"]["sessionUpdate"],
            AVAILABLE_COMMANDS_UPDATE
        );

        assert!(test.server.handle_incoming(changed()).is_continue());

        assert!(test.frames.is_empty());
    }

    #[test]
    fn shutdown_answers_owed_prompts_and_stops_every_session() {
        let mut test = TestServer::with_session();
        let second = test.add_session();
        for (sid, prompt_id) in [(test.sid.clone(), PROMPT_ID), (second, SECOND_PROMPT_ID)] {
            owe(&test.active(&sid).pending, prompt_id);
        }

        let failures = smol::block_on(test.server.close_all());

        assert!(failures.is_empty());
        assert!(test.server.sessions.is_empty());
        let mut answered: Vec<i64> = test
            .frames
            .drain()
            .map(|frame| {
                assert_eq!(frame.message()["result"]["stopReason"], CANCELLED);
                frame.message()["id"].as_i64().unwrap()
            })
            .collect();
        answered.sort_unstable();
        assert_eq!(answered, [PROMPT_ID, SECOND_PROMPT_ID]);
    }

    /// A request received right behind the shutdown is refused as shutting
    /// down, though no session is still starting or closing.
    #[test]
    fn a_request_received_behind_shutdown_is_refused() {
        let test = TestServer::with_session();
        let (events, inbox) = flume::unbounded();
        let list = json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": MODELS_LIST});
        for incoming in [
            Incoming::Shutdown,
            Incoming::Inbound(ConnectionId::TEST, Inbound::Message(list)),
        ] {
            events.send(incoming).unwrap();
        }

        smol::block_on(test.server.server.serve(inbox));

        let refusal = test
            .frames
            .drain()
            .map(|frame| frame.message())
            .find(|message| message["id"] == PROMPT_ID)
            .expect("the request is answered");
        assert_eq!(refusal["error"]["data"][DATA_DETAILS], SHUTTING_DOWN);
    }

    /// A session started for a native client, which published `BEFORE_START` before it started.
    fn natively_started(test: &mut TestServer) -> (SessionId, NativeAttachment, EnvelopeSender) {
        let sid = test.add_session();
        let Some(SessionSlot::Active(mut state)) = test
            .server
            .sessions
            .insert(sid.clone(), SessionSlot::starting())
        else {
            panic!("the session was active");
        };
        let (event_tx, hub, events) = SessionEvents::channel(SessionSnapshot::default());
        *state.owner.first_events_mut() = Some(events);
        state.headless_mut().events = hub;
        event_tx.send(text(BEFORE_START)).unwrap();
        let (reply, attached) = flume::bounded(1);
        test.server.native_opens.insert(
            sid.clone(),
            NativeReply {
                reply,
                attaches: false,
            },
        );
        test.server.settle_start(StartOutcome {
            caller: caller(START_REQUEST_ID),
            session: sid.clone(),
            result: Ok(Started {
                state: *state,
                response: AgentResponse::NewSessionResponse(methods::new_session_response(&sid.0)),
                initial_cost: None,
                info: None,
                updates: Vec::new(),
            }),
            failure: None,
        });
        let attachment = attached
            .try_recv()
            .expect(NOT_ATTACHED)
            .expect(NOT_ATTACHED);
        (sid, attachment, event_tx)
    }

    fn text(text: &str) -> Envelope {
        Envelope {
            event: AgentEvent::TextDelta { text: text.into() },
            task: None,
            subagent: None,
            run_id: 0,
            workflow: None,
        }
    }

    /// A native client hears every event of the session it opened from the first one, also
    /// what the session published before it started, and so does the ACP client attached to
    /// it, in the same order.
    #[test]
    fn a_native_attachment_hears_every_event_from_the_first_beside_an_acp_client() {
        let mut test = TestServer::initialized();
        let (_sid, attachment, event_tx) = natively_started(&mut test);
        event_tx.send(text(AFTER_START)).unwrap();

        let first = attachment.events.snapshot.sequence;
        let native: Vec<(u64, String)> = [BEFORE_START, AFTER_START]
            .map(|_| {
                let event = attachment.events.try_recv_sequenced().unwrap();
                let AgentEvent::TextDelta { text } = &event.envelope.event else {
                    panic!("the session published only text");
                };
                (event.sequence, text.clone())
            })
            .into();
        let mut acp = Vec::new();
        while acp.len() < native.len() {
            let update = test.awaited_message()["params"]["update"].take();
            if update["sessionUpdate"] == AGENT_MESSAGE_CHUNK {
                acp.push(update["content"]["text"].as_str().unwrap().to_owned());
            }
        }

        assert_eq!(
            native,
            [
                (first + 1, BEFORE_START.to_owned()),
                (first + 2, AFTER_START.to_owned())
            ]
        );
        assert_eq!(acp, [BEFORE_START, AFTER_START]);
    }

    /// A native client's control reaches the session while the host's loop handles nothing,
    /// and keeps nothing of it alive: once the host stopped the session, the control is
    /// refused as closed and the session's lease is free.
    #[test]
    fn native_control_bypasses_the_host_loop_and_ends_with_the_session() {
        let mut test = TestServer::initialized();
        let (sid, attachment, _event_tx) = natively_started(&mut test);
        let list = || {
            let (reply, listed) = ControlReply::channel();
            let sent = attachment
                .control
                .request(SessionCommand::Queue(QueueRequest::List { reply }).into());
            (sent, listed)
        };

        let (sent, listed) = list();
        let answered = listed.recv_timeout(FRAME_TIMEOUT);
        let Some(SessionSlot::Active(state)) = test.server.sessions.remove(&sid) else {
            panic!("the session is active");
        };
        let lease = Arc::downgrade(&state.headless().session_lease);
        assert!(
            smol::block_on(close_session(*state, STOP_WITHIN))
                .stopped()
                .is_none()
        );
        let (refused, _) = list();

        assert!(sent.is_ok());
        assert!(matches!(answered, Ok(Ok(_))), "{answered:?}");
        assert!(matches!(refused, Err(ControlError::Closed)));
        assert!(lease.upgrade().is_none());
    }
}
