//! `GET /api/acp?node=<id>`: the Agent Client Protocol over a WebSocket, one
//! text message per newline-delimited JSON frame, served by that node's ACP
//! host, for the server's own node on the smol side.

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{Query, Request, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_agent::mcp::McpServerSet;
use caudra_agent::session::live_media::Served;
use caudra_link::Acting;
use caudra_link::CloseCode as LinkCloseCode;
use caudra_storage::StateDir;
use caudra_storage::id::{ItemId, SessionId, SessionRef};
use caudra_storage::media::MediaHash;
use futures_lite::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use futures_util::future::BoxFuture;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use http::header::{SEC_WEBSOCKET_PROTOCOL, WWW_AUTHENTICATE};
use http::{HeaderMap, HeaderName, StatusCode};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncRead as SocketRead, AsyncWrite as SocketWrite};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::{self, MissedTickBehavior};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Error as SocketError, Message};
use tokio_util::sync::CancellationToken;

use crate::MobileSession;
use crate::access::{Action, Requester, Resource};
use crate::auth::{self, Auth, Principal, Ticket};
use crate::devices::DeviceId;
use crate::incognito::{IncognitoTurn, NO_INCOGNITO};
use crate::link::Selection;
use crate::node::{AcpClient, Node};
use crate::route::Route;
use crate::routes::{AppState, reach};
use crate::sessions::HostSessions;
use crate::websocket::{self, Socket, Upgrading};

pub(crate) const ACP_PATH: &str = "/api/acp";
pub(crate) const TICKET_PATH: &str = "/api/acp/ticket";
/// The query field that names the node a socket serves.
#[cfg(test)]
pub(crate) const NODE_FIELD: &str = "node";
/// The subprotocol a page asks for and the server answers with.
pub(crate) const ACP_PROTOCOL: &str = "caudra.acp";
/// The page offers its ticket as a second subprotocol, so the ticket rides in
/// no URL, history entry, or request line.
pub(crate) const TICKET_PROTOCOL_PREFIX: &str = "caudra.ticket.";
const PROTOCOL_SEPARATOR: char = ',';
const NO_ACP_PROTOCOL: &str = "Ask for the caudra.acp subprotocol\n";
const TICKET_REFUSED: &str = "Open the socket with a fresh ticket from POST /api/acp/ticket, offered as a caudra.ticket.<ticket> subprotocol\n";
pub(crate) const TOO_MANY_SOCKETS: &str = "Too many sockets are open; close a tab and try again\n";
const NO_TICKET: &str = "No secure random source\n";
const NO_NODE: &str = "Name the node to connect to, such as /api/acp?node=self\n";
pub(crate) const NOT_A_SESSION: &str = "The session to connect to is not a session id\n";
pub(crate) const BEARER_SCHEME: &str = "Bearer";
/// What one socket may hold, in pipe buffer each way and in frames queued for
/// the page, counted both one by one and in bytes. Beyond it, the host's own
/// queue holds what the page has not read, up to the budget at which the host
/// cuts the connection off.
const PIPE_BYTES: usize = 256 * 1024;
const QUEUED_FRAMES: usize = 64;
/// Ends each frame on the host's side, so a message must not hold one.
const FRAME_END: u8 = b'\n';
/// The largest message a page may send: a prompt with the largest image the
/// terminal UI attaches, 20 MiB and a third more once in base64, and its
/// text.
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
/// The longest line the host writes to a page. The host fits a longer
/// message into it: text goes in more chunks of the same message, a tool
/// card is shortened, an image becomes a notice, and an answer an error. A
/// line still longer closes the socket as too big.
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// The bytes the frames queued for a page, and the one being sent, hold at
/// most: two of the longest.
const QUEUED_BYTES: usize = 2 * MAX_FRAME_BYTES;
/// Upgraded sockets outlive the lifetime of an HTTP connection. A page that
/// is gone stops answering pings, and one that stops reading stalls a send.
const PING_INTERVAL: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// How long a closing socket waits for the page to answer its close frame,
/// well within the server's drain budget.
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
/// Far more than the tabs one person keeps open.
const MAX_SOCKETS: u32 = 64;
/// How long the sessions get to stop once the sockets closed. Past it, the
/// server exits with the sessions still running and its lock still held.
const STOP_DEADLINE: Duration = Duration::from_secs(10);
pub(crate) const SOCKET_LIMITS: SocketLimits = SocketLimits {
    max_sockets: MAX_SOCKETS,
    max_message_bytes: MAX_MESSAGE_BYTES,
    max_frame_bytes: MAX_FRAME_BYTES,
    queued_bytes: QUEUED_BYTES,
    ping_interval: PING_INTERVAL,
    idle_timeout: IDLE_TIMEOUT,
    send_timeout: IDLE_TIMEOUT,
    close_timeout: CLOSE_TIMEOUT,
    stop_deadline: STOP_DEADLINE,
};

pub type AcpInput = Box<dyn AsyncBufRead + Unpin + Send>;
pub type AcpOutput = Box<dyn AsyncWrite + Unpin + Send>;
pub type AcpStopError = Box<dyn Error + Send + Sync>;
type Outgoing = Result<Queued, CloseCode>;

/// A frame on its way to the page, holding its bytes of the queue's room
/// until it is sent.
struct Queued {
    frame: String,
    room: OwnedSemaphorePermit,
}

/// What serves ACP to the sockets: in `caudra serve`, its one shared host.
pub trait AcpConnector: HostSessions {
    fn session_hosts(
        &self,
        _request: Option<crate::HostRequest>,
    ) -> Result<serde_json::Value, String> {
        Err("This server does not manage session hosts".into())
    }

    fn interactive(
        &self,
        input: AcpInput,
        output: AcpOutput,
        max_line: usize,
        controller: Option<String>,
    ) -> Option<u64> {
        self.connect(input, output, max_line, controller)
    }

    /// Serves one more client: requests in on `input`, frames out on
    /// `output`, each a line of at most `max_line` bytes, held by the
    /// `controller` the hub names, when it names one. Either stream ending
    /// detaches the client. The number the host gave the client, which
    /// [`HostSessions::close_unclaimed`] takes; `None` from a host that
    /// numbers none, or once it stopped.
    fn connect(
        &self,
        input: AcpInput,
        output: AcpOutput,
        max_line: usize,
        controller: Option<String>,
    ) -> Option<u64>;

    fn mobile_session(&self, _session: SessionId) -> BoxFuture<'static, Option<MobileSession>> {
        Box::pin(async { None })
    }

    /// Runs on a blocking worker, only when this process has no mobile session.
    fn held_mobile(&self, _session: SessionId, _request: Value) -> Option<Value> {
        None
    }

    /// Live publishers in independent local processes. An empty list still
    /// warrants a fresh database read after their queued saves.
    fn held_media(
        &self,
        _hash: &MediaHash,
        _served: Served,
        _shown_in: Option<SessionId>,
    ) -> Option<Vec<SessionId>> {
        None
    }

    /// The MCP servers the running sessions hold, each set once with the
    /// sessions that share it. A host that runs no session holds none.
    fn mcp_servers(&self) -> BoxFuture<'static, Vec<McpServerSet>> {
        Box::pin(async { Vec::new() })
    }

    fn recorded_edit_counts(
        &self,
        _storage: &StateDir,
        _session: SessionId,
        _head: ItemId,
    ) -> Option<(usize, usize, usize)> {
        None
    }

    /// Stops every session, blocking until they have. The server calls it
    /// once its sockets have closed and lets go of its claim only once it
    /// returned `Ok` in time, so no server that starts next finds sessions
    /// still running.
    fn shutdown(&self) -> Result<(), AcpStopError>;

    fn runs_incognito(&self) -> bool {
        false
    }

    fn incognito(&self, _turn: IncognitoTurn) -> Result<(), String> {
        Err(NO_INCOGNITO.to_owned())
    }

    /// Joins the running `session` for a native client the hub names
    /// `controller`, answering what serves the client's channel once the
    /// host admitted it, or why it refused. A `read_only` client only
    /// observes the session. `None` from a host that serves no native client.
    fn join_native(
        &self,
        _session: SessionId,
        _controller: String,
        _read_only: bool,
    ) -> Option<NativeJoin> {
        None
    }

    /// Serves the hub's agent host as [`Self::connect`] serves a client,
    /// held by `controller`: the one client that may open a persistent
    /// agent's conversation. `None` from a host that opens no agent, or once
    /// it stopped.
    fn connect_agent(
        &self,
        _input: AcpInput,
        _output: AcpOutput,
        _max_line: usize,
        _controller: String,
    ) -> Option<u64> {
        None
    }
}

/// Serves one native channel, its frames in on the input and out on the
/// output, until either ends.
pub type NativeServing = Box<dyn FnOnce(AcpInput, AcpOutput) -> BoxFuture<'static, ()> + Send>;
/// A host's join of a session for a native client: what serves the client,
/// or why the host refused it.
pub type NativeJoin = BoxFuture<'static, Result<NativeServing, String>>;

/// How many sockets may be open, how large a message each may take and
/// send, how much each queues, how long each waits for its page, and how
/// long the sessions behind them get to stop.
pub(crate) struct SocketLimits {
    pub max_sockets: u32,
    pub max_message_bytes: usize,
    pub max_frame_bytes: usize,
    /// At least `max_frame_bytes`, or the longest frame never goes out.
    pub queued_bytes: usize,
    pub ping_interval: Duration,
    /// How long a page may send nothing, not even a pong.
    pub idle_timeout: Duration,
    /// How long a page may leave a frame unread.
    pub send_timeout: Duration,
    pub close_timeout: Duration,
    pub stop_deadline: Duration,
}

/// The open sockets, which the server's stop waits for. Each closes once the
/// server stops or its device is signed out.
pub(crate) struct Sockets {
    limits: Arc<SocketLimits>,
    slots: Arc<Semaphore>,
    /// How many ACP sockets each device holds open.
    by_device: Arc<Mutex<HashMap<DeviceId, usize>>>,
}

/// One ACP socket a device holds open, counted until it drops.
pub(crate) struct DeviceSocket {
    by_device: Arc<Mutex<HashMap<DeviceId, usize>>>,
    device: DeviceId,
}

impl Drop for DeviceSocket {
    fn drop(&mut self) {
        let mut by_device = self
            .by_device
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(open) = by_device.get_mut(&self.device) {
            *open -= 1;
            if *open == 0 {
                by_device.remove(&self.device);
            }
        }
    }
}

impl Sockets {
    pub(crate) fn new(limits: SocketLimits) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(limits.max_sockets as usize)),
            limits: Arc::new(limits),
            by_device: Arc::default(),
        }
    }

    /// Counts an ACP socket `holder` opens while the guard lives, when the
    /// holder is a device.
    pub(crate) fn held_by(&self, holder: Option<&Principal>) -> Option<DeviceSocket> {
        let Some(Principal::Device(device)) = holder else {
            return None;
        };
        *self.devices().entry(device.clone()).or_default() += 1;
        Some(DeviceSocket {
            by_device: Arc::clone(&self.by_device),
            device: device.clone(),
        })
    }

    /// Whether `device` holds an ACP socket open now.
    pub(crate) fn device_open(&self, device: &DeviceId) -> bool {
        self.devices().contains_key(device)
    }

    fn devices(&self) -> MutexGuard<'_, HashMap<DeviceId, usize>> {
        self.by_device
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A socket's share of the limit, while one is free.
    pub(crate) fn slot(&self) -> Option<OwnedSemaphorePermit> {
        let slot = Arc::clone(&self.slots).try_acquire_owned().ok();
        if slot.is_none() {
            tracing::warn!(
                max = self.limits.max_sockets,
                "refused a socket beyond the limit"
            );
        }
        slot
    }

    pub(crate) fn limits(&self) -> Arc<SocketLimits> {
        Arc::clone(&self.limits)
    }

    /// Waits until the last socket has closed.
    pub(crate) async fn drain(&self) {
        let _all_free = self.slots.acquire_many(self.limits.max_sockets).await;
    }
}

#[derive(Serialize)]
pub(crate) struct TicketReply {
    pub ticket: Ticket,
}

pub(crate) async fn ticket(
    State(state): State<Arc<AppState>>,
    Extension(holder): Extension<Principal>,
) -> Response {
    match state.auth.mint_ticket(holder, Instant::now()) {
        Ok(ticket) => Json(TicketReply { ticket }).into_response(),
        Err(error) => {
            tracing::error!(%error, "no socket ticket");
            (StatusCode::INTERNAL_SERVER_ERROR, NO_TICKET).into_response()
        }
    }
}

/// What a socket route asks of its opening handshake: the subprotocol the
/// page asks for, and what a page hears that asks for another one or offers
/// no fresh ticket.
pub(crate) struct Handshake {
    pub protocol: &'static str,
    pub no_protocol: &'static str,
    pub ticket_refused: &'static str,
}

const ACP_HANDSHAKE: Handshake = Handshake {
    protocol: ACP_PROTOCOL,
    no_protocol: NO_ACP_PROTOCOL,
    ticket_refused: TICKET_REFUSED,
};

/// A handshake a socket route took: the upgrade to serve once it lands, the
/// answer that switches protocols, and what closes the socket: the server's
/// stop, or its device's sign-out.
pub(crate) struct Accepted {
    pub upgrading: Upgrading,
    pub response: Response,
    pub closed: CancellationToken,
}

/// Upgrades a request for a known node that carries a fresh ticket, then
/// serves that node's ACP on it.
pub(crate) async fn upgrade(
    State(state): State<Arc<AppState>>,
    Query(target): Query<Selection>,
    mut request: Request,
) -> Response {
    let Some(node) = &target.node else {
        return (StatusCode::BAD_REQUEST, NO_NODE).into_response();
    };
    let session = match target.session.as_deref().map(str::parse::<SessionRef>) {
        None => None,
        Some(Ok(session)) => Some(session.id()),
        Some(Err(_)) => return (StatusCode::BAD_REQUEST, NOT_A_SESSION).into_response(),
    };
    let Some(holder) = offered_ticket(request.headers())
        .and_then(|ticket| state.auth.ticket_holder(ticket, Instant::now()))
    else {
        let refused = accept(&mut request, &ACP_HANDSHAKE, |_| None).err();
        return refused.map_or_else(auth::unauthorized, |refusal| *refusal);
    };
    let requester = Some(Requester::of(&holder));
    let node = match reach(
        &state.nodes,
        node,
        &target,
        requester,
        Resource::Acp,
        Action::Change,
    )
    .await
    {
        Ok(node) => node,
        Err(refusal) => return *refusal,
    };
    let accepted = match accept(&mut request, &ACP_HANDSHAKE, |ticket| {
        state.auth.redeem_ticket(ticket, Instant::now())
    }) {
        Ok(accepted) => accepted,
        Err(refusal) => return *refusal,
    };
    let sockets = &state.sockets;
    let Some(slot) = sockets.slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_SOCKETS).into_response();
    };
    let device_socket = sockets.held_by(Some(&holder));
    let open_route =
        Route::of(&request).and_then(|route| state.auth.devices().routes().open(&holder, route));
    let on_behalf_of = holder.acting();
    let controller = state.auth.attribution(&holder);
    let limits = sockets.limits();
    let closed = accepted.closed;
    tokio::spawn(async move {
        match accepted.upgrading.opened().await {
            Ok(socket) => {
                serve(
                    socket,
                    node.as_ref(),
                    controller,
                    on_behalf_of,
                    session,
                    &limits,
                    closed,
                )
                .await;
            }
            Err(error) => tracing::debug!(%error, "a socket upgrade did not finish"),
        }
        drop(device_socket);
        drop(open_route);
        drop(slot);
    });
    accepted.response
}

/// Takes a WebSocket opening handshake, from a page the Origin check admitted,
/// that asks for `handshake`'s subprotocol and offers a ticket `redeem`
/// spends. Every check that refuses before the ticket leaves it unspent.
pub(crate) fn accept(
    request: &mut Request,
    handshake: &Handshake,
    redeem: impl FnOnce(&str) -> Option<CancellationToken>,
) -> Result<Accepted, Box<Response>> {
    accept_closing(request, handshake, |headers| {
        offered_ticket(headers).and_then(redeem)
    })
}

/// [`accept`] for a socket the hub opens for `holder`, whose ticket the hub
/// spent: it ends once `holder` is signed out.
pub(crate) fn accept_held(
    request: &mut Request,
    handshake: &Handshake,
    auth: &Auth,
    holder: &Principal,
) -> Result<Accepted, Box<Response>> {
    accept_closing(request, handshake, |_| auth.closer(holder))
}

fn accept_closing(
    request: &mut Request,
    handshake: &Handshake,
    closer: impl FnOnce(&HeaderMap) -> Option<CancellationToken>,
) -> Result<Accepted, Box<Response>> {
    let opening =
        websocket::opening(request).map_err(|refusal| Box::new(refusal.into_response()))?;
    let headers = request.headers();
    if !offered_protocols(headers).any(|protocol| protocol == handshake.protocol) {
        return Err(Box::new(
            (StatusCode::BAD_REQUEST, handshake.no_protocol).into_response(),
        ));
    }
    let Some(closed) = closer(headers) else {
        tracing::debug!("refused a socket without a fresh ticket");
        return Err(Box::new(
            (
                StatusCode::UNAUTHORIZED,
                [(WWW_AUTHENTICATE, BEARER_SCHEME)],
                handshake.ticket_refused,
            )
                .into_response(),
        ));
    };
    let (response, upgrading) = opening.accept(request, Some(handshake.protocol));
    Ok(Accepted {
        upgrading,
        response,
        closed,
    })
}

/// The one value of a field the request sends once.
pub(crate) fn single(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn offered_protocols(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(PROTOCOL_SEPARATOR))
        .map(str::trim)
}

pub(crate) fn offered_ticket(headers: &HeaderMap) -> Option<&str> {
    offered_protocols(headers).find_map(|protocol| protocol.strip_prefix(TICKET_PROTOCOL_PREFIX))
}

async fn serve(
    socket: Socket,
    node: &dyn Node,
    controller: String,
    on_behalf_of: Option<Acting>,
    session: Option<SessionId>,
    limits: &SocketLimits,
    stop: CancellationToken,
) {
    let socket = WebSocketStream::from_raw_socket(socket, Role::Server, Some(config(limits))).await;
    bridge(
        socket,
        node,
        controller,
        on_behalf_of,
        session,
        limits,
        stop,
    )
    .await;
}

/// The write buffer holds one frame past what the socket writes out at once,
/// so pongs to a page that pings and never reads stop piling up in it.
fn config(limits: &SocketLimits) -> WebSocketConfig {
    let config = WebSocketConfig::default();
    let max_write_buffer = config.write_buffer_size + limits.max_frame_bytes;
    config
        .max_message_size(Some(limits.max_message_bytes))
        .max_frame_size(Some(limits.max_message_bytes))
        .max_write_buffer_size(max_write_buffer)
}

/// Bridges the socket to the host through two pipes: each text message in
/// becomes one line of the host's input, and each line of its output, of
/// which one write may carry several, becomes one text message out. Input
/// and output run apart, so frames keep going out while the host is slow to
/// take input, and either side ending ends both. A socket whose node's link
/// ended closes with the code the link ended with. A `session` the socket
/// named is the one session the host lets it reach.
async fn bridge<S: SocketRead + SocketWrite + Unpin>(
    socket: WebSocketStream<S>,
    node: &dyn Node,
    controller: String,
    on_behalf_of: Option<Acting>,
    session: Option<SessionId>,
    limits: &SocketLimits,
    stop: CancellationToken,
) {
    let (input_reader, mut input) = piper::pipe(PIPE_BYTES);
    let (output, output_writer) = piper::pipe(PIPE_BYTES);
    let link_ended = node.connect_acp(AcpClient {
        input: Box::new(BufReader::new(input_reader)),
        output: Box::new(output_writer),
        max_line: limits.max_frame_bytes,
        controller,
        on_behalf_of,
        session,
    });
    let (queue, mut frames) = mpsc::channel(QUEUED_FRAMES);
    let room = Arc::new(Semaphore::new(limits.queued_bytes));
    let pump = tokio::spawn(split_frames(output, queue, room, limits.max_frame_bytes));

    let (mut sink, mut stream) = socket.split();
    let ended = stop.child_token();
    let (sent, heard) = tokio::join!(
        async {
            let close = send_frames(&mut sink, &mut frames, limits, &ended).await;
            ended.cancel();
            close
        },
        async {
            let close = take_messages(&mut stream, &mut input, limits, &ended).await;
            ended.cancel();
            close
        },
    );
    pump.abort();
    drop(input);
    let link_code = link_ended
        .and_then(|mut ended| ended.try_recv().ok())
        .filter(|code| *code != LinkCloseCode::Normal);
    let close = if stop.is_cancelled() {
        Some(CloseCode::Away)
    } else if let Some(code) = &link_code {
        Some(CloseCode::from(code.websocket_code()))
    } else {
        sent.or(heard)
    };
    let Ok(mut socket) = sink.reunite(stream) else {
        return;
    };
    match close {
        Some(code) => {
            let reason = link_code
                .as_ref()
                .map_or("", LinkCloseCode::websocket_reason);
            let _ = time::timeout(
                limits.close_timeout,
                close_with_reason(&mut socket, code, reason),
            )
            .await;
        }
        None => {
            let flushed = time::timeout(limits.close_timeout, socket.flush());
            let _ = unless_stopped(&stop, flushed).await;
        }
    }
}

/// What ends the socket on the server's side, or `None` once a send failed
/// or the page's side ended.
async fn send_frames<K: Sink<Message, Error = SocketError> + Unpin>(
    sink: &mut K,
    frames: &mut mpsc::Receiver<Outgoing>,
    limits: &SocketLimits,
    ended: &CancellationToken,
) -> Option<CloseCode> {
    let mut ping = time::interval_at(
        time::Instant::now() + limits.ping_interval,
        limits.ping_interval,
    );
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let (message, _room) = tokio::select! {
            biased;
            () = ended.cancelled() => return None,
            _ = ping.tick() => (Message::Ping(Bytes::new()), None),
            frame = frames.recv() => match frame {
                Some(Ok(Queued { frame, room })) => (Message::text(frame), Some(room)),
                Some(Err(code)) => return Some(code),
                None => return Some(CloseCode::Away),
            },
        };
        let sent = send(sink, message, limits.send_timeout);
        if !unless_stopped(ended, sent).await.unwrap_or(false) {
            return None;
        }
    }
}

/// What ends the socket on the page's side, or `None` once it closed or the
/// server's side ended.
async fn take_messages<R: Stream<Item = Result<Message, SocketError>> + Unpin>(
    stream: &mut R,
    input: &mut piper::Writer,
    limits: &SocketLimits,
    ended: &CancellationToken,
) -> Option<CloseCode> {
    loop {
        let message = tokio::select! {
            biased;
            () = ended.cancelled() => return None,
            message = time::timeout(limits.idle_timeout, stream.next()) => message,
        };
        match message {
            Err(_) => {
                tracing::debug!(timeout = ?limits.idle_timeout, "closed a socket that went quiet");
                return Some(CloseCode::Away);
            }
            Ok(None | Some(Ok(Message::Close(_)))) => return None,
            Ok(Some(Ok(Message::Text(text)))) => {
                if text.as_bytes().contains(&FRAME_END) {
                    tracing::debug!("closed a socket that sent two frames in one message");
                    return Some(CloseCode::Invalid);
                }
                let forwarded = time::timeout(limits.send_timeout, forward(input, text.as_bytes()));
                match unless_stopped(ended, forwarded).await {
                    None => return None,
                    Some(Err(_)) => {
                        tracing::debug!(timeout = ?limits.send_timeout, "closed a socket whose host stopped taking input");
                        return Some(CloseCode::Away);
                    }
                    Some(Ok(Err(_))) => return Some(CloseCode::Away),
                    Some(Ok(Ok(()))) => {}
                }
            }
            Ok(Some(Ok(Message::Binary(_)))) => return Some(CloseCode::Unsupported),
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(error))) => {
                tracing::debug!(%error, "socket failed");
                return refusal_code(&error);
            }
        }
    }
}

/// Runs `work` until `stop`, which wins whenever both are ready, so nothing
/// a stopped socket holds gets through.
pub(crate) async fn unless_stopped<T>(
    stop: &CancellationToken,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = stop.cancelled() => None,
        done = work => Some(done),
    }
}

/// What to tell a page whose message the socket could not take.
pub(crate) fn refusal_code(error: &SocketError) -> Option<CloseCode> {
    match error {
        SocketError::Capacity(_) => Some(CloseCode::Size),
        SocketError::Utf8(_) => Some(CloseCode::Invalid),
        SocketError::Protocol(_) => Some(CloseCode::Protocol),
        _ => None,
    }
}

/// Sends a close frame, then waits for the page's own close, or for it to
/// hang up, before the caller drops the connection.
pub(crate) async fn close_with<S: SocketRead + SocketWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    code: CloseCode,
) {
    close_with_reason(socket, code, "").await;
}

pub(crate) async fn close_with_reason<S: SocketRead + SocketWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    code: CloseCode,
    reason: &'static str,
) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    if socket.close(Some(frame)).await.is_err() {
        return;
    }
    while let Some(Ok(message)) = socket.next().await {
        if message.is_close() {
            return;
        }
    }
}

async fn forward(input: &mut piper::Writer, message: &[u8]) -> std::io::Result<()> {
    input.write_all(message).await?;
    input.write_all(&[FRAME_END]).await
}

/// A send the page does not take within `timeout` ends the socket.
pub(crate) async fn send<K: Sink<Message, Error = SocketError> + Unpin>(
    socket: &mut K,
    message: Message,
    timeout: Duration,
) -> bool {
    match time::timeout(timeout, socket.send(message)).await {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            tracing::debug!(%error, "socket send failed");
            false
        }
        Err(_) => {
            tracing::debug!(?timeout, "closed a socket that stopped reading");
            false
        }
    }
}

/// Sends each line of the host's output as a frame once `room` has its
/// bytes, and a line longer than `max_frame_bytes` as the code that closes
/// the socket. Between lines it keeps room for what the pipe holds, not for
/// the longest line so far.
async fn split_frames(
    output: impl AsyncRead + Unpin,
    frames: mpsc::Sender<Outgoing>,
    room: Arc<Semaphore>,
    max_frame_bytes: usize,
) {
    let mut output = BufReader::new(output);
    let longest_line = u64::try_from(max_frame_bytes).map_or(u64::MAX, |bytes| bytes + 1);
    let mut line = Vec::new();
    loop {
        line.clear();
        line.shrink_to(PIPE_BYTES);
        let mut bounded = (&mut output).take(longest_line);
        match bounded.read_until(FRAME_END, &mut line).await {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "the ACP host's output failed");
                return;
            }
        }
        if line.last() == Some(&FRAME_END) {
            line.pop();
        }
        if line.len() > max_frame_bytes {
            tracing::warn!(
                max_frame_bytes,
                "the ACP host wrote a frame longer than a socket sends"
            );
            let _ = frames.send(Err(CloseCode::Size)).await;
            return;
        }
        if line.is_empty() {
            continue;
        }
        let Ok(bytes) = u32::try_from(line.len()) else {
            return;
        };
        let Ok(room) = Arc::clone(&room).acquire_many_owned(bytes).await else {
            return;
        };
        let Ok(frame) = String::from_utf8(line.clone()) else {
            tracing::warn!("the ACP host wrote a frame that is not UTF-8");
            return;
        };
        if frames.send(Ok(Queued { frame, room })).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{self, BufRead, Write};
    use std::iter;
    use std::net;
    use std::path::Path;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::sync::mpsc::Receiver;
    use std::task::{Context, Poll};
    use std::thread;

    use caudra_storage::sessions::OpenSession;
    use futures_lite::future;
    use futures_util::FutureExt;
    use futures_util::future::BoxFuture;
    use http::Method;
    use http::header::ORIGIN;
    use serde_json::Value;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt as _, DuplexStream, duplex};
    use tokio::net::TcpStream;
    use tokio::runtime::{Builder, Runtime};
    use tokio::sync::{oneshot, watch};
    use tokio::task::JoinHandle;
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;
    use crate::auth::{FOREIGN_ORIGIN, LOCALHOST};
    use crate::instance::HTTP_SCHEME;
    use crate::routes::{INFO_PATH, UNKNOWN_NODE};
    use crate::test_server::{
        Echo, TestServer, echo, own_acp_path, pongs_buffered_for_a_ping_flood, reads_watched,
    };
    use crate::{HostClaim, IdleClose, Limits, SERVE_LIMITS};

    const FRAME: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
    const UNLINKED_NODE: &str = "elsewhere";
    const TICKET_FIELD: &str = "ticket";
    const WRONG_TICKET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    /// Sixteen bytes, base64url.
    const DEVICE_ID: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const DETACH_TIMEOUT: Duration = Duration::from_secs(10);
    const SHORT_LIFETIME: Duration = Duration::from_millis(200);
    const HELD_FOR: Duration = Duration::from_secs(3600);
    const TWO_SLOTS: u32 = 2;
    const OK_STATUS_LINE: &str = "HTTP/1.1 200 OK";
    const ADDR_PLACEHOLDER: &str = "{addr}";
    const VERSION_FIELD: &str = "sec-websocket-version: 13\r\n";
    /// The sample key of RFC 6455.
    const KEY_FIELD: &str = "sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    const BAD_REQUEST_LINE: &str = "HTTP/1.1 400";
    const UPGRADE_REQUIRED_LINE: &str = "HTTP/1.1 426";
    const HUNG_UP_EARLY: &str = "the server hung up before the page answered its close";
    const SMALL_MESSAGE_BYTES: usize = 1024;
    const SMALL_QUEUED_BYTES: usize = 2 * SMALL_MESSAGE_BYTES;
    const QUEUED_PAST_ROOM: &str = "frames queued past their room";
    /// What the in-memory pipe between page and server holds each way.
    const PIPE_BETWEEN_BYTES: usize = 1024;
    /// More than that pipe holds, so a page that reads nothing stalls the
    /// send of its echo.
    const STALLING_BYTES: usize = 4 * PIPE_BETWEEN_BYTES;
    const ONE_SOCKET: u32 = 1;
    const TICK: Duration = Duration::from_millis(20);
    const QUIET: Duration = Duration::from_millis(300);
    const SHORT_LENGTH_MASK: u8 = 0x7f;
    const OPCODE_MASK: u8 = 0x0f;
    const CLOSE_OPCODE: u8 = 0x8;
    const BATCH_WITH_PARTIAL_LINE: &[u8] = b"one\ntwo\nthr";
    const REST_OF_LINE: &[u8] = b"ee\n";
    const SPLIT_FRAMES: [&str; 3] = ["one", "two", "three"];
    /// Far less than the send and idle timeouts, which would close a socket
    /// that the sign-out left open.
    const SIGNED_OUT_WITHIN: Duration = Duration::from_secs(5);
    const SOCKET_OUTLIVED_SIGN_OUT: &str = "a socket outlived its device's sign-out";
    /// More than the pipe to the host holds.
    const PIPE_FILLING_MESSAGES: usize = 5;
    const PIPE_FILLING_BYTES: usize = PIPE_BYTES / 4;
    const STILL_READING: &str = "the server read past input the host never took";
    /// More than the loopback buffers between server and page hold.
    const OUTGROWING_BYTES: usize = 8 * 1024 * 1024;
    /// A flood of small frames, which the frame queue counts one by one,
    /// four times what the pipes to and from the host hold.
    const FLOOD_MESSAGE_BYTES: usize = 1024;
    const FLOOD_MESSAGES: usize = 4 * PIPE_BYTES / FLOOD_MESSAGE_BYTES;
    /// Holds the whole flood and every echo of it.
    const FLOOD_PIPE_BYTES: usize = 16 * 1024 * 1024;
    const FLOOD_STALLED: &str = "the socket stopped sending while its page flooded it";
    const FLUSH_OUTLIVED_STOP: &str = "a socket's last flush outlived the server's stop";
    const HOST_PINNED_SOCKET: &str = "a host that took no input kept its socket open";
    const UNBOUNDED_PONGS: &str = "the server buffered pongs past its write buffer cap";
    const LINK_LOST_CODE: u16 = 4001;
    const REVOKED_CODE: u16 = 4003;
    const VERSION_SKEW_CODE: u16 = 4006;

    type Client = WebSocketStream<TcpStream>;

    enum Offer {
        Nothing,
        WrongTicket,
        UsedTicket,
    }

    struct Rig {
        server: TestServer,
        runtime: Runtime,
    }

    impl Rig {
        fn start(limits: Limits, socket_limits: SocketLimits, acp: Arc<dyn AcpConnector>) -> Self {
            Self {
                server: TestServer::start_serving(limits, socket_limits, acp),
                runtime: Builder::new_current_thread().enable_all().build().unwrap(),
            }
        }

        fn ticket(&self) -> String {
            self.ticket_for(self.server.server.secret().expose())
        }

        fn ticket_for(&self, credential: &str) -> String {
            let reply = self.server.send(Method::POST, TICKET_PATH, |request| {
                request.bearer_auth(credential)
            });
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            body[TICKET_FIELD].as_str().unwrap().to_owned()
        }

        /// A socket a signed-in browser opened, and its device's id.
        fn open_as_device(&self) -> (Client, String) {
            let token = self.server.device_token();
            let protocols = format!(
                "{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
                self.ticket_for(&token)
            );
            let (client, _) = self.open(&protocols).unwrap();
            (client, self.server.device_id(&token))
        }

        fn open(&self, protocols: &str) -> Result<(Client, Response<()>), Box<SocketError>> {
            let origin = format!("{HTTP_SCHEME}{}", self.server.server.url().addr());
            self.open_from(&own_acp_path(), Some(&origin), protocols)
        }

        fn open_from(
            &self,
            path: &str,
            origin: Option<&str>,
            protocols: &str,
        ) -> Result<(Client, Response<()>), Box<SocketError>> {
            let addr = self.server.server.url().addr();
            let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
            let headers = request.headers_mut();
            headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
            if let Some(origin) = origin {
                headers.insert(ORIGIN, origin.parse().unwrap());
            }
            self.runtime.block_on(async {
                let stream = TcpStream::connect(addr).await.unwrap();
                client_async(request, stream)
                    .await
                    .map(|(client, response)| (client, response.map(drop)))
                    .map_err(Box::new)
            })
        }

        fn open_with_ticket(&self) -> Client {
            let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}", self.ticket());
            let (client, response) = self.open(&protocols).unwrap();
            assert_eq!(response.headers()[SEC_WEBSOCKET_PROTOCOL], ACP_PROTOCOL);
            client
        }

        fn round_trip(&self, client: &mut Client) {
            self.runtime.block_on(async {
                client.send(Message::text(FRAME)).await.unwrap();
                for _ in 0..2 {
                    let message = client.next().await.unwrap().unwrap();
                    assert_eq!(message, Message::text(FRAME));
                }
            });
        }
    }

    /// The code of the close frame the server sends, or `None` when it hangs
    /// up without one or sends none in time.
    fn close_code(runtime: &Runtime, client: &mut Client) -> Option<CloseCode> {
        runtime.block_on(async {
            time::timeout(DETACH_TIMEOUT, async {
                while let Some(message) = client.next().await {
                    if let Ok(Message::Close(frame)) = message {
                        return frame.map(|frame| frame.code);
                    }
                }
                None
            })
            .await
            .ok()
            .flatten()
        })
    }

    /// Reads the server's frames off the wire, as a page that never answers
    /// a ping would, up to its close frame, and returns that frame's code.
    async fn raw_close_code<S: SocketRead + Unpin>(stream: &mut S) -> u16 {
        loop {
            let mut head = [0; 2];
            stream.read_exact(&mut head).await.unwrap();
            let mut payload = vec![0; usize::from(head[1] & SHORT_LENGTH_MASK)];
            stream.read_exact(&mut payload).await.unwrap();
            if head[0] & OPCODE_MASK == CLOSE_OPCODE {
                return u16::from_be_bytes([payload[0], payload[1]]);
            }
        }
    }

    /// The page's side of a socket bridged to an echo host over an in-memory
    /// pipe, with no kernel buffer between, so a page that reads nothing
    /// stalls the server once the pipe is full.
    fn bridged(limits: SocketLimits) -> (Runtime, WebSocketStream<DuplexStream>, Receiver<()>) {
        let (echo, detaches) = Echo::new();
        let bridged = bridged_with(echo, limits, PIPE_BETWEEN_BYTES, Vec::new());
        (bridged.runtime, bridged.page, detaches)
    }

    struct Bridged {
        runtime: Runtime,
        page: WebSocketStream<DuplexStream>,
        stop: CancellationToken,
        served: JoinHandle<()>,
        server_waits: watch::Receiver<Option<usize>>,
    }

    /// Like `bridged`, to `host`, with `pipe_bytes` each way between page and
    /// server, and with `sent_first` already sent once the server starts
    /// reading.
    fn bridged_with(
        host: Arc<dyn AcpConnector>,
        limits: SocketLimits,
        pipe_bytes: usize,
        sent_first: Vec<Message>,
    ) -> Bridged {
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let (page, server) = duplex(pipe_bytes);
        let (server, server_waits) = reads_watched(server);
        let (page, served) = runtime.block_on(async move {
            let mut page = WebSocketStream::from_raw_socket(page, Role::Client, None).await;
            for message in sent_first {
                page.send(message).await.unwrap();
            }
            let served = tokio::spawn(async move {
                let socket =
                    WebSocketStream::from_raw_socket(server, Role::Server, Some(config(&limits)))
                        .await;
                bridge(
                    socket,
                    &AcpOnly(host),
                    String::new(),
                    None,
                    None,
                    &limits,
                    stopped,
                )
                .await;
            });
            (page, served)
        });
        Bridged {
            runtime,
            page,
            stop,
            served,
            server_waits,
        }
    }

    /// A node that serves `0`'s ACP and no HTTP.
    struct AcpOnly(Arc<dyn AcpConnector>);

    impl Node for AcpOnly {
        fn connect_acp(&self, client: AcpClient) -> Option<oneshot::Receiver<LinkCloseCode>> {
            self.0.connect(
                client.input,
                client.output,
                client.max_line,
                Some(client.controller),
            );
            None
        }

        fn http(&self, _: Request) -> BoxFuture<'static, Response> {
            future::ready(StatusCode::NOT_FOUND.into_response()).boxed()
        }
    }

    /// Stands in for a host that takes each client and never reads its input.
    #[derive(Default)]
    struct Deaf(Mutex<Vec<(AcpInput, AcpOutput, usize)>>);

    impl HostSessions for Deaf {
        fn open_sessions(&self) -> Option<Vec<OpenSession>> {
            Some(Vec::new())
        }

        fn claim(&self, _: &Path) -> Option<HostClaim> {
            Some(HostClaim::new(|_, _| IdleClose::Closed))
        }
    }

    impl AcpConnector for Deaf {
        fn connect(
            &self,
            input: AcpInput,
            output: AcpOutput,
            max_line: usize,
            _: Option<String>,
        ) -> Option<u64> {
            self.0.lock().unwrap().push((input, output, max_line));
            None
        }

        fn shutdown(&self) -> Result<(), AcpStopError> {
            Ok(())
        }
    }

    /// Hands the host's output out a chunk per read, as its writes came.
    struct Chunks(VecDeque<&'static [u8]>);

    impl AsyncRead for Chunks {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _context: &mut Context<'_>,
            buffer: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            let chunk = self.0.pop_front().unwrap_or_default();
            buffer[..chunk.len()].copy_from_slice(chunk);
            Poll::Ready(Ok(chunk.len()))
        }
    }

    fn echo_rig(limits: Limits) -> (Rig, Receiver<()>) {
        echo_rig_with(limits, SOCKET_LIMITS)
    }

    fn echo_rig_with(limits: Limits, socket_limits: SocketLimits) -> (Rig, Receiver<()>) {
        let (echo, detaches) = Echo::new();
        (Rig::start(limits, socket_limits, echo), detaches)
    }

    /// Sends an opening handshake with `fields` as written, after the ones
    /// every handshake needs, and returns the answer's status line, fields,
    /// and body.
    fn raw_handshake(rig: &Rig, protocols: &str, fields: &str) -> String {
        let addr = rig.server.server.url().addr();
        let mut stream = net::TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(DETACH_TIMEOUT)).unwrap();
        let request = format!(
            "GET {} HTTP/1.1\r\nhost: {addr}\r\norigin: {HTTP_SCHEME}{addr}\r\nconnection: Upgrade, close\r\nupgrade: websocket\r\nsec-websocket-protocol: {protocols}\r\n{fields}\r\n",
            own_acp_path()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        io::Read::read_to_string(&mut stream, &mut answer).unwrap();
        answer
    }

    /// The host serves a browser's socket as held by the device it signed
    /// in as, by the name its Devices panel shows.
    #[test]
    fn a_socket_reaches_its_host_held_by_the_device_that_opened_it() {
        let (echo, _) = Echo::new();
        let rig = Rig::start(SERVE_LIMITS, SOCKET_LIMITS, echo.clone());
        let token = rig.server.device_token();
        let protocols = format!(
            "{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
            rig.ticket_for(&token)
        );
        let (mut client, _) = rig.open(&protocols).unwrap();
        rig.round_trip(&mut client);

        assert_eq!(echo.controllers(), [Some(rig.server.device_label(&token))]);
    }

    #[test]
    fn frames_pass_through_in_both_directions_one_message_each() {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let mut client = rig.open_with_ticket();

        rig.round_trip(&mut client);
    }

    #[test]
    fn closed_socket_detaches_from_the_host() {
        let (rig, detaches) = echo_rig(SERVE_LIMITS);
        let mut client = rig.open_with_ticket();
        let frame = CloseFrame {
            code: CloseCode::Normal,
            reason: Default::default(),
        };

        rig.runtime.block_on(client.close(Some(frame))).unwrap();

        assert_eq!(
            close_code(&rig.runtime, &mut client),
            Some(CloseCode::Normal)
        );
        detaches.recv_timeout(DETACH_TIMEOUT).unwrap();
    }

    #[test_case(Offer::Nothing ; "no_ticket")]
    #[test_case(Offer::WrongTicket ; "wrong_ticket")]
    #[test_case(Offer::UsedTicket ; "used_ticket")]
    fn upgrade_without_a_fresh_ticket_is_unauthorized(offer: Offer) {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let ticket = match offer {
            Offer::Nothing => None,
            Offer::WrongTicket => Some(WRONG_TICKET.to_owned()),
            Offer::UsedTicket => {
                let ticket = rig.ticket();
                let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}");
                let _first = rig.open(&protocols).unwrap();
                Some(ticket)
            }
        };
        let protocols = match ticket {
            Some(ticket) => format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"),
            None => ACP_PROTOCOL.to_owned(),
        };

        let Err(error) = rig.open(&protocols) else {
            panic!("upgraded without a fresh ticket");
        };
        let SocketError::Http(response) = *error else {
            panic!("refused without an answer: {error}");
        };

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.body().as_deref(), Some(TICKET_REFUSED.as_bytes()));
    }

    #[test_case(ACP_PATH.to_owned(), StatusCode::BAD_REQUEST, NO_NODE ; "no_node")]
    #[test_case(
        format!("{ACP_PATH}?{NODE_FIELD}={UNLINKED_NODE}"),
        StatusCode::NOT_FOUND,
        UNKNOWN_NODE ;
        "unknown_node"
    )]
    fn upgrade_for_a_node_this_server_lacks_is_refused_and_keeps_its_ticket(
        path: String,
        status: StatusCode,
        said: &str,
    ) {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}", rig.ticket());
        let origin = format!("{HTTP_SCHEME}{}", rig.server.server.url().addr());

        let Err(error) = rig.open_from(&path, Some(&origin), &protocols) else {
            panic!("upgraded for a node this server lacks");
        };
        let SocketError::Http(response) = *error else {
            panic!("refused without an answer: {error}");
        };

        assert_eq!(response.status(), status);
        assert_eq!(response.body().as_deref(), Some(said.as_bytes()));
        let (mut client, _) = rig.open(&protocols).unwrap();
        rig.round_trip(&mut client);
    }

    /// Without a fresh ticket, a socket for a node this server lacks hears
    /// only that, as one for a node it has does.
    #[test]
    fn upgrade_for_an_unknown_node_without_a_ticket_is_unauthorized() {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{WRONG_TICKET}");
        let origin = format!("{HTTP_SCHEME}{}", rig.server.server.url().addr());
        let path = format!("{ACP_PATH}?{NODE_FIELD}={UNLINKED_NODE}");

        let Err(error) = rig.open_from(&path, Some(&origin), &protocols) else {
            panic!("upgraded for a node this server lacks");
        };
        let SocketError::Http(response) = *error else {
            panic!("refused without an answer: {error}");
        };

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test_case(None ; "no_origin")]
    #[test_case(Some("null") ; "opaque_origin")]
    #[test_case(Some("http://evil.example") ; "another_site")]
    #[test_case(Some("http://127.0.0.1:1") ; "another_loopback_port")]
    #[test_case(Some("https://{addr}") ; "another_scheme")]
    #[test_case(Some("http://{addr}.evil.example") ; "name_that_starts_like_this_server")]
    fn upgrade_from_another_origin_is_forbidden_and_keeps_its_ticket(origin: Option<&str>) {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let addr = rig.server.server.url().addr().to_string();
        let origin = origin.map(|origin| origin.replace(ADDR_PLACEHOLDER, &addr));
        let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}", rig.ticket());

        let Err(error) = rig.open_from(&own_acp_path(), origin.as_deref(), &protocols) else {
            panic!("upgraded a socket from another origin");
        };
        let SocketError::Http(response) = *error else {
            panic!("refused without an answer: {error}");
        };

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response.body().as_deref(), Some(FOREIGN_ORIGIN.as_bytes()));
        let (mut client, _) = rig.open(&protocols).unwrap();
        rig.round_trip(&mut client);
    }

    /// The test client keeps its connection for the ticket open in one slot,
    /// so the socket gets the other, and a fresh connection gets that one
    /// only once the upgrade gave it back.
    #[test]
    fn socket_leaves_its_connection_slot_free() {
        let (rig, _) = echo_rig(Limits {
            lifetime: HELD_FOR,
            connections: TWO_SLOTS,
        });
        let mut client = rig.open_with_ticket();

        let mut fresh = net::TcpStream::connect(rig.server.server.url().addr()).unwrap();
        fresh.set_read_timeout(Some(DETACH_TIMEOUT)).unwrap();
        let request = format!(
            "GET {INFO_PATH} HTTP/1.1\r\nhost: {LOCALHOST}\r\nauthorization: {}\r\nconnection: close\r\n\r\n",
            rig.server.server.secret().bearer()
        );
        fresh.write_all(request.as_bytes()).unwrap();
        let mut status = String::new();
        io::BufReader::new(fresh).read_line(&mut status).unwrap();

        assert_eq!(status.trim_end(), OK_STATUS_LINE);
        rig.round_trip(&mut client);
    }

    #[test]
    fn socket_outlives_the_connection_lifetime() {
        let (rig, _) = echo_rig(Limits {
            lifetime: SHORT_LIFETIME,
            connections: TWO_SLOTS,
        });
        let mut client = rig.open_with_ticket();

        thread::sleep(SHORT_LIFETIME * 3);

        rig.round_trip(&mut client);
    }

    #[test]
    fn stop_closes_every_socket_as_going_away() {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let mut client = rig.open_with_ticket();
        let Rig { server, runtime } = rig;

        drop(server);

        assert_eq!(close_code(&runtime, &mut client), Some(CloseCode::Away));
    }

    /// Each refusal of `crate::websocket` comes before the ticket is spent,
    /// on every route that takes one.
    #[test_case(VERSION_FIELD, BAD_REQUEST_LINE ; "bad_key")]
    #[test_case(KEY_FIELD, UPGRADE_REQUIRED_LINE ; "no_version")]
    fn refused_handshake_keeps_its_ticket(fields: &str, status_line: &str) {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}", rig.ticket());

        let answer = raw_handshake(&rig, &protocols, fields);

        assert!(answer.starts_with(status_line), "{answer}");
        let (mut client, _) = rig.open(&protocols).unwrap();
        rig.round_trip(&mut client);
    }

    #[test]
    fn message_with_two_frames_closes_as_invalid() {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let mut client = rig.open_with_ticket();

        rig.runtime
            .block_on(client.send(Message::text(format!("{FRAME}\n{FRAME}"))))
            .unwrap();

        assert_eq!(
            close_code(&rig.runtime, &mut client),
            Some(CloseCode::Invalid)
        );
    }

    #[test]
    fn message_just_over_the_limit_closes_as_too_big() {
        let (rig, _) = echo_rig_with(
            SERVE_LIMITS,
            SocketLimits {
                max_message_bytes: SMALL_MESSAGE_BYTES,
                ..SOCKET_LIMITS
            },
        );
        let mut client = rig.open_with_ticket();

        rig.runtime
            .block_on(client.send(Message::text("x".repeat(SMALL_MESSAGE_BYTES + 1))))
            .unwrap();

        assert_eq!(close_code(&rig.runtime, &mut client), Some(CloseCode::Size));
    }

    #[test]
    fn server_close_waits_for_the_page_to_answer() {
        let (rig, _) = echo_rig_with(
            SERVE_LIMITS,
            SocketLimits {
                close_timeout: HELD_FOR,
                ..SOCKET_LIMITS
            },
        );
        let mut client = rig.open_with_ticket();

        let (code, open_before_answer, hung_up_after) = rig.runtime.block_on(async {
            client.send(Message::binary(FRAME)).await.unwrap();
            let code = raw_close_code(client.get_mut()).await;
            let mut byte = [0; 1];
            let open_before_answer = time::timeout(QUIET, client.get_mut().read(&mut byte))
                .await
                .is_err();
            client.close(None).await.unwrap();
            let hung_up_after =
                time::timeout(DETACH_TIMEOUT, client.get_mut().read(&mut byte)).await;
            (code, open_before_answer, hung_up_after)
        });

        assert_eq!(code, u16::from(CloseCode::Unsupported));
        assert!(open_before_answer, "{HUNG_UP_EARLY}");
        assert!(matches!(hung_up_after, Ok(Ok(0))), "{hung_up_after:?}");
    }

    #[test]
    fn quiet_page_is_closed_as_going_away() {
        let (runtime, mut page, detaches) = bridged(SocketLimits {
            ping_interval: TICK,
            idle_timeout: QUIET,
            close_timeout: TICK,
            ..SOCKET_LIMITS
        });

        let code = runtime.block_on(raw_close_code(page.get_mut()));

        assert_eq!(code, u16::from(CloseCode::Away));
        detaches.recv_timeout(DETACH_TIMEOUT).unwrap();
    }

    #[test]
    fn socket_beyond_the_limit_is_unavailable() {
        let (rig, _) = echo_rig_with(
            SERVE_LIMITS,
            SocketLimits {
                max_sockets: ONE_SOCKET,
                ..SOCKET_LIMITS
            },
        );
        let _open = rig.open_with_ticket();
        let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}", rig.ticket());

        let Err(error) = rig.open(&protocols) else {
            panic!("opened a socket beyond the limit");
        };
        let SocketError::Http(response) = *error else {
            panic!("refused without an answer: {error}");
        };

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.body().as_deref(),
            Some(TOO_MANY_SOCKETS.as_bytes())
        );
    }

    /// The page sends one message whose echo outgrows the pipe to the page,
    /// then reads nothing. With no idle close, only the send timeout can end
    /// the socket.
    #[test]
    fn page_that_stops_reading_is_cut_off() {
        let (runtime, mut page, detaches) = bridged(SocketLimits {
            ping_interval: HELD_FOR,
            idle_timeout: HELD_FOR,
            send_timeout: TICK,
            ..SOCKET_LIMITS
        });

        runtime
            .block_on(page.send(Message::text("x".repeat(STALLING_BYTES))))
            .unwrap();

        detaches.recv_timeout(DETACH_TIMEOUT).unwrap();
    }

    /// The host reads nothing, so the socket waits on the pipe to the host
    /// when its device is signed out.
    #[test]
    fn signed_out_device_socket_closes_while_its_host_reads_nothing() {
        let rig = Rig::start(SERVE_LIMITS, SOCKET_LIMITS, Arc::new(Deaf::default()));
        let (mut client, device) = rig.open_as_device();
        rig.runtime.block_on(async {
            for _ in 0..PIPE_FILLING_MESSAGES {
                let message = Message::text("x".repeat(PIPE_FILLING_BYTES));
                client.send(message).await.unwrap();
            }
            client.send(Message::Ping(Bytes::new())).await.unwrap();
            let answered = time::timeout(QUIET, async {
                while let Some(Ok(message)) = client.next().await {
                    if matches!(message, Message::Pong(_)) {
                        return;
                    }
                }
            })
            .await;
            assert!(answered.is_err(), "{STILL_READING}");
        });

        let signed_out = Instant::now();
        let (code, closed_after) = rig.server.while_signing_out(&device, || {
            (close_code(&rig.runtime, &mut client), signed_out.elapsed())
        });

        assert_eq!(code, Some(CloseCode::Away));
        assert!(
            closed_after < SIGNED_OUT_WITHIN,
            "{SOCKET_OUTLIVED_SIGN_OUT}"
        );
    }

    /// The device list's write stalls, as on a slow disk, so the sign-out
    /// has not answered when the socket closes.
    #[test]
    fn signed_out_device_socket_closes_while_its_sign_out_is_saved() {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let (mut client, device) = rig.open_as_device();
        let disk = rig.server.server.auth.devices().probe.disk.lock().unwrap();

        let signed_out = Instant::now();
        let (code, closed_after) = rig.server.while_signing_out(&device, || {
            let code = close_code(&rig.runtime, &mut client);
            let closed_after = signed_out.elapsed();
            drop(disk);
            (code, closed_after)
        });

        assert_eq!(code, Some(CloseCode::Away));
        assert!(
            closed_after < SIGNED_OUT_WITHIN,
            "{SOCKET_OUTLIVED_SIGN_OUT}"
        );
    }

    /// The page reads nothing of an echo larger than the loopback buffers
    /// hold, so the socket waits on its send to the page when its device is
    /// signed out.
    #[test]
    fn signed_out_device_socket_closes_while_its_page_reads_nothing() {
        let (rig, detaches) = echo_rig(SERVE_LIMITS);
        let (mut client, device) = rig.open_as_device();
        rig.runtime.block_on(async {
            let message = Message::text("x".repeat(OUTGROWING_BYTES));
            client.send(message).await.unwrap();
            time::sleep(QUIET).await;
        });

        rig.server.sign_out(&device);

        detaches
            .recv_timeout(SIGNED_OUT_WITHIN)
            .expect(SOCKET_OUTLIVED_SIGN_OUT);
    }

    /// The whole flood waits on the wire before the server reads any of it,
    /// and takes more than the pipes to and from the host and the frame
    /// queue hold together, so a socket that only sends while its page sends
    /// nothing would never get to.
    #[test]
    fn page_that_floods_before_reading_is_served() {
        let flood = vec![Message::text("x".repeat(FLOOD_MESSAGE_BYTES)); FLOOD_MESSAGES];
        let Bridged {
            runtime, mut page, ..
        } = bridged_with(
            echo(),
            SocketLimits {
                ping_interval: HELD_FOR,
                idle_timeout: HELD_FOR,
                send_timeout: HELD_FOR,
                ..SOCKET_LIMITS
            },
            FLOOD_PIPE_BYTES,
            flood,
        );

        let echoed = runtime.block_on(async {
            time::timeout(DETACH_TIMEOUT, async {
                for _ in 0..2 * FLOOD_MESSAGES {
                    let message = page.next().await.unwrap().unwrap();
                    assert!(message.is_text(), "{message:?}");
                }
            })
            .await
        });

        assert!(echoed.is_ok(), "{FLOOD_STALLED}");
    }

    /// The page closes while the server is stuck mid-send on a frame it
    /// never reads, so the server's last flush can never finish.
    #[test]
    fn page_that_closes_under_backpressure_detaches_before_the_flush() {
        let (echo, detaches) = Echo::new();
        let Bridged {
            runtime,
            mut page,
            stop,
            served,
            ..
        } = bridged_with(
            echo,
            SocketLimits {
                ping_interval: HELD_FOR,
                idle_timeout: HELD_FOR,
                send_timeout: HELD_FOR,
                close_timeout: HELD_FOR,
                ..SOCKET_LIMITS
            },
            PIPE_BETWEEN_BYTES,
            Vec::new(),
        );
        runtime.block_on(async {
            let message = Message::text("x".repeat(STALLING_BYTES));
            page.send(message).await.unwrap();
            let mut head = [0; 2];
            page.get_mut().read_exact(&mut head).await.unwrap();
            page.send(Message::Close(None)).await.unwrap();
        });

        detaches.recv_timeout(DETACH_TIMEOUT).unwrap();
        stop.cancel();

        let ended = runtime.block_on(async { time::timeout(DETACH_TIMEOUT, served).await });
        assert!(matches!(ended, Ok(Ok(()))), "{FLUSH_OUTLIVED_STOP}");
    }

    /// What `split_frames` queued, with the room each frame holds let go.
    fn sent(frames: &mut mpsc::Receiver<Outgoing>) -> Vec<Result<String, CloseCode>> {
        iter::from_fn(|| frames.try_recv().ok())
            .map(|queued| queued.map(|queued| queued.frame))
            .collect()
    }

    fn room(bytes: usize) -> Arc<Semaphore> {
        Arc::new(Semaphore::new(bytes))
    }

    #[test]
    fn frame_split_across_writes_goes_out_whole() {
        let (queue, mut frames) = mpsc::channel(QUEUED_FRAMES);
        let output = Chunks(VecDeque::from([BATCH_WITH_PARTIAL_LINE, REST_OF_LINE]));

        future::block_on(split_frames(
            output,
            queue,
            room(QUEUED_BYTES),
            MAX_FRAME_BYTES,
        ));

        assert_eq!(
            sent(&mut frames),
            SPLIT_FRAMES.map(|frame| Ok(frame.to_owned()))
        );
    }

    /// A frame as long as the cap goes out, and one a byte longer closes the
    /// socket before anything after it.
    #[test]
    fn host_frame_over_the_cap_closes_as_too_big() {
        let (queue, mut frames) = mpsc::channel(QUEUED_FRAMES);
        let at_cap = "x".repeat(SMALL_MESSAGE_BYTES);
        let output = format!("{at_cap}\n{at_cap}x\n{at_cap}\n");

        future::block_on(split_frames(
            output.as_bytes(),
            queue,
            room(QUEUED_BYTES),
            SMALL_MESSAGE_BYTES,
        ));

        assert_eq!(sent(&mut frames), [Ok(at_cap), Err(CloseCode::Size)]);
    }

    /// The host writes far more long frames than the queue has room for,
    /// and nothing reads them: what waits for the page stays within the room,
    /// as its permits count, and the rest waits in the host.
    #[test]
    fn frames_for_a_page_that_reads_nothing_queue_within_their_room() {
        let (queue, mut frames) = mpsc::channel(QUEUED_FRAMES);
        let room = room(SMALL_QUEUED_BYTES);
        let frame = "x".repeat(SMALL_MESSAGE_BYTES);
        let output = format!("{frame}\n").repeat(QUEUED_FRAMES);

        let pumping = split_frames(
            output.as_bytes(),
            queue,
            Arc::clone(&room),
            SMALL_MESSAGE_BYTES,
        );
        let finished = future::block_on(future::poll_once(pumping));
        let held = SMALL_QUEUED_BYTES - room.available_permits();
        let queued: usize = sent(&mut frames)
            .iter()
            .map(|frame| frame.as_ref().map_or(0, String::len))
            .sum();

        assert!(finished.is_none(), "{QUEUED_PAST_ROOM}");
        assert_eq!(queued, SMALL_QUEUED_BYTES, "{QUEUED_PAST_ROOM}");
        assert_eq!(held, queued);
    }

    /// The host never takes input, so the socket waits on the pipe to it,
    /// while the page reads all the server sends and sends nothing more, or
    /// half-closes. Neither ping nor idle timeout ends the socket.
    #[test_case(false ; "quiet")]
    #[test_case(true ; "half_closed")]
    fn host_that_stops_taking_input_ends_the_socket(half_close: bool) {
        let Bridged {
            runtime,
            mut page,
            served,
            ..
        } = bridged_with(
            Arc::new(Deaf::default()),
            SocketLimits {
                ping_interval: TICK,
                idle_timeout: HELD_FOR,
                send_timeout: QUIET,
                close_timeout: TICK,
                ..SOCKET_LIMITS
            },
            FLOOD_PIPE_BYTES,
            vec![Message::text("x".repeat(PIPE_FILLING_BYTES)); PIPE_FILLING_MESSAGES],
        );

        let closed = runtime.block_on(async {
            let page = page.get_mut();
            if half_close {
                page.shutdown().await.unwrap();
            }
            time::timeout(DETACH_TIMEOUT, async {
                let code = raw_close_code(page).await;
                let mut buffer = [0; PIPE_BETWEEN_BYTES];
                while page.read(&mut buffer).await.unwrap() > 0 {}
                code
            })
            .await
        });
        let ended = runtime.block_on(async { time::timeout(DETACH_TIMEOUT, served).await });

        assert_eq!(
            closed.ok(),
            Some(u16::from(CloseCode::Away)),
            "{HOST_PINNED_SOCKET}"
        );
        assert!(matches!(ended, Ok(Ok(()))), "{HOST_PINNED_SOCKET}");
    }

    /// The host is asked for lines no longer than the socket sends, so it
    /// fits what is longer rather than have the socket close.
    #[test]
    fn host_is_asked_for_lines_the_socket_sends() {
        let host = Arc::new(Deaf::default());
        let Bridged {
            runtime, mut page, ..
        } = bridged_with(
            Arc::clone(&host) as Arc<dyn AcpConnector>,
            SOCKET_LIMITS,
            PIPE_BETWEEN_BYTES,
            vec![Message::Ping(Bytes::new())],
        );

        let answered = runtime.block_on(page.next());

        assert!(
            matches!(answered, Some(Ok(Message::Pong(_)))),
            "{answered:?}"
        );
        let max_lines: Vec<usize> = host
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|client| client.2)
            .collect();
        assert_eq!(max_lines, [MAX_FRAME_BYTES]);
    }

    /// The page pings without end and reads nothing, so each ping's pong
    /// waits in the server's write buffer, then reads all of it once it
    /// closes.
    #[test]
    fn page_that_pings_and_never_reads_holds_a_bounded_buffer() {
        let Bridged {
            runtime,
            mut page,
            server_waits,
            ..
        } = bridged_with(
            echo(),
            SocketLimits {
                max_message_bytes: SMALL_MESSAGE_BYTES,
                max_frame_bytes: SMALL_MESSAGE_BYTES,
                queued_bytes: SMALL_QUEUED_BYTES,
                ping_interval: HELD_FOR,
                idle_timeout: HELD_FOR,
                send_timeout: HELD_FOR,
                close_timeout: DETACH_TIMEOUT,
                ..SOCKET_LIMITS
            },
            PIPE_BETWEEN_BYTES,
            Vec::new(),
        );
        let bound = WebSocketConfig::default().write_buffer_size
            + SMALL_MESSAGE_BYTES
            + 2 * PIPE_BETWEEN_BYTES;

        let buffered = runtime.block_on(pongs_buffered_for_a_ping_flood(
            &mut page,
            bound,
            server_waits,
            0,
        ));

        assert!(buffered <= bound, "{buffered} > {bound}: {UNBOUNDED_PONGS}");
    }

    /// A node whose link ended with `0` as the socket opened: it says why,
    /// then ends the client's output.
    struct LinkEnded(LinkCloseCode);

    impl Node for LinkEnded {
        fn connect_acp(&self, client: AcpClient) -> Option<oneshot::Receiver<LinkCloseCode>> {
            let (ended, end) = oneshot::channel();
            let _ = ended.send(self.0.clone());
            drop(client);
            Some(end)
        }

        fn http(&self, _: Request) -> BoxFuture<'static, Response> {
            future::ready(StatusCode::NOT_FOUND.into_response()).boxed()
        }
    }

    #[test_case(LinkCloseCode::LinkLost, LINK_LOST_CODE ; "link_lost")]
    #[test_case(LinkCloseCode::Revoked, REVOKED_CODE ; "revoked")]
    #[test_case(LinkCloseCode::VersionMismatch, VERSION_SKEW_CODE ; "version_skew")]
    fn socket_of_a_node_whose_link_ended_closes_with_the_links_code(
        ended: LinkCloseCode,
        expected: u16,
    ) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();

        let closed = runtime.block_on(async {
            let (page, server) = duplex(PIPE_BETWEEN_BYTES);
            tokio::spawn(async move {
                let socket = WebSocketStream::from_raw_socket(
                    server,
                    Role::Server,
                    Some(config(&SOCKET_LIMITS)),
                )
                .await;
                let stop = CancellationToken::new();
                bridge(
                    socket,
                    &LinkEnded(ended),
                    String::new(),
                    None,
                    None,
                    &SOCKET_LIMITS,
                    stop,
                )
                .await;
            });
            let mut page = WebSocketStream::from_raw_socket(page, Role::Client, None).await;
            time::timeout(DETACH_TIMEOUT, async {
                while let Some(Ok(message)) = page.next().await {
                    if let Message::Close(frame) = message {
                        return frame.map(|frame| u16::from(frame.code));
                    }
                }
                None
            })
            .await
        });

        assert_eq!(closed.ok().flatten(), Some(expected));
    }

    #[test]
    fn device_holds_a_socket_open_until_its_last_closes() {
        let sockets = Sockets::new(SOCKET_LIMITS);
        let device = DeviceId::try_from(DEVICE_ID.to_owned()).unwrap();
        let holder = Principal::Device(device.clone());

        let first = sockets.held_by(Some(&holder));
        let second = sockets.held_by(Some(&holder));
        drop(first);
        assert!(sockets.device_open(&device));
        drop(second);

        assert!(!sockets.device_open(&device));
    }

    #[test_case(Some(Principal::Cli) ; "command_line")]
    #[test_case(None ; "nobody")]
    fn socket_of_no_device_is_not_counted(holder: Option<Principal>) {
        let sockets = Sockets::new(SOCKET_LIMITS);

        assert!(sockets.held_by(holder.as_ref()).is_none());
    }
}
