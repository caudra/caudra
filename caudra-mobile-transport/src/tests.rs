//! Sockets against an HTTP/3 server scripted per path: openings nobody
//! answers, that the socket closes first, whose server certificate fails,
//! that wait for a request stream, and that the server answers with
//! informational, refused, withheld, or unacceptable answers, or follows
//! with its GOAWAY.

use std::collections::HashMap;
use std::future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use caudra_h3::nat::{Nat, NatSocket};
use caudra_h3::{
    ATTEMPT_STAGGER, PUNCH_GATHER_HEADER, PUNCH_KEY_LEN, PUNCH_WITHIN, PunchKey, PunchRole,
    Puncher, Unanswered, punch, punch_key, punching_endpoint,
};
use futures_util::FutureExt;
use h3::server::RequestStream;
use http::header::{SEC_WEBSOCKET_EXTENSIONS, SEC_WEBSOCKET_PROTOCOL};
use http::{HeaderValue, Response, StatusCode};
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{Endpoint, ServerConfig, TransportConfig, VarInt};
use rcgen::generate_simple_self_signed;
use rustls::crypto::ring::kx_group::{SECP256R1, SECP384R1, X25519};
use rustls::crypto::{
    ActiveKeyExchange, CompletedKeyExchange, CryptoProvider, SupportedKxGroup, aws_lc_rs, ring,
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{Error as TlsError, NamedGroup, RootCertStore, ServerConfig as TlsServerConfig};
use serde_json::{Value, json};
use test_case::test_case;
use tokio::net::UdpSocket;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::{self, Instant};

use crate::pool::{Origin, retired};
use crate::socket::{ABNORMAL_CLOSURE, Failure, TIMED_OUT};
use crate::{
    Dialer, MAX_QUEUED_MESSAGES, PunchError, QuicSocket, SocketError, SocketEvent, SocketListener,
    Timing, Unreached, public_roots,
};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const SERVER_NAME: &str = "localhost";
const SECURE_PORT: u16 = 443;
const OTHER_NAME: &str = "elsewhere.test";
const OPENED_PATH: &str = "/opened";
const INFORMATIONAL_PATH: &str = "/informational";
const INFORMATIONAL_MESSAGE_PATH: &str = "/informational-message";
const GOAWAY_PATH: &str = "/goaway";
const WITHHELD_PATH: &str = "/withheld";
const SILENT_PATH: &str = "/silent";
const TWO_PROTOCOLS_PATH: &str = "/two-protocols";
const NOT_OFFERED_PATH: &str = "/not-offered";
const EXTENSION_PATH: &str = "/extension";
const PUNCH_PATH: &str = "/api/direct/punch";
const GATHER_PATH: &str = "/api/direct/punch/gather";
const LOOPBACK_V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);
const DUAL_STACK: IpAddr = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
const SAME_SOCKET: &str = "the gather and the punch request left different sockets";
const ROUND: u64 = 7;
/// What a phone reaching the server at one IPv4 address alone tells of its
/// gather.
const ONE_FAMILY: &str = "one-family v6=0 v4=1";
const PROTOCOL: &str = "caudra.echo";
const OTHER_PROTOCOL: &str = "caudra.other";
const EXTENSION: &str = "permessage-deflate";
const MESSAGE: &str = "hi";
/// [`MESSAGE`] as the unmasked text frame a server sends.
const MESSAGE_FRAME: &[u8] = &[0x81, 0x02, b'h', b'i'];
/// How long a test waits on loopback QUIC before it fails.
const WAIT: Duration = Duration::from_secs(20);
/// A stage that never runs out within a test.
const UNREACHED: Duration = Duration::from_secs(3600);
/// A stage short enough to run out within a test.
const SHORT: Duration = Duration::from_millis(300);
/// Addresses that fail at once, as QUIC dials no port 0, between one that
/// never answers and the server's: more staggers' worth than [`WAIT`]
/// holds, were each dialed only after a stagger.
const FAILING_ADDRESSES: u128 = WAIT.as_millis() / ATTEMPT_STAGGER.as_millis() + 1;
/// The requests a server takes at once, for one socket to hold them all.
const ONE_STREAM: u32 = 1;
/// What a server that sends its GOAWAY still takes: the request it
/// answered.
const ANSWERED_REQUESTS: usize = 1;
const NO_SOCKET: &str = "no UDP socket";

/// Whom a test's dialer trusts.
#[derive(Debug)]
enum Trust {
    TheServer,
    Public,
}

struct Heard(UnboundedSender<SocketEvent>);

impl SocketListener for Heard {
    fn on_event(&self, event: SocketEvent) {
        let _ = self.0.send(event);
    }
}

fn lost() -> SocketEvent {
    SocketEvent::Closed {
        code: ABNORMAL_CLOSURE,
        reason: String::new(),
        clean: false,
    }
}

fn timing(open_within: Duration, answer_within: Duration) -> Timing {
    Timing {
        open_within,
        answer_within,
        ..Timing::default()
    }
}

fn opened(
    dialer: &Dialer,
    host: &str,
    path: &str,
) -> (Arc<QuicSocket>, UnboundedReceiver<SocketEvent>) {
    let (tell, heard) = mpsc::unbounded_channel();
    let socket = QuicSocket::open_with(
        dialer,
        &format!("wss://{host}{path}"),
        vec![PROTOCOL.to_owned()],
        &HashMap::new(),
        Box::new(Heard(tell)),
    )
    .unwrap();
    (socket, heard)
}

/// The next thing a socket told, which must come within [`WAIT`].
async fn next(heard: &mut UnboundedReceiver<SocketEvent>) -> Option<SocketEvent> {
    time::timeout(WAIT, heard.recv()).await.unwrap()
}

/// A UDP socket that takes datagrams and never reads them, and a dialer
/// timed by `timing` that reaches it.
async fn silent(timing: Timing) -> (UdpSocket, Dialer) {
    let silent = UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap();
    let dialer = Dialer::trusting(RootCertStore::empty(), Handle::current())
        .unwrap()
        .reaching(vec![silent.local_addr().unwrap()])
        .timed(timing);
    (silent, dialer)
}

/// Answers the opening at `path` as the path's name says, and keeps its
/// stream open.
async fn answer(path: &str, stream: &mut RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>) {
    let answer = |status: StatusCode, fields: &[(&str, &str)]| {
        let mut response = Response::builder().status(status);
        for &(name, value) in fields {
            response = response.header(name, value);
        }
        response.body(()).unwrap()
    };
    let protocol = (SEC_WEBSOCKET_PROTOCOL.as_str(), PROTOCOL);
    let responses = match path {
        OPENED_PATH | GOAWAY_PATH => vec![answer(StatusCode::OK, &[protocol])],
        INFORMATIONAL_PATH | INFORMATIONAL_MESSAGE_PATH => vec![
            answer(StatusCode::EARLY_HINTS, &[]),
            answer(StatusCode::OK, &[protocol]),
        ],
        WITHHELD_PATH => vec![answer(StatusCode::UNAUTHORIZED, &[])],
        TWO_PROTOCOLS_PATH => vec![answer(
            StatusCode::OK,
            &[protocol, (SEC_WEBSOCKET_PROTOCOL.as_str(), OTHER_PROTOCOL)],
        )],
        NOT_OFFERED_PATH => vec![answer(
            StatusCode::OK,
            &[(SEC_WEBSOCKET_PROTOCOL.as_str(), OTHER_PROTOCOL)],
        )],
        EXTENSION_PATH => vec![answer(
            StatusCode::OK,
            &[protocol, (SEC_WEBSOCKET_EXTENSIONS.as_str(), EXTENSION)],
        )],
        _ => Vec::new(),
    };
    for response in responses {
        stream.send_response(response).await.unwrap();
    }
    if path == INFORMATIONAL_MESSAGE_PATH {
        stream.send_data(Bytes::new()).await.unwrap();
        stream
            .send_data(Bytes::from_static(MESSAGE_FRAME))
            .await
            .unwrap();
    }
}

/// An HTTP/3 server for [`SERVER_NAME`], the root that trusts it, and how
/// many connections it took.
struct Server {
    endpoint: Endpoint,
    roots: RootCertStore,
    connections: Arc<AtomicUsize>,
}

impl Server {
    fn connections(&self) -> usize {
        self.connections.load(Ordering::Acquire)
    }
}

/// A [`Server`] that answers each opening as [`answer`] does, whose
/// SETTINGS enable extended CONNECT if `extended`, and that sends its
/// GOAWAY once it answered one at [`GOAWAY_PATH`].
fn server(extended: bool) -> Server {
    server_with(extended, TransportConfig::default())
}

/// A [`server`] bounded by `transport`.
fn server_with(extended: bool, transport: TransportConfig) -> Server {
    let (config, roots) = server_config(transport);
    let endpoint = Endpoint::server(config, SocketAddr::new(LOOPBACK, 0)).unwrap();
    serve(endpoint, roots, extended, None)
}

/// A server's configuration for [`SERVER_NAME`], bounded by `transport`,
/// and the root that trusts it.
fn server_config(transport: TransportConfig) -> (ServerConfig, RootCertStore) {
    server_config_with_provider(transport, classical())
}

#[expect(deprecated, reason = "earlier builds named ring")]
fn classical() -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![X25519, SECP256R1, SECP384R1],
        ..ring::default_provider()
    }
}

fn server_config_with_provider(
    transport: TransportConfig,
    provider: CryptoProvider,
) -> (ServerConfig, RootCertStore) {
    let certificate = generate_simple_self_signed(vec![SERVER_NAME.to_owned()]).unwrap();
    let mut tls = TlsServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.cert.der().clone()],
            PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
        )
        .unwrap();
    tls.alpn_protocols = vec![caudra_h3::H3_ALPN.to_vec()];
    let mut config = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));
    config.transport_config(Arc::new(transport));
    let mut roots = RootCertStore::empty();
    roots.add(certificate.cert.der().clone()).unwrap();
    (config, roots)
}

/// Quinn doesn't expose the negotiated group. Observe the expected group's server-side
/// exchange without changing the selection or order of either peer's groups.
#[derive(Debug)]
struct ObservedGroup {
    inner: &'static dyn SupportedKxGroup,
    completed: AtomicBool,
}

impl SupportedKxGroup for ObservedGroup {
    fn name(&self) -> NamedGroup {
        self.inner.name()
    }

    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, TlsError> {
        self.inner.start()
    }

    fn start_and_complete(&self, share: &[u8]) -> Result<CompletedKeyExchange, TlsError> {
        let exchange = self.inner.start_and_complete(share)?;
        self.completed.store(true, Ordering::Release);
        Ok(exchange)
    }
}

#[test_case(aws_lc_rs::default_provider(), NamedGroup::X25519MLKEM768; "desktop")]
#[test_case(classical(), NamedGroup::secp384r1; "classical")]
#[tokio::test]
async fn dialer_negotiates_with_server(mut provider: CryptoProvider, expected: NamedGroup) {
    let group = provider
        .kx_groups
        .iter_mut()
        .find(|group| group.name() == expected)
        .unwrap();
    let observed = Box::leak(Box::new(ObservedGroup {
        inner: *group,
        completed: AtomicBool::new(false),
    }));
    *group = observed;
    let (config, roots) = server_config_with_provider(TransportConfig::default(), provider);
    let endpoint = Endpoint::server(config, SocketAddr::new(LOOPBACK, 0)).unwrap();
    let dialer = Dialer::trusting(roots, Handle::current())
        .unwrap()
        .reaching(vec![endpoint.local_addr().unwrap()]);
    let (_socket, _heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    let _peer = time::timeout(WAIT, async {
        endpoint.accept().await.unwrap().await.unwrap()
    })
    .await
    .unwrap();
    assert!(observed.completed.load(Ordering::Acquire));
}

/// How a test's server takes punch requests.
#[derive(Clone)]
enum Punches {
    /// Behind a NAT, through a relay.
    Relayed(Arc<Punching>),
    /// On a dual-stack socket, taking gather requests too.
    Gathering(Arc<Gathering>),
}

/// Serves on `endpoint` as [`server`] does, and offers punch rounds at
/// [`PUNCH_PATH`] with `punching`.
fn serve(
    endpoint: Endpoint,
    roots: RootCertStore,
    extended: bool,
    punching: Option<Punches>,
) -> Server {
    let connections = Arc::new(AtomicUsize::new(0));
    let accepting = endpoint.clone();
    let counted = Arc::clone(&connections);
    tokio::spawn(async move {
        while let Some(incoming) = accepting.accept().await {
            let counted = Arc::clone(&counted);
            let punching = punching.clone();
            tokio::spawn(async move {
                let Ok(connection) = incoming.await else {
                    return;
                };
                let from = connection.remote_address();
                counted.fetch_add(1, Ordering::AcqRel);
                let Ok(mut server) = h3::server::builder()
                    .enable_extended_connect(extended)
                    .build::<_, Bytes>(h3_quinn::Connection::new(connection))
                    .await
                else {
                    return;
                };
                let mut held = Vec::new();
                while let Ok(Some(resolver)) = server.accept().await {
                    let Ok((request, mut stream)) = resolver.resolve_request().await else {
                        continue;
                    };
                    let path = request.uri().path().to_owned();
                    match (&punching, path.as_str()) {
                        (Some(Punches::Relayed(punching)), PUNCH_PATH) => {
                            punching.offer(&mut stream).await;
                        }
                        (Some(Punches::Gathering(gathering)), PUNCH_PATH | GATHER_PATH) => {
                            let told = request.headers().get(PUNCH_GATHER_HEADER);
                            gathering.heard(&path, from, told, &mut stream).await;
                        }
                        _ => answer(&path, &mut stream).await,
                    }
                    held.push(stream);
                    if path == GOAWAY_PATH {
                        let _ = server.shutdown(ANSWERED_REQUESTS).await;
                    }
                }
                let _kept = (server, held);
                future::pending::<()>().await;
            });
        }
    });
    Server {
        endpoint,
        roots,
        connections,
    }
}

fn dialer(server: &Server, timing: Timing) -> Dialer {
    dialer_trusting(server, server.roots.clone(), timing)
}

fn dialer_trusting(server: &Server, roots: RootCertStore, timing: Timing) -> Dialer {
    Dialer::trusting(roots, Handle::current())
        .unwrap()
        .reaching(vec![server.endpoint.local_addr().unwrap()])
        .timed(timing)
}

/// A dialer's timing for sockets that open, with all the time they need.
fn generous() -> Timing {
    timing(UNREACHED, UNREACHED)
}

fn opened_with(protocol: &str) -> Option<SocketEvent> {
    Some(SocketEvent::Opened {
        protocol: protocol.to_owned(),
        direct: false,
    })
}

/// A connect host's side of punch rounds: what punches from its socket,
/// the address a direct connection reaches it at, and where the relay last
/// heard the app from.
struct Punching {
    puncher: Puncher,
    candidate: SocketAddr,
    seen: Arc<Mutex<Option<SocketAddr>>>,
}

impl Punching {
    /// Offers a round at the server's own address, then punches toward
    /// where the relay saw the app, as the round's listener.
    async fn offer(&self, stream: &mut RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>) {
        let key = punch_key().unwrap();
        let mut round = self.puncher.listen(ROUND).unwrap();
        let seen = self.seen.lock().unwrap().unwrap();
        let offer = json!({
            "round": ROUND.to_string(),
            "key": URL_SAFE_NO_PAD.encode(key),
            "seen": seen.to_string(),
            "candidates": [{"address": self.candidate.to_string(), "via": "public"}],
            "in_ms": "0",
        });
        stream.send_response(Response::new(())).await.unwrap();
        stream
            .send_data(Bytes::from(offer.to_string()))
            .await
            .unwrap();
        stream.finish().await.unwrap();
        let puncher = self.puncher.clone();
        tokio::spawn(async move {
            punch(
                &puncher,
                &mut round,
                &PunchKey::new(&key),
                PunchRole::Listener,
                &[seen],
                PUNCH_WITHIN,
                |_| ControlFlow::Continue(()),
            )
            .await;
        });
    }
}

/// A connect host behind a filtering NAT that offers punch rounds at
/// [`PUNCH_PATH`], and a relay that carries the app's datagrams to it: the
/// relay sends each datagram the server sends to the address it last heard
/// another from, and the others to the server.
async fn punching_server() -> (Server, SocketAddr) {
    let (config, roots) = server_config(TransportConfig::default());
    let (endpoint, puncher) =
        punching_endpoint(NatSocket::bind(Nat::Filtering).unwrap(), Some(config)).unwrap();
    let address = endpoint.local_addr().unwrap();
    let relay = UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap();
    let relay_address = relay.local_addr().unwrap();
    puncher.send(relay_address, &[0]).await.unwrap();
    let seen = Arc::new(Mutex::new(None));
    let heard = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut datagram = vec![0; u16::MAX.into()];
        while let Ok((len, from)) = relay.recv_from(&mut datagram).await {
            let to = if from == address {
                *heard.lock().unwrap()
            } else {
                *heard.lock().unwrap() = Some(from);
                Some(address)
            };
            if let Some(to) = to {
                let _ = relay.send_to(&datagram[..len], to).await;
            }
        }
    });
    let punching = Punching {
        puncher,
        candidate: address,
        seen,
    };
    (
        serve(
            endpoint,
            roots,
            true,
            Some(Punches::Relayed(Arc::new(punching))),
        ),
        relay_address,
    )
}

/// A connect host on a dual-stack socket, which the app reaches over IPv4
/// and IPv6 alike: where each gather and punch request arrived from, and a
/// round's candidates, which answer the app's punches.
struct Gathering {
    key: [u8; PUNCH_KEY_LEN],
    candidates: Vec<SocketAddr>,
    heard: Mutex<Vec<(String, SocketAddr)>>,
    /// What the punch request told of the gather before it.
    told: Mutex<Option<String>>,
}

impl Gathering {
    /// Notes where the request to `path` came `from`, and what a punch
    /// request `told` of its gather, then answers a gather with no content,
    /// and a punch request with a round toward the candidates.
    async fn heard(
        &self,
        path: &str,
        from: SocketAddr,
        told: Option<&HeaderValue>,
        stream: &mut RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>,
    ) {
        let from = SocketAddr::new(from.ip().to_canonical(), from.port());
        self.heard.lock().unwrap().push((path.to_owned(), from));
        if path == GATHER_PATH {
            let gathered = Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(())
                .unwrap();
            stream.send_response(gathered).await.unwrap();
            stream.finish().await.unwrap();
            return;
        }
        *self.told.lock().unwrap() = told.map(|told| told.to_str().unwrap().to_owned());
        let candidates: Vec<Value> = self
            .candidates
            .iter()
            .map(|candidate| json!({"address": candidate.to_string(), "via": "public"}))
            .collect();
        let offer = json!({
            "round": ROUND.to_string(),
            "key": URL_SAFE_NO_PAD.encode(self.key),
            "seen": from.to_string(),
            "candidates": candidates,
            "in_ms": "0",
        });
        stream.send_response(Response::new(())).await.unwrap();
        stream
            .send_data(Bytes::from(offer.to_string()))
            .await
            .unwrap();
        stream.finish().await.unwrap();
    }

    fn heard_requests(&self) -> Vec<(String, SocketAddr)> {
        self.heard.lock().unwrap().clone()
    }

    fn told(&self) -> Option<String> {
        self.told.lock().unwrap().clone()
    }
}

/// A candidate of a round that answers each punch of the app's with one of
/// its own, and tells each it heard.
async fn candidate(ip: IpAddr, key: [u8; PUNCH_KEY_LEN]) -> (SocketAddr, UnboundedReceiver<()>) {
    let socket = UdpSocket::bind(SocketAddr::new(ip, 0)).await.unwrap();
    let address = socket.local_addr().unwrap();
    let (tell, heard) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let key = PunchKey::new(&key);
        let mut datagram = vec![0; u16::MAX.into()];
        while let Ok((len, from)) = socket.recv_from(&mut datagram).await {
            if key
                .verify(PunchRole::Dialer, ROUND, &datagram[..len])
                .is_err()
            {
                continue;
            }
            let _ = tell.send(());
            let answer = key.punch(PunchRole::Listener, ROUND).unwrap();
            let _ = socket.send_to(&answer, from).await;
        }
    });
    (address, heard)
}

/// A [`Gathering`] host on a dual-stack socket whose rounds offer a
/// candidate on IPv4 loopback and one on IPv6 loopback, and those
/// candidates' news of the punches they heard.
async fn gathering_server() -> (
    Server,
    Arc<Gathering>,
    [(SocketAddr, UnboundedReceiver<()>); 2],
) {
    let key = punch_key().unwrap();
    let ipv4 = candidate(LOOPBACK, key).await;
    let ipv6 = candidate(LOOPBACK_V6, key).await;
    let gathering = Arc::new(Gathering {
        key,
        candidates: vec![ipv4.0, ipv6.0],
        heard: Mutex::default(),
        told: Mutex::default(),
    });
    let (config, roots) = server_config(TransportConfig::default());
    let endpoint = Endpoint::server(config, SocketAddr::new(DUAL_STACK, 0)).unwrap();
    let server = serve(
        endpoint,
        roots,
        true,
        Some(Punches::Gathering(Arc::clone(&gathering))),
    );
    (server, gathering, [ipv4, ipv6])
}

/// A dialer that reaches `server` at each of `ips`, and gives up soon on a
/// connection past the relay, as no [`candidate`] takes one.
fn dialer_reaching(server: &Server, ips: &[IpAddr]) -> Dialer {
    let port = server.endpoint.local_addr().unwrap().port();
    Dialer::trusting(server.roots.clone(), Handle::current())
        .unwrap()
        .reaching(ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect())
        .timed(Timing {
            direct_within: SHORT,
            ..generous()
        })
}

/// A dialer behind `nat` that reaches `server` through `relay`.
fn dialer_behind(server: &Server, relay: SocketAddr, nat: Nat) -> Dialer {
    Dialer::trusting(server.roots.clone(), Handle::current())
        .unwrap()
        .reaching(vec![relay])
        .timed(generous())
        .behind(nat)
        .unwrap()
}

async fn round(dialer: &Dialer) -> Result<Option<SocketAddr>, PunchError> {
    let url = format!("https://{SERVER_NAME}{PUNCH_PATH}");
    time::timeout(WAIT, dialer.punch(&url, &HashMap::new()))
        .await
        .unwrap()
}

async fn punched(dialer: &Dialer) -> Option<SocketAddr> {
    round(dialer).await.unwrap()
}

/// The [`candidate`] a round got through to, where no connection opens.
async fn unopened(dialer: &Dialer) -> SocketAddr {
    match round(dialer).await {
        Err(PunchError::Unopened(through)) => through,
        punched => panic!("{punched:?}"),
    }
}

/// With no session started within the opening time, the opening never
/// went out, so a platform WebSocket may carry the socket.
#[tokio::test]
async fn an_opening_nobody_answers_is_unanswered_once_its_time_is_up() {
    let (_silent, dialer) = silent(timing(SHORT, UNREACHED)).await;
    let started = Instant::now();

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(
        next(&mut heard).await,
        Some(SocketEvent::Unanswered {
            unreached: Unreached::TimedOut,
            reason: TIMED_OUT.to_owned()
        })
    );
    assert!(started.elapsed() >= SHORT);
    assert_eq!(next(&mut heard).await, None);
}

#[tokio::test]
async fn a_socket_closed_while_it_opens_ends_unclean() {
    let (_silent, dialer) = silent(timing(UNREACHED, UNREACHED)).await;
    let (socket, mut heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    socket.close_with(None, String::new()).unwrap();

    assert_eq!(next(&mut heard).await, Some(lost()));
    assert_eq!(next(&mut heard).await, None);
}

/// The server that trusted root and name reach opens the socket; a
/// certificate the socket cannot trust, by either, fails it before the
/// opening went out, so a platform WebSocket, with the platform's trust,
/// may still carry it.
#[test_case(Trust::TheServer, SERVER_NAME, None ; "trusted")]
#[test_case(Trust::TheServer, OTHER_NAME, Some(Unreached::Certificate) ; "another_name")]
#[test_case(Trust::Public, SERVER_NAME, Some(Unreached::Certificate) ; "untrusted_issuer")]
#[tokio::test]
async fn only_a_certificate_the_socket_trusts_opens_it(
    trust: Trust,
    host: &str,
    unreached: Option<Unreached>,
) {
    let server = server(true);
    let roots = match trust {
        Trust::TheServer => server.roots.clone(),
        Trust::Public => public_roots(),
    };
    let dialer = dialer_trusting(&server, roots, generous());

    let (_socket, mut heard) = opened(&dialer, host, OPENED_PATH);

    match (next(&mut heard).await, unreached) {
        (Some(SocketEvent::Opened { protocol, .. }), None) => assert_eq!(protocol, PROTOCOL),
        (Some(SocketEvent::Unanswered { unreached, .. }), Some(expected)) => {
            assert_eq!(unreached, expected);
        }
        (event, _) => panic!("{event:?}"),
    }
}

#[tokio::test]
async fn a_server_without_extended_connect_leaves_the_socket_unanswered() {
    let server = server(false);
    let dialer = dialer(&server, generous());

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert!(matches!(
        next(&mut heard).await,
        Some(SocketEvent::Unanswered {
            unreached: Unreached::NoExtendedConnect,
            ..
        })
    ));
}

#[tokio::test]
async fn an_informational_answer_waits_for_the_final_one() {
    let server = server(true);
    let dialer = dialer(&server, generous());

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, INFORMATIONAL_PATH);

    assert_eq!(next(&mut heard).await, opened_with(PROTOCOL));
}

/// The socket's messages start after the final answer, so an empty DATA
/// frame then is no end of them.
#[tokio::test]
async fn a_message_after_an_informational_answer_and_an_empty_data_frame_arrives() {
    let server = server(true);
    let dialer = dialer(&server, generous());

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, INFORMATIONAL_MESSAGE_PATH);

    assert_eq!(next(&mut heard).await, opened_with(PROTOCOL));
    assert_eq!(
        next(&mut heard).await,
        Some(SocketEvent::Text {
            text: MESSAGE.to_owned()
        })
    );
}

/// Once the opening went out it may have spent its ticket, so whatever
/// the server does next fails the socket as a WebSocket fails, decided on
/// the answer's fields: a refusal whose body never comes, no answer within
/// the answer time, or an answer the socket cannot take.
#[test_case(WITHHELD_PATH, UNREACHED ; "refused_with_the_body_withheld")]
#[test_case(SILENT_PATH, SHORT ; "never_answered")]
#[test_case(TWO_PROTOCOLS_PATH, UNREACHED ; "two_protocols")]
#[test_case(NOT_OFFERED_PATH, UNREACHED ; "protocol_not_offered")]
#[test_case(EXTENSION_PATH, UNREACHED ; "an_extension")]
#[tokio::test]
async fn an_opening_that_went_out_and_failed_closes_unclean(path: &str, answer_within: Duration) {
    let server = server(true);
    let dialer = dialer(&server, timing(UNREACHED, answer_within));

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, path);

    assert_eq!(next(&mut heard).await, Some(lost()));
    assert_eq!(next(&mut heard).await, None);
}

/// The opening time runs only until the opening went out: one sent on a
/// connection already there waits the whole answer time, however short
/// the opening time, then closes unclean. The connection that left it
/// unanswered takes no later socket.
#[tokio::test]
async fn an_opening_sent_and_never_answered_closes_once_the_answer_time_is_up() {
    let server = server(true);
    let dialer = dialer(&server, generous());
    let (_first, mut first_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert_eq!(next(&mut first_heard).await, opened_with(PROTOCOL));
    let answer_within = SHORT * 3;
    let hurried = dialer.clone().timed(timing(SHORT, answer_within));
    let sent = Instant::now();

    let (_silent, mut silent_heard) = opened(&hurried, SERVER_NAME, SILENT_PATH);

    assert_eq!(next(&mut silent_heard).await, Some(lost()));
    assert!(sent.elapsed() >= answer_within);
    let (_next, mut next_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert_eq!(next(&mut next_heard).await, opened_with(PROTOCOL));
    assert_eq!(server.connections(), 2);
}

/// A connection out of request streams sends nothing, so an opening that
/// waits on one past the opening time never went out.
#[tokio::test]
async fn an_opening_without_a_request_stream_in_time_is_unanswered() {
    let mut transport = TransportConfig::default();
    transport.max_concurrent_bidi_streams(VarInt::from_u32(ONE_STREAM));
    let server = server_with(true, transport);
    let dialer = dialer(&server, generous());
    let (_holding, mut holding_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert_eq!(next(&mut holding_heard).await, opened_with(PROTOCOL));
    let waiting = Instant::now();

    let (_waiting, mut waiting_heard) = opened(
        &dialer.clone().timed(timing(SHORT, UNREACHED)),
        SERVER_NAME,
        OPENED_PATH,
    );

    assert_eq!(
        next(&mut waiting_heard).await,
        Some(SocketEvent::Unanswered {
            unreached: Unreached::TimedOut,
            reason: TIMED_OUT.to_owned()
        })
    );
    assert!(waiting.elapsed() >= SHORT);
}

/// A connection whose server sent its GOAWAY takes no later socket, which
/// opens on a new one.
#[tokio::test]
async fn a_socket_after_the_servers_goaway_opens_on_a_new_connection() {
    let server = server(true);
    let dialer = dialer(&server, generous());
    let (_first, mut first_heard) = opened(&dialer, SERVER_NAME, GOAWAY_PATH);
    assert_eq!(next(&mut first_heard).await, opened_with(PROTOCOL));
    let draining = dialer.shared(SERVER_NAME, SECURE_PORT).unwrap();
    time::timeout(WAIT, draining.session().draining())
        .await
        .unwrap();

    let (_second, mut second_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(next(&mut second_heard).await, opened_with(PROTOCOL));
    assert_eq!(server.connections(), 2);
}

/// An address that fails starts the next at once, rather than after the
/// stagger, so a run of them holds up the dial by no more than one.
#[tokio::test]
async fn a_dial_past_addresses_that_fail_reaches_the_server_without_a_stagger_each() {
    let server = server(true);
    let silent = UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap();
    let unreachable = SocketAddr::new(LOOPBACK, 0);
    let mut addresses = vec![silent.local_addr().unwrap()];
    addresses.extend((0..FAILING_ADDRESSES).map(|_| unreachable));
    addresses.push(server.endpoint.local_addr().unwrap());
    let dialer = Dialer::trusting(server.roots.clone(), Handle::current())
        .unwrap()
        .reaching(addresses)
        .timed(generous());

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(next(&mut heard).await, opened_with(PROTOCOL));
}

/// A socket may take a session that lingered unused just as its tending
/// found it so, and the network may change before the tending acts on it:
/// the session, no longer shared, still carries that socket until it ends.
#[tokio::test]
async fn a_session_taken_as_it_was_found_unused_outlives_a_network_change() {
    let server = server(true);
    let dialer = dialer(&server, generous());
    drop(dialer.lease(SERVER_NAME, SECURE_PORT).await.unwrap());
    let pooled = dialer.shared(SERVER_NAME, SECURE_PORT).unwrap();
    let pool = Arc::downgrade(dialer.pool());

    let lease = dialer.lease(SERVER_NAME, SECURE_PORT).await.unwrap();
    dialer.network_changed().unwrap();

    assert!(!retired(&pool, &pooled));
    assert!(pooled.session().is_open());
    drop(lease);
    assert!(retired(&pool, &pooled));
}

/// A dial that fails just as the network changes under it gives way to a
/// new one, whose outcome is the socket's.
#[tokio::test]
async fn a_dial_that_failed_as_the_network_changed_gives_way_to_a_new_one() {
    let dialer = Dialer::trusting(RootCertStore::empty(), Handle::current()).unwrap();
    let pool = Arc::clone(dialer.pool());
    let mut dials = 0;

    let leased = dialer
        .leased(&Origin::new(SERVER_NAME, SECURE_PORT), |_| {
            dials += 1;
            if dials > 1 {
                return future::ready(Err(Failure::Answered)).boxed();
            }
            let pool = Arc::clone(&pool);
            async move {
                pool.moved(|| Ok(())).unwrap();
                Err(Failure::unresolved(io::Error::other(NO_SOCKET)))
            }
            .boxed()
        })
        .await;

    assert_eq!(leased.err(), Some(Failure::Answered));
    assert_eq!(dials, 2);
}

/// A dial whose session was draining by the time it ended gives way to one
/// more, and a second like it leaves the socket unanswered.
#[tokio::test]
async fn a_socket_redials_once_past_a_session_that_drained_as_it_was_dialed() {
    let server = server(true);
    let dialer = dialer(&server, generous());
    let lease = dialer.lease(SERVER_NAME, SECURE_PORT).await.unwrap();
    lease.session().close();
    let drained = dialer.shared(SERVER_NAME, SECURE_PORT).unwrap();
    let mut dials = 0;

    let leased = dialer
        .leased(&Origin::new(SERVER_NAME, SECURE_PORT), |_| {
            dials += 1;
            let dialed = match dials {
                1 | 2 => Ok(Arc::clone(&drained)),
                _ => Err(Failure::Answered),
            };
            future::ready(dialed).boxed()
        })
        .await;

    assert_eq!(leased.err(), Some(Failure::from(Unanswered::Draining)));
    assert_eq!(dials, 2);
}

/// Without a new UDP socket the network change fails and leaves the
/// connections as they were, for later sockets to share.
#[tokio::test]
async fn a_network_change_without_a_new_socket_leaves_the_connections() {
    let server = server(true);
    let dialer = dialer(&server, generous());
    let (_first, mut first_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert_eq!(next(&mut first_heard).await, opened_with(PROTOCOL));

    let changed = dialer.network_changed_to(|| Err(io::Error::other(NO_SOCKET)));

    assert_eq!(
        changed,
        Err(SocketError::Unavailable {
            reason: NO_SOCKET.to_owned()
        })
    );
    let (_second, mut second_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert_eq!(next(&mut second_heard).await, opened_with(PROTOCOL));
    assert_eq!(server.connections(), 1);
}

/// A socket holds at most [`MAX_QUEUED_MESSAGES`] messages it has not
/// sent, however small.
#[tokio::test]
async fn a_socket_refuses_messages_past_how_many_it_holds() {
    let (_silent, dialer) = silent(timing(UNREACHED, UNREACHED)).await;
    let (socket, _heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    for _ in 0..MAX_QUEUED_MESSAGES {
        socket.send_text(String::new()).unwrap();
    }

    assert_eq!(
        socket.send_binary(Vec::new()),
        Err(SocketError::Backlogged {
            buffered: 0,
            messages: MAX_QUEUED_MESSAGES
        })
    );
}

/// The server's punches get through a NAT that filters by the addresses the
/// app sent to, once the app punched toward the server's candidate, and the
/// round opens a connection through the hole before any socket asks, which
/// a later socket takes, while the one already open stays on the relayed
/// connection. Through a NAT that maps each destination apart, the server
/// punches toward a mapping only the relay reaches, and sockets stay
/// relayed.
#[test_case(Nat::Filtering, true ; "filtering")]
#[test_case(Nat::Symmetric, false ; "symmetric")]
#[tokio::test]
async fn a_punch_through_the_apps_nat_opens_later_sockets_past_the_relay(nat: Nat, through: bool) {
    let (server, relay) = punching_server().await;
    let candidate = server.endpoint.local_addr().unwrap();
    let dialer = dialer_behind(&server, relay, nat);
    let (_relayed, mut relayed_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert_eq!(next(&mut relayed_heard).await, opened_with(PROTOCOL));

    let punched = punched(&dialer).await;
    let connections = server.connections();
    let (_later, mut later_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(punched, through.then_some(candidate));
    assert_eq!(connections, if through { 2 } else { 1 });
    assert_eq!(
        next(&mut later_heard).await,
        Some(SocketEvent::Opened {
            protocol: PROTOCOL.to_owned(),
            direct: through,
        })
    );
    assert_eq!(server.connections(), connections);
}

/// Unpinning a host, as the app does before each socket without a nearby
/// route, leaves the hole a punch opened: a later socket takes the
/// connection through it, and the next round asks nothing.
#[tokio::test]
async fn unpinning_keeps_the_hole_a_punch_opened() {
    let (server, relay) = punching_server().await;
    let dialer = dialer_behind(&server, relay, Nat::Filtering);
    punched(&dialer).await.unwrap();
    let connections = server.connections();

    dialer.pin(SERVER_NAME, SECURE_PORT, Vec::new());
    let (_later, mut later_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert!(matches!(
        next(&mut later_heard).await,
        Some(SocketEvent::Opened { direct: true, .. })
    ));
    assert_eq!(server.connections(), connections);
    assert!(matches!(
        round(&dialer).await,
        Err(PunchError::PastTheRelay)
    ));
}

/// A punch that got through to a candidate no connection opens at leaves
/// later sockets on the relay, and the next round may run.
#[tokio::test]
async fn a_hole_no_connection_opens_through_leaves_sockets_on_the_relay() {
    let (server, _gathering, _candidates) = gathering_server().await;
    let dialer = dialer_reaching(&server, &[LOOPBACK]);

    unopened(&dialer).await;
    let (_later, mut later_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(next(&mut later_heard).await, opened_with(PROTOCOL));
    assert!(!dialer.goes_past_the_relay(SERVER_NAME, SECURE_PORT));
}

/// A phone that reaches the relay over IPv6 and IPv4 gathers over the
/// family its shared connection does not use, from the same socket, so the
/// server learns its mapping in each, and punches toward the candidates of
/// both families.
#[tokio::test]
async fn a_phone_with_both_families_gathers_over_the_other_and_punches_toward_both() {
    let (server, gathering, [(ipv4, mut ipv4_heard), (ipv6, mut ipv6_heard)]) =
        gathering_server().await;
    let dialer = dialer_reaching(&server, &[LOOPBACK, LOOPBACK_V6]);

    let punched = unopened(&dialer).await;

    assert!(punched == ipv4 || punched == ipv6, "{punched}");
    let heard = gathering.heard_requests();
    let paths: Vec<&str> = heard.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, [GATHER_PATH, PUNCH_PATH]);
    let (gathered, asked) = (heard[0].1, heard[1].1);
    assert_ne!(gathered.is_ipv6(), asked.is_ipv6());
    assert_eq!(gathered.port(), asked.port(), "{SAME_SOCKET}");
    let family = if gathered.is_ipv6() { "v6" } else { "v4" };
    assert_eq!(gathering.told(), Some(format!("gathered {family}")));
    for heard in [&mut ipv4_heard, &mut ipv6_heard] {
        assert_eq!(time::timeout(WAIT, heard.recv()).await.unwrap(), Some(()));
    }
}

/// A phone that reaches the relay over IPv4 alone gathers nothing, and
/// punches as it did before gathering.
#[tokio::test]
async fn a_phone_with_one_family_punches_without_gathering() {
    let (server, gathering, [(ipv4, mut ipv4_heard), _]) = gathering_server().await;
    let dialer = dialer_reaching(&server, &[LOOPBACK]);

    let punched = unopened(&dialer).await;

    assert_eq!(punched, ipv4);
    let paths: Vec<String> = gathering
        .heard_requests()
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, [PUNCH_PATH]);
    assert_eq!(gathering.told().as_deref(), Some(ONE_FAMILY));
    assert_eq!(
        time::timeout(WAIT, ipv4_heard.recv()).await.unwrap(),
        Some(())
    );
}

/// The holes a punch made lead nowhere from another network, so after a
/// network change later sockets open through the relay again.
#[tokio::test]
async fn a_network_change_opens_later_sockets_through_the_relay_again() {
    let (server, relay) = punching_server().await;
    let dialer = dialer_behind(&server, relay, Nat::Filtering);
    punched(&dialer).await.unwrap();

    dialer
        .network_changed_to(|| Ok(NatSocket::bind(Nat::Filtering)?))
        .unwrap();
    let (_later, mut later_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(next(&mut later_heard).await, opened_with(PROTOCOL));
}

/// The app unpins a host whenever it leaves a nearby route, even one a
/// network change already forgot. An unpin with nothing pinned keeps the
/// connection the host's sockets share, and one after a pin dials later
/// sockets anew through the relay.
#[test_case(false, 1 ; "nothing_pinned_keeps_the_shared_connection")]
#[test_case(true, 2 ; "a_pin_gives_way_to_a_new_connection_through_the_relay")]
#[tokio::test]
async fn unpinning_a_host_dials_anew_only_after_a_pin(pinned: bool, connections: usize) {
    let server = server(true);
    let dialer = dialer(&server, generous());
    if pinned {
        let candidate = server.endpoint.local_addr().unwrap();
        dialer.pin(SERVER_NAME, SECURE_PORT, vec![candidate]);
    }
    let (_first, mut first_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert!(matches!(
        next(&mut first_heard).await,
        Some(SocketEvent::Opened { direct, .. }) if direct == pinned
    ));

    dialer.pin(SERVER_NAME, SECURE_PORT, Vec::new());
    let (_second, mut second_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(next(&mut second_heard).await, opened_with(PROTOCOL));
    assert_eq!(server.connections(), connections);
}

/// A candidate that never answers within the direct time leaves the socket
/// to open through the relay.
#[tokio::test]
async fn a_preferred_candidate_that_never_answers_gives_way_to_the_relay() {
    let server = server(true);
    let silent = UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap();
    let dialer = dialer(
        &server,
        Timing {
            direct_within: SHORT,
            ..generous()
        },
    );
    dialer.prefer(SERVER_NAME, SECURE_PORT, vec![silent.local_addr().unwrap()]);

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(next(&mut heard).await, opened_with(PROTOCOL));
}

/// A host pinned to a candidate opens its sockets there, past the relay.
#[tokio::test]
async fn a_pinned_candidate_carries_the_sockets() {
    let server = server(true);
    let dialer = dialer(&server, generous());
    dialer.pin(
        SERVER_NAME,
        SECURE_PORT,
        vec![server.endpoint.local_addr().unwrap()],
    );

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(
        next(&mut heard).await,
        Some(SocketEvent::Opened {
            protocol: PROTOCOL.to_owned(),
            direct: true,
        })
    );
}

/// Pinning a host again to the same candidate, as the app does before each
/// socket, keeps the connection its sockets share.
#[tokio::test]
async fn pinning_again_to_the_same_candidate_keeps_the_shared_connection() {
    let server = server(true);
    let dialer = dialer(&server, generous());
    let candidate = server.endpoint.local_addr().unwrap();
    dialer.pin(SERVER_NAME, SECURE_PORT, vec![candidate]);
    let (_first, mut first_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert!(matches!(
        next(&mut first_heard).await,
        Some(SocketEvent::Opened { direct: true, .. })
    ));

    dialer.pin(SERVER_NAME, SECURE_PORT, vec![candidate]);
    let (_second, mut second_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert!(matches!(
        next(&mut second_heard).await,
        Some(SocketEvent::Opened { direct: true, .. })
    ));
    assert_eq!(server.connections(), 1);
}

/// A pinned candidate that never answers leaves the socket unanswered,
/// so the app opens a WebSocket at the address it picked, and nothing
/// goes through the relay.
#[tokio::test]
async fn a_pinned_candidate_that_never_answers_never_gives_way_to_the_relay() {
    let server = server(true);
    let silent = UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap();
    let dialer = dialer(&server, timing(SHORT, UNREACHED));
    dialer.pin(SERVER_NAME, SECURE_PORT, vec![silent.local_addr().unwrap()]);

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert_eq!(
        next(&mut heard).await,
        Some(SocketEvent::Unanswered {
            unreached: Unreached::TimedOut,
            reason: TIMED_OUT.to_owned()
        })
    );
    assert_eq!(server.connections(), 0);
}

#[derive(Clone, Copy, Debug)]
enum Choice {
    Prefer,
    Pin,
    Neither,
}

/// For one host, `pin` and `prefer` replace each other, the last call
/// wins, and pinning no candidates unpins: a pinned candidate that never
/// answers leaves the socket unanswered, a preferred one, kept or not, gives
/// way to the relay.
#[test_case(Choice::Prefer, Choice::Pin, None ; "pin_after_prefer")]
#[test_case(Choice::Pin, Choice::Prefer, opened_with(PROTOCOL) ; "prefer_after_pin")]
#[test_case(Choice::Pin, Choice::Neither, opened_with(PROTOCOL) ; "nothing_after_pin")]
#[test_case(Choice::Prefer, Choice::Neither, opened_with(PROTOCOL) ; "nothing_after_prefer")]
#[tokio::test]
async fn the_last_of_pin_and_prefer_decides_where_sockets_dial(
    first: Choice,
    last: Choice,
    expected: Option<SocketEvent>,
) {
    let server = server(true);
    let silent = UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.unwrap();
    let dialer = dialer(
        &server,
        Timing {
            direct_within: SHORT,
            ..timing(SHORT * 3, UNREACHED)
        },
    );
    for choice in [first, last] {
        let candidates = vec![silent.local_addr().unwrap()];
        match choice {
            Choice::Prefer => dialer.prefer(SERVER_NAME, SECURE_PORT, candidates),
            Choice::Pin => dialer.pin(SERVER_NAME, SECURE_PORT, candidates),
            Choice::Neither => dialer.pin(SERVER_NAME, SECURE_PORT, Vec::new()),
        }
    }

    let (_socket, mut heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    let expected = expected.unwrap_or(SocketEvent::Unanswered {
        unreached: Unreached::TimedOut,
        reason: TIMED_OUT.to_owned(),
    });
    assert_eq!(next(&mut heard).await, Some(expected));
}

/// Preferring the punched candidate the round already prefers keeps later
/// sockets past the relay.
#[tokio::test]
async fn preferring_the_same_punched_candidate_again_keeps_sockets_past_the_relay() {
    let (server, relay) = punching_server().await;
    let dialer = dialer_behind(&server, relay, Nat::Filtering);
    let candidate = punched(&dialer).await.unwrap();
    let (_first, mut first_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);
    assert!(matches!(
        next(&mut first_heard).await,
        Some(SocketEvent::Opened { direct: true, .. })
    ));

    dialer.prefer(SERVER_NAME, SECURE_PORT, vec![candidate]);
    let (_second, mut second_heard) = opened(&dialer, SERVER_NAME, OPENED_PATH);

    assert!(matches!(
        next(&mut second_heard).await,
        Some(SocketEvent::Opened { direct: true, .. })
    ));
}

/// The server offers rounds only through the relay, so once a punch got
/// through and the host's sockets go past the relay, another round asks
/// nothing and takes no connection.
#[tokio::test]
async fn a_punch_while_sockets_go_past_the_relay_asks_nothing() {
    let (server, relay) = punching_server().await;
    let dialer = dialer_behind(&server, relay, Nat::Filtering);
    punched(&dialer).await.unwrap();
    let connections = server.connections();
    let url = format!("https://{SERVER_NAME}{PUNCH_PATH}");

    let again = time::timeout(WAIT, dialer.punch(&url, &HashMap::new()))
        .await
        .unwrap();

    assert!(matches!(again, Err(PunchError::PastTheRelay)), "{again:?}");
    assert_eq!(server.connections(), connections);
}
