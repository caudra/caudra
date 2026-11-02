//! The two sockets: a viewer's, which a page this server served opens with a ticket offered as a
//! subprotocol, and DevTools', whose sandboxed frame says `Origin: null` and carries its
//! single-use ticket in the path.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use caudra_browser::viewer::{self, Outgoing};
use caudra_browser::wire::{ClientMessage, ServerMessage, ViewerKind};
use caudra_browser::{Browser, Supervisor, devtools, dom};
use caudra_config::LinkService;
use futures_util::StreamExt;
use http::header::{CONNECTION, SEC_WEBSOCKET_ACCEPT, UPGRADE};
use http::{HeaderValue, StatusCode};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{
    CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode,
};

use super::dom::resources;
use super::{ApiError, NOT_RUNNING, devtools_scope, viewer_scope};
use crate::acp_socket::{
    CONNECTION_UPGRADE, Handshake, TOO_MANY_SOCKETS, WEBSOCKET, accept, handshake_key, send,
};
use crate::link::{ChannelPolicy, PolicyAdmission};
use crate::node::NodeState;
use crate::roots::Roots;

pub(crate) const VIEWER_PROTOCOL: &str = "caudra.browser";
const HANDSHAKE: Handshake = Handshake {
    protocol: VIEWER_PROTOCOL,
    no_protocol: "Ask for the caudra.browser subprotocol",
    ticket_refused: "Request a fresh ticket for this project's browser and viewer kind",
};
pub(super) const DEVTOOLS_TICKET_REFUSED: &str = "Request a fresh DevTools ticket for this tab";
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Files the user picks in a page's file chooser arrive in one message, in base64.
const MAX_INPUT_BYTES: usize = 48 * 1024 * 1024;
/// DevTools asks for whole heap snapshots and response bodies in one message.
const MAX_DEVTOOLS_BYTES: usize = 256 * 1024 * 1024;
const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;
const INPUT_QUEUE: usize = 64;
pub(crate) const OUTSIDE_ROOTS: &str =
    "is outside the directories this machine lets a hub reach, so the browser does not open it";

type Socket = WebSocketStream<TokioIo<Upgraded>>;

fn config(max_message: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(max_message))
        .max_frame_size(Some(max_message))
        .max_write_buffer_size(MAX_QUEUED_BYTES)
}

pub(crate) fn relay_config() -> WebSocketConfig {
    config(MAX_INPUT_BYTES.max(MAX_DEVTOOLS_BYTES))
}

pub(super) async fn viewer(
    State(state): State<Arc<NodeState>>,
    Path((project, kind)): Path<(String, ViewerKind)>,
    mut request: Request,
) -> Response {
    let accepted = match accept(&mut request, &HANDSHAKE, |ticket| {
        state
            .auth
            .redeem_workbench_ticket(ticket, &viewer_scope(&project, kind), Instant::now())
    }) {
        Ok(accepted) => accepted,
        Err(refusal) => return *refusal,
    };
    let supervisor = match state.projects.browsers().supervisor(&project) {
        Ok(supervisor) => supervisor,
        Err(error) => return ApiError::new(StatusCode::CONFLICT, error).into_response(),
    };
    let Some(slot) = state.sockets.slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_SOCKETS).into_response();
    };
    let policy = if let Some(policy) = &state.policy {
        let Some(admitted) = request.extensions().get::<PolicyAdmission>().cloned() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let listing = Arc::clone(&state);
        let id = project.clone();
        let directory =
            match tokio::task::spawn_blocking(move || listing.projects.project(&id)).await {
                Ok(Ok(project)) => project.root,
                Ok(Err(error)) => return error.into_response(),
                Err(error) => {
                    return ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error).into_response();
                }
            };
        Some(policy.channel(LinkService::Browser, &directory, admitted))
    } else {
        None
    };
    let closed = accepted.closed;
    tokio::spawn(async move {
        if let Ok(upgraded) = accepted.upgrading.await {
            let socket = WebSocketStream::from_raw_socket(
                TokioIo::new(upgraded),
                Role::Server,
                Some(config(MAX_INPUT_BYTES)),
            )
            .await;
            tokio::select! {
                _ = closed.cancelled() => (),
                _ = state.stop.cancelled() => (),
                _ = watch(socket, supervisor, kind, resources(&state.prefix, &project), state.projects.roots().cloned(), policy) => (),
            }
        }
        drop(slot);
    });
    accepted.response
}

/// Serves one viewer of `kind` until either side ends. A new kind is one more arm here and a
/// module beside `caudra_browser::viewer` that takes the same channels. A DOM viewer's copy loads
/// its resources under `resources`. Under `roots`, a page the viewer asks for that they do not
/// hold is refused.
async fn watch(
    socket: Socket,
    supervisor: Arc<Supervisor>,
    kind: ViewerKind,
    resources: String,
    roots: Option<Arc<Roots>>,
    policy: Option<ChannelPolicy>,
) {
    let (input, incoming) = mpsc::channel(INPUT_QUEUE);
    let (output, outgoing) = mpsc::unbounded_channel();
    let viewing = match kind {
        ViewerKind::Screencast => tokio::spawn(viewer::run(supervisor, incoming, output)),
        ViewerKind::Dom => tokio::spawn(dom::run(supervisor, incoming, output, resources)),
    };
    relay_viewer(socket, input, outgoing, roots, policy).await;
    let _ = viewing.await;
}

async fn relay_viewer<S: AsyncRead + AsyncWrite + Unpin>(
    socket: WebSocketStream<S>,
    input: mpsc::Sender<ClientMessage>,
    mut outgoing: mpsc::UnboundedReceiver<Outgoing>,
    roots: Option<Arc<Roots>>,
    policy: Option<ChannelPolicy>,
) {
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            biased;
            reason = async {
                match &policy {
                    Some(policy) => policy.revoked().await,
                    None => std::future::pending().await,
                }
            } => {
                let close = Message::Close(Some(CloseFrame { code: CloseCode::Policy, reason: reason.into() }));
                let _ = send(&mut sink, close, SEND_TIMEOUT).await;
                break;
            },
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<ClientMessage>(&text).map_err(|error| error.to_string()).and_then(|message| admitted(roots.as_deref(), message)) {
                    Ok(message) => if input.send(message).await.is_err() { break },
                    Err(message) => {
                        let refusal = ServerMessage::Error { message };
                        let Ok(text) = serde_json::to_string(&refusal) else { break };
                        if !send(&mut sink, Message::Text(text.into()), SEND_TIMEOUT).await { break }
                    }
                },
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            out = outgoing.recv() => {
                let message = match out {
                    Some(Outgoing::Text(text)) => Message::Text(text.into()),
                    Some(Outgoing::Frame(frame)) => Message::Binary(frame.into()),
                    None => break,
                };
                if !send(&mut sink, message, SEND_TIMEOUT).await { break }
            }
        }
    }
}

/// `message`, unless it opens a page `roots` do not hold.
fn admitted(roots: Option<&Roots>, message: ClientMessage) -> Result<ClientMessage, String> {
    let url = match &message {
        ClientMessage::Navigate { url } | ClientMessage::NewTab { url: Some(url) } => url,
        _ => return Ok(message),
    };
    match roots {
        Some(roots) if !roots.opens(url) => Err(format!("{url} {OUTSIDE_ROOTS}")),
        _ => Ok(message),
    }
}

/// The frontend's socket. Its frame has an opaque origin, so no Origin check applies: the
/// ticket in the path, minted with a device token for this tab, is the credential, and works
/// once.
pub(super) async fn devtools(
    State(state): State<Arc<NodeState>>,
    Path((project, tab, ticket)): Path<(String, String, String)>,
    request: Request,
) -> Response {
    let key = match handshake_key(request.headers()) {
        Ok(key) => derive_accept_key(key.as_bytes()),
        Err(refusal) => return refusal.into_response(),
    };
    let Some(closed) = state.auth.redeem_workbench_ticket(
        &ticket,
        &devtools_scope(&project, &tab),
        Instant::now(),
    ) else {
        return (StatusCode::UNAUTHORIZED, DEVTOOLS_TICKET_REFUSED).into_response();
    };
    let Some(browser) = state
        .projects
        .browsers()
        .running(&project)
        .and_then(|supervisor| supervisor.current())
    else {
        return ApiError::new(StatusCode::CONFLICT, NOT_RUNNING).into_response();
    };
    let Ok(accept) = HeaderValue::from_str(&key) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some(slot) = state.sockets.slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_SOCKETS).into_response();
    };
    let upgrading = hyper::upgrade::on(request);
    tokio::spawn(async move {
        if let Ok(upgraded) = upgrading.await {
            let socket = WebSocketStream::from_raw_socket(
                TokioIo::new(upgraded),
                Role::Server,
                Some(config(MAX_DEVTOOLS_BYTES)),
            )
            .await;
            tokio::select! {
                _ = closed.cancelled() => (),
                _ = state.stop.cancelled() => (),
                _ = relay(socket, browser, tab) => (),
            }
        }
        drop(slot);
    });
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static(WEBSOCKET));
    headers.insert(CONNECTION, HeaderValue::from_static(CONNECTION_UPGRADE));
    headers.insert(SEC_WEBSOCKET_ACCEPT, accept);
    response
}

async fn relay(socket: Socket, browser: Arc<Browser>, tab: String) {
    let (input, incoming) = mpsc::channel(INPUT_QUEUE);
    let (output, mut outgoing) = mpsc::unbounded_channel();
    let proxying = tokio::spawn(devtools::proxy(browser, tab, incoming, output));
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    if input.send(text.as_str().to_owned()).await.is_err() { break }
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            out = outgoing.recv() => match out {
                Some(text) => if !send(&mut sink, Message::Text(text.into()), SEND_TIMEOUT).await { break },
                None => break,
            }
        }
    }
    drop(input);
    if let Ok(Err(error)) = proxying.await {
        tracing::debug!(%error, "a DevTools socket ended");
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::slice;
    use std::sync::Arc;

    use caudra_browser::viewer::Outgoing;
    use caudra_config::LinkService;
    use caudra_storage::sessions::PermissionMode;
    use futures_util::StreamExt;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::duplex;
    use tokio::runtime::Builder;
    use tokio::sync::mpsc;
    use tokio::time::timeout;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::{Role, frame::coding::CloseCode};

    use super::{SEND_TIMEOUT, relay_viewer};
    use crate::link::{LiveNodePolicy, NodePolicy, POLICY_CHANGED, PolicyAdmission};
    use crate::roots::Roots;

    const INSIDE: &str = "inside";
    const ELSEWHERE: &str = "elsewhere";
    const STILL_OPEN: &str = "viewer is still connected";
    const SOCKET_BYTES: usize = 4096;

    enum Narrowing {
        Pause,
        Service,
        Directory,
    }

    #[test_case(Narrowing::Pause; "pause")]
    #[test_case(Narrowing::Service; "service_removed")]
    #[test_case(Narrowing::Directory; "directory_removed")]
    fn viewer_sockets_survive_widening_and_close_with_a_reason_when_their_authority_shrinks(
        narrowing: Narrowing,
    ) {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let temp = TempDir::new().unwrap();
                let root = temp.path().join(INSIDE);
                let elsewhere = temp.path().join(ELSEWHERE);
                fs::create_dir(&root).unwrap();
                fs::create_dir(&elsewhere).unwrap();
                let source = LiveNodePolicy::from(NodePolicy {
                    roots: Arc::new(Roots::new(slice::from_ref(&root)).unwrap()),
                    services: LinkService::ALL.into(),
                    max_permission_mode: PermissionMode::Auto,
                    allow_new_sessions: true,
                });
                let channel = source.channel(
                    LinkService::Browser,
                    &root,
                    PolicyAdmission(source.snapshot().revision),
                );
                let (server, client) = duplex(SOCKET_BYTES);
                let server = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
                let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
                let (input, _incoming) = mpsc::channel(1);
                let (output, outgoing) = mpsc::unbounded_channel();
                let serving =
                    tokio::spawn(relay_viewer(server, input, outgoing, None, Some(channel)));

                let mut policy = NodePolicy {
                    roots: Arc::new(Roots::new(&[temp.path().to_owned()]).unwrap()),
                    services: [LinkService::Browser].into(),
                    max_permission_mode: PermissionMode::Ask,
                    allow_new_sessions: false,
                };
                source
                    .update(policy.clone(), Some(temp.path().to_owned()), false)
                    .unwrap();
                output.send(Outgoing::Text(STILL_OPEN.to_owned())).unwrap();
                assert_eq!(
                    timeout(SEND_TIMEOUT, client.next())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap(),
                    Message::Text(STILL_OPEN.into())
                );

                match narrowing {
                    Narrowing::Pause => source.set_paused(true).unwrap(),
                    Narrowing::Service => {
                        policy.services.clear();
                        source.update(policy, None, false).unwrap();
                    }
                    Narrowing::Directory => {
                        policy.roots = Arc::new(Roots::new(&[elsewhere]).unwrap());
                        source.update(policy, None, false).unwrap();
                    }
                }
                let Message::Close(Some(closed)) = timeout(SEND_TIMEOUT, client.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
                else {
                    panic!("{POLICY_CHANGED}");
                };
                assert_eq!(closed.code, CloseCode::Policy);
                assert!(
                    closed.reason.starts_with(POLICY_CHANGED),
                    "{}",
                    closed.reason
                );
                timeout(SEND_TIMEOUT, serving).await.unwrap().unwrap();
            });
    }
}
