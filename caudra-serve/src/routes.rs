use std::mem;
use std::path::PathBuf;
use std::process;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::extract::{DefaultBodyLimit, Query, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Extension, Json, Router};
use caudra_docs::DocsLibrary;
use caudra_files::scm::engine::MERGE_LIMITS;
use caudra_integrations::Hub;
use caudra_link::Acting;
use caudra_storage::StateDir;
use caudra_storage::id::{Node as NodeKind, canonical_id};
use http::header::InvalidHeaderValue;
use http::header::{
    ACCEPT_RANGES, ALLOW, AUTHORIZATION, CACHE_CONTROL, CONNECTION, CONTENT_DISPOSITION,
    CONTENT_ENCODING, CONTENT_LANGUAGE, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, COOKIE, ETAG, HOST, LAST_MODIFIED, PROXY_AUTHORIZATION, REFERRER_POLICY,
    SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_EXTENSIONS, SEC_WEBSOCKET_PROTOCOL, UPGRADE, VARY,
    X_CONTENT_TYPE_OPTIONS,
};
use http::{Extensions, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use hyper::ext::Protocol;
use hyper::upgrade::OnUpgrade;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::access::{Action, Requester, Resource, Target, authorize};
use crate::acp_socket::{self, ACP_PATH, Sockets, TICKET_PATH, TicketReply, offered_ticket};
use crate::addresses;
use crate::agents;
use crate::app_triggers::{self, Triggers};
use crate::apps::{self, AppFrames};
#[cfg(feature = "web-ui")]
use crate::assets::pages;
use crate::auth::{
    self, Auth, DeviceToken, Hosts, LoginCode, LoginRefusal, NO_CREDENTIAL_REFUSED, PairingId,
    Principal, SocketScope, person_only, request_host, require_cli, require_credential,
    require_known_host, require_same_origin,
};
use crate::browser::{CROSS_ORIGIN_RESOURCE_POLICY, VIEWER_TICKET_PATH};
use crate::commissions;
#[cfg(test)]
use crate::compression::COMPRESSIBLE_ROUTE;
use crate::compression::compressed;
use crate::computers::DESKTOP_TICKET_PATH;
#[cfg(caudra_computers)]
use crate::computers::transfers::{self, Transfers};
use crate::connect::{self, Connect, ConnectLink};
use crate::detect_language;
use crate::device_proof::{
    self, CHALLENGE_PATH, PAIRING_PATH, Pairing, PairingKey, PairingUnavailable,
};
use crate::device_sessions::{self, DeviceSessions};
use crate::devices::{self, DEVICE_PATH, DEVICES_PATH, device_label};
use crate::docs;
use crate::events::{self, EVENTS_PATH, EventHub};
use crate::hub_name::{self, HubName};
use crate::inbox;
use crate::incognito::INCOGNITO_TICKET_PATH;
use crate::integrations;
use crate::interfaces::PairInterface;
use crate::lifetime::Lifetime;
use crate::link::{self, HUB_HEADER_PREFIX, Selection, VaultQuota, WORKTREES_SEGMENT};
use crate::mail_ingress::{self, MailIngress};
use crate::mail_stream;
use crate::mail_tokens;
use crate::manage::{self, settings};
use crate::media;
use crate::node::{
    Caller, FRAME_ROUTES, FRAMES_PREFIX, NODES_PREFIX, Node, NodeLookup, Nodes, SELF_NODE,
};
use crate::notification_policy;
use crate::pairing::{self, DEVICE_INVITATION_PATH, DEVICE_INVITATIONS_PATH};
#[cfg(not(feature = "web-ui"))]
use crate::placeholder::pages;
use crate::push::{self, Live, PushOff, WebPush};
use crate::remote_media;
use crate::restart::{self, RESTART_PATH, Restarts};
use crate::route::Route;
use crate::spaces;
use crate::terminal::TERMINAL_TICKET_PATH;
use crate::websocket::{self, H3Upgrade};
use crate::workbench::page::PAGE_SEGMENT;
use crate::workbench::sheets::{
    SHEET_DROPPED_HEADER, SHEET_HASH_HEADER, SHEET_NUMBERS_HEADER, SHEET_READ_ONLY_HEADER,
    SHEET_SAVE_REFUSED_HEADER,
};
use crate::workbench::{BINARY_HEADER, HASH_HEADER, STREAM_TICKET_PATH, TYPST_HEAD_HEADER};
use crate::{Ingress, Peer, StopCause, console};

pub(crate) const INFO_PATH: &str = "/api/info";
pub(crate) const SHUTDOWN_PATH: &str = "/api/shutdown";
pub(crate) const LOGIN_CODE_PATH: &str = "/api/login-code";
pub const LOGIN_PATH: &str = "/auth/login";
/// The field of a login request that carries the code.
pub const LOGIN_CODE_FIELD: &str = "code";
pub(crate) const NO_STORE: &str = "no-store";
pub(crate) const ONLY_OWN_RESOURCES: &str =
    "default-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
pub(crate) const NO_SNIFF: &str = "nosniff";
pub(crate) const NO_REFERRER: &str = "no-referrer";
const FALLBACK_NAME: &str = "download";
/// The marks a parameter value holds unencoded beside letters and digits
/// (RFC 8187).
const ATTRIBUTE_MARKS: &[u8] = b"!#$&+-.^_`|~";
const LOGIN_BODY_LIMIT: usize = 1024;
const NODE_ROUTE: &str = "/api/n/{node}/{*path}";
/// Where a node's route sits under the hub, before the route.
const NODE_ROUTE_PREFIX: &str = "/api/n/{node}";
/// The node routes that admit a socket at their sibling
/// [`CONNECT_SEGMENT`], whose ticket the hub mints.
const SOCKET_TICKET_ROUTES: [&str; 5] = [
    TERMINAL_TICKET_PATH,
    INCOGNITO_TICKET_PATH,
    STREAM_TICKET_PATH,
    VIEWER_TICKET_PATH,
    DESKTOP_TICKET_PATH,
];
/// The last segment of a route in [`SOCKET_TICKET_ROUTES`].
const TICKET_SEGMENT: &str = "ticket";
/// The last segment of the socket a route in [`SOCKET_TICKET_ROUTES`]
/// admits.
const CONNECT_SEGMENT: &str = "connect";
const NO_SOCKET_TICKET: &str = "No secure random source\n";
const FRAME_ROUTE: &str = "/f/{node}/{*path}";
/// What the hub adds to every reply of a node's frame content, beside any
/// policy of the node's own: browsers enforce each, so a node can only
/// tighten it. The frame never shares the hub's origin, so its scripts
/// never reach the device token.
pub(crate) const FRAME_SANDBOX: &str =
    "sandbox allow-scripts allow-popups allow-modals allow-downloads; frame-ancestors 'self'";
/// [`FRAME_SANDBOX`] without `frame-ancestors`, for a worktree page and what it
/// loads: its opaque origin matches no source, so a page could never frame its
/// sibling pages, and with no cookie or origin of its own it holds nothing a
/// framing site could abuse.
pub(crate) const PAGE_SANDBOX: &str =
    "sandbox allow-scripts allow-popups allow-modals allow-downloads";
/// What the hub adds to every reply of a node's interfaces, which no page
/// renders.
pub(crate) const INTERFACE_SANDBOX: &str = "sandbox; default-src 'none'";
/// The longest a change holds its connection open while a node makes it. Starting a computer that
/// first installs Caudra takes tens of seconds.
const CHANGE_BUDGET: Duration = Duration::from_secs(10 * 60);
const MEDIA_READ_BUDGET: Duration = Duration::from_secs(30);
/// The longest any other read holds its connection open. The slowest, a merge, waits for its place
/// in the git engine for as long as it may then run.
const READ_BUDGET: Duration = MERGE_LIMITS.time.saturating_mul(2);
/// The headers a node's reply keeps on the hub's origin: none of them
/// redirects the browser, stores anything on the origin or clears it.
const NODE_REPLY_HEADERS: [HeaderName; 25] = [
    ACCEPT_RANGES,
    ALLOW,
    CACHE_CONTROL,
    CONTENT_DISPOSITION,
    CONTENT_ENCODING,
    CONTENT_LANGUAGE,
    CONTENT_LENGTH,
    CONTENT_RANGE,
    CONTENT_SECURITY_POLICY,
    CONTENT_TYPE,
    ETAG,
    LAST_MODIFIED,
    VARY,
    X_CONTENT_TYPE_OPTIONS,
    SEC_WEBSOCKET_ACCEPT,
    SEC_WEBSOCKET_EXTENSIONS,
    SEC_WEBSOCKET_PROTOCOL,
    BINARY_HEADER,
    HASH_HEADER,
    SHEET_HASH_HEADER,
    SHEET_DROPPED_HEADER,
    SHEET_SAVE_REFUSED_HEADER,
    SHEET_READ_ONLY_HEADER,
    SHEET_NUMBERS_HEADER,
    TYPST_HEAD_HEADER,
];
/// What a node's reply keeps beside [`NODE_REPLY_HEADERS`] when it opens a
/// socket.
const SWITCHING_HEADERS: [HeaderName; 2] = [CONNECTION, UPGRADE];
/// The CORS headers DevTools' frame needs to load its module scripts, which
/// only frame content keeps, as it does the DOM frame's resource policy.
const CORS_HEADER_PREFIX: &str = "access-control-";
const NODE_REDIRECTED: &str = "The node answered with a redirect, which the hub never follows\n";
pub(crate) const UNKNOWN_NODE: &str = "No node with this id is linked to this server\n";
pub(crate) const NODE_OFFLINE: &str =
    "This node is paired but not linked now; start Caudra on it and try again\n";
const INVALID_NODE_PATH: &str = "The path within the node is not a valid URI\n";
const NO_NODE_ROUTE: &str = "No route of a node starts with this path\n";
const ROUTING_BODY_LIMIT: usize = 2 * 1024 * 1024;
const INVALID_DIRECTORY_REQUEST: &str = "Send a JSON object naming the directory\n";
/// What a node's management routes start with, relative to its prefix.
const MANAGE_PREFIX: &str = "manage/";
const AUDITED_KEYS_SEPARATOR: &str = ",";
/// The most keys the audit names, and counts, of one write.
const MAX_AUDITED_KEYS: usize = 64;
pub(crate) const MANAGED_A_NODE: &str = "a request managed a node";

#[derive(Clone, Serialize)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct ServerInfo {
    pub version: String,
    pub pid: u32,
    pub started_at: Timestamp,
    /// Sessions live in a root that goes with the server, which a `caudra`
    /// started from a terminal does not find.
    pub ephemeral: bool,
    /// The stamp of the web UI this server embeds, which changes with every
    /// rebuild of its sources, where the version may not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_ui: Option<&'static str>,
    /// The machine's host name, which apps before `name` call the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The name the hub goes by, chosen or its host name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The hub's own node id, while it has a link key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct LoginRequest {
    pub code: String,
    /// The app asks for a pairing. A browser never does.
    #[serde(default)]
    pub pairing: bool,
}

/// The token, and for a device that asked, the pairing it keeps with it to
/// check this server before it sends the token anywhere.
#[derive(Serialize)]
pub(crate) struct LoginReply {
    pub token: DeviceToken,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing: Option<Pairing>,
}

/// A fresh login code, which server minted it, and where other devices reach
/// that server, so one call both proves the server is the process its record
/// names and signs a browser in, on this machine or another.
#[derive(Serialize, Deserialize)]
pub(crate) struct LoginCodeReply {
    pub pid: u32,
    pub code: LoginCode,
    #[serde(default)]
    pub interfaces: Vec<PairInterface>,
    /// False from a server too old to say, which then reads as loopback
    /// only, as it did.
    #[serde(default)]
    pub listens_beyond_loopback: bool,
    /// The browser address while `caudra connect` is on.
    #[serde(default)]
    pub connect: Option<ConnectLink>,
    /// What tells what becomes of `code`, `None` from a server too old to
    /// say.
    #[serde(default)]
    pub pairing: Option<PairingId>,
}

pub(crate) struct AppState {
    pub default_model: Option<crate::setup::DefaultModel>,
    pub host: Arc<dyn crate::AcpConnector>,
    pub mail: Option<Arc<MailIngress>>,
    pub auth: Arc<Auth>,
    pub hub_name: HubName,
    pub docs: DocsLibrary,
    pub integrations: Arc<Hub>,
    pub stop: CancellationToken,
    pub cause: StopCause,
    pub restarts: Option<Restarts>,
    pub sockets: Arc<Sockets>,
    pub nodes: Nodes,
    #[cfg(caudra_computers)]
    pub transfers: Transfers,
    pub events: EventHub,
    pub hosts: Hosts,
    pub allowed_origins: Vec<String>,
    /// Where a device signs in, the likeliest first and loopback last.
    pub pair_interfaces: Vec<PairInterface>,
    pub listens_beyond_loopback: bool,
    pub connect: Arc<Connect>,
    pub push: Result<Arc<WebPush>, PushOff>,
    pub live: Arc<Live>,
    /// What proves this server to a paired phone, or why it has no key.
    pub pairing: Result<PairingKey, PairingUnavailable>,
    pub device_sessions: Arc<DeviceSessions>,
    /// What the hub read itself of the subscriptions it stores.
    pub vault_quota: Arc<VaultQuota>,
    pub apps: Arc<AppFrames>,
    pub triggers: Arc<Triggers>,
    /// Where the sessions a command-line caller proves it acts for keep their leases.
    pub state_dir: StateDir,
    /// The global `caudra.toml`, `None` when this machine has no place for one.
    pub config_path: Option<PathBuf>,
}

pub(crate) fn router(state: Arc<AppState>) -> Router {
    let command_line = Router::new()
        .route(LOGIN_CODE_PATH, post(login_code))
        .route(SHUTDOWN_PATH, post(shutdown))
        .route_layer(middleware::from_fn(require_cli));
    let messaging = Router::new()
        .merge(mail_tokens::routes())
        .merge(mail_stream::owner_routes())
        .merge(agents::routes())
        .merge(crate::messaging::routes())
        .merge(inbox::routes())
        .merge(commissions::routes())
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_mail_owner,
        ));
    let api = Router::new()
        .route(INFO_PATH, get(info))
        .route(crate::setup::PATH, get(crate::setup::read))
        .route(
            crate::remote_images::PATH,
            post(crate::remote_images::fetch),
        )
        .route(RESTART_PATH, post(restart::restart))
        .route(TICKET_PATH, post(acp_socket::ticket))
        .route(EVENTS_PATH, get(events::stream))
        .route(
            DEVICES_PATH,
            get(devices::list).delete(devices::sign_out_all),
        )
        .route(DEVICE_PATH, delete(devices::sign_out))
        .route(PAIRING_PATH, get(device_proof::pairing))
        .route(DEVICE_INVITATIONS_PATH, post(pairing::invite))
        .route(DEVICE_INVITATION_PATH, get(pairing::watch))
        .merge(compressed_api())
        .merge(detect_language::routes())
        .merge(integrations::routes())
        .merge(remote_media::ticket_routes())
        .merge(link::routes())
        .merge(connect::routes())
        .merge(messaging)
        .merge(push::routes())
        .merge(device_sessions::routes())
        .merge(notification_policy::routes())
        .merge(addresses::routes())
        .merge(hub_name::routes())
        .merge(apps::api_routes())
        .merge(crate::session_hosts::routes())
        .merge(command_line);
    #[cfg(caudra_computers)]
    let api = api.merge(transfers::routes(&state));
    let api = if cfg!(debug_assertions) {
        api.merge(spaces::routes())
    } else {
        api
    };
    let api = api.route_layer(middleware::from_fn_with_state(
        Arc::clone(&state),
        require_credential,
    ));
    let same_origin = pages(Router::new())
        .route(
            LOGIN_PATH,
            post(login).layer(DefaultBodyLimit::max(LOGIN_BODY_LIMIT)),
        )
        .route(
            CHALLENGE_PATH,
            post(device_proof::challenge).layer(DefaultBodyLimit::max(LOGIN_BODY_LIMIT)),
        )
        .route(ACP_PATH, websocket::route(acp_socket::upgrade))
        .merge(remote_media::media_routes())
        .merge(api)
        .with_state(Arc::clone(&state))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_same_origin,
        ));
    let socket_tickets = SOCKET_TICKET_ROUTES
        .into_iter()
        .fold(Router::new(), |routes, route| {
            routes.route(&format!("{NODE_ROUTE_PREFIX}{route}"), post(socket_ticket))
        });
    Router::new()
        .route(
            NODE_ROUTE,
            any(|state, request| forward(NodeClass::Interface, state, request)),
        )
        .merge(socket_tickets)
        .route(
            FRAME_ROUTE,
            any(|state, request| forward(NodeClass::Frame, state, request)),
        )
        .merge(apps::frame_routes())
        .merge(app_triggers::webhook_routes())
        .route(link::LINK_PATH, websocket::route(link::upgrade))
        .merge(connect::gather_routes())
        .with_state(Arc::clone(&state))
        .merge(same_origin)
        .merge(mail_ingress::routes(Arc::clone(&state)).with_state(Arc::clone(&state)))
        .layer(middleware::from_fn_with_state(state, require_known_host))
        .layer(middleware::from_fn(harden_responses))
}

/// The hub's large reads, [`compressed`]: the docs and what the web UI reads
/// of the connected services. Sign-in, tickets, invitations, devices,
/// connections, nodes, sockets and every change stay out.
fn compressed_api() -> Router<Arc<AppState>> {
    compressed(docs::routes().merge(integrations::reads()))
}

/// Which class of a node's routes a request addresses. Its URL prefix names
/// it, so the hub, never the node, decides what each class needs and which
/// policy its replies run under.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeClass {
    /// `/api/n/<node>/`: interfaces that need a credential.
    Interface,
    /// `/f/<node>/`: what frames, media elements and navigations load by a
    /// ticket or a capability in the URL.
    Frame,
}

impl NodeClass {
    fn prefix(self) -> &'static str {
        match self {
            Self::Interface => NODES_PREFIX,
            Self::Frame => FRAMES_PREFIX,
        }
    }

    /// Where the node routes `path`, which is relative to its prefix.
    fn routed(self, path: &str) -> String {
        match self {
            Self::Interface => format!("/{path}"),
            Self::Frame => format!("{FRAME_ROUTES}/{path}"),
        }
    }

    /// Whether a node's reply of `status` keeps the header `name`.
    fn keeps(self, status: StatusCode, name: &HeaderName) -> bool {
        #[cfg(test)]
        if name == COMPRESSIBLE_ROUTE {
            return true;
        }
        NODE_REPLY_HEADERS.contains(name)
            || (status == StatusCode::SWITCHING_PROTOCOLS && SWITCHING_HEADERS.contains(name))
            || (self == Self::Frame
                && (name.as_str().starts_with(CORS_HEADER_PREFIX)
                    || name == CROSS_ORIGIN_RESOURCE_POLICY))
    }

    /// What a node's `reply` hands the browser: no redirect, and only the
    /// headers this class keeps.
    fn confined(self, mut reply: Response) -> Response {
        let status = reply.status();
        if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
            tracing::warn!(%status, "node redirect refused");
            return (StatusCode::BAD_GATEWAY, NODE_REDIRECTED).into_response();
        }
        let headers = reply.headers_mut();
        let refused: Vec<HeaderName> = headers
            .keys()
            .filter(|name| !self.keeps(status, name))
            .cloned()
            .collect();
        for name in refused {
            headers.remove(name);
        }
        reply
    }
}

/// Hands a request under a node's prefix to that node. A socket opening
/// without a credential takes its caller from the hub's ticket it offers.
async fn forward(
    class: NodeClass,
    State(state): State<Arc<AppState>>,
    request: Request,
) -> Response {
    let mut caller = noted_caller(&state, &request);
    if class == NodeClass::Interface
        && caller.principal.is_none()
        && websocket::opening(&request).is_ok()
        && let Some((holder, _)) = offered_ticket(request.headers()).and_then(|ticket| {
            let opening = SocketScope {
                path: request.uri().path().to_owned(),
                instance: instance_of(request.uri()),
            };
            state
                .auth
                .redeem_socket_ticket(ticket, &opening, Instant::now())
        })
    {
        caller.principal = Some(holder);
    }
    delivered(&state.nodes, class, caller, request, None).await
}

/// Asks the node `request` addresses to admit a socket, and once it does,
/// hands the caller a ticket of the hub's that opens the socket beside the
/// route, of the process the request selects, for the caller alone.
async fn socket_ticket(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let caller = noted_caller(&state, &request);
    let holder = caller.principal.clone();
    let scope = request
        .uri()
        .path()
        .strip_suffix(TICKET_SEGMENT)
        .map(|parent| SocketScope {
            path: format!("{parent}{CONNECT_SEGMENT}"),
            instance: instance_of(request.uri()),
        });
    let admitted = delivered(&state.nodes, NodeClass::Interface, caller, request, None).await;
    let (Some(holder), Some(scope)) = (holder, scope) else {
        return admitted;
    };
    if admitted.status() != StatusCode::NO_CONTENT {
        return admitted;
    }
    match state.auth.mint_socket_ticket(scope, holder, Instant::now()) {
        Ok(ticket) => Json(TicketReply { ticket }).into_response(),
        Err(error) => {
            tracing::error!(%error, "no socket ticket");
            (StatusCode::INTERNAL_SERVER_ERROR, NO_SOCKET_TICKET).into_response()
        }
    }
}

/// [`person_only`] for the routes of the hub that show the messages of every space.
async fn require_mail_owner(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let caller = auth::caller(&state, &request);
    request.extensions_mut().insert(caller);
    person_only(State(state.state_dir.clone()), request, next).await
}

/// The process of its node `uri` selects, if it selects one.
fn instance_of(uri: &Uri) -> Option<String> {
    Query::<Selection>::try_from_uri(uri)
        .ok()
        .and_then(|Query(selection)| selection.instance)
}

/// What the hub tells a node of the caller of `request`, noting the route
/// a device reached it by.
fn noted_caller(state: &AppState, request: &Request) -> Caller {
    let caller = auth::caller(state, request);
    if let Some((principal, route)) = caller.principal.as_ref().zip(Route::of(request)) {
        state.auth.devices().routes().seen(principal, route);
    }
    caller
}

/// What node `id` answers a `POST` of its route `path` `within` its
/// deadline, sent for `caller` as a page of this hub would send it, and
/// audited the same way, a node too slow to answer as a gateway timeout.
pub(crate) async fn post_to_node(
    nodes: &Nodes,
    caller: Caller,
    id: &str,
    path: &str,
    within: Duration,
) -> Response {
    ask_node(nodes, caller, Method::POST, id, path, within).await
}

/// [`post_to_node`] for a `GET`.
pub(crate) async fn get_from_node(
    nodes: &Nodes,
    caller: Caller,
    id: &str,
    path: &str,
    within: Duration,
) -> Response {
    ask_node(nodes, caller, Method::GET, id, path, within).await
}

async fn ask_node(
    nodes: &Nodes,
    caller: Caller,
    method: Method,
    id: &str,
    path: &str,
    within: Duration,
) -> Response {
    let mut request = Request::new(Body::empty());
    *request.method_mut() = method;
    match format!("{NODES_PREFIX}{id}{path}").parse() {
        Ok(uri) => *request.uri_mut() = uri,
        Err(_) => return (StatusCode::BAD_REQUEST, INVALID_NODE_PATH).into_response(),
    }
    delivered(nodes, NodeClass::Interface, caller, request, Some(within)).await
}

/// What the node `request` addresses answers, [`NodeClass::confined`], or
/// why the hub refused it, a gateway timeout once `within` passes. Each
/// request that manages a node is audited.
async fn delivered(
    nodes: &Nodes,
    class: NodeClass,
    caller: Caller,
    request: Request,
    within: Option<Duration>,
) -> Response {
    let audit = ManageAudit::of(class, &caller, &request);
    let _hold = request
        .extensions()
        .get::<Lifetime>()
        .filter(|_| !matches!(*request.method(), Method::GET | Method::HEAD))
        .map(|lifetime| lifetime.hold(CHANGE_BUDGET));
    let answered = async {
        match addressed(nodes, class, caller, request).await {
            Ok((node, request)) => {
                let reply = if !matches!(*request.method(), Method::GET | Method::HEAD) {
                    node.http(request).await
                } else if request.uri().path().starts_with(media::PREFIX) {
                    read(node, request, MEDIA_READ_BUDGET).await
                } else {
                    read(node, request, READ_BUDGET).await
                };
                let keys = audit
                    .as_ref()
                    .and_then(|audit| audited_keys(&reply, audit.operation));
                (class.confined(reply), keys)
            }
            Err(refusal) => (*refusal, None),
        }
    };
    let (response, keys) = match within {
        Some(within) => time::timeout(within, answered)
            .await
            .unwrap_or_else(|_| (StatusCode::GATEWAY_TIMEOUT.into_response(), None)),
        None => answered.await,
    };
    if let Some(audit) = audit {
        audit.log(response.status(), keys);
    }
    response
}

/// What `node` answers a read, whose connection it holds open for up to `budget` until the reply
/// is sent.
async fn read(node: Arc<dyn Node>, request: Request, budget: Duration) -> Response {
    let started = Instant::now();
    let head = request.method() == Method::HEAD;
    let hold = request
        .extensions()
        .get::<Lifetime>()
        .map(|lifetime| lifetime.hold(budget));
    let reply = node.http(request).await;
    tracing::debug!(
        head,
        status = reply.status().as_u16(),
        elapsed_ms = started.elapsed().as_millis(),
        "received the headers of a read"
    );
    match hold {
        Some(hold) if !head && reply.status().is_success() => reply.map(|body| hold.through(body)),
        _ => reply,
    }
}

/// A request that manages a node, as the hub's audit log names it: who
/// asked, of which node, and what, never with a value it carries.
struct ManageAudit {
    acting: Option<Acting>,
    node: String,
    method: Method,
    operation: &'static str,
}

impl ManageAudit {
    fn of(class: NodeClass, caller: &Caller, request: &Request) -> Option<Self> {
        let (node, path) = request
            .uri()
            .path()
            .strip_prefix(class.prefix())?
            .split_once('/')?;
        path.starts_with(MANAGE_PREFIX).then(|| Self {
            acting: caller.principal.as_ref().and_then(Principal::acting),
            node: node.to_owned(),
            method: request.method().clone(),
            operation: manage::operation(request.method(), path),
        })
    }

    fn log(self, status: StatusCode, keys: Option<AuditedKeys>) {
        let (keys, unknown_keys) = keys.map_or((None, None), |keys| {
            (
                Some(keys.known.join(AUDITED_KEYS_SEPARATOR)),
                Some(keys.unknown),
            )
        });
        tracing::info!(
            acting = ?self.acting,
            node = self.node,
            method = %self.method,
            operation = self.operation,
            keys,
            unknown_keys,
            status = status.as_u16(),
            "{MANAGED_A_NODE}"
        );
    }
}

/// The keys a node's reply says a write named: those the hub knows the
/// write `operation` to change, and how many others it named, which the
/// log never prints. The header stops at the hub.
#[derive(Debug, PartialEq)]
struct AuditedKeys {
    known: Vec<String>,
    unknown: usize,
}

fn audited_keys(reply: &Response, operation: &str) -> Option<AuditedKeys> {
    let named = reply.headers().get(settings::KEYS_HEADER)?.to_str().ok()?;
    let mut keys = AuditedKeys {
        known: Vec::new(),
        unknown: 0,
    };
    for key in named
        .split(AUDITED_KEYS_SEPARATOR)
        .filter(|key| !key.is_empty())
        .take(MAX_AUDITED_KEYS)
    {
        if manage::writes_key(operation, key) {
            keys.known.push(key.to_owned());
        } else {
            keys.unknown += 1;
        }
    }
    Some(keys)
}

/// The node `request`'s path names, and the request as that node takes it:
/// its path made relative to the node's prefix, the host it named kept in
/// its Host field, as the relative path drops HTTP/2's `:authority`,
/// `caller` attached in place of everything else the hub's stack put on it
/// but the connection's lifetime, the upgrade and its protocol, and none of the browser's
/// credentials or of the headers only the hub may set.
async fn addressed(
    nodes: &Nodes,
    class: NodeClass,
    caller: Caller,
    mut request: Request,
) -> Result<(Arc<dyn Node>, Request), Box<Response>> {
    let (id, path) = request
        .uri()
        .path()
        .strip_prefix(class.prefix())
        .and_then(|within| within.split_once('/'))
        .map(|(id, path)| (id.to_owned(), path.to_owned()))
        .unwrap_or_default();
    let Query(selection) = Query::<Selection>::try_from_uri(request.uri())
        .map_err(|error| Box::new(error.into_response()))?;
    let mutation = !request.method().is_safe() || request.headers().contains_key(UPGRADE);
    let mut selection = selection
        .for_http(&path, mutation)
        .ok_or_else(|| Box::new((StatusCode::NOT_FOUND, NO_NODE_ROUTE).into_response()))?;
    if id != SELF_NODE
        && caller.principal.is_some()
        && request.method() == Method::POST
        && matches!(path.as_str(), "projects" | "terminals")
    {
        #[derive(Deserialize)]
        struct Directory {
            cwd: Option<String>,
            path: Option<String>,
        }
        let body = to_bytes(
            mem::replace(request.body_mut(), Body::empty()),
            ROUTING_BODY_LIMIT,
        )
        .await
        .map_err(|_| Box::new(StatusCode::PAYLOAD_TOO_LARGE.into_response()))?;
        let directory: Directory = serde_json::from_slice(&body).map_err(|_| {
            Box::new((StatusCode::BAD_REQUEST, INVALID_DIRECTORY_REQUEST).into_response())
        })?;
        selection.cwd = directory.cwd.or(directory.path);
        *request.body_mut() = Body::from(body);
    }
    let requester = match (&caller.principal, class) {
        (Some(principal), _) => Some(Requester::of(principal)),
        (None, NodeClass::Frame) => Some(Requester::Capability),
        (None, NodeClass::Interface) => None,
    };
    let action = if mutation {
        Action::Change
    } else {
        Action::Read
    };
    let resource = if selection.manage {
        Resource::Manage
    } else {
        Resource::Routes(selection.service)
    };
    let node = reach(nodes, &id, &selection, requester, resource, action)
        .await
        .map_err(|refusal| {
            // An unrouteable page capability is indistinguishable from an unknown one,
            // whether its node or its instance is missing.
            if class == NodeClass::Frame
                && refusal.status() == StatusCode::UNAUTHORIZED
                && names_page(&path)
            {
                Box::new(StatusCode::NOT_FOUND.into_response())
            } else {
                refusal
            }
        })?;
    let routed = class.routed(&path);
    let relative = match request.uri().query() {
        Some(query) => format!("{routed}?{query}"),
        None => routed,
    };
    let uri = relative
        .parse::<Uri>()
        .map_err(|_| Box::new((StatusCode::BAD_REQUEST, INVALID_NODE_PATH).into_response()))?;
    let (mut parts, body) = request.into_parts();
    if let Some(host) =
        request_host(&parts.uri, &parts.headers).and_then(|host| HeaderValue::from_str(host).ok())
    {
        parts.headers.insert(HOST, host);
    }
    let mut extensions = Extensions::new();
    extensions.insert(caller);
    if let Some(lifetime) = parts.extensions.remove::<Lifetime>() {
        extensions.insert(lifetime);
    }
    if let Some(upgrade) = parts.extensions.remove::<OnUpgrade>() {
        extensions.insert(upgrade);
    }
    if let Some(upgrade) = parts.extensions.remove::<H3Upgrade>() {
        extensions.insert(upgrade);
    }
    if let Some(protocol) = parts.extensions.remove::<Protocol>() {
        extensions.insert(protocol);
    }
    strip_credentials(&mut parts.headers);
    parts.uri = uri;
    parts.extensions = extensions;
    Ok((node, Request::from_parts(parts, body)))
}

/// The node `id` names once [`authorize`] lets `requester` reach `resource`
/// of it to `action` it, or what a request for one the hub cannot reach
/// hears: only that it lacks a credential, unless it carries one, so no one
/// learns which ids are paired. A request without a requester goes no
/// further.
pub(crate) async fn reach(
    nodes: &Nodes,
    id: &str,
    selection: &Selection,
    requester: Option<Requester<'_>>,
    resource: Resource,
    action: Action,
) -> Result<Arc<dyn Node>, Box<Response>> {
    let Some(requester) = requester else {
        tracing::debug!(service = ?selection.service, "{NO_CREDENTIAL_REFUSED}");
        return Err(Box::new(auth::unauthorized()));
    };
    let id = canonical_id::<NodeKind>(id);
    let refusal = match (nodes.lookup(&id, selection).await, requester.credentialed()) {
        (NodeLookup::Found(node, scopes), _) => {
            let target = Target {
                id: &id,
                scopes: &scopes,
            };
            return authorize(requester, target, resource, action)
                .map(|()| node)
                .map_err(|refusal| Box::new(refusal.into_response()));
        }
        (_, false) => auth::unauthorized(),
        (NodeLookup::Offline, true) => {
            (StatusCode::SERVICE_UNAVAILABLE, NODE_OFFLINE).into_response()
        }
        (NodeLookup::Unknown, true) => (StatusCode::NOT_FOUND, UNKNOWN_NODE).into_response(),
        (NodeLookup::Refused(refusal), true) => refusal.into_response(),
    };
    Err(Box::new(refusal))
}

/// Drops what proves who the browser is to the hub, which no node needs,
/// and every header in the hub's reserved namespace, which only the hub
/// sets for a node.
fn strip_credentials(headers: &mut HeaderMap) {
    let reserved: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with(HUB_HEADER_PREFIX))
        .cloned()
        .collect();
    for name in [AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION]
        .into_iter()
        .chain(reserved)
    {
        headers.remove(name);
    }
}

/// Whether `path`, relative to a node's prefix, is under a worktree page's
/// capability.
fn names_page(path: &str) -> bool {
    let mut segments = path.split('/');
    segments.next() == Some(WORKTREES_SEGMENT) && segments.nth(1) == Some(PAGE_SEGMENT)
}

/// The sandbox the hub joins to every reply under `path`, whoever made it:
/// a node, or the hub refusing before the request reached one.
fn sandbox_of(path: &str) -> Option<&'static str> {
    if path.starts_with(NODES_PREFIX) {
        Some(INTERFACE_SANDBOX)
    } else if path
        .strip_prefix(FRAMES_PREFIX)
        .and_then(|within| within.split_once('/'))
        .is_some_and(|(_, within)| names_page(within))
    {
        Some(PAGE_SANDBOX)
    } else if path.starts_with(FRAMES_PREFIX) || path.starts_with(remote_media::MEDIA_PREFIX) {
        Some(FRAME_SANDBOX)
    } else {
        None
    }
}

async fn harden_responses(request: Request, next: Next) -> Response {
    let sandbox = sandbox_of(request.uri().path());
    hardened(sandbox, next.run(request).await)
}

/// `response` with `sandbox` joined to any policy of its own. Caching and
/// the CSP default to the strictest values; only the web UI's own files set
/// theirs.
fn hardened(sandbox: Option<&'static str>, mut response: Response) -> Response {
    let headers = response.headers_mut();
    if let Some(sandbox) = sandbox {
        headers.append(CONTENT_SECURITY_POLICY, HeaderValue::from_static(sandbox));
    }
    for (name, value) in [
        (CACHE_CONTROL, NO_STORE),
        (CONTENT_SECURITY_POLICY, ONLY_OWN_RESOURCES),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    for (name, value) in [
        (X_CONTENT_TYPE_OPTIONS, NO_SNIFF),
        (REFERRER_POLICY, NO_REFERRER),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn info(State(state): State<Arc<AppState>>) -> Json<ServerInfo> {
    Json(state.hub_name.info())
}

/// The one route without a credential: it trades a login code for a device
/// token, with a pairing where the device asks for one. It refuses that
/// device while the server has no pairing key, so no token goes to an app
/// that cannot check its server later. Each sign-in shows on the server's terminal, so a code that leaked
/// does not go unnoticed. Through the `caudra connect` tunnel, sign-ins are
/// limited by failures per network.
async fn login(
    State(state): State<Arc<AppState>>,
    Extension(peer): Extension<Peer>,
    Extension(ingress): Extension<Ingress>,
    Extension(lifetime): Extension<Lifetime>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginReply>, LoginRefusal> {
    let key = match (&state.pairing, request.pairing) {
        (Ok(key), true) => Some(key),
        (Err(unavailable), true) => {
            return Err(LoginRefusal::PairingUnavailable(unavailable.to_string()));
        }
        (_, false) => None,
    };
    let reservation = if ingress == Ingress::Connect
        && let Peer::Network(addr) = &peer
    {
        let Some(window) = state.connect.admits_sign_in(addr.ip()) else {
            tracing::warn!(%peer, "refused a sign-in through caudra connect past its limit");
            return Err(LoginRefusal::TooMany);
        };
        Some((addr.ip(), window))
    } else {
        None
    };
    let label = device_label(&headers);
    let now = Instant::now();
    let auth = Arc::clone(&state.auth);
    let signing_in = label.clone();
    let address = peer.to_string();
    let redeemed = devices::off_workers(&lifetime, move || {
        auth.redeem(&request.code, signing_in, address, now)
    })
    .await
    .unwrap_or_else(|error| {
        tracing::error!(%error, "a sign-in did not finish");
        Err(LoginRefusal::NotSaved)
    });
    let redeemed = redeemed?;
    if let Some((ip, window)) = reservation {
        state.connect.successful_sign_in(ip, window);
    }
    console::signed_in(&redeemed.pairing, &label, &peer.to_string());
    Ok(Json(LoginReply {
        token: redeemed.token,
        pairing: key.map(|key| key.pairing(&redeemed.device)),
    }))
}

async fn login_code(
    State(state): State<Arc<AppState>>,
) -> Result<Json<LoginCodeReply>, StatusCode> {
    match state.auth.mint_login_code(Instant::now()) {
        Ok(minted) => Ok(Json(LoginCodeReply {
            pid: process::id(),
            code: minted.code,
            interfaces: state.pair_interfaces.clone(),
            listens_beyond_loopback: state.listens_beyond_loopback,
            connect: state.connect.link(),
            pairing: Some(minted.pairing),
        })),
        Err(error) => {
            tracing::error!(%error, "no login code");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// A `Content-Disposition` that saves a reply as `name` (RFC 6266): its
/// printable ASCII for old clients, and the whole name in UTF-8.
pub(crate) fn attachment(name: &str) -> Result<HeaderValue, InvalidHeaderValue> {
    let ascii: String = name
        .chars()
        .filter(|character| character.is_ascii_graphic() && !matches!(character, '"' | '\\'))
        .collect();
    let ascii = if ascii.is_empty() {
        FALLBACK_NAME
    } else {
        &ascii
    };
    let encoded: String = name
        .bytes()
        .map(
            |byte| match byte.is_ascii_alphanumeric() || ATTRIBUTE_MARKS.contains(&byte) {
                true => char::from(byte).to_string(),
                false => format!("%{byte:02X}"),
            },
        )
        .collect();
    let utf8 = match encoded.is_empty() {
        true => String::new(),
        false => format!("; filename*=UTF-8''{encoded}"),
    };
    HeaderValue::from_str(&format!("attachment; filename=\"{ascii}\"{utf8}"))
}

async fn shutdown(State(state): State<Arc<AppState>>) -> StatusCode {
    tracing::info!(source = "api", "stop requested");
    state.stop.cancel();
    StatusCode::ACCEPTED
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::future::ready;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Mutex;

    use futures_lite::future;
    use futures_util::future::BoxFuture;
    use futures_util::{FutureExt, stream};
    use http::Method;
    use http::header::{
        ACCESS_CONTROL_ALLOW_ORIGIN, LINK, LOCATION, ORIGIN, SEC_WEBSOCKET_KEY,
        SEC_WEBSOCKET_VERSION, SET_COOKIE, STRICT_TRANSPORT_SECURITY,
    };
    use http::request::Builder;
    use test_case::test_case;
    use tracing::Level;
    use tracing_subscriber::fmt::MakeWriter;

    use super::*;
    use caudra_link::CloseCode;
    use tokio::sync::oneshot;

    use crate::acp_socket::BEARER_SCHEME;
    use crate::auth::{CLI_ONLY_REFUSED, FOREIGN_ORIGIN_REFUSED, NO_CREDENTIAL_REFUSED};
    use crate::manage::CAPABILITIES_PATH;
    use crate::media::PREFIX;
    use crate::node::{AcpClient, SELF_FRAME_PREFIX, SELF_PREFIX};
    #[cfg(not(feature = "web-ui"))]
    use crate::placeholder::SCRIPT_PATH;
    #[cfg(not(feature = "web-ui"))]
    use crate::test_server::PAGE_PATH;
    use crate::test_server::TestServer;
    use crate::{
        CONNECTION_LIFETIME, DRAIN_BUDGET, LOOPBACK_ONLY, NO_REACHABLE_ADDRESS, REBIND_ADVICE,
        no_pair_line,
    };

    const EPHEMERAL_FIELD: &str = "ephemeral";
    const HOST_FIELD: &str = "host";
    const NODE_ID_FIELD: &str = "node_id";
    const TICKET_FIELD: &str = "ticket";
    const LEAKED_TICKET: &str = "nEvErLoGgEdTiCkEtnEvErLoGgEdTiCkEtnEvErLoG";
    const MEDIA_HASH: &str = "4d1e5c0f9b2a7d3e8c6f0a1b2c3d4e5f60718293a4b5c6d7e8f9011223344556";
    const WORKTREE_PLAY: &str = "/f/self/worktrees/AAAAAAAAAAAAAAAAAAAAAA/play";
    const UNKNOWN_PAGE: &str = "/f/self/worktrees/AAAAAAAAAAAAAAAAAAAAAA/page/cap/_/a.html";
    const PAGE_HELPER: &str =
        "/f/node/worktrees/AAAAAAAAAAAAAAAAAAAAAA/page-helper/_/page-helper.js";
    const DOM_FRAME: &str = "/f/self/browser/project/dom/frame/capability";
    const DEVTOOLS: &str = "/f/self/browser/project/devtools/tab";
    const UNROUTED: &str = "unrouted";
    const ANOTHER_ORIGIN: &str = "http://elsewhere.example";
    const OPAQUE_ORIGIN: &str = "null";
    const UNLINKED_NODE: &str = "elsewhere";
    const UNLINKED_NODE_PROJECTS: &str = "/api/n/elsewhere/projects";
    const HOSTILE_ROUTED: &str = "/projects";
    const HOSTILE_FRAME_ROUTED: &str = "/f/projects";
    const HOSTILE_CSP: &str = "script-src 'unsafe-inline'";
    const HOSTILE_COOKIE: &str = "caudra-device-token=stolen; Path=/";
    const HTML: &str = "text/html";
    const WEBSOCKET_VERSION: &str = "13";
    const WEBSOCKET_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
    const SELF_PROJECTS: &str = "/api/n/self/projects";
    const UNPREFIXED_PROJECTS: &str = "/api/projects";
    const NODE_TARGET: &str = "/terminals/1/ticket?cursor=3";
    const SPOOFED_CONTROLLER: &str = "caudra-controller";
    const KEPT_HEADER: &str = "x-kept";
    const SOME_VALUE: &str = "someone";
    const FOREIGN_HOST: &str = "elsewhere.example";
    const UNKNOWN_API_PATH: &str = "/api/no-such-route";
    const LEAKED_SEGMENT: &str = "sk-ant-api03-nEvErLoGgEd";
    const CAPABILITIES_OPERATION: &str = "capabilities.read";
    const UNKNOWN_OPERATION: &str = "unknown";
    const SETTINGS_WRITE: &str = "settings.write";
    const LIMITS_WRITE: &str = "limits.write";
    const SETTING_KEY: &str = "ui.update_check";
    const LIMIT_KEY: &str = "roots";
    const AUDITED_NODE: &str = "node";
    /// What [`hardened`] sets on every reply, a node's among them.
    const HUB_SET_HEADERS: [HeaderName; 4] = [
        CACHE_CONTROL,
        CONTENT_SECURITY_POLICY,
        REFERRER_POLICY,
        X_CONTENT_TYPE_OPTIONS,
    ];
    const ANSWERED_HEADERS: [(HeaderName, &str); 11] = [
        (CONTENT_TYPE, HTML),
        (ETAG, "\"tag\""),
        (BINARY_HEADER, "false"),
        (ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (LOCATION, DEVICES_PATH),
        (SET_COOKIE, HOSTILE_COOKIE),
        (STRICT_TRANSPORT_SECURITY, "max-age=31536000"),
        (LINK, "</sw.js>; rel=preload"),
        (HeaderName::from_static("clear-site-data"), "\"*\""),
        (HeaderName::from_static("refresh"), "0; url=/api/devices"),
        (HeaderName::from_static("service-worker-allowed"), "/"),
    ];

    /// Loopback is always the last link, and the advice for a server no
    /// other device reaches tells a wildcard with no other address from a
    /// loopback bind.
    #[test_case(Ipv4Addr::LOCALHOST.into(), LOOPBACK_ONLY ; "loopback_bind")]
    #[test_case(Ipv4Addr::UNSPECIFIED.into(), NO_REACHABLE_ADDRESS ; "wildcard_bind")]
    fn login_code_lists_loopback_last_and_says_how_to_rebind(ip: IpAddr, why: &str) {
        let server = TestServer::start_bound(ip);

        let reply = server.send_without_origin(Method::POST, LOGIN_CODE_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        let reply: LoginCodeReply = serde_json::from_str(&reply.body).unwrap();

        let last = reply.interfaces.last().map(|interface| interface.address);
        assert_eq!(
            last,
            Some(SocketAddr::new(
                Ipv4Addr::LOCALHOST.into(),
                server.server.url().addr().port()
            ))
        );
        assert_eq!(
            no_pair_line(reply.listens_beyond_loopback),
            format!("{why} {REBIND_ADVICE}")
        );
    }

    #[test_case(false ; "persistent")]
    #[test_case(true ; "ephemeral")]
    fn info_says_whether_sessions_go_with_the_server(ephemeral: bool) {
        let server = if ephemeral {
            TestServer::start_ephemeral()
        } else {
            TestServer::start()
        };

        let reply = server.send(Method::GET, INFO_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        let info: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(info[EPHEMERAL_FIELD], ephemeral);
    }

    #[test]
    fn info_names_the_machine() {
        let server = TestServer::start();

        let reply = server.send(Method::GET, INFO_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        let info: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(info[HOST_FIELD].as_str(), link::machine_name().as_deref());
    }

    #[test]
    fn info_names_the_hub_by_its_node_id() {
        let server = TestServer::start();

        let reply = server.send(Method::GET, INFO_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        let info: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
        let own = link::own_node_id(&server.state_dir).unwrap();
        assert_eq!(info[NODE_ID_FIELD].as_str(), Some(own.as_str()));
    }

    #[test]
    fn api_responses_are_never_cached_framed_or_sniffed() {
        assert_hardened(INFO_PATH);
    }

    /// Refusals tell browsers to send no referrer as well, so no page hands
    /// its address to a site it links to, whatever it answered.
    #[test_case(Some(FOREIGN_HOST), INFO_PATH, StatusCode::MISDIRECTED_REQUEST ; "unknown_host")]
    #[test_case(None, UNKNOWN_API_PATH, StatusCode::NOT_FOUND ; "unknown_route")]
    fn refusals_send_no_referrer(host: Option<&str>, path: &str, expected: StatusCode) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| match host {
            Some(host) => request.header(HOST, host),
            None => request.bearer_auth(server.server.secret().expose()),
        });

        assert_eq!(reply.status, expected, "{}", reply.body);
        assert_eq!(reply.headers[REFERRER_POLICY], NO_REFERRER);
    }

    /// What the hub answers itself under a node's prefix or a media ticket's,
    /// before any route runs, takes the sandbox a node's reply there does.
    #[test_case(None, "/api/n/self", StatusCode::NOT_FOUND, INTERFACE_SANDBOX ; "interface_prefix_without_a_route")]
    #[test_case(Some(FOREIGN_HOST), SELF_PROJECTS, StatusCode::MISDIRECTED_REQUEST, INTERFACE_SANDBOX ; "interface_for_an_unknown_host")]
    #[test_case(None, "/f/self", StatusCode::NOT_FOUND, FRAME_SANDBOX ; "frame_prefix_without_a_route")]
    #[test_case(Some(FOREIGN_HOST), DOM_FRAME, StatusCode::MISDIRECTED_REQUEST, FRAME_SANDBOX ; "frame_for_an_unknown_host")]
    #[test_case(None, "/remote-media/ticket/extra", StatusCode::NOT_FOUND, FRAME_SANDBOX ; "media_without_a_route")]
    #[test_case(None, UNKNOWN_PAGE, StatusCode::NOT_FOUND, PAGE_SANDBOX ; "page_without_a_capability")]
    fn hub_refusal_under_a_node_prefix_runs_in_its_sandbox(
        host: Option<&str>,
        path: &str,
        expected: StatusCode,
        sandbox: &str,
    ) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| match host {
            Some(host) => request.header(HOST, host),
            None => request,
        });

        assert_eq!(reply.status, expected, "{}", reply.body);
        let policies: Vec<&[u8]> = reply
            .headers
            .get_all(CONTENT_SECURITY_POLICY)
            .iter()
            .map(HeaderValue::as_bytes)
            .collect();
        assert_eq!(policies, [sandbox.as_bytes()]);
    }

    /// Only a worktree page may be framed by another page, which never shares
    /// the hub's origin.
    #[test_case(UNKNOWN_PAGE, PAGE_SANDBOX ; "page")]
    #[test_case(PAGE_HELPER, FRAME_SANDBOX ; "page_helper")]
    #[test_case(WORKTREE_PLAY, FRAME_SANDBOX ; "worktree_play")]
    #[test_case(DOM_FRAME, FRAME_SANDBOX ; "dom_frame")]
    fn frame_ancestors_are_left_open_for_pages_only(path: &str, sandbox: &str) {
        assert_eq!(sandbox_of(path), Some(sandbox));
    }

    #[cfg(not(feature = "web-ui"))]
    #[test_case(PAGE_PATH ; "page")]
    #[test_case(SCRIPT_PATH ; "script")]
    fn placeholder_is_never_cached_framed_or_sniffed(path: &str) {
        assert_hardened(path);
    }

    /// A ticket travels in the query of a frame or playback route and in the path of a DevTools
    /// socket. Requests carry one each way, also to a path no route matches. The server logs
    /// the ones it refuses, and no log line holds a ticket.
    #[test]
    fn ticketed_requests_never_log_their_tickets() {
        static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(Level::TRACE)
                .with_ansi(false)
                .with_writer(|| LOGS.make_writer())
                .finish(),
        )
        .unwrap();
        let server = TestServer::start();
        let device = format!("{BEARER_SCHEME} {}", server.device_token());
        let origin = server.origin();
        let frame = format!("{SELF_FRAME_PREFIX}{PREFIX}{MEDIA_HASH}/frame");
        let minted = server
            .server
            .auth
            .mint_workbench_ticket(frame.clone(), Principal::Cli, Instant::now())
            .unwrap();
        let tickets = [minted.expose(), LEAKED_TICKET];

        for ticket in tickets {
            let query = format!("?{TICKET_FIELD}={ticket}");
            let devtools_socket = || vec![(ORIGIN, OPAQUE_ORIGIN), (UPGRADE, websocket::WEBSOCKET)];
            for (method, path, headers) in [
                (Method::GET, format!("{frame}{query}"), vec![]),
                (
                    Method::POST,
                    format!("{SELF_PREFIX}{PREFIX}{MEDIA_HASH}/frame-ticket{query}"),
                    vec![(ORIGIN, ANOTHER_ORIGIN), (AUTHORIZATION, device.as_str())],
                ),
                (
                    Method::GET,
                    format!("{SELF_FRAME_PREFIX}{PREFIX}{MEDIA_HASH}/play{query}"),
                    vec![],
                ),
                (Method::GET, format!("{WORKTREE_PLAY}{query}"), vec![]),
                (
                    Method::GET,
                    format!("{DOM_FRAME}{query}"),
                    vec![(ORIGIN, OPAQUE_ORIGIN)],
                ),
                (
                    Method::GET,
                    format!("{DEVTOOLS}/{ticket}"),
                    devtools_socket(),
                ),
                (
                    Method::GET,
                    format!("{DEVTOOLS}/{ticket}/{UNROUTED}"),
                    devtools_socket(),
                ),
                (Method::GET, format!("{INFO_PATH}{query}"), vec![]),
                (
                    Method::POST,
                    format!("{LOGIN_CODE_PATH}{query}"),
                    vec![(ORIGIN, origin.as_str()), (AUTHORIZATION, device.as_str())],
                ),
            ] {
                server.send_without_origin(method, &path, |request| {
                    headers.into_iter().fold(request, |request, (name, value)| {
                        request.header(name, value)
                    })
                });
            }
        }

        let logs = String::from_utf8(LOGS.lock().unwrap().clone()).unwrap();
        for refusal in [
            FOREIGN_ORIGIN_REFUSED,
            NO_CREDENTIAL_REFUSED,
            CLI_ONLY_REFUSED,
        ] {
            assert!(logs.contains(refusal), "no {refusal:?} in {logs}");
        }
        for ticket in tickets {
            assert!(!logs.contains(ticket), "{ticket} logged in {logs}");
        }
    }

    /// The audit names each management request by its operation, and one no
    /// route answers `unknown`, never by the path the caller sent.
    #[test]
    fn the_management_audit_never_logs_the_path_it_was_sent() {
        static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(Level::TRACE)
                .with_ansi(false)
                .with_writer(|| LOGS.make_writer())
                .finish(),
        )
        .unwrap();
        let server = TestServer::start();
        let token = server.device_token();

        for path in [
            format!("{SELF_PREFIX}{CAPABILITIES_PATH}"),
            format!("{SELF_PREFIX}/{MANAGE_PREFIX}{LEAKED_SEGMENT}"),
        ] {
            server.send(Method::GET, &path, |request| request.bearer_auth(&token));
        }

        let logs = String::from_utf8(LOGS.lock().unwrap().clone()).unwrap();
        let audited: Vec<&str> = logs
            .lines()
            .filter(|line| line.contains(MANAGED_A_NODE))
            .collect();
        assert_eq!(audited.len(), 2, "{logs}");
        assert!(audited[0].contains(CAPABILITIES_OPERATION), "{logs}");
        assert!(audited[1].contains(UNKNOWN_OPERATION), "{logs}");
        assert!(!logs.contains(LEAKED_SEGMENT), "the path logged in {logs}");
    }

    /// A node names the keys of a write in a reply header. The audit prints
    /// only those the hub knows the write to change, and counts the rest.
    #[test_case(SETTINGS_WRITE, &[SETTING_KEY, LIMIT_KEY], &[SETTING_KEY] ; "a_settings_write")]
    #[test_case(LIMITS_WRITE, &[LIMIT_KEY, SETTING_KEY], &[LIMIT_KEY] ; "a_limits_write")]
    #[test_case(CAPABILITIES_OPERATION, &[SETTING_KEY], &[] ; "a_read")]
    fn the_audit_names_only_keys_the_write_changes(
        operation: &'static str,
        named: &[&str],
        known: &[&str],
    ) {
        let logs: &'static Mutex<Vec<u8>> = Box::leak(Box::default());
        let header = [named, &[LEAKED_SEGMENT]]
            .concat()
            .join(AUDITED_KEYS_SEPARATOR);
        let reply = Response::builder()
            .header(settings::KEYS_HEADER, header)
            .body(Body::empty())
            .unwrap();
        let audit = ManageAudit {
            acting: None,
            node: AUDITED_NODE.to_owned(),
            method: Method::PATCH,
            operation,
        };

        let keys = audited_keys(&reply, operation).unwrap();
        let unknown = named.len() + 1 - known.len();
        assert_eq!(
            keys,
            AuditedKeys {
                known: known.iter().copied().map(str::to_owned).collect(),
                unknown,
            }
        );
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || logs.make_writer())
            .finish();
        tracing::subscriber::with_default(subscriber, || audit.log(StatusCode::OK, Some(keys)));

        let logged = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains(&format!(
                "keys=\"{}\" unknown_keys={unknown}",
                known.join(AUDITED_KEYS_SEPARATOR)
            )),
            "{logged}"
        );
        assert!(!logged.contains(LEAKED_SEGMENT), "{logged}");
    }

    #[test_case(UNLINKED_NODE_PROJECTS, StatusCode::NOT_FOUND, UNKNOWN_NODE ; "unknown_node")]
    #[test_case(UNPREFIXED_PROJECTS, StatusCode::NOT_FOUND, "" ; "path_outside_every_node")]
    fn node_service_outside_a_known_node_is_not_found(path: &str, status: StatusCode, said: &str) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        assert_eq!((reply.status, reply.body.as_str()), (status, said));
    }

    /// Whether a node by that id is linked or not, a request without a
    /// credential hears only that it has none.
    #[test_case(UNLINKED_NODE_PROJECTS ; "unknown_node")]
    #[test_case(SELF_PROJECTS ; "own_node")]
    fn node_service_without_a_credential_is_unauthorized_whatever_the_node(path: &str) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| request);

        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn node_request_reaches_its_node_relative_to_its_prefix_with_only_the_caller() {
        let probe = Arc::new(Probe::default());
        let nodes = Nodes::of_self(Arc::clone(&probe) as Arc<dyn Node>);
        let request = Request::builder()
            .uri(format!("{SELF_PREFIX}{NODE_TARGET}"))
            .extension(HubOnly)
            .header(AUTHORIZATION, SOME_VALUE)
            .header(COOKIE, SOME_VALUE)
            .header(PROXY_AUTHORIZATION, SOME_VALUE)
            .header(SPOOFED_CONTROLLER, SOME_VALUE)
            .header(KEPT_HEADER, SOME_VALUE)
            .body(Body::empty())
            .unwrap();
        let caller = Caller {
            principal: Some(Principal::Cli),
            same_origin: true,
            session: None,
        };

        let (node, request) =
            future::block_on(addressed(&nodes, NodeClass::Interface, caller, request)).unwrap();
        drop(node.http(request));

        let handed = probe.0.lock().unwrap().take().unwrap();
        assert_eq!(handed.uri(), NODE_TARGET);
        let caller = handed.extensions().get::<Caller>().unwrap();
        assert_eq!(
            (caller.principal.as_ref(), caller.same_origin),
            (Some(&Principal::Cli), true)
        );
        assert!(handed.extensions().get::<HubOnly>().is_none());
        let headers: Vec<&str> = handed.headers().keys().map(HeaderName::as_str).collect();
        assert_eq!(headers, [KEPT_HEADER]);
    }

    /// The hub refuses a path whose first segment no node route of its class
    /// starts with, so no scope it grants opens it.
    #[test_case(NodeClass::Interface, "/f/media/hash/frame" ; "frame_route_under_interface")]
    #[test_case(NodeClass::Interface, "/unknown" ; "unknown_interface")]
    #[test_case(NodeClass::Frame, "/f/media/hash/frame" ; "frame_route_twice")]
    #[test_case(NodeClass::Frame, "/unknown" ; "unknown_frame")]
    fn a_path_no_node_route_starts_with_never_reaches_the_node(class: NodeClass, path: &str) {
        let probe = Arc::new(Probe::default());
        let nodes = Nodes::of_self(Arc::clone(&probe) as Arc<dyn Node>);
        let request = Request::builder()
            .uri(format!("{}{SELF_NODE}{path}", class.prefix()))
            .body(Body::empty())
            .unwrap();
        let caller = Caller {
            principal: Some(Principal::Cli),
            same_origin: true,
            session: None,
        };

        let reply = future::block_on(delivered(&nodes, class, caller, request, None));

        assert_eq!(reply.status(), StatusCode::NOT_FOUND);
        assert_eq!(body(reply), NO_NODE_ROUTE);
        assert!(probe.0.lock().unwrap().is_none());
    }

    /// Whether a node by that id is linked or not, an anonymous request for
    /// one of its interfaces never reaches it.
    #[test_case(SELF_NODE ; "own_node")]
    #[test_case(UNLINKED_NODE ; "unknown_node")]
    fn anonymous_interface_request_never_reaches_a_node(node: &str) {
        let reply = hostile_reply(NodeClass::Interface, node, None, Request::builder());

        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    }

    /// A socket opening names its caller by the hub's ticket, which the hub
    /// spends before it reaches the node: one without a caller goes no
    /// further.
    #[test_case(None, StatusCode::UNAUTHORIZED ; "anonymous")]
    #[test_case(Some(Principal::Cli), StatusCode::OK ; "ticket_holder")]
    fn socket_opening_reaches_its_node_only_for_a_caller(
        principal: Option<Principal>,
        expected: StatusCode,
    ) {
        let opening = Request::builder()
            .header(CONNECTION, websocket::CONNECTION_UPGRADE)
            .header(UPGRADE, websocket::WEBSOCKET)
            .header(SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION)
            .header(SEC_WEBSOCKET_KEY, WEBSOCKET_KEY);

        let reply = hostile_reply(NodeClass::Interface, SELF_NODE, principal, opening);

        assert_eq!(reply.status(), expected);
    }

    /// The node's own policy stays and the hub's joins it, so a node can
    /// only tighten what its replies may do on the hub's origin.
    #[test_case(NodeClass::Interface, Some(Principal::Cli), INTERFACE_SANDBOX, HOSTILE_ROUTED ; "interface")]
    #[test_case(NodeClass::Frame, None, FRAME_SANDBOX, HOSTILE_FRAME_ROUTED ; "anonymous_frame")]
    fn node_reply_runs_in_its_class_sandbox_and_sets_nothing_on_the_hub(
        class: NodeClass,
        principal: Option<Principal>,
        sandbox: &str,
        routed: &str,
    ) {
        let reply = hostile_reply(class, SELF_NODE, principal, Request::builder());

        let headers = reply.headers();
        let policies: Vec<&[u8]> = headers
            .get_all(CONTENT_SECURITY_POLICY)
            .iter()
            .map(HeaderValue::as_bytes)
            .collect();
        assert_eq!(policies, [HOSTILE_CSP.as_bytes(), sandbox.as_bytes()]);
        assert!(!headers.contains_key(SET_COOKIE));
        assert!(
            !headers
                .keys()
                .any(|name| name.as_str().starts_with(HUB_HEADER_PREFIX))
        );
        assert_eq!(body(reply), routed);
    }

    /// Each node route answers in its own class only, whatever credential
    /// the request carries.
    #[test_case(Method::GET, SELF_PREFIX, "/media/hash/frame?ticket=t" ; "media_frame_as_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/media/hash/play?ticket=t" ; "media_play_as_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/worktrees/tree/download?path=a&ticket=t" ; "worktree_download_as_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/browser/project/devtools-ui/devtools_app.html" ; "devtools_as_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/browser/project/dom/frame/capability?ticket=t" ; "dom_frame_as_interface")]
    #[test_case(Method::GET, SELF_FRAME_PREFIX, "/projects" ; "projects_as_frame")]
    #[test_case(Method::GET, SELF_FRAME_PREFIX, "/media/hash" ; "media_as_frame")]
    #[test_case(Method::POST, SELF_FRAME_PREFIX, "/media/hash/frame-ticket" ; "media_ticket_as_frame")]
    #[test_case(Method::GET, SELF_PREFIX, "/f/media/hash/frame?ticket=t" ; "media_frame_nested_in_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/f/media/hash/play?ticket=t" ; "media_play_nested_in_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/f/worktrees/tree/download?path=a&ticket=t" ; "worktree_download_nested_in_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/f/worktrees/tree/svg-frame?path=a&ticket=t" ; "worktree_svg_nested_in_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/f/browser/project/dom/frame/capability?ticket=t" ; "dom_frame_nested_in_interface")]
    #[test_case(Method::GET, SELF_PREFIX, "/f/browser/project/devtools-ui/devtools_app.html" ; "devtools_nested_in_interface")]
    #[test_case(Method::GET, SELF_FRAME_PREFIX, "/terminals" ; "terminals_as_frame")]
    #[test_case(Method::GET, SELF_FRAME_PREFIX, "/sessions/search" ; "sessions_as_frame")]
    #[test_case(Method::GET, SELF_FRAME_PREFIX, "/worktrees/tree/read?path=a" ; "worktree_read_as_frame")]
    #[test_case(Method::POST, SELF_FRAME_PREFIX, "/worktrees/tree/download-ticket" ; "download_ticket_as_frame")]
    #[test_case(Method::GET, SELF_FRAME_PREFIX, "/browser/project/status" ; "browser_status_as_frame")]
    #[test_case(Method::GET, SELF_PREFIX, "/unknown" ; "unknown_interface_segment")]
    #[test_case(Method::GET, SELF_FRAME_PREFIX, "/unknown" ; "unknown_frame_segment")]
    fn node_route_outside_its_class_is_not_found(method: Method, prefix: &str, path: &str) {
        let server = TestServer::start();

        let reply = server.send(method, &format!("{prefix}{path}"), |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    }

    /// A node cannot send the browser elsewhere on the hub's origin, where
    /// it would follow with the device token, method and body.
    #[test_case(NodeClass::Interface, StatusCode::TEMPORARY_REDIRECT ; "interface_temporary")]
    #[test_case(NodeClass::Interface, StatusCode::PERMANENT_REDIRECT ; "interface_permanent")]
    #[test_case(NodeClass::Frame, StatusCode::FOUND ; "frame_found")]
    fn node_redirect_answers_bad_gateway(class: NodeClass, status: StatusCode) {
        let reply = answered(class, status);

        assert_eq!(reply.status(), StatusCode::BAD_GATEWAY);
        assert!(!reply.headers().contains_key(LOCATION));
    }

    /// A node's reply keeps what describes its content, and never what
    /// would store, clear, redirect or preload anything on the hub's origin.
    #[test_case(NodeClass::Interface, StatusCode::OK, &[CONTENT_TYPE, ETAG, BINARY_HEADER] ; "interface")]
    #[test_case(NodeClass::Interface, StatusCode::NOT_MODIFIED, &[CONTENT_TYPE, ETAG, BINARY_HEADER] ; "not_modified")]
    #[test_case(NodeClass::Frame, StatusCode::OK, &[CONTENT_TYPE, ETAG, BINARY_HEADER, ACCESS_CONTROL_ALLOW_ORIGIN] ; "frame")]
    fn node_reply_keeps_only_the_headers_its_class_allows(
        class: NodeClass,
        status: StatusCode,
        kept: &[HeaderName],
    ) {
        let reply = answered(class, status);

        assert_eq!(reply.status(), status);
        let mut headers: Vec<&HeaderName> = reply
            .headers()
            .keys()
            .filter(|name| !HUB_SET_HEADERS.contains(name))
            .collect();
        headers.sort_by_key(|name| name.as_str());
        let mut kept: Vec<&HeaderName> = kept.iter().collect();
        kept.sort_by_key(|name| name.as_str());
        assert_eq!(headers, kept);
    }

    /// What `class` of a node that answers `status` with every header in
    /// [`ANSWERED_HEADERS`] hands back.
    fn answered(class: NodeClass, status: StatusCode) -> Response {
        reply_of(
            Arc::new(Answering(status)),
            class,
            SELF_NODE,
            Some(Principal::Cli),
            Request::builder(),
        )
    }

    /// What `class` of a node that answers with a page that would script the
    /// hub's origin and set a cookie on it hands back.
    fn hostile_reply(
        class: NodeClass,
        node: &str,
        principal: Option<Principal>,
        request: Builder,
    ) -> Response {
        reply_of(Arc::new(Hostile), class, node, principal, request)
    }

    fn reply_of(
        answering: Arc<dyn Node>,
        class: NodeClass,
        node: &str,
        principal: Option<Principal>,
        request: Builder,
    ) -> Response {
        let nodes = Nodes::of_self(answering);
        let request = request
            .uri(format!("{}{node}{HOSTILE_ROUTED}", class.prefix()))
            .body(Body::empty())
            .unwrap();
        let caller = Caller {
            principal,
            same_origin: true,
            session: None,
        };
        let sandbox = sandbox_of(request.uri().path());
        hardened(
            sandbox,
            future::block_on(delivered(&nodes, class, caller, request, None)),
        )
    }

    fn body(response: Response) -> String {
        let bytes = future::block_on(to_bytes(response.into_body(), usize::MAX)).unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    /// A node that answers every request with a page whose inline scripts
    /// its own policy allows, a cookie, and a header only the hub may set,
    /// its body the path it was handed.
    struct Hostile;

    impl Node for Hostile {
        fn connect_acp(&self, _: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
            None
        }

        fn http(&self, request: Request) -> BoxFuture<'static, Response> {
            let page = (
                [
                    (CONTENT_TYPE, HTML),
                    (CONTENT_SECURITY_POLICY, HOSTILE_CSP),
                    (SET_COOKIE, HOSTILE_COOKIE),
                    (HeaderName::from_static(SPOOFED_CONTROLLER), SOME_VALUE),
                ],
                request.uri().path().to_owned(),
            );
            ready(page.into_response()).boxed()
        }
    }

    struct SlowBody;

    impl Node for SlowBody {
        fn connect_acp(&self, _: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
            None
        }

        fn http(&self, request: Request) -> BoxFuture<'static, Response> {
            let body = if request.method() == Method::HEAD {
                Body::empty()
            } else {
                Body::from_stream(stream::once(async {
                    time::sleep(DRAIN_BUDGET * 3).await;
                    Ok::<_, Infallible>(SOME_VALUE)
                }))
            };
            ready(Response::new(body)).boxed()
        }
    }

    #[test_case(Method::GET, format!("{SELF_PREFIX}{PREFIX}{MEDIA_HASH}"), true; "a_slow_image")]
    #[test_case(Method::HEAD, format!("{SELF_PREFIX}{PREFIX}{MEDIA_HASH}"), false; "metadata_has_no_body")]
    #[test_case(Method::GET, SELF_PROJECTS.to_owned(), true; "another_slow_read")]
    #[tokio::test(start_paused = true)]
    async fn a_read_on_an_aged_connection_drains_after_its_body(
        method: Method,
        uri: String,
        held: bool,
    ) {
        let nodes = Nodes::of_self(Arc::new(SlowBody));
        let lifetime = Lifetime::starting_now(CONNECTION_LIFETIME);
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .extension(lifetime.clone())
            .body(Body::empty())
            .unwrap();
        let caller = Caller {
            principal: Some(Principal::Cli),
            same_origin: true,
            session: None,
        };
        time::advance(CONNECTION_LIFETIME - DRAIN_BUDGET).await;
        let reply = delivered(&nodes, NodeClass::Interface, caller, request, None).await;
        assert_eq!(reply.status(), StatusCode::OK);
        lifetime.ended().await;
        let reading = tokio::spawn(to_bytes(reply.into_body(), SOME_VALUE.len()));
        let drained = time::timeout(DRAIN_BUDGET * 2, lifetime.drained(DRAIN_BUDGET)).await;
        assert_eq!(drained.is_err(), held);
        assert_eq!(
            reading.await.unwrap().unwrap(),
            if held { SOME_VALUE } else { "" }
        );
        time::timeout(DRAIN_BUDGET * 2, lifetime.drained(DRAIN_BUDGET))
            .await
            .unwrap();
    }

    struct SlowAnswer;

    impl Node for SlowAnswer {
        fn connect_acp(&self, _: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
            None
        }

        fn http(&self, _: Request) -> BoxFuture<'static, Response> {
            async {
                time::sleep(DRAIN_BUDGET * 3).await;
                StatusCode::NO_CONTENT.into_response()
            }
            .boxed()
        }
    }

    #[test_case(Method::GET; "get")]
    #[test_case(Method::HEAD; "head")]
    #[test_case(Method::POST; "post")]
    #[test_case(Method::DELETE; "delete")]
    #[tokio::test(start_paused = true)]
    async fn a_slow_request_on_an_aged_connection_drains_after_its_answer(method: Method) {
        let nodes = Nodes::of_self(Arc::new(SlowAnswer));
        let lifetime = Lifetime::starting_now(CONNECTION_LIFETIME);
        let request = Request::builder()
            .method(method)
            .uri(SELF_PROJECTS)
            .extension(lifetime.clone())
            .body(Body::empty())
            .unwrap();
        let caller = Caller {
            principal: Some(Principal::Cli),
            same_origin: true,
            session: None,
        };
        time::advance(CONNECTION_LIFETIME).await;
        let drained = lifetime.drained(DRAIN_BUDGET);
        let reply = tokio::select! {
            biased;
            reply = delivered(&nodes, NodeClass::Interface, caller, request, None) => reply,
            () = drained => panic!("the connection drained before the answer"),
        };
        assert_eq!(reply.status(), StatusCode::NO_CONTENT);
        drop(reply);
        time::timeout(DRAIN_BUDGET * 2, lifetime.drained(DRAIN_BUDGET))
            .await
            .unwrap();
    }

    /// A node that answers every request with its status and
    /// [`ANSWERED_HEADERS`].
    struct Answering(StatusCode);

    impl Node for Answering {
        fn connect_acp(&self, _: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
            None
        }

        fn http(&self, _: Request) -> BoxFuture<'static, Response> {
            let mut reply = self.0.into_response();
            for (name, value) in ANSWERED_HEADERS {
                reply
                    .headers_mut()
                    .insert(name, HeaderValue::from_static(value));
            }
            ready(reply).boxed()
        }
    }

    /// What the hub's stack puts on a request and no node may see.
    #[derive(Clone)]
    struct HubOnly;

    /// A node that keeps the last request it was handed.
    #[derive(Default)]
    struct Probe(Mutex<Option<Request>>);

    impl Node for Probe {
        fn connect_acp(&self, _: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
            None
        }

        fn http(&self, request: Request) -> BoxFuture<'static, Response> {
            *self.0.lock().unwrap() = Some(request);
            ready(StatusCode::OK.into_response()).boxed()
        }
    }

    fn assert_hardened(path: &str) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| request);

        assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], ONLY_OWN_RESOURCES);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
        assert_eq!(reply.headers[REFERRER_POLICY], NO_REFERRER);
    }

    #[test_case("plain.txt", "attachment; filename=\"plain.txt\"; filename*=UTF-8''plain.txt" ; "ascii")]
    #[test_case("naïve \"draft\".zip", "attachment; filename=\"navedraft.zip\"; filename*=UTF-8''na%C3%AFve%20%22draft%22.zip" ; "utf8_spaces_and_quotes")]
    #[test_case("", "attachment; filename=\"download\"" ; "unnamed")]
    fn attachments_name_the_file_for_every_client(name: &str, expected: &str) {
        assert_eq!(attachment(name).unwrap(), expected);
    }
}
