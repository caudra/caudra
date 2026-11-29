//! One HTTP/3 connection served straight over loopback QUIC, with no relay
//! or tunnel between: what its streams and its setup and drain bound.

use std::convert::Infallible;
use std::future::poll_fn;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request as RouteRequest;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt, future, stream};
use h3::ConnectionState;
use h3::client::{RequestStream, SendRequest};
use h3::error::Code;
use h3_quinn::{BidiStream, OpenStreams};
use http::header::{CONTENT_LENGTH, SEC_WEBSOCKET_PROTOCOL};
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode};
use hyper::body::{Body as HttpBody, Buf, Bytes, Frame};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{
    ClientConfig as QuinnClientConfig, Connection, ConnectionError, Endpoint,
    ServerConfig as QuinnServerConfig, TransportConfig, VarInt,
};
use rcgen::generate_simple_self_signed;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::version::TLS13;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use test_case::test_case;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_util::sync::CancellationToken;
use tracing::Level;

use super::sockets::PROTOCOLS_PARAMETER;
use super::test_client::{self, ClientSettings, Driver, Opened, Requests};
use super::udp_gate::{Gate, UdpGate};
use super::{H3_ALPN, H3_NO_ERROR, NO_VALID_HEAD, serve_http3, transport};
use crate::ConnectPath;
use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
use crate::websocket::{self, WEBSOCKET};
use caudra_proxy::tls::crypto_provider;

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const SERVER_NAME: &str = "localhost";
const WAIT: Duration = Duration::from_secs(20);
const LONG_LIFETIME: Duration = Duration::from_secs(3600);
const ECHO_PATH: &str = "/echo";
const SLOW_PATH: &str = "/slow";
const FIRST_CHUNK: &[u8] = b"first";
const LAST_CHUNK: &[u8] = b"last";
const BODY: &[u8] = b"a request body";
const TRAILER: &str = "x-checksum";
const TRAILER_VALUE: &str = "abc123";
/// A HEADERS frame header whose length, a four-byte varint, is past any
/// field section the server takes.
const LONG_HEADERS_FRAME: [u8; 5] = [0x01, 0x80, 0x10, 0x00, 0x00];
/// How long a test lets a client that stalls the setup hold it.
const STALLED_SETUP: Duration = Duration::from_millis(100);
/// A control stream with empty SETTINGS, then a GOAWAY of one byte that
/// starts a two-byte integer, which h3 would wait past the frame's end for.
const GOAWAY_CUT_SHORT: [u8; 6] = [0x00, 0x04, 0x00, 0x07, 0x01, 0x40];
/// The datagrams the server sends after a response's last byte that a
/// client never sees: the one carrying it, and the probe that sends it again.
const LOST_DATAGRAMS: usize = 2;
/// A request for `POST https://localhost/echo` as a HEADERS frame, its
/// fields from QPACK's static table (RFC 9204 appendix A): `:method POST`,
/// `:scheme https`, then `:authority` and `:path` as literals.
const ECHO_HEADERS_FRAME: &[u8] = &[
    0x01, 0x16, 0x00, 0x00, 0xd4, 0xd7, 0x50, 0x09, b'l', b'o', b'c', b'a', b'l', b'h', b'o', b's',
    b't', 0x51, 0x05, b'/', b'e', b'c', b'h', b'o',
];
/// A DATA frame that declares five bytes and carries two.
const DATA_CUT_SHORT: &[u8] = &[0x00, 0x05, b'f', b'i'];
/// The first byte of a two-byte unidirectional stream type.
const STREAM_TYPE_CUT_SHORT: [u8; 1] = [0x40];
const SOCKET_PATH: &str = "/socket";
const MISSING_PATH: &str = "/missing";
const STALLED_REFUSAL_PATH: &str = "/stalled-refusal";
const SOCKET_PROTOCOL: &str = "caudra.echo";
const ORIGIN: &str = "https://localhost";
const MESSAGE: &str = "a message over HTTP/3";
/// How long a test lets a WebTransport session go without its socket.
const SESSION_WITHIN: Duration = Duration::from_secs(1);
const HEADERS_FRAME_TYPE: u8 = 0x01;
/// A QPACK field line with a literal name (RFC 9204 section 4.5.6), and the
/// bits of its first byte that start the name's length.
const LITERAL_NAME: u8 = 0x20;
const NAME_LENGTH_BITS: u32 = 3;
const VALUE_LENGTH_BITS: u32 = 7;
/// What a QPACK integer's bytes past the prefix carry (RFC 7541 section 5.1).
const CONTINUED: usize = 0x80;
const METHOD: &str = ":method";
const SCHEME: &str = ":scheme";
const AUTHORITY: &str = ":authority";
const PATH: &str = ":path";
const PROTOCOL: &str = ":protocol";
const HTTPS: &str = "https";
const CONNECT: &str = "CONNECT";
const GET: &str = "GET";
const WEBTRANSPORT: &str = "webtransport";
const LEAKED_TICKET: &str = "LeakedTicketSentinel0123456789";
/// What makes a path or a field value unreadable: a space, and a control
/// character.
const NOT_IN_A_PATH: &str = " x";
const NOT_IN_A_FIELD: &str = "\u{1}";

static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static LOGGED: Notify = Notify::const_new();

/// Where a malformed opening carries its ticket.
#[derive(Debug)]
enum TicketIn {
    Path,
    Subprotocols,
}

/// How a client that never lets the server open its streams ends.
#[derive(Debug)]
enum Ended {
    Deadline,
    Stop,
}

/// An HTTP/3 connection a test drives from the client side.
struct Served {
    client: Connection,
    stop: CancellationToken,
    served: JoinHandle<()>,
    /// What passes between the client and the server.
    gate: UdpGate,
    _endpoints: (Endpoint, Endpoint),
}

impl Served {
    async fn start(
        router: Router,
        client_transport: TransportConfig,
        setup_within: Duration,
    ) -> Self {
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
        let mut server_config =
            QuinnServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));
        server_config.transport_config(Arc::new(transport()));
        let server = Endpoint::server(server_config, SocketAddr::new(LOOPBACK, 0)).unwrap();

        let mut roots = RootCertStore::empty();
        roots.add(certificate.cert.der().clone()).unwrap();
        let mut tls = ClientConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![H3_ALPN.to_vec()];
        let mut client_config =
            QuinnClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
        client_config.transport_config(Arc::new(client_transport));
        let client_endpoint = Endpoint::client(SocketAddr::new(LOOPBACK, 0)).unwrap();
        let gate = UdpGate::start(server.local_addr().unwrap(), Gate::Open).await;

        let connecting = client_endpoint
            .connect_with(client_config, gate.address, SERVER_NAME)
            .unwrap();
        let incoming = server.accept().await.unwrap();
        let peer = incoming.remote_address();
        let accepted = incoming.await.unwrap();
        let client = connecting.await.unwrap();
        let stop = CancellationToken::new();
        let served = tokio::spawn(serve_http3(
            accepted,
            peer,
            ConnectPath::Relayed,
            router,
            LONG_LIFETIME,
            setup_within,
            stop.clone(),
        ));
        Self {
            client,
            stop,
            served,
            gate,
            _endpoints: (server, client_endpoint),
        }
    }

    async fn requests(&self) -> SendRequest<OpenStreams, Bytes> {
        let (mut driver, requests) =
            h3::client::new(h3_quinn::Connection::new(self.client.clone()))
                .await
                .unwrap();
        tokio::spawn(async move { driver.wait_idle().await });
        requests
    }

    /// Requests on the connection, whose client sends GOAWAY once `goaway`
    /// fires.
    async fn requests_until(
        &self,
        goaway: oneshot::Receiver<()>,
    ) -> SendRequest<OpenStreams, Bytes> {
        let (mut driver, requests) =
            h3::client::new(h3_quinn::Connection::new(self.client.clone()))
                .await
                .unwrap();
        tokio::spawn(async move {
            tokio::select! {
                _ = driver.wait_idle() => return,
                _ = goaway => {}
            }
            if driver.shutdown(0).await.is_ok() {
                driver.wait_idle().await;
            }
        });
        requests
    }
}

/// A body of one chunk, then trailers.
struct WithTrailers {
    data: Option<Bytes>,
    trailers: Option<HeaderMap>,
}

impl HttpBody for WithTrailers {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let body = self.get_mut();
        let frame = match body.data.take() {
            Some(data) => Some(Frame::data(data)),
            None => body.trailers.take().map(Frame::trailers),
        };
        Poll::Ready(frame.map(Ok))
    }
}

/// Answers with the request's body and its trailers.
async fn echo(request: Request<Body>) -> Response<Body> {
    let mut body = request.into_body();
    let mut data = Vec::new();
    let mut trailers = None;
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        match frame.unwrap().into_data() {
            Ok(chunk) => data.extend_from_slice(&chunk),
            Err(frame) => trailers = frame.into_trailers().ok(),
        }
    }
    Response::new(Body::new(WithTrailers {
        data: Some(Bytes::from(data)),
        trailers,
    }))
}

fn trailers() -> HeaderMap {
    HeaderMap::from_iter([(
        TRAILER.parse().unwrap(),
        HeaderValue::from_static(TRAILER_VALUE),
    )])
}

fn url(path: &str) -> String {
    format!("https://{SERVER_NAME}{path}")
}

#[tokio::test]
async fn trailers_cross_in_both_directions() {
    let served = Served::start(
        Router::new().route(ECHO_PATH, post(echo)),
        TransportConfig::default(),
        WAIT,
    )
    .await;
    let mut requests = served.requests().await;

    let mut stream = requests
        .send_request(Request::post(url(ECHO_PATH)).body(()).unwrap())
        .await
        .unwrap();
    stream.send_data(Bytes::from_static(BODY)).await.unwrap();
    stream.send_trailers(trailers()).await.unwrap();
    stream.finish().await.unwrap();
    let response = stream.recv_response().await.unwrap();
    let mut body = Vec::new();
    while let Some(mut chunk) = stream.recv_data().await.unwrap() {
        body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
    }
    let echoed = stream.recv_trailers().await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body, BODY);
    assert_eq!(echoed, Some(trailers()));
}

#[tokio::test]
async fn a_long_headers_frame_ends_its_stream_before_the_server_buffers_it() {
    let served = Served::start(Router::new(), TransportConfig::default(), WAIT).await;
    let _requests = served.requests().await;

    let (mut send, _receive) = served.client.open_bi().await.unwrap();
    send.write_all(&LONG_HEADERS_FRAME).await.unwrap();
    let stopped = time::timeout(WAIT, send.stopped()).await.unwrap();

    assert_eq!(
        stopped.unwrap(),
        Some(VarInt::from_u64(u64::from(Code::H3_EXCESSIVE_LOAD)).unwrap())
    );
    assert!(served.client.close_reason().is_none());
}

#[tokio::test]
async fn empty_data_frames_leave_the_body_whole() {
    let served = Served::start(
        Router::new().route(ECHO_PATH, post(echo)),
        TransportConfig::default(),
        WAIT,
    )
    .await;
    let mut requests = served.requests().await;
    let body = [FIRST_CHUNK, LAST_CHUNK].concat();

    let mut stream = requests
        .send_request(
            Request::post(url(ECHO_PATH))
                .header(CONTENT_LENGTH, body.len())
                .body(())
                .unwrap(),
        )
        .await
        .unwrap();
    for chunk in [FIRST_CHUNK, &[], LAST_CHUNK, &[]] {
        stream
            .send_data(Bytes::copy_from_slice(chunk))
            .await
            .unwrap();
    }
    stream.send_trailers(trailers()).await.unwrap();
    stream.finish().await.unwrap();
    let response = stream.recv_response().await.unwrap();
    let mut echoed = Vec::new();
    while let Some(mut chunk) = stream.recv_data().await.unwrap() {
        echoed.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
    }

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(echoed, body);
    assert_eq!(stream.recv_trailers().await.unwrap(), Some(trailers()));
}

#[tokio::test]
async fn a_control_frame_that_does_not_fill_its_length_closes_the_connection() {
    let served = Served::start(Router::new(), TransportConfig::default(), WAIT).await;

    let mut control = served.client.open_uni().await.unwrap();
    control.write_all(&GOAWAY_CUT_SHORT).await.unwrap();
    let closed = time::timeout(WAIT, served.client.closed()).await.unwrap();

    assert!(
        matches!(
            &closed,
            ConnectionError::ApplicationClosed(close)
                if close.error_code == VarInt::from_u64(u64::from(Code::H3_FRAME_ERROR)).unwrap()
        ),
        "{closed:?}"
    );
}

/// The stream ends after h3 read the start of a DATA frame's payload, which
/// h3 alone takes for the body's end.
#[tokio::test]
async fn a_request_cut_off_inside_a_frame_closes_the_connection() {
    let (read, was_read) = oneshot::channel();
    let read = Arc::new(Mutex::new(Some(read)));
    let router = Router::new().route(
        ECHO_PATH,
        post(move |mut body: Body| async move {
            let read = read.lock().unwrap().take().unwrap();
            if let Some(Ok(_)) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
                read.send(()).unwrap();
            }
            while let Some(Ok(_)) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {}
        }),
    );
    let served = Served::start(router, TransportConfig::default(), WAIT).await;
    let _requests = served.requests().await;

    let (mut send, _receive) = served.client.open_bi().await.unwrap();
    send.write_all(&[ECHO_HEADERS_FRAME, DATA_CUT_SHORT].concat())
        .await
        .unwrap();
    was_read.await.unwrap();
    send.finish().unwrap();
    let closed = time::timeout(WAIT, served.client.closed()).await.unwrap();

    assert!(
        matches!(
            &closed,
            ConnectionError::ApplicationClosed(close)
                if close.error_code == VarInt::from_u64(u64::from(Code::H3_FRAME_ERROR)).unwrap()
        ),
        "{closed:?}"
    );
    time::timeout(WAIT, served.served).await.unwrap().unwrap();
}

/// The server holds the unidirectional stream with its end before it
/// accepts the request, and h3 reads every stream it holds first.
#[tokio::test]
async fn a_unidirectional_stream_that_ends_inside_its_type_is_ignored() {
    let served = Served::start(
        Router::new().route(ECHO_PATH, post(echo)),
        TransportConfig::default(),
        WAIT,
    )
    .await;
    let mut requests = served.requests().await;

    let mut cut_short = served.client.open_uni().await.unwrap();
    cut_short.write_all(&STREAM_TYPE_CUT_SHORT).await.unwrap();
    cut_short.finish().unwrap();
    time::timeout(WAIT, cut_short.stopped())
        .await
        .unwrap()
        .unwrap();
    let mut stream = requests
        .send_request(Request::post(url(ECHO_PATH)).body(()).unwrap())
        .await
        .unwrap();
    stream.send_data(Bytes::from_static(BODY)).await.unwrap();
    stream.finish().await.unwrap();
    let response = stream.recv_response().await.unwrap();
    let mut echoed = Vec::new();
    while let Some(mut chunk) = stream.recv_data().await.unwrap() {
        echoed.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
    }

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(echoed, BODY);
    assert!(served.client.close_reason().is_none());
}

/// A slow response whose last chunk was accepted, its last chunk and end,
/// and a signal once the router's body ended.
fn slow_response() -> (
    Router,
    oneshot::Receiver<()>,
    oneshot::Sender<()>,
    oneshot::Receiver<()>,
) {
    let (entered, was_entered) = oneshot::channel();
    let (release, released) = oneshot::channel::<()>();
    let (ended, body_ended) = oneshot::channel();
    let held = Arc::new(Mutex::new(Some((entered, released, ended))));
    let router = Router::new().route(
        SLOW_PATH,
        get(move || {
            let (entered, released, ended) = held.lock().unwrap().take().unwrap();
            async move {
                entered.send(()).unwrap();
                let rest = async move {
                    let _ = released.await;
                    Ok::<_, Infallible>(Bytes::from_static(LAST_CHUNK))
                };
                let first =
                    stream::once(async { Ok::<_, Infallible>(Bytes::from_static(FIRST_CHUNK)) });
                let end = stream::once(async move {
                    let _ = ended.send(());
                })
                .filter_map(|()| future::ready(None));
                Body::from_stream(first.chain(stream::once(rest)).chain(end))
            }
        }),
    );
    (router, was_entered, release, body_ended)
}

/// Reads what is left of a response after its first chunk, once the gate
/// lost its last chunk and end and opened again.
async fn rest_of_the_body(
    served: &Served,
    stream: &mut RequestStream<BidiStream<Bytes>, Bytes>,
    mut first: impl Buf,
    body_ended: oneshot::Receiver<()>,
) -> Vec<u8> {
    body_ended.await.unwrap();
    let lost = served.gate.returned_so_far() + LOST_DATAGRAMS;
    time::timeout(WAIT, served.gate.returned(lost))
        .await
        .unwrap();
    served.gate.set(Gate::Open);
    let mut body = first.copy_to_bytes(first.remaining()).to_vec();
    while let Some(mut chunk) = time::timeout(WAIT, stream.recv_data())
        .await
        .unwrap()
        .unwrap()
    {
        body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
    }
    body
}

/// The client says GOAWAY while a response is under way, and its last chunk
/// and end are lost on the way, so only a server that waits for the client
/// to have them sends them again before it closes.
#[tokio::test]
async fn a_response_reaches_a_client_that_said_goaway() {
    let (router, was_entered, release, body_ended) = slow_response();
    let served = Served::start(router, TransportConfig::default(), WAIT).await;
    let (goaway, said_goaway) = oneshot::channel();
    let mut requests = served.requests_until(said_goaway).await;
    let mut stream = requests
        .send_request(Request::get(url(SLOW_PATH)).body(()).unwrap())
        .await
        .unwrap();
    stream.finish().await.unwrap();
    was_entered.await.unwrap();
    let response = stream.recv_response().await.unwrap();
    let first = stream.recv_data().await.unwrap().unwrap();

    served.gate.set(Gate::OneWay);
    goaway.send(()).unwrap();
    release.send(()).unwrap();
    let body = rest_of_the_body(&served, &mut stream, first, body_ended).await;
    served.client.close(H3_NO_ERROR, &[]);

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body, [FIRST_CHUNK, LAST_CHUNK].concat());
    time::timeout(WAIT, served.served).await.unwrap().unwrap();
}

/// The response's last chunk and its end are lost on the way while the
/// connection drains, so only a server that waits for the client to have
/// them sends them again before it closes.
#[tokio::test]
async fn an_accepted_response_reaches_its_client_while_the_connection_drains() {
    let (router, was_entered, release, body_ended) = slow_response();
    let served = Served::start(router, TransportConfig::default(), WAIT).await;
    let mut requests = served.requests().await;
    let mut stream = requests
        .send_request(Request::get(url(SLOW_PATH)).body(()).unwrap())
        .await
        .unwrap();
    stream.finish().await.unwrap();
    was_entered.await.unwrap();
    let response = stream.recv_response().await.unwrap();
    let first = stream.recv_data().await.unwrap().unwrap();

    served.gate.set(Gate::Closed);
    served.stop.cancel();
    release.send(()).unwrap();
    let body = rest_of_the_body(&served, &mut stream, first, body_ended).await;
    served.client.close(H3_NO_ERROR, &[]);

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body, [FIRST_CHUNK, LAST_CHUNK].concat());
    time::timeout(WAIT, served.served).await.unwrap().unwrap();
}

#[test_case(Ended::Deadline, STALLED_SETUP ; "deadline")]
#[test_case(Ended::Stop, WAIT ; "stop")]
#[tokio::test]
async fn a_client_that_stalls_the_setup_is_let_go(ended: Ended, setup_within: Duration) {
    let mut stalling = TransportConfig::default();
    stalling.max_concurrent_uni_streams(VarInt::from_u32(0));
    let served = Served::start(Router::new(), stalling, setup_within).await;

    if matches!(ended, Ended::Stop) {
        served.stop.cancel();
    }
    let closed = time::timeout(WAIT, served.client.closed()).await.unwrap();

    assert!(
        matches!(&closed, ConnectionError::ApplicationClosed(close) if close.error_code == H3_NO_ERROR),
        "{closed:?}"
    );
    time::timeout(WAIT, served.served).await.unwrap().unwrap();
}

/// A socket route that sends back every message.
fn echo_socket() -> Router {
    Router::new().route(
        SOCKET_PATH,
        websocket::route(|mut request: RouteRequest| async move {
            let opening = match websocket::opening(&request) {
                Ok(opening) => opening,
                Err(refusal) => return refusal.into_response(),
            };
            let (response, upgrading) = opening.accept(&mut request, Some(SOCKET_PROTOCOL));
            tokio::spawn(async move { echo_messages(upgrading.opened().await.unwrap()).await });
            response
        })
        .merge(post(echo)),
    )
}

/// Sends a message on `socket` and reads it back.
async fn echoed<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> Message {
    socket.send(Message::text(MESSAGE)).await.unwrap();
    time::timeout(WAIT, socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

async fn open(requests: &mut Requests, path: &str, webtransport: bool) -> (StatusCode, Opened) {
    let (response, opened) =
        test_client::open(requests, &url(path), ORIGIN, SOCKET_PROTOCOL, webtransport).await;
    (response.status(), opened)
}

async fn echo_body(requests: &mut Requests) -> Vec<u8> {
    let mut stream = requests
        .send_request(Request::post(url(SOCKET_PATH)).body(()).unwrap())
        .await
        .unwrap();
    stream.send_data(Bytes::from_static(BODY)).await.unwrap();
    stream.finish().await.unwrap();
    assert_eq!(
        stream.recv_response().await.unwrap().status(),
        StatusCode::OK
    );
    let mut body = Vec::new();
    while let Some(mut chunk) = stream.recv_data().await.unwrap() {
        body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
    }
    body
}

#[tokio::test]
async fn a_websocket_opens_over_extended_connect() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let mut requests = test_client::requests(served.client.clone()).await;

    let (response, opened) = test_client::open(
        &mut requests,
        &url(SOCKET_PATH),
        ORIGIN,
        SOCKET_PROTOCOL,
        false,
    )
    .await;
    let mut socket = test_client::request_socket(opened).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[SEC_WEBSOCKET_PROTOCOL], SOCKET_PROTOCOL);
    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));
    assert_eq!(echo_body(&mut requests).await, BODY);
}

/// The session takes the connection over, which still answers requests.
#[tokio::test]
async fn a_webtransport_session_carries_a_websocket_on_its_first_stream() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let mut requests = test_client::requests(served.client.clone()).await;

    let (status, opened) = open(&mut requests, SOCKET_PATH, true).await;
    let mut socket = test_client::webtransport_socket(&served.client, &opened).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));
    assert_eq!(echo_body(&mut requests).await, BODY);
    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));
}

#[tokio::test]
async fn a_connection_carries_one_webtransport_session() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let mut requests = test_client::requests(served.client.clone()).await;
    let (_, opened) = open(&mut requests, SOCKET_PATH, true).await;
    let mut socket = test_client::webtransport_socket(&served.client, &opened).await;

    let (second, _) = open(&mut requests, SOCKET_PATH, true).await;

    assert_eq!(second, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));
}

/// A refused opening leaves the connection as it was, which a later
/// session can take.
#[tokio::test]
async fn a_webtransport_opening_hears_what_its_route_answers() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let mut requests = test_client::requests(served.client.clone()).await;

    let (refused, _) = open(&mut requests, MISSING_PATH, true).await;
    let (status, opened) = open(&mut requests, SOCKET_PATH, true).await;
    assert_eq!(refused, StatusCode::NOT_FOUND);
    assert_eq!(status, StatusCode::OK);
    let mut socket = test_client::webtransport_socket(&served.client, &opened).await;

    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));
}

/// A refusal whose answer never ends holds nothing of the session, which a
/// later opening on the connection takes.
#[tokio::test]
async fn a_webtransport_refusal_still_being_answered_leaves_the_session_free() {
    let router = echo_socket().route(
        STALLED_REFUSAL_PATH,
        websocket::route(|| async {
            let endless = stream::pending::<Result<Bytes, Infallible>>();
            (StatusCode::FORBIDDEN, Body::from_stream(endless))
        }),
    );
    let served = Served::start(router, TransportConfig::default(), WAIT).await;
    let mut requests = test_client::requests(served.client.clone()).await;

    let (refused, _refusal) = open(&mut requests, STALLED_REFUSAL_PATH, true).await;
    let (status, opened) = open(&mut requests, SOCKET_PATH, true).await;
    assert_eq!(refused, StatusCode::FORBIDDEN);
    assert_eq!(status, StatusCode::OK);
    let mut socket = test_client::webtransport_socket(&served.client, &opened).await;

    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));
}

#[tokio::test]
async fn webtransport_from_a_client_that_did_not_enable_it_is_refused() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let (mut driver, mut requests) = h3::client::builder()
        .enable_extended_connect(true)
        .build::<_, _, Bytes>(h3_quinn::Connection::new(served.client.clone()))
        .await
        .unwrap();
    tokio::spawn(async move { driver.wait_idle().await });

    let mut stream = requests
        .send_request(
            Request::connect(url(SOCKET_PATH))
                .extension(h3::ext::Protocol::WEB_TRANSPORT)
                .body(())
                .unwrap(),
        )
        .await
        .unwrap();
    let response = stream.recv_response().await.unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(served.client.close_reason().is_none());
}

/// Sends back every message `socket` gets.
async fn echo_messages(socket: websocket::Socket) {
    let mut socket = WebSocketStream::from_raw_socket(socket, Role::Server, None).await;
    while let Some(Ok(message)) = socket.next().await {
        if message.is_close() || socket.send(message).await.is_err() {
            return;
        }
    }
}

/// A socket route that lets each opening open once the test adds a permit
/// to `release`, and tells the test of each opening it takes and whether
/// its socket opened. An open socket sends back every message.
struct Gated {
    release: Arc<Semaphore>,
    entered: mpsc::UnboundedReceiver<()>,
    opened: mpsc::UnboundedReceiver<bool>,
    /// Says when a route lets go of what it holds, as a linked node's
    /// route lets go of its hold on the node.
    let_go: mpsc::UnboundedReceiver<()>,
}

/// What a gated route holds while it runs.
struct RouteHold(mpsc::UnboundedSender<()>);

impl Drop for RouteHold {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

fn gated_socket() -> (Router, Gated) {
    let release = Arc::new(Semaphore::new(0));
    let (entered, was_entered) = mpsc::unbounded_channel();
    let (opened, was_opened) = mpsc::unbounded_channel();
    let (let_go, was_let_go) = mpsc::unbounded_channel();
    let gate = Arc::clone(&release);
    let router = Router::new().route(
        SOCKET_PATH,
        websocket::route(move |mut request: RouteRequest| {
            let (gate, entered, opened) = (Arc::clone(&gate), entered.clone(), opened.clone());
            let hold = RouteHold(let_go.clone());
            async move {
                let _hold = hold;
                entered.send(()).unwrap();
                gate.acquire().await.unwrap().forget();
                let (response, upgrading) = websocket::opening(&request)
                    .unwrap()
                    .accept(&mut request, Some(SOCKET_PROTOCOL));
                tokio::spawn(async move {
                    match upgrading.opened().await {
                        Ok(socket) => {
                            opened.send(true).unwrap();
                            echo_messages(socket).await;
                        }
                        Err(_) => opened.send(false).unwrap(),
                    }
                });
                response
            }
        }),
    );
    let gated = Gated {
        release,
        entered: was_entered,
        opened: was_opened,
        let_go: was_let_go,
    };
    (router, gated)
}

/// Polls `driver` until the server's GOAWAY reached it, then leaves it to
/// run.
async fn goaway(mut driver: Driver, requests: &Requests) {
    let said = poll_fn(|cx| match driver.poll_close(cx) {
        Poll::Ready(error) => panic!("the connection closed before GOAWAY: {error}"),
        Poll::Pending if requests.is_closing() => Poll::Ready(()),
        Poll::Pending => Poll::Pending,
    });
    time::timeout(WAIT, said).await.unwrap();
    tokio::spawn(async move { driver.wait_idle().await });
}

/// `value` as a QPACK integer after `flags`, in a prefix of `bits` bits.
fn prefixed(block: &mut Vec<u8>, flags: u8, bits: u32, value: usize) {
    let largest = (1 << bits) - 1;
    if value < largest {
        block.push(flags | value as u8);
        return;
    }
    block.push(flags | largest as u8);
    let mut rest = value - largest;
    while rest >= CONTINUED {
        block.push(((rest % CONTINUED) | CONTINUED) as u8);
        rest /= CONTINUED;
    }
    block.push(rest as u8);
}

/// A HEADERS frame of `fields`, each a literal of its own, as h3's client
/// would never send them.
fn headers_frame(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut block = vec![0, 0];
    for (name, value) in fields {
        prefixed(&mut block, LITERAL_NAME, NAME_LENGTH_BITS, name.len());
        block.extend_from_slice(name.as_bytes());
        prefixed(&mut block, 0, VALUE_LENGTH_BITS, value.len());
        block.extend_from_slice(value.as_bytes());
    }
    let mut frame = vec![HEADERS_FRAME_TYPE];
    frame.extend(test_client::varint(block.len() as u64));
    frame.extend(block);
    frame
}

/// Every log line, captured for the one test that installs it.
struct CapturedLogs;

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        LOGS.lock().unwrap().extend_from_slice(bytes);
        LOGGED.notify_one();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Every line logged, once one holds `wanted`.
async fn logged(wanted: &str) -> String {
    loop {
        let logs = String::from_utf8_lossy(&LOGS.lock().unwrap()).into_owned();
        if logs.contains(wanted) {
            return logs;
        }
        LOGGED.notified().await;
    }
}

/// `text`'s bytes as `{:?}` writes a byte slice's, without the brackets.
fn decimal(text: &str) -> String {
    text.bytes()
        .map(|byte| byte.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// An opening that comes while another holds the connection's session is
/// refused before its route sees it, so its ticket stays unspent.
#[tokio::test]
async fn a_second_webtransport_opening_is_refused_before_its_route() {
    let (router, mut gated) = gated_socket();
    let served = Served::start(router, TransportConfig::default(), WAIT).await;
    let mut requests = test_client::requests(served.client.clone()).await;
    let mut first = requests.clone();
    let first = tokio::spawn(async move { open(&mut first, SOCKET_PATH, true).await });
    gated.entered.recv().await.unwrap();

    let (second, _) = open(&mut requests, SOCKET_PATH, true).await;
    gated.release.add_permits(1);
    let (first, opened) = first.await.unwrap();
    let mut socket = test_client::webtransport_socket(&served.client, &opened).await;

    assert_eq!(second, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(first, StatusCode::OK);
    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));
    assert!(gated.entered.try_recv().is_err());
}

/// A session that opens no socket in time, or before the connection
/// drains, lets its route go.
#[test_case(Ended::Deadline, SESSION_WITHIN ; "deadline")]
#[test_case(Ended::Stop, WAIT ; "stop")]
#[tokio::test]
async fn a_webtransport_session_without_its_socket_lets_its_route_go(
    ended: Ended,
    within: Duration,
) {
    let (router, mut gated) = gated_socket();
    gated.release.add_permits(1);
    let served = Served::start(router, TransportConfig::default(), within).await;
    let mut requests = test_client::requests(served.client.clone()).await;

    let (status, _opened) = open(&mut requests, SOCKET_PATH, true).await;
    if matches!(ended, Ended::Stop) {
        served.stop.cancel();
    }
    let opened = time::timeout(WAIT, gated.opened.recv()).await.unwrap();

    assert_eq!(status, StatusCode::OK);
    assert_eq!(opened, Some(false));
}

/// An opening whose route never answers, as one to a stalled linked node,
/// ends within the setup time, or once the connection drains, and drops its
/// route, which lets go of what it holds.
#[test_case(Ended::Deadline, SESSION_WITHIN ; "deadline")]
#[test_case(Ended::Stop, WAIT ; "stop")]
#[tokio::test]
async fn a_webtransport_opening_whose_route_never_answers_lets_it_go(
    ended: Ended,
    within: Duration,
) {
    let (router, mut gated) = gated_socket();
    let served = Served::start(router, TransportConfig::default(), within).await;
    let requests = test_client::requests(served.client.clone()).await;
    let mut opening = requests.clone();
    let opening = tokio::spawn(async move { open(&mut opening, SOCKET_PATH, true).await.0 });
    gated.entered.recv().await.unwrap();

    if matches!(ended, Ended::Stop) {
        served.stop.cancel();
    }
    let status = time::timeout(WAIT, opening).await.unwrap().unwrap();
    let let_go = time::timeout(WAIT, gated.let_go.recv()).await.unwrap();

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(let_go, Some(()));
}

/// An opening that waits for the client's SETTINGS is refused once the
/// connection drains.
#[tokio::test]
async fn a_webtransport_opening_waiting_for_the_client_settings_is_refused_on_drain() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let (mut driver, requests) =
        test_client::connect(served.client.clone(), ClientSettings::Withheld).await;
    tokio::spawn(async move { driver.wait_idle().await });
    let mut sent = requests.clone();
    let mut opening =
        test_client::send_opening(&mut sent, &url(SOCKET_PATH), ORIGIN, SOCKET_PROTOCOL, true)
            .await;
    echo_body(&mut sent).await;

    served.stop.cancel();
    let answer = time::timeout(WAIT, opening.recv_response()).await.unwrap();

    assert_eq!(answer.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
}

/// A connection that carries a session drains as any other: GOAWAY, then
/// the drain budget for what it holds.
#[tokio::test]
async fn a_connection_that_carries_a_webtransport_session_drains_with_goaway() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let (driver, mut requests) =
        test_client::connect(served.client.clone(), ClientSettings::Sent).await;
    let (_, opened) = open(&mut requests, SOCKET_PATH, true).await;
    let mut socket = test_client::webtransport_socket(&served.client, &opened).await;
    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));

    served.stop.cancel();
    goaway(driver, &requests).await;

    time::timeout(WAIT, served.served).await.unwrap().unwrap();
}

/// A client's SETTINGS come on a stream of their own, which can arrive after
/// its first request, and an opening that came first still opens.
#[tokio::test]
async fn a_webtransport_opening_before_the_client_settings_opens() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let (mut driver, requests) =
        test_client::connect(served.client.clone(), ClientSettings::Withheld).await;
    tokio::spawn(async move { driver.wait_idle().await });
    let returned = served.gate.returned_so_far();
    let mut opening = requests.clone();
    let opening = tokio::spawn(async move { open(&mut opening, SOCKET_PATH, true).await });

    time::timeout(WAIT, served.gate.returned(returned + 1))
        .await
        .unwrap();
    let _control = test_client::send_settings(&served.client).await;
    let (status, opened) = opening.await.unwrap();
    let mut socket = test_client::webtransport_socket(&served.client, &opened).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(echoed(&mut socket).await, Message::text(MESSAGE));
}

/// Only an extended `CONNECT` names a protocol (RFC 9220 section 3).
#[tokio::test]
async fn a_protocol_on_a_request_other_than_connect_is_malformed() {
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let _requests = served.requests().await;

    let (mut send, _receive) = served.client.open_bi().await.unwrap();
    send.write_all(&headers_frame(&[
        (METHOD, GET),
        (SCHEME, HTTPS),
        (AUTHORITY, SERVER_NAME),
        (PATH, SOCKET_PATH),
        (PROTOCOL, WEBSOCKET),
    ]))
    .await
    .unwrap();
    let stopped = time::timeout(WAIT, send.stopped()).await.unwrap();

    assert_eq!(
        stopped.unwrap(),
        Some(VarInt::from_u64(u64::from(Code::H3_MESSAGE_ERROR)).unwrap())
    );
}

/// h3 quotes a field it cannot read in the error it gives, so a ticket in a
/// malformed opening's path or subprotocols would reach the logs with it.
#[test_case(TicketIn::Path ; "path")]
#[test_case(TicketIn::Subprotocols ; "subprotocols")]
#[tokio::test]
async fn a_ticket_in_a_malformed_opening_never_reaches_the_logs(ticket_in: TicketIn) {
    let _ = tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(Level::TRACE)
            .with_ansi(false)
            .with_writer(|| CapturedLogs)
            .finish(),
    );
    let served = Served::start(echo_socket(), TransportConfig::default(), WAIT).await;
    let _requests = test_client::requests(served.client.clone()).await;
    let ticket = format!("{TICKET_PROTOCOL_PREFIX}{LEAKED_TICKET}");
    let (path, protocols) = match ticket_in {
        TicketIn::Path => (
            format!("{SOCKET_PATH}?{PROTOCOLS_PARAMETER}={ticket}{NOT_IN_A_PATH}"),
            None,
        ),
        TicketIn::Subprotocols => (
            SOCKET_PATH.to_owned(),
            Some(format!("{SOCKET_PROTOCOL}, {ticket}{NOT_IN_A_FIELD}")),
        ),
    };
    let protocol = match ticket_in {
        TicketIn::Path => WEBTRANSPORT,
        TicketIn::Subprotocols => WEBSOCKET,
    };
    let mut fields = vec![
        (METHOD, CONNECT),
        (SCHEME, HTTPS),
        (AUTHORITY, SERVER_NAME),
        (PATH, path.as_str()),
        (PROTOCOL, protocol),
    ];
    if let Some(protocols) = &protocols {
        fields.push((SEC_WEBSOCKET_PROTOCOL.as_str(), protocols.as_str()));
    }

    let (mut send, _receive) = served.client.open_bi().await.unwrap();
    send.write_all(&headers_frame(&fields)).await.unwrap();
    let logs = time::timeout(WAIT, logged(NO_VALID_HEAD)).await.unwrap();

    assert!(!logs.contains(LEAKED_TICKET), "{logs}");
    assert!(!logs.contains(&decimal(LEAKED_TICKET)), "{logs}");
}
