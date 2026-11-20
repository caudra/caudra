//! One HTTP/3 connection served straight over loopback QUIC, with no relay
//! or tunnel between: what its streams and its setup and drain bound.

use std::convert::Infallible;
use std::future::poll_fn;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::routing::{get, post};
use futures_util::{StreamExt, future, stream};
use h3::client::{RequestStream, SendRequest};
use h3::error::Code;
use h3_quinn::{BidiStream, OpenStreams};
use http::header::CONTENT_LENGTH;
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
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::udp_gate::{Gate, UdpGate};
use super::{H3_ALPN, H3_NO_ERROR, serve_http3, transport};
use crate::connect::provider;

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
        let mut tls = ServerConfig::builder_with_provider(provider())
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
        let mut tls = ClientConfig::builder_with_provider(provider())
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
