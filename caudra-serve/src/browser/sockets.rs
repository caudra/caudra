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
use futures_util::StreamExt;
use http::header::{CONNECTION, SEC_WEBSOCKET_ACCEPT, UPGRADE};
use http::{HeaderValue, StatusCode};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};

use super::dom::resources;
use super::{ApiError, NOT_RUNNING, devtools_scope, viewer_scope};
use crate::acp_socket::{
    CONNECTION_UPGRADE, Handshake, TOO_MANY_SOCKETS, WEBSOCKET, accept, handshake_key, send,
};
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
                _ = watch(socket, supervisor, kind, resources(&state.prefix, &project), state.projects.roots().cloned()) => (),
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
) {
    let (input, incoming) = mpsc::channel(INPUT_QUEUE);
    let (output, mut outgoing) = mpsc::unbounded_channel();
    let viewing = match kind {
        ViewerKind::Screencast => tokio::spawn(viewer::run(supervisor, incoming, output)),
        ViewerKind::Dom => tokio::spawn(dom::run(supervisor, incoming, output, resources)),
    };
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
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
    drop(input);
    let _ = viewing.await;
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
