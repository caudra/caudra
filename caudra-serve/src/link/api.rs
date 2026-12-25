//! The hub's routes for linked nodes: `GET /link`, where a node dials
//! in, and `/api/nodes`, where the command line and any signed-in device list
//! the paired nodes, invite one more, rename one or change the scopes the
//! hub grants it, and remove or revoke one.

use std::collections::BTreeSet;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use caudra_link::control::{NodeLabel, Policy, ProcessKind};
use caudra_link::invitation::INVITATION_TTL;
use caudra_link::transport::WebSocketTransport;
use caudra_link::{LinkError, Session};
use caudra_storage::id::{Node, canonical_id};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use url::{Url, form_urlencoded};

use super::registry::Grant;
use super::{
    LinkHub, NodeKind, Removal, SpacesView, hub_assignments, hub_endpoints, hub_env, hub_library,
    hub_mcp, hub_projects, hub_provider_accounts, memory_api,
};
use crate::Peer;
use crate::access::Scope;
use crate::auth::Principal;
use crate::instance::HTTP_SCHEME;
use crate::interfaces::PairInterface;
use crate::lifetime::Lifetime;
use crate::qr::{self, QrView};
use crate::route::{Route, RoutePath, RouteTransport};
use crate::routes::{AppState, MANAGED_A_NODE};
use crate::websocket::{self, Socket};

pub(crate) const LINK_PATH: &str = "/link";
pub(crate) const NODES_PATH: &str = "/api/nodes";
pub(crate) const INVITATIONS_PATH: &str = "/api/nodes/invitations";
pub(crate) const NODE_PATH: &str = "/api/nodes/{id}";
pub(crate) const NODE_REMOVE_PATH: &str = "/api/nodes/{id}/remove";
/// What the hub's audit log names a removal and a revocation.
pub(crate) const REMOVE_OPERATION: &str = "node.remove";
pub(crate) const REVOKE_OPERATION: &str = "node.revoke";
const REMOVE_SEGMENT: &str = "remove";
/// What a process on this machine asks the server's socket to switch to
/// before it sends link records.
#[cfg(unix)]
pub(crate) const LINK_PROTOCOL: &str = "caudra-link/1";
const NO_NODE: &str = "No node with this id is paired with this server\n";
const NO_LINK_UPGRADE: &str =
    "Open this route as a WebSocket, or upgrade it to caudra-link/1 on the server's socket\n";
const NOT_SAVED: &str =
    "The node is denied until the server can save its revocation; see the server's log\n";
const NOT_REMOVED: &str =
    "The server could not finish removing the node. See the server's log, then remove it again\n";
pub(crate) const REVOKED_NODE: &str =
    "This node is revoked, which removing never undoes. Pair the machine as a new node instead\n";
const NO_INVITATION: &str = "The server could not mint an invitation; see the server's log\n";
const NO_REGISTRY: &str = "The server could not read its paired nodes; see the server's log\n";
const NO_CHANGE: &str = "Send a label, scopes, or both\n";
const BAD_TERMS: &str = "Send no body, or a JSON object with any of scopes, label, and ttl_secs";
const MIN_INVITATION_SECS: u64 = 1;

/// An invitation that pairs one node within five minutes, or the time it
/// was asked for: one URL for each address the node may dial, all for the
/// same single use.
#[derive(Serialize, Deserialize)]
pub(crate) struct NodeInvitation {
    pub urls: Vec<String>,
    /// UTC milliseconds.
    pub expires_at: u64,
    /// What `GET /api/nodes` lists the node that pairs with it under. Not
    /// a secret: it pairs nothing alone.
    #[serde(default)]
    pub invitation_id: String,
}

/// What `POST /api/nodes/invitations` may ask of the invitation, each part
/// optional: the scopes the node gets instead of every one but
/// `mail:control`, what the hub lists it as, and how many seconds it stays
/// valid, at most five minutes.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct InvitationTerms {
    scopes: Option<BTreeSet<Scope>>,
    label: Option<NodeLabel>,
    ttl_secs: Option<u64>,
}

impl InvitationTerms {
    /// The terms `body` asks for, the defaults when it is empty.
    fn read(body: &[u8]) -> serde_json::Result<Self> {
        if body.trim_ascii().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_slice(body)
    }

    fn ttl(&self) -> Duration {
        self.ttl_secs.map_or(INVITATION_TTL, |ttl| {
            Duration::from_secs(ttl.clamp(MIN_INVITATION_SECS, INVITATION_TTL.as_secs()))
        })
    }

    fn grant(self) -> Grant {
        Grant {
            invitation_id: None,
            scopes: self.scopes.unwrap_or_else(Scope::paired),
            label: self.label.map(String::from),
        }
    }
}

/// The invitation, and for a browser, the interface of each URL and its QR
/// code, in the same order. The command line prints neither.
#[derive(Serialize)]
struct InvitationReply {
    #[serde(flatten)]
    invitation: NodeInvitation,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    interfaces: Vec<PairInterface>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    qr_codes: Vec<QrView>,
}

/// A node, as `GET /api/nodes` lists it.
#[derive(Serialize, Deserialize)]
pub(crate) struct NodeView {
    pub id: String,
    pub label: String,
    pub kind: NodeKind,
    pub online: bool,
    pub instances: Vec<InstanceView>,
    pub sessions: SessionCounts,
    /// What the hub grants the node: every scope for a process of this
    /// machine.
    pub scopes: BTreeSet<Scope>,
    /// UTC milliseconds, as for every time below; `None` for a process of
    /// this machine, which pairs with nothing.
    pub created_at: Option<u64>,
    pub last_seen: Option<u64>,
    pub revoked_at: Option<u64>,
    /// The invitation the node last paired with, as its mint answered it;
    /// `None` for a process of this machine, or a node paired before the
    /// hub noted it.
    #[serde(default)]
    pub invitation_id: Option<String>,
    /// The node lets this hub manage it, which a process of this machine
    /// always does.
    #[serde(default)]
    pub managed: bool,
    /// No hub manages the node, after it paired with `--no-manage`, ran
    /// `caudra link manage --none`, or its managing hub's pin went.
    #[serde(default)]
    pub no_manage: bool,
    /// A process of the node last tried to link speaking another link wire
    /// version, so the node or this hub needs a Caudra update.
    #[serde(default)]
    pub incompatible: bool,
    /// Where the node stands with the hub's spaces; `None` while they are
    /// not in use, and for a process of this machine.
    #[serde(default)]
    pub spaces: Option<SpacesView>,
}

#[cfg(caudra_computers)]
impl NodeView {
    /// The ID of the linked machine `name` names by its ID or its label, among `nodes`.
    pub(crate) fn find(nodes: &[Self], name: &str) -> Result<String, String> {
        let id = canonical_id::<Node>(name);
        let active = nodes.iter().filter(|n| n.revoked_at.is_none());
        if let Some(node) = active.clone().find(|n| n.id == id) {
            return Ok(node.id.clone());
        }
        let mut matches = active.filter(|n| n.label == name);
        match (matches.next(), matches.next()) {
            (Some(node), None) => Ok(node.id.clone()),
            (None, _) => Err(format!("No linked machine named {name}.")),
            _ => Err(format!(
                "More than one machine is named {name}. Use its node ID."
            )),
        }
    }
}

/// One process of a node with a link open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InstanceView {
    pub instance: String,
    pub process_kind: ProcessKind,
    pub pid: u32,
    pub app_version: String,
    pub linked_at: u64,
    pub policy: PolicyView,
    /// How the process's link reaches the hub; absent from a hub too old to
    /// say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct SessionCounts {
    pub total: usize,
    /// Held by a process whose link ended.
    pub offline: usize,
}

/// One instance's policy, as it last told the hub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PolicyView {
    pub revision: u64,
    pub paused: bool,
    pub allow_new_sessions: bool,
    /// The folders the node opens projects under.
    pub roots: Vec<String>,
    pub max_permission_mode: String,
    pub services: BTreeSet<String>,
}

impl From<Policy> for PolicyView {
    fn from(policy: Policy) -> Self {
        Self {
            revision: policy.revision.0,
            paused: policy.paused,
            allow_new_sessions: policy.allow_new_sessions,
            roots: policy.roots,
            max_permission_mode: policy.max_permission_mode,
            services: policy.services,
        }
    }
}

/// What `PATCH /api/nodes/{id}` changes of a paired node: its name, the
/// scopes the hub grants it, or both.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NodeChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopes: Option<BTreeSet<Scope>>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    let routes = Router::new()
        .route(NODES_PATH, get(list))
        .route(INVITATIONS_PATH, post(invite))
        .route(NODE_PATH, patch(change).delete(revoke))
        .route(NODE_REMOVE_PATH, post(remove))
        .merge(memory_api::routes())
        .merge(hub_provider_accounts::routes())
        .merge(hub_endpoints::routes())
        .merge(hub_assignments::routes())
        .merge(hub_mcp::routes())
        .merge(hub_env::routes())
        .merge(hub_library::routes())
        .merge(hub_projects::routes());
    #[cfg(caudra_computers)]
    let routes = routes.merge(super::hub_firewall::routes());
    routes
}

pub(super) fn links(state: &AppState) -> Result<&Arc<LinkHub>, Box<Response>> {
    state.nodes.links().map_err(|unavailable| {
        Box::new((StatusCode::SERVICE_UNAVAILABLE, format!("{unavailable}\n")).into_response())
    })
}

/// `GET /api/nodes`: every node paired, and each process of this machine
/// linked now.
async fn list(State(state): State<Arc<AppState>>) -> Response {
    let links = match links(&state) {
        Ok(links) => links,
        Err(refusal) => return *refusal,
    };
    match links.views().await {
        Ok(views) => Json(views).into_response(),
        Err(error) => {
            tracing::error!(%error, "could not read the paired nodes");
            (StatusCode::INTERNAL_SERVER_ERROR, NO_REGISTRY).into_response()
        }
    }
}

/// `POST /api/nodes/invitations`: an invitation at each address the server
/// answers at, the likeliest first and loopback, which pairs a node of this
/// machine, last. An optional JSON body asks for [`InvitationTerms`].
async fn invite(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let links = match links(&state) {
        Ok(links) => links,
        Err(refusal) => return *refusal,
    };
    let terms = match InvitationTerms::read(&body) {
        Ok(terms) => terms,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, format!("{BAD_TERMS}: {error}\n")).into_response();
        }
    };
    let (interfaces, addresses): (Vec<PairInterface>, Vec<Url>) = state
        .pair_interfaces
        .iter()
        .filter_map(|interface| Some((interface.clone(), dial_url(interface.address)?)))
        .unzip();
    let invitation = match links.invite(&addresses, terms.ttl(), terms.grant()).await {
        Ok(invitation) => invitation,
        Err(error) => {
            tracing::error!(%error, "could not mint a node invitation");
            return (StatusCode::INTERNAL_SERVER_ERROR, NO_INVITATION).into_response();
        }
    };
    let (interfaces, qr_codes) = if matches!(principal, Principal::Device(_)) {
        match invitation.urls.iter().map(|url| qr::view(url)).collect() {
            Ok(qr_codes) => (interfaces, qr_codes),
            Err(error) => {
                tracing::error!(%error, "no QR code for a node invitation");
                return (StatusCode::INTERNAL_SERVER_ERROR, NO_INVITATION).into_response();
            }
        }
    } else {
        (Vec::new(), Vec::new())
    };
    Json(InvitationReply {
        invitation,
        interfaces,
        qr_codes,
    })
    .into_response()
}

/// The route of node `id`, which no character of `id` can leave.
pub(crate) fn node_path(id: &str) -> String {
    let encoded: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
    format!("{NODES_PATH}/{encoded}")
}

/// The route that removes node `id`.
pub(crate) fn node_remove_path(id: &str) -> String {
    format!("{}/{REMOVE_SEGMENT}", node_path(id))
}

fn dial_url(address: SocketAddr) -> Option<Url> {
    Url::parse(&format!("{HTTP_SCHEME}{address}")).ok()
}

/// `PATCH /api/nodes/{id}` with `{"label": …}`, `{"scopes": […]}`, or both.
async fn change(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(change): Json<NodeChange>,
) -> Response {
    let id = canonical_id::<Node>(&id);
    let links = match links(&state) {
        Ok(links) => links,
        Err(refusal) => return *refusal,
    };
    if change.label.is_none() && change.scopes.is_none() {
        return (StatusCode::UNPROCESSABLE_ENTITY, NO_CHANGE).into_response();
    }
    match links.change(&id, change.label, change.scopes).await {
        Ok(Some(view)) => Json(view).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, NO_NODE).into_response(),
        Err(error) => {
            tracing::error!(node = %id, %error, "could not change a node");
            (StatusCode::INTERNAL_SERVER_ERROR, NO_REGISTRY).into_response()
        }
    }
}

/// `DELETE /api/nodes/{id}`: answers once the revocation is saved. Every
/// link of the node closes either way, and none opens again.
async fn revoke(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Response {
    let id = canonical_id::<Node>(&id);
    let links = match links(&state) {
        Ok(links) => links,
        Err(refusal) => return *refusal,
    };
    let response = match links.revoke(&id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, NO_NODE).into_response(),
        Err(error) => {
            tracing::error!(node = %id, %error, "could not save a node's revocation");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
    };
    audit(&principal, &id, REVOKE_OPERATION, response.status());
    response
}

/// `POST /api/nodes/{id}/remove`: answers once the removal is saved and the
/// hub took back all it lent the node. Every link of the node closes, and a
/// new invitation pairs it again. A revoked node stays revoked.
async fn remove(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Response {
    let id = canonical_id::<Node>(&id);
    let links = match links(&state) {
        Ok(links) => links,
        Err(refusal) => return *refusal,
    };
    let response = match links.remove(&id).await {
        Ok(Removal::Removed) => StatusCode::NO_CONTENT.into_response(),
        Ok(Removal::Unknown) => (StatusCode::NOT_FOUND, NO_NODE).into_response(),
        Ok(Removal::Revoked) => (StatusCode::CONFLICT, REVOKED_NODE).into_response(),
        Err(error) => {
            tracing::error!(node = %id, %error, "could not finish removing a node");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_REMOVED).into_response()
        }
    };
    audit(&principal, &id, REMOVE_OPERATION, response.status());
    response
}

/// The hub's audit line for a request that removed or revoked a node: who
/// asked, of which node, what, and how it ended.
fn audit(principal: &Principal, node: &str, operation: &str, status: StatusCode) {
    tracing::info!(
        acting = ?principal.acting(),
        node,
        operation,
        status = status.as_u16(),
        "{MANAGED_A_NODE}"
    );
}

/// `GET /link`: a WebSocket on the server's port, or on its socket an
/// upgrade to `caudra-link/1`, then link records. It takes no credential:
/// the handshake that follows proves the node's keys.
pub(crate) async fn upgrade(
    State(state): State<Arc<AppState>>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let links = match links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let route = Route::reached(&peer, &request);
    match peer {
        Peer::Network(address) => {
            let seen = (route.path == RoutePath::Relay && route.transport == RouteTransport::Quic)
                .then_some(address);
            upgrade_websocket(links, request, route, seen)
        }
        #[cfg(unix)]
        Peer::ControlSocket { .. } => local::upgrade(links, request, route),
    }
}

/// Anyone may open the socket, so it holds an HTTP/2 connection only once
/// the handshake proved a node's keys. Until then the handshake's own
/// deadline bounds it.
fn upgrade_websocket(
    links: Arc<LinkHub>,
    mut request: Request,
    route: Route,
    seen: Option<SocketAddr>,
) -> Response {
    let Ok(opening) = websocket::opening(&request) else {
        return (StatusCode::BAD_REQUEST, NO_LINK_UPGRADE).into_response();
    };
    let lifetime = request
        .extensions_mut()
        .remove::<Lifetime>()
        .filter(|_| websocket::carries_sockets(request.version()));
    let (response, upgrading) = opening.accept(&mut request, None);
    tokio::spawn(async move {
        let session = match upgrading.opened().await {
            Ok(socket) => accept_websocket(&links, socket).await,
            Err(error) => Err(LinkError::Io(io::Error::other(error))),
        };
        let _held = session
            .as_ref()
            .ok()
            .and(lifetime.as_ref())
            .map(Lifetime::hold_open);
        serve_session(links, session, route, seen).await;
    });
    response
}

async fn accept_websocket(links: &LinkHub, socket: Socket) -> Result<Session, LinkError> {
    let frames = WebSocketTransport.accept(socket).await?;
    links.accept(frames).await
}

async fn serve_session(
    links: Arc<LinkHub>,
    session: Result<Session, LinkError>,
    route: Route,
    seen: Option<SocketAddr>,
) {
    #[cfg(test)]
    if let Ok(session) = &session {
        accepted::note(session.peer_identity().node_id().to_string());
    }
    match session {
        Ok(session) => links.serve(session, route, seen).await,
        Err(error) => tracing::info!(%error, code = ?error.close_code(), "refused a link"),
    }
}

/// The nodes whose handshakes the hubs of this process completed.
#[cfg(test)]
pub(crate) mod accepted {
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::time::Duration;

    static ACCEPTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static NOTED: Condvar = Condvar::new();

    pub(super) fn note(node: String) {
        ACCEPTED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(node);
        NOTED.notify_all();
    }

    /// Whether a hub completed a handshake of node `id`, waiting `within`.
    pub(crate) fn within(id: &str, within: Duration) -> bool {
        let accepted = ACCEPTED.lock().unwrap_or_else(PoisonError::into_inner);
        let (accepted, _) = NOTED
            .wait_timeout_while(accepted, within, |accepted| {
                !accepted.iter().any(|node| node == id)
            })
            .unwrap_or_else(PoisonError::into_inner);
        accepted.iter().any(|node| node == id)
    }
}

/// Links over the socket of the server or of the node, which only this user
/// can open: the process's uid is checked again before the handshake, which
/// then proves either the state's own key, for a process sharing the
/// server's state, or a paired node's, which only the server takes.
#[cfg(unix)]
pub(crate) mod local {
    use std::io;
    use std::os::unix::net::UnixStream as StdUnixStream;
    use std::sync::Arc;

    use axum::extract::Request;
    use axum::response::{IntoResponse, Response};
    use caudra_link::transport::{Transport, UnixTransport};
    use caudra_link::{HANDSHAKE_DEADLINE, LinkError, Session};
    use http::StatusCode;
    use http::header::{CONNECTION, UPGRADE};
    use hyper::upgrade::Upgraded;
    use hyper_util::rt::TokioIo;
    use rustix::net::{RecvFlags, recv};
    use rustix::process::getuid;
    use tokio::net::UnixStream;
    use tokio::task;

    use super::{LINK_PROTOCOL, LinkHub, NO_LINK_UPGRADE, serve_session};
    use crate::acp_socket::single;
    use crate::route::Route;
    use crate::websocket::{CONNECTION_UPGRADE, switching};

    /// The first record's length, magic and version come before its mode.
    const MODE_OFFSET: usize = 10;
    const LOCAL_MODE: u8 = 3;
    const SENT_EARLY: &str = "a process sent link records before the upgrade";
    /// Takes link records only from a process that runs as this user.
    pub(crate) const TRANSPORT: UnixTransport<fn(u32) -> Result<(), LinkError>> = UnixTransport {
        verify_uid: own_uid,
    };

    pub(super) fn upgrade(links: Arc<LinkHub>, request: Request, route: Route) -> Response {
        switch(request, move |upgraded| async move {
            let session = match upgraded {
                Ok(upgraded) => accept(&links, upgraded).await,
                Err(error) => Err(error),
            };
            serve_session(links, session, route, None).await;
        })
    }

    /// Switches `request` to link records and hands the switched connection
    /// to `serve` on a task of its own, or answers why it does not switch.
    pub(crate) fn switch<F>(
        mut request: Request,
        serve: impl FnOnce(Result<Upgraded, LinkError>) -> F + Send + 'static,
    ) -> Response
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let upgrades = single(request.headers(), UPGRADE) == Some(LINK_PROTOCOL);
        let connection = single(request.headers(), CONNECTION)
            .is_some_and(|value| value.eq_ignore_ascii_case(CONNECTION_UPGRADE));
        if !(upgrades && connection) {
            return (StatusCode::BAD_REQUEST, NO_LINK_UPGRADE).into_response();
        }
        let upgrading = hyper::upgrade::on(&mut request);
        tokio::spawn(async move {
            serve(
                upgrading
                    .await
                    .map_err(|error| LinkError::Io(io::Error::other(error))),
            )
            .await;
        });
        switching(LINK_PROTOCOL)
    }

    async fn accept(links: &LinkHub, upgraded: Upgraded) -> Result<Session, LinkError> {
        let (stream, local) = switched(upgraded).await?;
        if local {
            links.accept_local(TRANSPORT.local(stream).await?).await
        } else {
            links.accept(TRANSPORT.accept(stream).await?).await
        }
    }

    /// The stream `upgraded` switched, and whether its first record asks for
    /// a link of the state's own key.
    pub(crate) async fn switched(upgraded: Upgraded) -> Result<(UnixStream, bool), LinkError> {
        let parts = upgraded
            .downcast::<TokioIo<UnixStream>>()
            .map_err(|_| LinkError::Protocol(SENT_EARLY))?;
        if !parts.read_buf.is_empty() {
            return Err(LinkError::Protocol(SENT_EARLY));
        }
        peek_mode(parts.io.into_inner()).await
    }

    /// Admits only a peer that runs as this user.
    pub(crate) fn own_uid(uid: u32) -> Result<(), LinkError> {
        if uid == getuid().as_raw() {
            Ok(())
        } else {
            Err(LinkError::Authentication)
        }
    }

    /// Whether the first record asks for a link of the state's own key,
    /// waiting at most the handshake's deadline for it.
    async fn peek_mode(stream: UnixStream) -> Result<(UnixStream, bool), LinkError> {
        let stream = stream.into_std()?;
        let (stream, mode) = task::spawn_blocking(move || peek(stream))
            .await
            .map_err(io::Error::other)??;
        Ok((UnixStream::from_std(stream)?, mode == LOCAL_MODE))
    }

    fn peek(stream: StdUnixStream) -> io::Result<(StdUnixStream, u8)> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(HANDSHAKE_DEADLINE))?;
        let mut first = [0; MODE_OFFSET + 1];
        let peeked = recv(&stream, &mut first, RecvFlags::PEEK | RecvFlags::WAITALL)?;
        stream.set_read_timeout(None)?;
        stream.set_nonblocking(true)?;
        if peeked.0 < first.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok((stream, first[MODE_OFFSET]))
    }
}
