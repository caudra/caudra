//! The services a node holds behind the hub: sessions, projects, files, git,
//! terminals, media and the browser. The hub authenticates each request, then
//! hands it to the node its path names under `/api/n/<node>/`, with the path
//! made relative to that prefix and what it learned of the caller attached.
//! `caudra serve` holds one node of its own, [`SELF_NODE`], in process.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use caudra_config::LinkService;
use caudra_link::CloseCode;
#[cfg(test)]
use caudra_link::LinkError;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use http::StatusCode;
use hyper::service::Service;
use hyper_util::service::TowerToHyperService;
use serde_json::json;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::acp_socket::{AcpConnector, AcpInput, AcpOutput, NativeJoin, Sockets};
use crate::auth::{Auth, Principal, require_admitted_origin, require_cli, require_principal};
use crate::compression::compressed;
use crate::grouped::{self, PROJECT_SESSIONS_PATH, WORKTREE_SESSIONS_PATH};
use crate::link::{
    LinkHub, LinkingUnavailable, LiveNodePolicy, PAUSED, PolicyAdmission, RoutingRefusal, Selection,
};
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
use crate::workbench::{self, Diffs};
use crate::{browser, media};

/// The node `caudra serve` holds in its own process.
pub(crate) const SELF_NODE: &str = "self";
/// What every node's paths sit under, followed by the node's id.
pub(crate) const NODES_PREFIX: &str = "/api/n/";
/// Where the hub serves the node services of [`SELF_NODE`].
pub(crate) const SELF_PREFIX: &str = "/api/n/self";
pub(crate) const NOT_SERVED: &str =
    "This machine does not serve it to hubs: [link] services leaves out";
const ERROR_FIELD: &str = "error";
const KIND_FIELD: &str = "kind";
const PAUSED_KIND: &str = "paused";
const SERVICE_DENIED_KIND: &str = "service_denied";
const LINK_DISABLED_KIND: &str = "link_disabled";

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
}

/// What the hub learned of a request before handing it to a node: who sent
/// it, and whether it came from a page the hub served, or from the command
/// line with the secret. Each node route decides which of these it needs.
#[derive(Clone)]
pub(crate) struct Caller {
    pub principal: Option<Principal>,
    pub same_origin: bool,
}

/// One ACP client: requests in on `input`, frames out on `output`, each a
/// line of at most `max_line` bytes, for `controller`, as the hub names who
/// holds the socket.
pub(crate) struct AcpClient {
    pub input: AcpInput,
    pub output: AcpOutput,
    pub max_line: usize,
    pub controller: String,
}

/// What the hub knows of a node id.
pub(crate) enum NodeLookup {
    Found(Arc<dyn Node>),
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

    pub(crate) async fn lookup(&self, id: &str, selection: &Selection) -> NodeLookup {
        if id == SELF_NODE {
            if selection.instance.is_some() {
                return NodeLookup::Refused(RoutingRefusal::UnknownInstance);
            }
            return NodeLookup::Found(Arc::clone(&self.own));
        }
        match &self.links {
            Ok(links) => links.lookup(id, selection).await,
            Err(_) => NodeLookup::Unknown,
        }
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
}

/// Where a node's projects, terminals and browsers say they changed, which
/// the event stream wakes on to list them again.
#[derive(Clone, Default)]
pub(crate) struct NodeChanges(Arc<watch::Sender<ChangeCounts>>);

impl NodeChanges {
    pub(crate) fn projects(&self) {
        self.0.send_modify(|counts| counts.projects += 1);
    }

    pub(crate) fn terminals(&self) {
        self.0.send_modify(|counts| counts.terminals += 1);
    }

    pub(crate) fn browsers(&self) {
        self.0.send_modify(|counts| counts.browsers += 1);
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<ChangeCounts> {
        self.0.subscribe()
    }
}

/// The session list clock: one connection to the store kept across polls,
/// so SQLite's `data_version` moves with every commit another makes, and
/// the fingerprint of the list read as it did. The clock of every board is
/// read again as `data_version` moves.
#[derive(Default)]
pub(crate) struct SessionsClock {
    database: Option<SessionDatabase>,
    data_version: Option<i64>,
    fingerprint: Option<u64>,
    clock: u64,
    boards: Arc<BTreeMap<String, u64>>,
}

impl SessionsClock {
    /// Moves the clock when the list changed since asked before. Blocks.
    pub(crate) fn tick(&mut self, state_dir: &StateDir) -> u64 {
        if let Err(error) = self.read(state_dir) {
            tracing::debug!(%error, "could not read whether the session list changed");
            self.database = None;
            self.data_version = None;
        }
        self.clock
    }

    /// The clock of each repository's board as the last tick read it.
    pub(crate) fn boards(&self) -> Arc<BTreeMap<String, u64>> {
        Arc::clone(&self.boards)
    }

    fn read(&mut self, state_dir: &StateDir) -> Result<(), SessionError> {
        let database = match &mut self.database {
            Some(database) => database,
            None => match SessionDatabase::open_existing_state(state_dir)? {
                Some(database) => self.database.insert(database),
                None => return Ok(()),
            },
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

/// What the node services of an in-process node share. `prefix` is where
/// the hub serves them, which the URLs they hand out start with.
pub(crate) struct NodeState {
    pub auth: Arc<Auth>,
    pub stop: CancellationToken,
    pub sockets: Arc<Sockets>,
    pub host: Arc<dyn AcpConnector>,
    pub terminals: Arc<Terminals>,
    pub state_dir: StateDir,
    pub projects: Arc<Projects>,
    pub take_overs: TakeOvers,
    pub prefix: String,
    /// What a hub across a link may use besides sessions, `None` for all.
    pub policy: Option<LiveNodePolicy>,
    pub diffs: Arc<Diffs>,
}

impl NodeState {
    pub(crate) fn serves(&self, service: LinkService) -> bool {
        serves(self.policy.as_ref(), service)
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
    services: Router,
}

impl LocalNode {
    pub(crate) fn new(state: NodeState) -> Self {
        Self {
            host: Arc::clone(&state.host),
            services: services(Arc::new(state)),
        }
    }
}

impl Node for LocalNode {
    fn connect_acp(&self, client: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
        let controller = Some(client.controller).filter(|label| !label.is_empty());
        self.host
            .connect(client.input, client.output, client.max_line, controller);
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
}

/// Every node route. Most need a [`Principal`] and a request from a page the
/// hub served; the ticketed ones need only the latter, and the ones that
/// sandboxed frames reach need neither. A service the node does not serve
/// refuses each of its routes.
fn services(state: Arc<NodeState>) -> Router {
    let serving = |service: LinkService, routes: Router<Arc<NodeState>>| {
        let policy = state.policy.clone();
        routes.route_layer(middleware::from_fn(move |request: Request, next: Next| {
            served_only(serves(policy.as_ref(), service), service, request, next)
        }))
    };
    let command_line = browser::command_line_routes().route_layer(middleware::from_fn(require_cli));
    let terminals = Router::new()
        .route(TERMINALS_PATH, get(terminal::list).post(terminal::open))
        .route(TERMINAL_PATH, put(terminal::resize).delete(terminal::close))
        .route(TERMINAL_TICKET_PATH, post(terminal::ticket))
        .route(TERMINAL_OPEN_PATH, post(terminal::open_clicked));
    let credentialed = Router::new()
        .merge(compressed_reads(serving(
            LinkService::Workbench,
            workbench::reads(),
        )))
        .merge(serving(LinkService::Workbench, workbench::routes()))
        .merge(serving(LinkService::Browser, browser::routes()))
        .route(projects::PROJECTS_PATH, post(projects::add))
        .route(PROJECT_WORKTREES_PATH, post(projects::create))
        .route(projects::CLONE_PATH, post(projects::clone))
        .route(projects::CLONE_RUN_PATH, delete(projects::cancel_clone))
        .route(PROJECT_PATH, delete(projects::remove_project))
        .route(WORKTREE_PATH, delete(projects::remove))
        .route(
            SESSION_PATH,
            get(projects::session_directory).patch(sessions::arrange),
        )
        .route(TAKE_OVER_PATH, post(take_over::take_over))
        .merge(serving(LinkService::Terminal, terminals))
        .merge(command_line)
        .route_layer(middleware::from_fn(require_principal));
    let same_origin = Router::new()
        .merge(serving(
            LinkService::Workbench,
            workbench::ticketed_routes(),
        ))
        .merge(serving(LinkService::Browser, browser::socket_routes()))
        .merge(serving(
            LinkService::Terminal,
            Router::new().route(TERMINAL_CONNECT_PATH, websocket::route(terminal::connect)),
        ))
        .merge(credentialed)
        .route_layer(middleware::from_fn(require_admitted_origin));
    let policy = state.policy.clone();
    Router::new()
        .merge(serving(LinkService::Browser, browser::frame_routes()))
        .merge(media::routes())
        .merge(same_origin)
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
                        || request.headers().contains_key(http::header::UPGRADE))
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
        }))
        .with_state(state)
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

/// Runs `request` when the node serves `service`, else refuses it, naming
/// the service and the setting that leaves it out.
async fn served_only(served: bool, service: LinkService, request: Request, next: Next) -> Response {
    if served {
        return next.run(request).await;
    }
    (
        StatusCode::FORBIDDEN,
        Json(json!({ ERROR_FIELD: format!("{NOT_SERVED} {}", service.name()), KIND_FIELD: SERVICE_DENIED_KIND, "service": service.name() })),
    )
        .into_response()
}
