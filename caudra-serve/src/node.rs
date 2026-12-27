//! The services a node holds behind the hub: sessions, projects, files, git,
//! terminals, media and the browser. The hub authenticates each request, then
//! hands it to the node its path names under `/api/n/<node>/`, with the path
//! made relative to that prefix and what it learned of the caller attached.
//! `caudra serve` holds one node of its own, [`SELF_NODE`], in process.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use axum::extract::{MatchedPath, Request};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use caudra_agent::library::LibraryRoots;
use caudra_config::LinkService;
#[cfg(test)]
use caudra_link::LinkError;
use caudra_link::control::ProcessKind;
use caudra_link::{Acting, CloseCode};
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::{SessionDatabase, SessionError, SessionName};
use caudra_storage::spaces::{HubTree, SpaceError};
use caudra_storage::{StateClass, StateDir};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use http::header::UPGRADE;
use http::{Method, StatusCode};
use hyper::service::Service;
use hyper_util::service::TowerToHyperService;
use serde_json::json;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use tracing::Level;

use crate::access::Scope;
use crate::acp_socket::{AcpConnector, AcpInput, AcpOutput, NativeJoin, Sockets};
#[cfg(caudra_computers)]
use crate::auth::require_command_line;
use crate::auth::{
    Auth, Principal, person_only, require_admitted_origin, require_cli, require_principal,
};
use crate::compression::compressed;
use crate::computers;
#[cfg(caudra_computers)]
use crate::computers::ComputerService;
use crate::grouped::{self, PROJECT_SESSIONS_PATH, WORKTREE_SESSIONS_PATH};
use crate::incognito::{self, INCOGNITO_CONNECT_PATH, INCOGNITO_PATH, INCOGNITO_TICKET_PATH};
use crate::link::{
    HubProviderAccountsStore, LinkHub, LinkingUnavailable, LiveNodePolicy, NodeLimits, PAUSED,
    PolicyAdmission, RoutingRefusal, Selection, TuiSessions,
};
use crate::manage::mcp::McpSignIns;
use crate::manage::models::ModelTests;
use crate::manage::provider_accounts::ProviderAccountPools;
use crate::manage::speed::SpeedFits;
use crate::manage::{self, Managers};
use crate::projects::{
    self, PROJECT_PATH, PROJECT_WORKTREES_PATH, Projects, SESSION_PATH, WORKTREE_PATH,
};
use crate::sessions::{self, HELD_PATH, PROJECTS_PATH, SEARCH_PATH};
use crate::take_over::{self, TAKE_OVER_PATH, TakeOvers};
use crate::terminal::{
    self, TERMINAL_CONNECT_PATH, TERMINAL_OPEN_PATH, TERMINAL_PATH, TERMINAL_TICKET_PATH,
    TERMINALS_PATH, Terminals,
};
use crate::websocket;
use crate::workbench::{self, Diffs, Merges};
use crate::{browser, media};

/// The node `caudra serve` holds in its own process.
pub(crate) const SELF_NODE: &str = "self";
const SERVED_FROM_HUB: &str = "served a request from the hub";
/// What every node's paths sit under, followed by the node's id.
pub(crate) const NODES_PREFIX: &str = "/api/n/";
/// Where the hub serves the node services of [`SELF_NODE`].
pub(crate) const SELF_PREFIX: &str = "/api/n/self";
/// What every node's frame content sits under, followed by the node's id:
/// what frames, media elements and navigations load by a ticket or a
/// capability in their URL.
pub(crate) const FRAMES_PREFIX: &str = "/f/";
/// Where the hub serves the frame content of [`SELF_NODE`].
pub(crate) const SELF_FRAME_PREFIX: &str = "/f/self";
/// Where a node mounts its frame routes, which the hub keeps ahead of a
/// frame request's path, so no route answers outside its class.
pub(crate) const FRAME_ROUTES: &str = "/f";
pub(crate) const NOT_SERVED: &str =
    "This machine does not serve it to hubs: its link limits leave out";
pub(crate) const TUI_SERVES_SESSIONS: &str =
    "A TUI serves hubs only its sessions, so caudra node on this machine serves its";
const ERROR_FIELD: &str = "error";
const KIND_FIELD: &str = "kind";
/// How long reading the names of sessions waits for a SQLite writer.
const NAMES_READ_WAIT: Duration = Duration::from_millis(250);
const PAUSED_KIND: &str = "paused";
const SERVICE_DENIED_KIND: &str = "service_denied";
const LINK_DISABLED_KIND: &str = "link_disabled";
/// The reads a hub makes of a node for no one, to keep the lists it shows
/// every page: its projects, terminals and browsers.
pub(crate) const HUB_OWN_READS: [&str; 3] = [
    projects::PROJECTS_PATH,
    TERMINALS_PATH,
    browser::STATUS_PATH,
];

/// Something that holds sessions and serves them to the hub: ACP for each
/// browser socket, and its HTTP services for every path under its prefix.
pub(crate) trait Node: Send + Sync {
    /// Serves one more ACP client, as [`AcpConnector::connect`] does. A node
    /// across a link answers why the client's link ended, once that is what
    /// detached it, before it ends the client's output.
    fn connect_acp(&self, client: AcpClient) -> Option<oneshot::Receiver<CloseCode>>;

    /// Answers one request the hub admitted, its path relative to the node's
    /// prefix and its [`Caller`] attached. A request that upgrades to a
    /// socket carries its upgrade along.
    fn http(&self, request: Request) -> BoxFuture<'static, Response>;

    /// Joins `session` for a native client, as [`AcpConnector::join_native`]
    /// does. `None` from a node that serves no native client.
    fn join_native(
        &self,
        _session: SessionId,
        _controller: String,
        _read_only: bool,
    ) -> Option<NativeJoin> {
        None
    }

    /// Serves the hub's agent host, as [`AcpConnector::connect_agent`] does.
    /// False from a node that opens no agent.
    fn connect_agent(&self, _client: AcpClient) -> bool {
        false
    }

    /// Notes that `devices` are signed in to the hub `hub` now, as it told
    /// across a link, so what any other device of the hub opened here ends.
    fn hub_signed_in(&self, _hub: &str, _devices: Vec<String>) {}

    /// The computers the node runs, which take the firewall profiles of the
    /// hub that manages it. `None` from a node that runs none.
    #[cfg(caudra_computers)]
    fn computers(&self) -> Option<Arc<ComputerService>> {
        None
    }
}

/// What the hub learned of a request before handing it to a node: who sent
/// it, and whether it came from a page the hub served, or from the command
/// line with the secret, and the session it proved it acts for. Each node
/// route decides which of these it needs.
#[derive(Clone)]
pub(crate) struct Caller {
    pub principal: Option<Principal>,
    pub same_origin: bool,
    /// The session whose lease the calling process holds, as the hub saw on
    /// its own socket, or as the agent named it in process.
    pub session: Option<SessionId>,
}

/// One ACP client: requests in on `input`, frames out on `output`, each a
/// line of at most `max_line` bytes, for `controller`, as the hub names who
/// holds the socket, acting for `on_behalf_of`, `None` for the hub's own
/// agent host.
pub(crate) struct AcpClient {
    pub input: AcpInput,
    pub output: AcpOutput,
    pub max_line: usize,
    pub controller: String,
    pub on_behalf_of: Option<Acting>,
    /// The one session the client may reach, when its opener named one.
    pub session: Option<SessionId>,
}

/// What the hub knows of a node id.
pub(crate) enum NodeLookup {
    /// Linked now, with the scopes the hub grants it.
    Found(Arc<dyn Node>, BTreeSet<Scope>),
    /// Paired, and not linked now.
    Offline,
    Unknown,
    Refused(RoutingRefusal),
}

/// The nodes the hub routes to: its own, and those linked to it, or why
/// none can link.
pub(crate) struct Nodes {
    own: Arc<dyn Node>,
    links: Result<Arc<LinkHub>, LinkingUnavailable>,
}

impl Nodes {
    /// The hub with only its own node.
    #[cfg(test)]
    pub(crate) fn of_self(node: Arc<dyn Node>) -> Self {
        Self::new(node, Err(LinkError::Authentication.into()))
    }

    /// The hub with its own node and those that link to `links`, when its
    /// link storage opened.
    pub(crate) fn new(own: Arc<dyn Node>, links: Result<Arc<LinkHub>, LinkingUnavailable>) -> Self {
        Self { own, links }
    }

    /// The node `id` names. The hub's own node serves what the processes of this machine link
    /// for it, as [`LinkHub::local`] says.
    pub(crate) async fn lookup(&self, id: &str, selection: &Selection) -> NodeLookup {
        let own = || NodeLookup::Found(Arc::clone(&self.own), Scope::held(Scope::all(), true));
        if id == SELF_NODE {
            if selection.instance.is_some() {
                return NodeLookup::Refused(RoutingRefusal::UnknownInstance);
            }
            return own();
        }
        let Ok(links) = &self.links else {
            return NodeLookup::Unknown;
        };
        if let Some(local) = links.local(id, selection) {
            return match local {
                Ok(()) => own(),
                Err(refusal) => NodeLookup::Refused(refusal),
            };
        }
        links.lookup(id, selection).await
    }

    pub(crate) fn links(&self) -> Result<&Arc<LinkHub>, &LinkingUnavailable> {
        self.links.as_ref()
    }
}

/// How many times each list a node holds may have changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChangeCounts {
    pub projects: u64,
    pub terminals: u64,
    pub browsers: u64,
    pub computers: u64,
}

/// Where a node's projects, terminals, browsers and computers say they
/// changed, which the event stream wakes on to list or tell them again, and
/// whether an event stream or a hub link is open to hear it, as
/// `(streams, links)`.
#[derive(Clone, Default)]
pub(crate) struct NodeChanges {
    counts: Arc<watch::Sender<ChangeCounts>>,
    watched: Arc<watch::Sender<(bool, usize)>>,
}

/// A hub link telling the node's changes, which keeps them watched until dropped.
pub(crate) struct LinkWatching(NodeChanges);

impl Drop for LinkWatching {
    fn drop(&mut self) {
        self.0
            .watched
            .send_modify(|(_, links)| *links = links.saturating_sub(1));
    }
}

impl NodeChanges {
    pub(crate) fn projects(&self) {
        self.counts.send_modify(|counts| counts.projects += 1);
    }

    pub(crate) fn terminals(&self) {
        self.counts.send_modify(|counts| counts.terminals += 1);
    }

    pub(crate) fn browsers(&self) {
        self.counts.send_modify(|counts| counts.browsers += 1);
    }

    #[cfg(caudra_computers)]
    pub(crate) fn computers(&self) {
        self.counts.send_modify(|counts| counts.computers += 1);
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<ChangeCounts> {
        self.counts.subscribe()
    }

    /// Says whether an event stream is open now.
    pub(crate) fn watch(&self, open: bool) {
        self.watched.send_if_modified(|(streams, _)| {
            let changed = *streams != open;
            *streams = open;
            changed
        });
    }

    /// Keeps the changes watched while a hub link tells them.
    pub(crate) fn watch_linked(&self) -> LinkWatching {
        self.watched.send_modify(|(_, links)| *links += 1);
        LinkWatching(self.clone())
    }

    #[cfg(caudra_computers)]
    pub(crate) fn watched(&self) -> watch::Receiver<(bool, usize)> {
        self.watched.subscribe()
    }
}

/// The session list clock: one connection to the store kept across polls,
/// so SQLite's `data_version` moves with every commit another makes, and
/// the fingerprint of the list read as it did. The clock of every board is
/// read again as `data_version` moves, and the spaces as their revision does.
#[derive(Default)]
pub(crate) struct SessionsClock {
    database: Option<SessionDatabase>,
    /// The store of the spaces, while the sessions are in another one that
    /// goes with the server.
    lasting: Option<SessionDatabase>,
    data_version: Option<i64>,
    fingerprint: Option<u64>,
    clock: u64,
    boards: Arc<BTreeMap<String, u64>>,
    spaces: Arc<HubTree>,
    /// The space each session was saved in as last read.
    saved_in: HashMap<SessionId, Option<SpaceId>>,
}

impl SessionsClock {
    /// Moves the clock when the list changed since asked before. Blocks.
    pub(crate) fn tick(&mut self, state_dir: &StateDir) -> u64 {
        if let Err(error) = self.read(state_dir) {
            tracing::debug!(%error, "could not read whether the session list changed");
            self.reopen();
        }
        self.clock
    }

    /// The clock of each repository's board as the last tick read it.
    pub(crate) fn boards(&self) -> Arc<BTreeMap<String, u64>> {
        Arc::clone(&self.boards)
    }

    /// The spaces as they are now. Blocks.
    pub(crate) fn spaces(&mut self, state_dir: &StateDir) -> Arc<HubTree> {
        if let Err(error) = self.read_spaces(state_dir) {
            tracing::debug!(%error, "could not read the spaces");
            self.reopen();
        }
        Arc::clone(&self.spaces)
    }

    /// The space each of `sessions` is saved in, `None` while nobody decided
    /// it. Knows none of them while no one uses spaces. A read that fails
    /// leaves each where it was last read. Blocks.
    pub(crate) fn spaces_of(
        &mut self,
        state_dir: &StateDir,
        sessions: impl Iterator<Item = SessionId> + Clone,
    ) -> HashMap<SessionId, Option<SpaceId>> {
        if !self.spaces(state_dir).tree.is_used() {
            return HashMap::new();
        }
        match self.read_spaces_of(state_dir, sessions.clone()) {
            Ok(saved_in) => self.saved_in = saved_in,
            Err(error) => {
                tracing::debug!(%error, "could not read the spaces of the open sessions");
                self.reopen();
            }
        }
        sessions
            .map(|session| (session, self.saved_in.get(&session).copied().flatten()))
            .collect()
    }

    fn reopen(&mut self) {
        self.database = None;
        self.lasting = None;
        self.data_version = None;
    }

    fn read_spaces_of(
        &mut self,
        state_dir: &StateDir,
        sessions: impl Iterator<Item = SessionId>,
    ) -> Result<HashMap<SessionId, Option<SpaceId>>, SpaceError> {
        let Some(database) = kept(&mut self.database, state_dir)? else {
            return Ok(HashMap::new());
        };
        let spaces = database.spaces();
        sessions
            .map(|session| Ok((session, spaces.session_space(session)?)))
            .collect()
    }

    fn read_spaces(&mut self, state_dir: &StateDir) -> Result<(), SpaceError> {
        let store = if state_dir.is_ephemeral() {
            &mut self.lasting
        } else {
            &mut self.database
        };
        let Some(database) = kept(store, &state_dir.for_class(StateClass::Persistent))? else {
            return Ok(());
        };
        let spaces = database.spaces();
        if spaces.revision()? != self.spaces.tree.revision() {
            self.spaces = Arc::new(spaces.tree_and_gone()?);
        }
        Ok(())
    }

    fn read(&mut self, state_dir: &StateDir) -> Result<(), SessionError> {
        let Some(database) = kept(&mut self.database, state_dir)? else {
            return Ok(());
        };
        let data_version = database.data_version()?;
        if self.data_version == Some(data_version) {
            return Ok(());
        }
        let fingerprint = database.listing_fingerprint()?;
        match database.board_clocks() {
            Ok(boards) => self.boards = Arc::new(boards.into_iter().collect()),
            Err(error) => tracing::debug!(%error, "could not read the board clocks"),
        }
        self.data_version = Some(data_version);
        if self.fingerprint != Some(fingerprint) {
            self.fingerprint = Some(fingerprint);
            self.clock += 1;
        }
        Ok(())
    }
}

/// The connection `database` keeps to the store of `state_dir`, opened once
/// there is one.
fn kept<'a>(
    database: &'a mut Option<SessionDatabase>,
    state_dir: &StateDir,
) -> Result<Option<&'a SessionDatabase>, SessionError> {
    if database.is_none() {
        *database = SessionDatabase::open_existing_state(state_dir)?;
    }
    Ok(database.as_ref())
}

/// The names of sessions as their store tells them, read on one connection
/// kept while the store has its WAL, so a read learns from `data_version`
/// whether anything was written since it last checked a session. A session
/// is named again as its `write_version` moves.
#[derive(Default)]
pub(crate) struct SessionNames {
    database: Option<SessionDatabase>,
    named: HashMap<SessionId, Named>,
}

/// A session's name, and when it was read.
struct Named {
    write_version: Option<i64>,
    /// The kept connection's `data_version` when the session was last
    /// checked, `None` when read on a connection that was not kept.
    checked: Option<i64>,
    name: SessionName,
}

impl SessionNames {
    /// The name of each of `sessions` in the store of `state_dir`, `Untitled`
    /// for one that cannot be read, and none when the store cannot be.
    /// Blocks.
    pub(crate) fn of(
        &mut self,
        state_dir: &StateDir,
        sessions: &[SessionId],
    ) -> HashMap<SessionId, SessionName> {
        if sessions.is_empty() {
            return HashMap::new();
        }
        if let Err(error) = self.read(state_dir, sessions) {
            tracing::debug!(%error, sessions = sessions.len(), "could not read the names of sessions");
            self.database = None;
            self.named.clear();
            return HashMap::new();
        }
        sessions
            .iter()
            .map(|session| {
                let name = self.named.get(session).map(|named| named.name.clone());
                (*session, name.unwrap_or_default())
            })
            .collect()
    }

    fn read(&mut self, state_dir: &StateDir, sessions: &[SessionId]) -> Result<(), SessionError> {
        if self.database.is_none() {
            self.database = SessionDatabase::open_read_only_shared(state_dir, NAMES_READ_WAIT).ok();
        }
        match &self.database {
            Some(database) => {
                let data_version = database.data_version()?;
                name_again(&mut self.named, database, Some(data_version), sessions);
            }
            None => {
                let database = SessionDatabase::open_read_only_briefly(state_dir, NAMES_READ_WAIT)?;
                name_again(&mut self.named, &database, None, sessions);
            }
        }
        Ok(())
    }
}

/// Names again each of `sessions` that was not checked at `data_version`
/// and was written since it was named, forgetting one that cannot be read.
fn name_again(
    named: &mut HashMap<SessionId, Named>,
    database: &SessionDatabase,
    data_version: Option<i64>,
    sessions: &[SessionId],
) {
    for &session in sessions {
        let known = named.get(&session);
        if data_version.is_some() && known.is_some_and(|known| known.checked == data_version) {
            continue;
        }
        match name_at(database, session, known) {
            Ok((write_version, name)) => {
                let entry = Named {
                    write_version,
                    checked: data_version,
                    name,
                };
                named.insert(session, entry);
            }
            Err(error) => {
                tracing::debug!(%error, %session, "could not read a session's name");
                named.remove(&session);
            }
        }
    }
}

/// The `write_version` of `session` and its name, `known` unless it was
/// written since.
fn name_at(
    database: &SessionDatabase,
    session: SessionId,
    known: Option<&Named>,
) -> Result<(Option<i64>, SessionName), SessionError> {
    let write_version = database.write_version(session)?;
    let name = match known {
        Some(known) if write_version.is_some() && known.write_version == write_version => {
            known.name.clone()
        }
        _ => database.session_name(session)?,
    };
    Ok((write_version, name))
}

/// What the node services of an in-process node share. `frame_prefix` is
/// where the hub serves its frame content, which the ticketed URLs it hands
/// out start with.
pub(crate) struct NodeState {
    pub auth: Arc<Auth>,
    pub stop: CancellationToken,
    pub sockets: Arc<Sockets>,
    pub host: Arc<dyn AcpConnector>,
    pub terminals: Arc<Terminals>,
    pub state_dir: StateDir,
    pub projects: Arc<Projects>,
    pub take_overs: TakeOvers,
    pub frame_prefix: String,
    /// What a hub across a link may use besides sessions, `None` for all.
    pub policy: Option<LiveNodePolicy>,
    pub diffs: Arc<Diffs>,
    pub pages: workbench::page::Pages,
    pub merges: Arc<Merges>,
    pub provider_accounts: Arc<ProviderAccountPools>,
    /// The global `caudra.toml` its settings edit, `None` without a
    /// configuration directory.
    pub config_path: Option<PathBuf>,
    /// Which hub manages the node, `None` for the hub's own node.
    pub managers: Option<Managers>,
    /// What keeps `policy` at the link limits in force, `None` for the
    /// hub's own node and a policy held as it is.
    pub limits: Option<NodeLimits>,
    pub model_tests: Arc<ModelTests>,
    pub speed_fits: Arc<SpeedFits>,
    pub mcp_sign_ins: McpSignIns,
    /// What the hub lends its nodes, told each time its own global
    /// `mcp.toml` changes here. `None` on a node that lends nothing.
    pub hub_lending: Option<Arc<HubProviderAccountsStore>>,
    /// The links of the hub this node is, which an edit of a provider it
    /// lends checks with. Weak, as the links hold the hub's own node.
    pub hub_links: Option<Weak<LinkHub>>,
    /// The sessions the TUIs linked to a `caudra node` run, `None` on any
    /// other process.
    pub tuis: Option<Arc<dyn TuiSessions>>,
    /// The headless kind is its state directory's `caudra node`.
    pub kind: ProcessKind,
    /// Where `manage/library` reads and writes the node's skills, profiles
    /// and commands, and the copies its hub assigned it.
    pub library: LibraryRoots,
    /// The computers the node runs, `None` on a process that runs none.
    #[cfg(caudra_computers)]
    pub computers: Option<Arc<ComputerService>>,
}

impl NodeState {
    /// Whether a hub may use `service` here now. A TUI serves none of its
    /// machine's services.
    pub(crate) fn serves(&self, service: LinkService) -> bool {
        self.kind != ProcessKind::Tui && serves(self.policy.as_ref(), service)
    }
}

/// Whether a hub may use `service` now. A node without a policy is the
/// hub's own, which serves everything.
fn serves(policy: Option<&LiveNodePolicy>, service: LinkService) -> bool {
    policy.is_none_or(|policy| policy.in_effect().policy.services.contains(&service))
}

/// A node in the hub's process: its ACP host and the services over it.
pub(crate) struct LocalNode {
    host: Arc<dyn AcpConnector>,
    auth: Arc<Auth>,
    services: Router,
    #[cfg(caudra_computers)]
    computers: Option<Arc<ComputerService>>,
}

impl LocalNode {
    pub(crate) fn new(state: Arc<NodeState>) -> Self {
        Self {
            host: Arc::clone(&state.host),
            auth: Arc::clone(&state.auth),
            #[cfg(caudra_computers)]
            computers: state.computers.clone(),
            services: services(state),
        }
    }
}

impl Node for LocalNode {
    fn connect_acp(&self, client: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
        let controller = Some(client.controller).filter(|label| !label.is_empty());
        self.host
            .interactive(client.input, client.output, client.max_line, controller);
        None
    }

    fn http(&self, request: Request) -> BoxFuture<'static, Response> {
        TowerToHyperService::new(self.services.clone())
            .call(request)
            .map(|answered| match answered {
                Ok(response) => response,
                Err(infallible) => match infallible {},
            })
            .boxed()
    }

    fn join_native(
        &self,
        session: SessionId,
        controller: String,
        read_only: bool,
    ) -> Option<NativeJoin> {
        self.host.join_native(session, controller, read_only)
    }

    fn connect_agent(&self, client: AcpClient) -> bool {
        self.host
            .connect_agent(
                client.input,
                client.output,
                client.max_line,
                client.controller,
            )
            .is_some()
    }

    fn hub_signed_in(&self, hub: &str, devices: Vec<String>) {
        self.auth
            .devices()
            .hub_signed_in(hub, devices.into_iter().collect());
    }

    #[cfg(caudra_computers)]
    fn computers(&self) -> Option<Arc<ComputerService>> {
        self.computers.clone()
    }
}

/// Every node route, in two classes. The interfaces need a request from a
/// page the hub served and a [`Principal`]: their sockets' tickets are the
/// hub's, which names the principal once it spends one.
/// What frames, media elements and navigations load sits under
/// [`FRAME_ROUTES`] and needs neither: a ticket or a capability in its URL
/// opens it. A service the node does not serve refuses each of its routes.
fn services(state: Arc<NodeState>) -> Router {
    let tui = state.kind == ProcessKind::Tui;
    let serving = |service: LinkService, routes: Router<Arc<NodeState>>| {
        let policy = state.policy.clone();
        routes.route_layer(middleware::from_fn(move |request: Request, next: Next| {
            let refusal = if tui {
                Some(TUI_SERVES_SESSIONS)
            } else {
                (!serves(policy.as_ref(), service)).then_some(NOT_SERVED)
            };
            served_only(refusal, service, request, next)
        }))
    };
    let persons = |routes: Router<Arc<NodeState>>| {
        routes.route_layer(middleware::from_fn_with_state(
            state.state_dir.clone(),
            person_only,
        ))
    };
    let browsing = |routes: Router<Arc<NodeState>>| {
        serving(LinkService::Browser, persons(routes)).route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            browser::unless_served_elsewhere,
        ))
    };
    let command_line = browser::command_line_routes().route_layer(middleware::from_fn(require_cli));
    let terminals = Router::new()
        .route(TERMINALS_PATH, get(terminal::list).post(terminal::open))
        .route(TERMINAL_PATH, put(terminal::resize).delete(terminal::close))
        .route(TERMINAL_TICKET_PATH, post(terminal::ticket))
        .route(TERMINAL_CONNECT_PATH, websocket::route(terminal::connect))
        .route(TERMINAL_OPEN_PATH, post(terminal::open_clicked));
    // A computer runs shells for whoever reaches it, so a hub reaches computers where it may
    // open terminals, and its agents' calls where it acts for its command line.
    let computing = persons(computers::routes());
    #[cfg(caudra_computers)]
    let computing = computing
        .merge(
            computers::command_line_routes().route_layer(middleware::from_fn(require_command_line)),
        )
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            computers::unless_served_elsewhere,
        ));
    let terminals = persons(terminals).merge(computing);
    let credentialed = Router::new()
        .merge(compressed_reads(serving(
            LinkService::Workbench,
            workbench::reads(),
        )))
        .merge(serving(LinkService::Workbench, workbench::routes()))
        .merge(browsing(browser::routes()))
        .route(projects::PROJECTS_PATH, post(projects::add))
        .route(projects::FOLDERS_PATH, post(projects::create_folder))
        .route(PROJECT_WORKTREES_PATH, post(projects::create))
        .route(
            projects::FRESH_WORKTREES_PATH,
            get(projects::suggest_fresh).post(projects::create_fresh),
        )
        .route(projects::CLONE_PATH, post(projects::clone))
        .route(projects::CLONE_RUN_PATH, delete(projects::cancel_clone))
        .route(PROJECT_PATH, delete(projects::remove_project))
        .route(WORKTREE_PATH, delete(projects::remove))
        .route(
            SESSION_PATH,
            get(projects::session_directory).patch(sessions::arrange),
        )
        .route(TAKE_OVER_PATH, post(take_over::take_over))
        .route(INCOGNITO_PATH, get(incognito::capability))
        .route(INCOGNITO_TICKET_PATH, post(incognito::ticket))
        .route(INCOGNITO_CONNECT_PATH, websocket::route(incognito::connect))
        .merge(serving(LinkService::Terminal, terminals))
        .merge(serving(LinkService::Workbench, workbench::socket_routes()))
        .merge(browsing(browser::socket_routes()))
        .merge(command_line)
        .route_layer(middleware::from_fn(require_principal));
    let interfaces = credentialed.route_layer(middleware::from_fn(require_admitted_origin));
    let frames = Router::new()
        .merge(browsing(browser::frame_routes()))
        .merge(serving(LinkService::Workbench, workbench::frame_routes()))
        .merge(media::frame_routes());
    let management = manage::routes(state.managers.clone())
        .route_layer(middleware::from_fn(require_principal))
        .route_layer(middleware::from_fn(require_admitted_origin))
        .route_layer(middleware::from_fn(audit));
    let policy = state.policy.clone();
    let routes = Router::new()
        .merge(media::routes())
        .merge(interfaces)
        .nest(FRAME_ROUTES, frames)
        .route_layer(middleware::from_fn(audit))
        .layer(middleware::from_fn(move |mut request: Request, next: Next| {
            let admitted = policy.as_ref().map(LiveNodePolicy::admit);
            async move {
                let Some(admitted) = admitted else {
                    return next.run(request).await;
                };
                let policy = Arc::clone(admitted.snapshot());
                if !policy.enabled {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({ ERROR_FIELD: CloseCode::LinkDisabled.websocket_reason(), KIND_FIELD: LINK_DISABLED_KIND })),
                    ).into_response();
                }
                if policy.paused
                    && (!request.method().is_safe()
                        || request.headers().contains_key(UPGRADE))
                {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({ ERROR_FIELD: PAUSED, KIND_FIELD: PAUSED_KIND })),
                    )
                        .into_response();
                }
                request
                    .extensions_mut()
                    .insert(PolicyAdmission(policy.revision));
                admitted.scope(next.run(request)).await
            }
        }));
    if tui {
        routes.with_state(state)
    } else {
        routes.merge(management).with_state(state)
    }
}

/// Logs each request a hub sends across a link, with whom it acts for, so
/// the node's owner can audit what the hub did: what opens a socket or may
/// change something at `info`, and every read at `debug`.
async fn audit(request: Request, next: Next) -> Response {
    let caller = request
        .extensions()
        .get::<Caller>()
        .and_then(|caller| match &caller.principal {
            Some(Principal::Hub(caller)) => Some(caller.clone()),
            _ => None,
        });
    let Some(caller) = caller else {
        return next.run(request).await;
    };
    let method = request.method().clone();
    let socket = request.headers().contains_key(UPGRADE) || method == Method::CONNECT;
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|route| route.as_str().to_owned());
    let started = Instant::now();
    let response = next.run(request).await;
    macro_rules! served {
        ($level:expr) => {
            tracing::event!(
                $level,
                hub = %caller.hub,
                on_behalf_of = ?caller.on_behalf_of,
                %method,
                route,
                socket,
                status = response.status().as_u16(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "{SERVED_FROM_HUB}"
            )
        };
    }
    if socket || !method.is_safe() {
        served!(Level::INFO);
    } else {
        served!(Level::DEBUG);
    }
    response
}

/// The node's large reads, [`compressed`]: session lists and search,
/// projects and worktrees, and `workbench`'s reads. Each is user content
/// and carries no secret the server issues. Tickets, terminals, the
/// browser, media, raw file bytes and every change stay out.
fn compressed_reads(workbench: Router<Arc<NodeState>>) -> Router<Arc<NodeState>> {
    compressed(
        workbench
            .route(SEARCH_PATH, get(sessions::search))
            .route(HELD_PATH, get(sessions::held))
            .route(PROJECTS_PATH, get(sessions::projects))
            .route(projects::PROJECTS_PATH, get(projects::list))
            .route(PROJECT_WORKTREES_PATH, get(projects::worktrees))
            .route(projects::FOLDERS_PATH, get(projects::folders))
            .route(PROJECT_SESSIONS_PATH, get(grouped::of_project))
            .route(WORKTREE_SESSIONS_PATH, get(grouped::of_worktree)),
    )
}

/// Runs `request` unless `refusal` says why hubs may not reach `service`
/// here, else refuses it, naming the service. Management routes sit outside
/// it.
async fn served_only(
    refusal: Option<&str>,
    service: LinkService,
    request: Request,
    next: Next,
) -> Response {
    let Some(refusal) = refusal else {
        return next.run(request).await;
    };
    (
        StatusCode::FORBIDDEN,
        Json(json!({ ERROR_FIELD: format!("{refusal} {}", service.name()), KIND_FIELD: SERVICE_DENIED_KIND, "service": service.name() })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use axum::Router;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::middleware;
    use axum::routing::any;
    use caudra_storage::StateDir;
    use caudra_storage::id::{ItemId, SessionId};
    use caudra_storage::sessions::{SESSIONS_DB_FILE, Session, SessionDatabase, SessionName};
    use futures_lite::future;
    use http::header::UPGRADE;
    use http::{Method, StatusCode};
    use hyper::service::Service;
    use hyper_util::service::TowerToHyperService;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tracing::Level;
    use tracing_subscriber::fmt::MakeWriter;

    use super::{Caller, SERVED_FROM_HUB, SessionNames, audit};
    use crate::auth::{HubCaller, Principal};
    use crate::sessions::tests::Message;

    const MODEL: &str = "anthropic/claude-test";
    const CWD: &str = "/project";
    const FIRST_TITLE: &str = "Fix the flaky test";
    const SECOND_TITLE: &str = "Ship the release";
    const RENAMED: &str = "Ship the release notes";
    const PROMPT: &str = "why does the test fail";
    const AUDITED_ROUTE: &str = "/audited";
    const HUB: &str = "hub-a";
    const WEBSOCKET: &str = "websocket";

    type StoredSession = Session<Message, Value, Value>;

    /// What a hub opens or may change shows in the node's log by default,
    /// and what it only reads shows below that.
    #[test_case(Method::GET, false, Level::DEBUG ; "read")]
    #[test_case(Method::POST, false, Level::INFO ; "change")]
    #[test_case(Method::GET, true, Level::INFO ; "socket_opening")]
    fn the_audit_logs_what_a_hub_changes_above_what_it_reads(
        method: Method,
        socket: bool,
        expected: Level,
    ) {
        let logs: &'static Mutex<Vec<u8>> = Box::leak(Box::default());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(Level::TRACE)
            .with_ansi(false)
            .with_writer(move || logs.make_writer())
            .finish();
        let audited = TowerToHyperService::new(
            Router::new()
                .route(AUDITED_ROUTE, any(|| async { StatusCode::NO_CONTENT }))
                .route_layer(middleware::from_fn(audit)),
        );
        let mut request = Request::builder().method(method).uri(AUDITED_ROUTE);
        if socket {
            request = request.header(UPGRADE, WEBSOCKET);
        }
        let mut request = request.body(Body::empty()).unwrap();
        request.extensions_mut().insert(Caller {
            principal: Some(Principal::Hub(HubCaller {
                hub: HUB.to_owned(),
                on_behalf_of: None,
            })),
            same_origin: false,
            session: None,
        });

        tracing::subscriber::with_default(subscriber, || {
            future::block_on(audited.call(request)).unwrap();
        });

        let logged = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        let line = logged
            .lines()
            .find(|line| line.contains(SERVED_FROM_HUB))
            .unwrap();
        assert!(line.contains(expected.as_str()), "{line}");
        assert!(line.contains(&format!("socket={socket}")), "{line}");
    }

    /// A store held open as a running node holds it, so the names are read
    /// on a kept connection.
    fn held_store() -> (TempDir, StateDir, SessionDatabase) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let store = SessionDatabase::open_state(&state).unwrap();
        (temp, state, store)
    }

    fn titled(store: &mut SessionDatabase, title: &str) -> StoredSession {
        let mut session = StoredSession::new(MODEL, CWD);
        session.set_title(title.to_owned());
        store.save(&session, None).unwrap();
        session
    }

    fn named(names: &[(SessionId, &str)]) -> HashMap<SessionId, SessionName> {
        names
            .iter()
            .map(|(session, title)| (*session, SessionName::Title((*title).to_owned())))
            .collect()
    }

    #[test_case(true ; "after_another_was_asked")]
    #[test_case(false ; "asked_first")]
    fn a_rename_names_a_session_however_the_others_were_asked_since(other_asked_first: bool) {
        let (_temp, state, mut store) = held_store();
        let first = titled(&mut store, FIRST_TITLE);
        let mut second = titled(&mut store, SECOND_TITLE);
        let mut names = SessionNames::default();
        let both = names.of(&state, &[first.id, second.id]);
        assert!(names.database.is_some());

        second.set_title(RENAMED.to_owned());
        store.save(&second, None).unwrap();
        let first_again = other_asked_first.then(|| names.of(&state, &[first.id]));
        let second_again = names.of(&state, &[second.id]);

        assert_eq!(
            both,
            named(&[(first.id, FIRST_TITLE), (second.id, SECOND_TITLE)])
        );
        assert_eq!(
            first_again,
            other_asked_first.then(|| named(&[(first.id, FIRST_TITLE)]))
        );
        assert_eq!(second_again, named(&[(second.id, RENAMED)]));
    }

    #[test_case(false ; "asked_after_a_readable_one")]
    #[test_case(true ; "asked_before_a_readable_one")]
    fn a_session_that_cannot_be_read_leaves_the_others_named(unreadable_first: bool) {
        let (_temp, state, mut store) = held_store();
        let healthy = titled(&mut store, FIRST_TITLE);
        let mut unreadable = StoredSession::new(MODEL, CWD);
        unreadable.replace_messages(vec![
            serde_json::from_value(json!({
                "id": ItemId::generate().to_string(),
                "type": "user",
                "origin": "turn",
                "text": PROMPT,
            }))
            .unwrap(),
        ]);
        store.save(&unreadable, None).unwrap();
        store.spoil_history(unreadable.id).unwrap();
        let mut names = SessionNames::default();

        let mut asked = [healthy.id, unreadable.id];
        if unreadable_first {
            asked.reverse();
        }

        let read = names.of(&state, &asked);

        assert_eq!(
            read,
            HashMap::from([
                (healthy.id, SessionName::Title(FIRST_TITLE.into())),
                (unreadable.id, SessionName::Untitled),
            ])
        );
        assert!(names.database.is_some());
    }

    #[test_case(true ; "while_a_store_is_held_open")]
    #[test_case(false ; "while_no_store_exists")]
    fn asking_for_no_sessions_opens_no_store(stored: bool) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let _store = stored.then(|| SessionDatabase::open_state(&state).unwrap());
        let mut names = SessionNames::default();

        let read = names.of(&state, &[]);

        assert!(read.is_empty());
        assert!(names.database.is_none());
        assert_eq!(state.path().join(SESSIONS_DB_FILE).exists(), stored);
    }
}
