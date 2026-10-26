//! `GET /api/acp`: the Agent Client Protocol over a WebSocket, one text
//! message per newline-delimited JSON frame, served by the server's one ACP
//! host on the smol side.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_lite::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader,
};
use futures_util::{Sink, SinkExt, StreamExt};
use http::header::{
    CONNECTION, HOST, ORIGIN, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_PROTOCOL,
    SEC_WEBSOCKET_VERSION, UPGRADE, WWW_AUTHENTICATE,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use hyper::upgrade::{OnUpgrade, Upgraded};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tokio::io::{AsyncRead as SocketRead, AsyncWrite as SocketWrite};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::{self, MissedTickBehavior};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Error as SocketError, Message};
use tokio_util::sync::CancellationToken;

use crate::auth::Ticket;
use crate::routes::AppState;
use crate::sessions::HostSessions;

pub(crate) const ACP_PATH: &str = "/api/acp";
pub(crate) const TICKET_PATH: &str = "/api/acp/ticket";
/// The subprotocol a page asks for and the server answers with.
pub(crate) const ACP_PROTOCOL: &str = "caudra.acp";
/// The page offers its ticket as a second subprotocol, so the ticket rides in
/// no URL, history entry, or request line.
pub(crate) const TICKET_PROTOCOL_PREFIX: &str = "caudra.ticket.";
const WEBSOCKET: &str = "websocket";
const WEBSOCKET_VERSION: &str = "13";
const CONNECTION_UPGRADE: &str = "upgrade";
const PROTOCOL_SEPARATOR: char = ',';
const NOT_A_WEBSOCKET: &str = "This route takes only a WebSocket upgrade\n";
const BAD_KEY: &str = "Send one Sec-WebSocket-Key: 16 random bytes in base64\n";
const OTHER_VERSION: &str = "This server speaks WebSocket version 13 only\n";
/// RFC 6455: the key is a random 16-byte value.
const KEY_BYTES: usize = 16;
const NO_ACP_PROTOCOL: &str = "Ask for the caudra.acp subprotocol\n";
const FOREIGN_ORIGIN: &str = "Only a page this server served may open a socket\n";
/// The server speaks plain HTTP on loopback, so its pages have this scheme.
const PAGE_SCHEME: &str = "http://";
const TICKET_REFUSED: &str = "Open the socket with a fresh ticket from POST /api/acp/ticket, offered as a caudra.ticket.<ticket> subprotocol\n";
pub(crate) const TOO_MANY_SOCKETS: &str = "Too many sockets are open; close a tab and try again\n";
const NO_TICKET: &str = "No secure random source\n";
pub(crate) const BEARER_SCHEME: &str = "Bearer";
/// What one socket may hold, in pipe buffer each way and in frames queued for
/// the page. Beyond it, the host's own queue holds what the page has not
/// read, up to the budget at which the host cuts the connection off.
const PIPE_BYTES: usize = 256 * 1024;
const QUEUED_FRAMES: usize = 64;
/// Ends each frame on the host's side, so a message must not hold one.
const FRAME_END: u8 = b'\n';
/// The largest message a page may send: a prompt with the largest image the
/// terminal UI attaches, 20 MiB and a third more once in base64, and its
/// text.
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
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
    ping_interval: PING_INTERVAL,
    idle_timeout: IDLE_TIMEOUT,
    send_timeout: IDLE_TIMEOUT,
    close_timeout: CLOSE_TIMEOUT,
    stop_deadline: STOP_DEADLINE,
};

pub type AcpInput = Box<dyn AsyncBufRead + Unpin + Send>;
pub type AcpOutput = Box<dyn AsyncWrite + Unpin + Send>;
pub type AcpStopError = Box<dyn Error + Send + Sync>;

/// What serves ACP to the sockets: in `caudra serve`, its one shared host.
pub trait AcpConnector: HostSessions {
    /// Serves one more client: requests in on `input`, frames out on
    /// `output`. Either one ending detaches the client.
    fn connect(&self, input: AcpInput, output: AcpOutput);

    /// Stops every session, blocking until they have. The server calls it
    /// once its sockets have closed and lets go of its claim only once it
    /// returned `Ok` in time, so no server that starts next finds sessions
    /// still running.
    fn shutdown(&self) -> Result<(), AcpStopError>;
}

/// How many sockets may be open, how large a message each may take, how
/// long each waits for its page, and how long the sessions behind them get
/// to stop.
pub(crate) struct SocketLimits {
    pub max_sockets: u32,
    pub max_message_bytes: usize,
    pub ping_interval: Duration,
    /// How long a page may send nothing, not even a pong.
    pub idle_timeout: Duration,
    /// How long a page may leave a frame unread.
    pub send_timeout: Duration,
    pub close_timeout: Duration,
    pub stop_deadline: Duration,
}

/// The open sockets, which the server's stop closes and waits for.
pub(crate) struct Sockets {
    connector: Arc<dyn AcpConnector>,
    limits: Arc<SocketLimits>,
    slots: Arc<Semaphore>,
    stop: CancellationToken,
}

impl Sockets {
    /// The host the sockets connect to.
    pub(crate) fn host(&self) -> Arc<dyn AcpConnector> {
        Arc::clone(&self.connector)
    }

    pub(crate) fn new(
        connector: Arc<dyn AcpConnector>,
        limits: SocketLimits,
        stop: CancellationToken,
    ) -> Self {
        Self {
            connector,
            slots: Arc::new(Semaphore::new(limits.max_sockets as usize)),
            limits: Arc::new(limits),
            stop,
        }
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

    /// Cancelled once the server stops, which closes every socket.
    pub(crate) fn stop(&self) -> CancellationToken {
        self.stop.clone()
    }

    /// Waits until the last socket has closed.
    pub(crate) async fn drain(&self) {
        let _all_free = self.slots.acquire_many(self.limits.max_sockets).await;
    }
}

/// Why a request is not a WebSocket opening handshake this server takes.
enum Refusal {
    NotAWebSocket,
    BadKey,
    OtherVersion,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Self::NotAWebSocket => (StatusCode::BAD_REQUEST, NOT_A_WEBSOCKET).into_response(),
            Self::BadKey => (StatusCode::BAD_REQUEST, BAD_KEY).into_response(),
            Self::OtherVersion => (
                StatusCode::UPGRADE_REQUIRED,
                [(SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION)],
                OTHER_VERSION,
            )
                .into_response(),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct TicketReply {
    pub ticket: Ticket,
}

pub(crate) async fn ticket(State(state): State<Arc<AppState>>) -> Response {
    match state.auth.mint_ticket(Instant::now()) {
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

/// A handshake a socket route took: the upgrade to serve once it lands, and
/// the answer that switches protocols.
pub(crate) struct Accepted {
    pub upgrading: OnUpgrade,
    pub response: Response,
}

/// Upgrades a request that carries a fresh ticket, then serves ACP on it.
pub(crate) async fn upgrade(State(state): State<Arc<AppState>>, mut request: Request) -> Response {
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
    let connector = Arc::clone(&sockets.connector);
    let limits = sockets.limits();
    let stop = sockets.stop();
    tokio::spawn(async move {
        match accepted.upgrading.await {
            Ok(upgraded) => serve(upgraded, connector.as_ref(), &limits, stop).await,
            Err(error) => tracing::debug!(%error, "a socket upgrade did not finish"),
        }
        drop(slot);
    });
    accepted.response
}

/// Takes a WebSocket opening handshake from a page this server served that
/// asks for `handshake`'s subprotocol and offers a ticket `redeem` spends.
/// Every check that refuses before the ticket leaves it unspent.
pub(crate) fn accept(
    request: &mut Request,
    handshake: &Handshake,
    redeem: impl FnOnce(&str) -> bool,
) -> Result<Accepted, Box<Response>> {
    let headers = request.headers();
    let key = handshake_key(headers).map_err(|refusal| Box::new(refusal.into_response()))?;
    let accept = derive_accept_key(key.as_bytes());
    if !same_origin(headers) {
        tracing::debug!(origin = ?headers.get(ORIGIN), "refused a socket from another origin");
        return Err(Box::new(
            (StatusCode::FORBIDDEN, FOREIGN_ORIGIN).into_response(),
        ));
    }
    if !offered_protocols(headers).any(|protocol| protocol == handshake.protocol) {
        return Err(Box::new(
            (StatusCode::BAD_REQUEST, handshake.no_protocol).into_response(),
        ));
    }
    let ticket = offered_protocols(headers)
        .find_map(|protocol| protocol.strip_prefix(TICKET_PROTOCOL_PREFIX));
    if !ticket.is_some_and(redeem) {
        tracing::debug!("refused a socket without a fresh ticket");
        return Err(Box::new(
            (
                StatusCode::UNAUTHORIZED,
                [(WWW_AUTHENTICATE, BEARER_SCHEME)],
                handshake.ticket_refused,
            )
                .into_response(),
        ));
    }
    let Ok(accept) = HeaderValue::from_str(&accept) else {
        tracing::error!("unusable accept key");
        return Err(Box::new(StatusCode::INTERNAL_SERVER_ERROR.into_response()));
    };
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static(WEBSOCKET));
    headers.insert(CONNECTION, HeaderValue::from_static(CONNECTION_UPGRADE));
    headers.insert(
        SEC_WEBSOCKET_PROTOCOL,
        HeaderValue::from_static(handshake.protocol),
    );
    headers.insert(SEC_WEBSOCKET_ACCEPT, accept);
    Ok(Accepted {
        upgrading: hyper::upgrade::on(request),
        response,
    })
}

/// The client's key, when the request is a WebSocket opening handshake of
/// the version this server speaks, with one key of the size RFC 6455 sets.
fn handshake_key(headers: &HeaderMap) -> Result<&str, Refusal> {
    let has_token = |name, token: &str| {
        headers.get_all(name).iter().any(|value| {
            value.to_str().is_ok_and(|value| {
                value
                    .split(PROTOCOL_SEPARATOR)
                    .any(|part| part.trim().eq_ignore_ascii_case(token))
            })
        })
    };
    if !(has_token(CONNECTION, CONNECTION_UPGRADE) && has_token(UPGRADE, WEBSOCKET)) {
        return Err(Refusal::NotAWebSocket);
    }
    if single(headers, SEC_WEBSOCKET_VERSION) != Some(WEBSOCKET_VERSION) {
        return Err(Refusal::OtherVersion);
    }
    let key = single(headers, SEC_WEBSOCKET_KEY).ok_or(Refusal::BadKey)?;
    match STANDARD.decode(key) {
        Ok(nonce) if nonce.len() == KEY_BYTES => Ok(key),
        _ => Err(Refusal::BadKey),
    }
}

/// The one value of a field the request sends once.
fn single(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

/// A browser names the page that opens a socket in its one Origin field, and
/// the page this server serves has the origin of the Host it asked for, which
/// the loopback check admitted. Any other page, or a request that names none,
/// does not get to spend a ticket.
fn same_origin(headers: &HeaderMap) -> bool {
    let (Some(origin), Some(host)) = (single(headers, ORIGIN), single(headers, HOST)) else {
        return false;
    };
    origin
        .strip_prefix(PAGE_SCHEME)
        .is_some_and(|origin_host| origin_host.eq_ignore_ascii_case(host))
}

fn offered_protocols(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(PROTOCOL_SEPARATOR))
        .map(str::trim)
}

async fn serve(
    upgraded: Upgraded,
    connector: &dyn AcpConnector,
    limits: &SocketLimits,
    stop: CancellationToken,
) {
    let socket = WebSocketStream::from_raw_socket(
        TokioIo::new(upgraded),
        Role::Server,
        Some(config(limits)),
    )
    .await;
    bridge(socket, connector, limits, stop).await;
}

fn config(limits: &SocketLimits) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(limits.max_message_bytes))
        .max_frame_size(Some(limits.max_message_bytes))
}

/// Bridges the socket to the host through two pipes: each text message in
/// becomes one line of the host's input, and each line of its output, of
/// which one write may carry several, becomes one text message out.
async fn bridge<S: SocketRead + SocketWrite + Unpin>(
    mut socket: WebSocketStream<S>,
    connector: &dyn AcpConnector,
    limits: &SocketLimits,
    stop: CancellationToken,
) {
    let (input_reader, mut input) = piper::pipe(PIPE_BYTES);
    let (output, output_writer) = piper::pipe(PIPE_BYTES);
    connector.connect(
        Box::new(BufReader::new(input_reader)),
        Box::new(output_writer),
    );
    let (queue, mut frames) = mpsc::channel(QUEUED_FRAMES);
    let pump = tokio::spawn(split_frames(output, queue));

    let mut heard = time::Instant::now();
    let mut ping = time::interval_at(heard + limits.ping_interval, limits.ping_interval);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let close = loop {
        tokio::select! {
            () = stop.cancelled() => break Some(CloseCode::Away),
            message = socket.next() => {
                heard = time::Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => {
                        if text.as_bytes().contains(&FRAME_END) {
                            tracing::debug!("closed a socket that sent two frames in one message");
                            break Some(CloseCode::Invalid);
                        }
                        if forward(&mut input, text.as_bytes()).await.is_err() {
                            break Some(CloseCode::Away);
                        }
                    }
                    Some(Ok(Message::Binary(_))) => break Some(CloseCode::Unsupported),
                    Some(Ok(Message::Close(_))) => {
                        let _ = time::timeout(limits.close_timeout, socket.flush()).await;
                        break None;
                    }
                    None => break None,
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        tracing::debug!(%error, "socket failed");
                        break refusal_code(&error);
                    }
                }
            }
            frame = frames.recv() => match frame {
                Some(frame) => {
                    if !send(&mut socket, Message::text(frame), limits.send_timeout).await {
                        break None;
                    }
                }
                None => break Some(CloseCode::Away),
            },
            _ = ping.tick() => {
                if heard.elapsed() >= limits.idle_timeout {
                    tracing::debug!(timeout = ?limits.idle_timeout, "closed a socket that went quiet");
                    break Some(CloseCode::Away);
                }
                if !send(&mut socket, Message::Ping(Bytes::new()), limits.send_timeout).await {
                    break None;
                }
            }
        }
    };
    pump.abort();
    if let Some(code) = close {
        let _ = time::timeout(limits.close_timeout, close_with(&mut socket, code)).await;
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
    let frame = CloseFrame {
        code,
        reason: Default::default(),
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

async fn split_frames(output: impl AsyncRead + Unpin, frames: mpsc::Sender<String>) {
    let mut output = BufReader::new(output);
    let mut line = String::new();
    loop {
        line.clear();
        match output.read_line(&mut line).await {
            Ok(0) => return,
            Ok(_) => {
                let frame = line.trim_end_matches('\n');
                if !frame.is_empty() && frames.send(frame.to_owned()).await.is_err() {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "the ACP host wrote a frame that is not UTF-8");
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{self, BufRead, Write};
    use std::iter;
    use std::net;
    use std::pin::Pin;
    use std::sync::mpsc::Receiver;
    use std::task::{Context, Poll};
    use std::thread;

    use futures_lite::future;
    use http::Method;
    use serde_json::Value;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, DuplexStream, duplex};
    use tokio::net::TcpStream;
    use tokio::runtime::{Builder, Runtime};
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;
    use crate::auth::LOCALHOST;
    use crate::routes::INFO_PATH;
    use crate::test_server::{Echo, TestServer};
    use crate::{Limits, SERVE_LIMITS};

    const FRAME: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
    const TICKET_FIELD: &str = "ticket";
    const WRONG_TICKET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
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
            let reply = self.server.send(Method::POST, TICKET_PATH, |request| {
                request.bearer_auth(self.server.server.secret().expose())
            });
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            body[TICKET_FIELD].as_str().unwrap().to_owned()
        }

        fn open(&self, protocols: &str) -> Result<(Client, Response<()>), Box<SocketError>> {
            let origin = format!("{PAGE_SCHEME}{}", self.server.server.url().addr());
            self.open_from(Some(&origin), protocols)
        }

        fn open_from(
            &self,
            origin: Option<&str>,
            protocols: &str,
        ) -> Result<(Client, Response<()>), Box<SocketError>> {
            let addr = self.server.server.url().addr();
            let mut request = format!("ws://{addr}{ACP_PATH}")
                .into_client_request()
                .unwrap();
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
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (echo, detaches) = Echo::new();
        let (page, server) = duplex(PIPE_BETWEEN_BYTES);
        let page = runtime.block_on(async move {
            tokio::spawn(async move {
                let socket =
                    WebSocketStream::from_raw_socket(server, Role::Server, Some(config(&limits)))
                        .await;
                bridge(socket, echo.as_ref(), &limits, CancellationToken::new()).await;
            });
            WebSocketStream::from_raw_socket(page, Role::Client, None).await
        });
        (runtime, page, detaches)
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
            "GET {ACP_PATH} HTTP/1.1\r\nhost: {addr}\r\norigin: {PAGE_SCHEME}{addr}\r\nconnection: Upgrade, close\r\nupgrade: websocket\r\nsec-websocket-protocol: {protocols}\r\n{fields}\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        io::Read::read_to_string(&mut stream, &mut answer).unwrap();
        answer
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

        let Err(error) = rig.open_from(origin.as_deref(), &protocols) else {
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

    #[test_case("" ; "no_key")]
    #[test_case("sec-websocket-key: \r\n" ; "empty_key")]
    #[test_case("sec-websocket-key: not a key at all!!!!!==\r\n" ; "not_base64")]
    #[test_case("sec-websocket-key: AAAAAAAAAAAAAAAAAAAA\r\n" ; "fifteen_bytes")]
    #[test_case("sec-websocket-key: AAAAAAAAAAAAAAAAAAAAAAA=\r\n" ; "seventeen_bytes")]
    #[test_case("sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ\r\n" ; "unpadded")]
    #[test_case("sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n" ; "two_keys")]
    fn handshake_without_one_sixteen_byte_key_is_refused_and_keeps_its_ticket(key: &str) {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}", rig.ticket());

        let answer = raw_handshake(&rig, &protocols, &format!("{VERSION_FIELD}{key}"));

        assert!(answer.starts_with(BAD_REQUEST_LINE), "{answer}");
        assert!(answer.ends_with(BAD_KEY), "{answer}");
        let (mut client, _) = rig.open(&protocols).unwrap();
        rig.round_trip(&mut client);
    }

    #[test_case("" ; "no_version")]
    #[test_case("sec-websocket-version: 8\r\n" ; "older_version")]
    #[test_case("sec-websocket-version: 13\r\nsec-websocket-version: 13\r\n" ; "two_versions")]
    fn handshake_of_another_version_names_the_one_spoken(version: &str) {
        let (rig, _) = echo_rig(SERVE_LIMITS);
        let protocols = format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}", rig.ticket());

        let answer = raw_handshake(&rig, &protocols, &format!("{version}{KEY_FIELD}"));

        assert!(answer.starts_with(UPGRADE_REQUIRED_LINE), "{answer}");
        assert!(
            answer.to_ascii_lowercase().contains(VERSION_FIELD),
            "{answer}"
        );
        assert!(answer.ends_with(OTHER_VERSION), "{answer}");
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

    #[test]
    fn frame_split_across_writes_goes_out_whole() {
        let (queue, mut frames) = mpsc::channel(QUEUED_FRAMES);
        let output = Chunks(VecDeque::from([BATCH_WITH_PARTIAL_LINE, REST_OF_LINE]));

        future::block_on(split_frames(output, queue));
        let sent: Vec<String> = iter::from_fn(|| frames.try_recv().ok()).collect();

        assert_eq!(sent, SPLIT_FRAMES);
    }
}
