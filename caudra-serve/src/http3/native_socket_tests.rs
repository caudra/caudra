//! The app's native sockets (`caudra-mobile-transport`) against this
//! server's own HTTP/3 path, straight over loopback QUIC: the bridge, the
//! router, and a socket route as every socket route takes them.

use std::collections::HashMap;
use std::future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::Request as RouteRequest;
use axum::response::IntoResponse;
use axum::routing::MethodRouter;
use caudra_h3::client_socket;
use caudra_mobile_transport::{
    Dialer, MAX_BUFFERED, QuicSocket, SocketError, SocketEvent, SocketListener, Timing, Unreached,
};
use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{
    ApplicationClose, Connection, ConnectionError, Endpoint, Runtime,
    ServerConfig as QuinnServerConfig, TokioRuntime,
};
use rcgen::generate_simple_self_signed;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::version::TLS13;
use rustls::{RootCertStore, ServerConfig};
use test_case::test_case;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task;
use tokio::time::{self, Instant};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::udp_gate::{Gate, UdpGate};
use super::{H3_ALPN, H3_NO_ERROR, serve_http3, transport};
use crate::ConnectPath;
use crate::websocket::{self, Socket};
use caudra_proxy::tls::crypto_provider;

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const SERVER_NAME: &str = "localhost";
const WAIT: Duration = Duration::from_secs(20);
const LONG_LIFETIME: Duration = Duration::from_secs(3600);
/// A stage short enough to run out within a test.
const SHORT: Duration = Duration::from_millis(300);
const SOCKET_PATH: &str = "/socket";
const CLOSING_PATH: &str = "/closing";
const STALLED_PATH: &str = "/stalled";
const CLOSE_HELD_PATH: &str = "/close-held";
const CLOSE_TOLD_PATH: &str = "/close-told";
const REFUSING_PATH: &str = "/refusing";
const WRONG_PROTOCOL_PATH: &str = "/wrong-protocol";
const MISSING_PATH: &str = "/missing";
const SOCKET_PROTOCOL: &str = "caudra.echo";
const OTHER_PROTOCOL: &str = "caudra.other";
const MESSAGE: &str = "a message over HTTP/3";
const BINARY: &[u8] = &[0x00, 0xff, 0x7f, 0x80];
const CLIENT_CODE: u16 = 4000;
const CLIENT_REASON: &str = "the app is done";
const SERVER_CODE: u16 = 4001;
const SERVER_REASON: &str = "the server is done";
const GOING_AWAY: u16 = 1001;
const ABNORMAL_CLOSURE: u16 = 1006;
/// What a server that reads nothing takes of a socket before the socket's
/// writes stall, many times over: QUIC's windows and the buffers each side
/// holds come to less than half of [`MAX_BUFFERED`].
const STALLING_MESSAGES: u64 = 4;
const KILLED: &[u8] = b"killed";

/// The close frames a route heard, and the test side of it.
type Heard = (
    UnboundedSender<(u16, String)>,
    UnboundedReceiver<(u16, String)>,
);

/// Tells a test what a native socket tells.
pub(crate) struct Listener(pub(crate) UnboundedSender<SocketEvent>);

impl SocketListener for Listener {
    fn on_event(&self, event: SocketEvent) {
        let _ = self.0.send(event);
    }
}

/// A server for [`SERVER_NAME`] behind a UDP gate, serving every HTTP/3
/// connection with `router`, and the connections it took.
struct Hub {
    gate: UdpGate,
    roots: RootCertStore,
    connections: Arc<Mutex<Vec<Connection>>>,
    _server: Endpoint,
    _stop: DropGuard,
}

impl Hub {
    async fn start(router: Router) -> Self {
        let certificate = generate_simple_self_signed(vec![SERVER_NAME.to_owned()]).unwrap();
        let mut tls = ServerConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap();
        tls.alpn_protocols = vec![H3_ALPN.to_vec()];
        let mut config =
            QuinnServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));
        config.transport_config(Arc::new(transport()));
        let server = Endpoint::server(config, SocketAddr::new(LOOPBACK, 0)).unwrap();
        let gate = UdpGate::start(server.local_addr().unwrap(), Gate::Open).await;
        let stop = CancellationToken::new();
        let connections = Arc::new(Mutex::new(Vec::new()));
        let accepting = server.clone();
        let stopping = stop.clone();
        let taken = Arc::clone(&connections);
        tokio::spawn(async move {
            while let Some(incoming) = accepting.accept().await {
                let (taken, router, stopping) =
                    (Arc::clone(&taken), router.clone(), stopping.clone());
                tokio::spawn(async move {
                    let peer = incoming.remote_address();
                    let Ok(connection) = incoming.await else {
                        return;
                    };
                    taken
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(connection.clone());
                    serve_http3(
                        connection,
                        peer,
                        ConnectPath::Relayed,
                        router,
                        LONG_LIFETIME,
                        WAIT,
                        stopping,
                    )
                    .await;
                });
            }
        });
        let mut roots = RootCertStore::empty();
        roots.add(certificate.cert.der().clone()).unwrap();
        Self {
            gate,
            roots,
            connections,
            _server: server,
            _stop: stop.drop_guard(),
        }
    }

    /// A dialer that reaches the hub, timed by `timing`.
    fn dialer(&self, timing: Timing) -> Dialer {
        Dialer::trusting(self.roots.clone(), Handle::current())
            .unwrap()
            .reaching(vec![self.gate.address])
            .timed(timing)
    }

    /// A socket at `path` through a dialer of its own.
    fn open(&self, path: &str) -> (Arc<QuicSocket>, UnboundedReceiver<SocketEvent>) {
        open(&self.dialer(generous()), path)
    }

    fn connections(&self) -> Vec<Connection> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// A socket at `path` through `dialer`, offering [`SOCKET_PROTOCOL`], and
/// what it tells.
fn open(dialer: &Dialer, path: &str) -> (Arc<QuicSocket>, UnboundedReceiver<SocketEvent>) {
    let (tell, told) = mpsc::unbounded_channel();
    let socket = QuicSocket::open_with(
        dialer,
        &format!("wss://{SERVER_NAME}{path}"),
        vec![SOCKET_PROTOCOL.to_owned()],
        &HashMap::new(),
        Box::new(Listener(tell)),
    )
    .unwrap();
    (socket, told)
}

/// The next thing a native socket told, which must come within [`WAIT`].
pub(crate) async fn next(told: &mut UnboundedReceiver<SocketEvent>) -> SocketEvent {
    time::timeout(WAIT, told.recv()).await.unwrap().unwrap()
}

/// Whether a native socket told nothing more and ended.
async fn ended(told: &mut UnboundedReceiver<SocketEvent>) -> bool {
    time::timeout(WAIT, told.recv()).await.unwrap().is_none()
}

fn opened() -> SocketEvent {
    SocketEvent::Opened {
        protocol: SOCKET_PROTOCOL.to_owned(),
        direct: false,
    }
}

fn lost() -> SocketEvent {
    SocketEvent::Closed {
        code: ABNORMAL_CLOSURE,
        reason: String::new(),
        clean: false,
    }
}

fn text(text: &str) -> SocketEvent {
    SocketEvent::Text {
        text: text.to_owned(),
    }
}

fn close_frame(code: u16, reason: &str) -> CloseFrame {
    CloseFrame {
        code: code.into(),
        reason: reason.into(),
    }
}

/// A dialer's timing for sockets that open, with all the time they need.
fn generous() -> Timing {
    Timing {
        open_within: LONG_LIFETIME,
        ..Timing::default()
    }
}

/// A dialer's timing for sockets that must open well within [`WAIT`], or
/// end unanswered.
fn opening_in_time() -> Timing {
    Timing {
        open_within: WAIT / 2,
        ..Timing::default()
    }
}

fn short_closing() -> Timing {
    Timing {
        closing_within: SHORT,
        ..generous()
    }
}

/// Sends back every message, tells `heard` of the close frame it hears,
/// and reads on until the socket ends, so its reply goes out. With
/// `closes_first`, closes after the first message instead of echoing it.
async fn serve_socket(socket: Socket, heard: UnboundedSender<(u16, String)>, closes_first: bool) {
    let mut socket = WebSocketStream::from_raw_socket(socket, Role::Server, None).await;
    while let Some(Ok(message)) = socket.next().await {
        match message {
            Message::Close(frame) => {
                let frame = frame.map(|frame| (u16::from(frame.code), frame.reason.to_string()));
                let _ = heard.send(frame.unwrap_or_default());
            }
            Message::Text(_) | Message::Binary(_) if closes_first => {
                let closing = Message::Close(Some(close_frame(SERVER_CODE, SERVER_REASON)));
                if socket.send(closing).await.is_err() {
                    return;
                }
            }
            Message::Text(_) | Message::Binary(_) => {
                if socket.send(message).await.is_err() {
                    return;
                }
            }
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
}

/// What a socket route does with the socket it opened.
#[derive(Clone)]
enum Serving {
    Echoes,
    ClosesFirst,
    /// Holds the socket and never reads it.
    Stalls,
    /// Sends its close frame, then holds the socket, never reading it or
    /// ending its stream.
    ClosesAndHolds,
    /// Holds the socket and never reads it, and sends its close frame once
    /// told.
    ClosesWhenTold(Arc<Notify>),
}

async fn serve(socket: Socket, heard: UnboundedSender<(u16, String)>, serving: Serving) {
    match serving {
        Serving::Echoes => serve_socket(socket, heard, false).await,
        Serving::ClosesFirst => serve_socket(socket, heard, true).await,
        Serving::Stalls => {
            let _held = socket;
            future::pending::<()>().await;
        }
        Serving::ClosesAndHolds => close_and_hold(socket).await,
        Serving::ClosesWhenTold(told) => {
            told.notified().await;
            close_and_hold(socket).await;
        }
    }
}

async fn close_and_hold(socket: Socket) {
    let mut socket = WebSocketStream::from_raw_socket(socket, Role::Server, None).await;
    let closing = Message::Close(Some(close_frame(SERVER_CODE, SERVER_REASON)));
    if socket.send(closing).await.is_ok() {
        future::pending::<()>().await;
    }
}

/// A socket route that chooses `protocol` and serves the socket as
/// `serving` says.
fn socket_route(
    heard: &UnboundedSender<(u16, String)>,
    protocol: &'static str,
    serving: Serving,
) -> MethodRouter {
    let heard = heard.clone();
    websocket::route(move |mut request: RouteRequest| {
        let (heard, serving) = (heard.clone(), serving.clone());
        async move {
            let opening = match websocket::opening(&request) {
                Ok(opening) => opening,
                Err(refusal) => return refusal.into_response(),
            };
            let (response, upgrading) = opening.accept(&mut request, Some(protocol));
            tokio::spawn(async move {
                if let Ok(socket) = upgrading.opened().await {
                    serve(socket, heard, serving).await;
                }
            });
            response
        }
    })
}

/// Socket routes that echo, that close after the first message, that
/// stall, that close and hold, that refuse, and that choose a subprotocol
/// never offered.
fn routes(heard: &UnboundedSender<(u16, String)>) -> Router {
    let socket_route = |protocol, serving| socket_route(heard, protocol, serving);
    Router::new()
        .route(SOCKET_PATH, socket_route(SOCKET_PROTOCOL, Serving::Echoes))
        .route(
            CLOSING_PATH,
            socket_route(SOCKET_PROTOCOL, Serving::ClosesFirst),
        )
        .route(STALLED_PATH, socket_route(SOCKET_PROTOCOL, Serving::Stalls))
        .route(
            CLOSE_HELD_PATH,
            socket_route(SOCKET_PROTOCOL, Serving::ClosesAndHolds),
        )
        .route(
            WRONG_PROTOCOL_PATH,
            socket_route(OTHER_PROTOCOL, Serving::Echoes),
        )
        .route(
            REFUSING_PATH,
            websocket::route(|| async { StatusCode::UNAUTHORIZED }),
        )
}

/// Sends `text` and waits for its echo.
async fn echoed(
    socket: &QuicSocket,
    told: &mut UnboundedReceiver<SocketEvent>,
    message: &str,
) -> SocketEvent {
    socket.send_text(message.to_owned()).unwrap();
    next(told).await
}

/// What a socket sends before it opened waits for it, then text and binary
/// messages cross both ways.
#[tokio::test]
async fn a_native_socket_carries_text_and_binary_both_ways() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let (socket, mut told) = hub.open(SOCKET_PATH);

    socket.send_text(MESSAGE.to_owned()).unwrap();
    assert_eq!(next(&mut told).await, opened());
    socket.send_binary(BINARY.to_vec()).unwrap();

    assert_eq!(next(&mut told).await, text(MESSAGE));
    assert_eq!(
        next(&mut told).await,
        SocketEvent::Binary {
            data: BINARY.to_vec()
        }
    );
}

#[tokio::test]
async fn a_native_socket_closed_by_the_app_ends_with_the_server_close_in_turn() {
    let (heard, mut hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let (socket, mut told) = hub.open(SOCKET_PATH);
    assert_eq!(next(&mut told).await, opened());

    socket
        .close_with(Some(CLIENT_CODE), CLIENT_REASON.to_owned())
        .unwrap();

    assert_eq!(
        time::timeout(WAIT, hearing.recv()).await.unwrap(),
        Some((CLIENT_CODE, CLIENT_REASON.to_owned()))
    );
    assert_eq!(
        next(&mut told).await,
        SocketEvent::Closed {
            code: CLIENT_CODE,
            reason: CLIENT_REASON.to_owned(),
            clean: true
        }
    );
}

#[tokio::test]
async fn a_dropped_native_socket_closes_as_going_away() {
    let (heard, mut hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let (socket, mut told) = hub.open(SOCKET_PATH);
    assert_eq!(next(&mut told).await, opened());

    drop(socket);

    assert_eq!(
        time::timeout(WAIT, hearing.recv()).await.unwrap(),
        Some((GOING_AWAY, String::new()))
    );
}

#[tokio::test]
async fn a_native_socket_closed_by_the_server_ends_clean_with_its_code() {
    let (heard, mut hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let (socket, mut told) = hub.open(CLOSING_PATH);
    assert_eq!(next(&mut told).await, opened());

    socket.send_text(MESSAGE.to_owned()).unwrap();

    assert_eq!(
        next(&mut told).await,
        SocketEvent::Closed {
            code: SERVER_CODE,
            reason: SERVER_REASON.to_owned(),
            clean: true
        }
    );
    assert_eq!(
        time::timeout(WAIT, hearing.recv()).await.unwrap(),
        Some((SERVER_CODE, SERVER_REASON.to_owned()))
    );
}

/// A server that sent its close frame and never ends its stream still has
/// the socket end, once the close handshake's time is up, with its code.
#[tokio::test]
async fn a_server_that_closes_and_never_ends_its_stream_still_ends_the_socket() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let (_socket, mut told) = open(&hub.dialer(short_closing()), CLOSE_HELD_PATH);
    assert_eq!(next(&mut told).await, opened());

    assert_eq!(
        next(&mut told).await,
        SocketEvent::Closed {
            code: SERVER_CODE,
            reason: SERVER_REASON.to_owned(),
            clean: true
        }
    );
    assert!(ended(&mut told).await);
}

/// A server that reads nothing holds up the socket's writes, and the app's
/// close, or its drop of the socket, still ends it once the close
/// handshake's time is up, counted from the close.
#[test_case(true ; "closed")]
#[test_case(false ; "dropped")]
#[tokio::test]
async fn a_native_socket_a_server_stalls_ends_in_time_once_closed(closed: bool) {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let (socket, mut told) = open(&hub.dialer(short_closing()), STALLED_PATH);
    assert_eq!(next(&mut told).await, opened());
    let message = vec![0; usize::try_from(MAX_BUFFERED / STALLING_MESSAGES).unwrap()];
    for _ in 0..STALLING_MESSAGES {
        socket.send_binary(message.clone()).unwrap();
    }

    let closing = Instant::now();
    if closed {
        socket
            .close_with(Some(CLIENT_CODE), CLIENT_REASON.to_owned())
            .unwrap();
    } else {
        drop(socket);
    }

    assert_eq!(next(&mut told).await, lost());
    assert!(closing.elapsed() >= SHORT);
    assert!(ended(&mut told).await);
}

/// What a socket holds unsent is bounded: past [`MAX_BUFFERED`] a send is
/// refused and the socket carries on, and once the server took what it
/// held, it takes more.
#[tokio::test]
async fn a_native_socket_refuses_sends_past_what_it_holds_and_carries_on() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    hub.gate.set(Gate::Holding);
    let (socket, mut told) = hub.open(SOCKET_PATH);
    let half = vec![0; usize::try_from(MAX_BUFFERED / 2).unwrap()];

    socket.send_binary(half.clone()).unwrap();
    socket.send_binary(half.clone()).unwrap();
    let refused = socket.send_text(MESSAGE.to_owned());
    let held = socket.buffered_amount();
    hub.gate.set(Gate::Open);

    assert_eq!(
        refused,
        Err(SocketError::Backlogged {
            buffered: MAX_BUFFERED,
            messages: 2
        })
    );
    assert_eq!(held, MAX_BUFFERED);
    assert_eq!(next(&mut told).await, opened());
    for _ in 0..2 {
        assert_eq!(
            next(&mut told).await,
            SocketEvent::Binary { data: half.clone() }
        );
    }
    assert_eq!(socket.buffered_amount(), 0);
    assert_eq!(echoed(&socket, &mut told, MESSAGE).await, text(MESSAGE));
}

/// Sockets to one host share one connection, and closing one leaves the
/// other carrying.
#[tokio::test]
async fn native_sockets_to_one_host_share_a_connection() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let dialer = hub.dialer(generous());
    let (first, mut first_told) = open(&dialer, SOCKET_PATH);
    assert_eq!(next(&mut first_told).await, opened());
    let (second, mut second_told) = open(&dialer, SOCKET_PATH);
    assert_eq!(next(&mut second_told).await, opened());

    first.close_with(None, String::new()).unwrap();
    assert!(matches!(
        next(&mut first_told).await,
        SocketEvent::Closed { clean: true, .. }
    ));

    assert_eq!(
        echoed(&second, &mut second_told, MESSAGE).await,
        text(MESSAGE)
    );
    assert_eq!(hub.connections().len(), 1);
}

/// A connection outlives its last socket by the dialer's linger, then
/// ends gracefully: the hub hears the client's close, or closes it in turn
/// once the client's GOAWAY came.
#[tokio::test]
async fn a_connection_closes_once_it_lingered_without_sockets() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let dialer = hub.dialer(Timing {
        linger: SHORT,
        ..generous()
    });
    let (socket, mut told) = open(&dialer, SOCKET_PATH);
    assert_eq!(next(&mut told).await, opened());

    socket.close_with(None, String::new()).unwrap();
    assert!(matches!(
        next(&mut told).await,
        SocketEvent::Closed { clean: true, .. }
    ));
    let last_closed = Instant::now();

    let connection = hub.connections().remove(0);
    let closed = time::timeout(WAIT, connection.closed()).await.unwrap();
    assert!(
        matches!(
            closed,
            ConnectionError::LocallyClosed
                | ConnectionError::ApplicationClosed(ApplicationClose {
                    error_code: H3_NO_ERROR,
                    ..
                })
        ),
        "{closed:?}"
    );
    assert!(last_closed.elapsed() >= SHORT);
}

/// A socket on a connection that died ends unclean, and the next socket to
/// the host dials a new one.
#[tokio::test]
async fn a_dead_connection_ends_its_sockets_and_the_next_dials_anew() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let dialer = hub.dialer(generous());
    let (_first, mut first_told) = open(&dialer, SOCKET_PATH);
    assert_eq!(next(&mut first_told).await, opened());

    hub.connections()[0].close(H3_NO_ERROR, KILLED);
    assert_eq!(next(&mut first_told).await, lost());
    let (second, mut second_told) = open(&dialer, SOCKET_PATH);

    assert_eq!(next(&mut second_told).await, opened());
    assert_eq!(
        echoed(&second, &mut second_told, MESSAGE).await,
        text(MESSAGE)
    );
    assert_eq!(hub.connections().len(), 2);
}

/// After the network changed, the connection moves to a new UDP socket
/// and its sockets carry on over it, while a later socket dials a
/// connection of its own.
#[tokio::test]
async fn a_native_socket_carries_on_across_a_network_change() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let dialer = hub.dialer(generous());
    let (socket, mut told) = open(&dialer, SOCKET_PATH);
    assert_eq!(next(&mut told).await, opened());
    assert_eq!(echoed(&socket, &mut told, MESSAGE).await, text(MESSAGE));
    let connection = hub.connections().remove(0);
    let before = connection.remote_address();

    dialer.network_changed().unwrap();
    let (later, mut later_told) = open(&dialer, SOCKET_PATH);

    assert_eq!(next(&mut later_told).await, opened());
    assert_eq!(echoed(&socket, &mut told, MESSAGE).await, text(MESSAGE));
    assert_eq!(
        echoed(&later, &mut later_told, MESSAGE).await,
        text(MESSAGE)
    );
    assert_ne!(connection.remote_address(), before);
    assert_eq!(hub.connections().len(), 2);
}

/// A connection without sockets when the network changed closes then,
/// rather than linger on a path no socket takes.
#[tokio::test]
async fn an_unused_connection_closes_as_the_network_changes() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    let dialer = hub.dialer(Timing {
        linger: LONG_LIFETIME,
        ..generous()
    });
    let (socket, mut told) = open(&dialer, SOCKET_PATH);
    assert_eq!(next(&mut told).await, opened());
    socket.close_with(None, String::new()).unwrap();
    assert!(matches!(
        next(&mut told).await,
        SocketEvent::Closed { clean: true, .. }
    ));

    dialer.network_changed().unwrap();

    let connection = hub.connections().remove(0);
    time::timeout(WAIT, connection.closed()).await.unwrap();
}

/// Sockets that open together before any connection to the host is up
/// wait on one dial and share the connection it gives.
#[tokio::test]
async fn native_sockets_opened_together_share_one_dial() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    hub.gate.set(Gate::Holding);
    let dialer = hub.dialer(generous());
    let (_first, mut first_told) = open(&dialer, SOCKET_PATH);
    let (_second, mut second_told) = open(&dialer, SOCKET_PATH);
    hub.gate.forwarded(1).await;

    hub.gate.set(Gate::Open);

    assert_eq!(next(&mut first_told).await, opened());
    assert_eq!(next(&mut second_told).await, opened());
    assert_eq!(hub.connections().len(), 1);
}

/// A socket closed while it waits on a dial it shares leaves the dial to
/// the others, which open on the connection it gives.
#[tokio::test]
async fn a_native_socket_closed_while_its_shared_dial_is_under_way_leaves_it_to_the_others() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    hub.gate.set(Gate::Holding);
    let dialer = hub.dialer(generous());
    let (first, mut first_told) = open(&dialer, SOCKET_PATH);
    let (_second, mut second_told) = open(&dialer, SOCKET_PATH);
    hub.gate.forwarded(1).await;

    first.close_with(None, String::new()).unwrap();
    assert_eq!(next(&mut first_told).await, lost());
    hub.gate.set(Gate::Open);

    assert_eq!(next(&mut second_told).await, opened());
    assert_eq!(hub.connections().len(), 1);
}

/// A connection still in its handshake as the network changes cannot move
/// to the new path, where the old one's answers never come, so its socket
/// dials anew from the new UDP socket and opens.
#[tokio::test]
async fn a_native_socket_mid_dial_as_the_network_changes_opens_on_a_new_connection() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    hub.gate.set(Gate::OneWay);
    let dialer = hub.dialer(opening_in_time());
    let (_socket, mut told) = open(&dialer, SOCKET_PATH);
    hub.gate.forwarded(1).await;

    dialer.network_changed().unwrap();
    hub.gate.set(Gate::Open);

    assert_eq!(next(&mut told).await, opened());
}

/// Guards the network change's order: a dial that starts while the new UDP
/// socket is being made, so from the old one, must still be called off by
/// the change, which forgets dials only once it moved to the new socket.
/// The socket then dials anew from the new socket and opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_native_socket_opened_as_the_network_changes_opens_from_the_new_socket() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    hub.gate.set(Gate::OneWay);
    let dialer = hub.dialer(opening_in_time());
    let mut opening = None;

    dialer
        .network_changed_to(|| {
            opening = Some(open(&dialer, SOCKET_PATH));
            task::block_in_place(|| Handle::current().block_on(hub.gate.forwarded(1)));
            client_socket().and_then(|socket| TokioRuntime.wrap_udp_socket(socket))
        })
        .unwrap();
    hub.gate.set(Gate::Open);

    let (_socket, mut told) = opening.unwrap();
    assert_eq!(next(&mut told).await, opened());
}

/// A close frame from the server while the socket's own writes are held
/// up leaves the reply unsent, so the socket ends unclean.
#[tokio::test]
async fn a_server_close_the_socket_cannot_reply_to_ends_it_unclean() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let told = Arc::new(Notify::new());
    let router = routes(&heard).route(
        CLOSE_TOLD_PATH,
        socket_route(
            &heard,
            SOCKET_PROTOCOL,
            Serving::ClosesWhenTold(Arc::clone(&told)),
        ),
    );
    let hub = Hub::start(router).await;
    let (socket, mut socket_told) = open(&hub.dialer(short_closing()), CLOSE_TOLD_PATH);
    assert_eq!(next(&mut socket_told).await, opened());
    let message = vec![0; usize::try_from(MAX_BUFFERED / STALLING_MESSAGES).unwrap()];
    for _ in 0..STALLING_MESSAGES {
        socket.send_binary(message.clone()).unwrap();
    }

    told.notify_one();

    assert_eq!(next(&mut socket_told).await, lost());
    assert!(ended(&mut socket_told).await);
}

/// Once the server answered, the opening may have spent its ticket, so a
/// socket it refused, or answered with a subprotocol never offered, fails
/// as a WebSocket does, rather than leave a platform WebSocket to try.
#[test_case(REFUSING_PATH ; "refused")]
#[test_case(MISSING_PATH ; "not_found")]
#[test_case(WRONG_PROTOCOL_PATH ; "protocol_not_offered")]
#[tokio::test]
async fn a_native_socket_the_server_answered_and_refused_fails_unclean(path: &str) {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;

    let (_socket, mut told) = hub.open(path);

    assert_eq!(next(&mut told).await, lost());
    assert!(ended(&mut told).await);
}

/// With UDP blocked the connection never starts, so a platform WebSocket
/// may carry the socket instead.
#[tokio::test]
async fn a_native_socket_with_udp_blocked_is_unanswered() {
    let (heard, _hearing): Heard = mpsc::unbounded_channel();
    let hub = Hub::start(routes(&heard)).await;
    hub.gate.set(Gate::Closed);

    let (_socket, mut told) = open(
        &hub.dialer(Timing {
            open_within: SHORT,
            ..Timing::default()
        }),
        SOCKET_PATH,
    );

    assert!(matches!(
        next(&mut told).await,
        SocketEvent::Unanswered {
            unreached: Unreached::TimedOut,
            ..
        }
    ));
    assert!(ended(&mut told).await);
}
