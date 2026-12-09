//! Client QUIC through the relay's UDP port, to devices on either tunnel kind.

use std::{
    io::{self, ErrorKind},
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket},
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use caudra_connect::{
    DeviceKey, PacketReceiver, PacketSender, Tunnel,
    api::SuspensionReason,
    label::Label,
    quic::{ACCESS_DENIED, CONNECTION_ID_LEN, ROUTE_LEN, Route as QuicRoute, RoutedCidGenerator},
    testing::within,
    virtual_socket::{DatagramSink, VirtualFeed, virtual_socket},
    wire::{HANDSHAKE_DEADLINE, Packet},
};
use caudra_proxy::tls::testing::{Negotiated, classical, recording};
use quinn::{
    ClientConfig, Connection, ConnectionError, ConnectionId, ConnectionIdGenerator, Endpoint,
    EndpointConfig, Incoming, ServerConfig, TokioRuntime, TransportConfig, TransportErrorCode,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    NamedGroup, RootCertStore,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject},
    version::TLS13,
};
use test_case::test_case;
use tokio::{net::UdpSocket, sync::mpsc, task::JoinSet};
use tracing_subscriber::EnvFilter;

use super::{
    APEX_HOST, CLIENT_CONNECTION_LOG, CapturedLogs, PING, RELAY_LOGS, Registered, UNKNOWN_HOST,
    apex_relay, issue, register, stored_device,
};
use crate::{
    Limits, RelayConfig,
    metrics::{DatagramDrop, Outcome},
    testing::{TEST_DEVICE_ZONE, TEST_RELAY_HOST, TestRelay},
    tls::crypto_provider,
    udp::{MAX_ADMISSIONS_PER_DEVICE, READING_DEADLINE},
    unix_now,
};

const TEST_ALPN: &[u8] = b"caudra-test";
/// Where the device's QUIC endpoint believes it listens, behind its tunnel.
const DEVICE_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443);
/// Where a captured client claims to send from; only its Initial leaves.
const CAPTURED_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1);
/// A loopback address of another client network than 127.0.0.1.
const OTHER_LOOPBACK: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
/// A loopback address of a third client network.
const THIRD_LOOPBACK: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);
const UNKNOWN_VERSION: [u8; 4] = [0x1a, 0x2a, 0x3a, 0x4a];
const QUIC_V1: [u8; 4] = [0, 0, 0, 1];
const LONG_INITIAL: u8 = 0xc0;
const SHORT_HEADER: u8 = 0x40;
const PROBE_DCID: [u8; 8] = [1; 8];
const PROBE_SCID: [u8; 8] = [2; 8];
const MIN_CLIENT_DATAGRAM: usize = 1200;
const RECEIVE_BUFFER: usize = 2048;
/// What an unvalidated address may receive per byte it sent.
const AMPLIFICATION: usize = 3;
const QUIC_TRANSPORT_LOG: &str = "transport=\"quic\"";
const CLIENT_SCID: [u8; 8] = [3; 8];
const OTHER_SCID: [u8; 8] = [4; 8];
const ORIGINAL_DCID: [u8; 8] = [5; 8];
const REPLY_SUFFIX: u8 = 6;
const OTHER_SUFFIX: u8 = 7;
const REPLY: usize = 100;
const BAN_DAYS: u64 = 1;
/// Protocol names long enough that a ClientHello offering them spans two Initials.
const LONG_ALPN: [u8; 200] = [b'a'; 200];
const LONG_ALPNS: usize = 8;
const JUST_BEFORE: Duration = Duration::from_millis(1);

#[derive(Debug, Clone, Copy)]
enum TunnelKind {
    WebSocket,
    Quic,
}

impl TunnelKind {
    async fn open(self, relay: &TestRelay, key: &DeviceKey) -> Tunnel {
        let tunnel = match self {
            Self::WebSocket => relay.tunnel(key).await,
            Self::Quic => relay.quic_tunnel(key).await,
        };
        tunnel.unwrap()
    }
}

/// A device serving QUIC through its tunnel, echoing every stream. Its endpoint outlives the
/// tunnel it started on.
struct QuicDevice {
    tunnel: Tunnel,
    sink: SwitchingSink,
    feed: VirtualFeed,
    _endpoint: Endpoint,
    tasks: JoinSet<()>,
    negotiated: Negotiated,
}

impl QuicDevice {
    /// Moves the device's endpoint onto `tunnel`, closing the one it had.
    fn reconnect(&mut self, mut tunnel: Tunnel) {
        *self.sink.0.lock().unwrap() = tunnel.packet_sender();
        self.tasks
            .spawn(deliver(tunnel.take_packets().unwrap(), self.feed.clone()));
        self.tunnel = tunnel;
    }
}

/// Sends through whichever tunnel the device has now.
#[derive(Debug, Clone)]
struct SwitchingSink(Arc<Mutex<PacketSender>>);

impl DatagramSink for SwitchingSink {
    fn try_send_to(&self, datagram: &[u8], destination: SocketAddr) -> io::Result<()> {
        self.0.lock().unwrap().try_send_to(datagram, destination)
    }

    fn poll_writable(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

async fn deliver(mut packets: PacketReceiver, feed: VirtualFeed) {
    while let Some(packet) = packets.recv().await {
        feed.feed(packet.client, packet.payload);
    }
}

fn transport() -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    config.mtu_discovery_config(None);
    Arc::new(config)
}

fn roots(relay: &TestRelay) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(relay.root_pem().as_bytes()).unwrap())
        .unwrap();
    roots
}

fn client_config(relay: &TestRelay) -> ClientConfig {
    client_config_offering(relay, crypto_provider(), vec![TEST_ALPN.to_vec()])
}

fn client_config_offering(
    relay: &TestRelay,
    provider: Arc<CryptoProvider>,
    alpns: Vec<Vec<u8>>,
) -> ClientConfig {
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .with_root_certificates(roots(relay))
        .with_no_client_auth();
    tls.alpn_protocols = alpns;
    let mut config = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
    config.transport_config(transport());
    config
}

fn quic_device(
    mut tunnel: Tunnel,
    chain_pem: &str,
    key_pkcs8: Vec<u8>,
    provider: &CryptoProvider,
) -> QuicDevice {
    let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pkcs8));
    let (provider, negotiated) = recording(provider);
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
    tls.alpn_protocols = vec![TEST_ALPN.to_vec()];
    let mut server = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));
    server.transport_config(transport());
    let route = tunnel.ready().route.clone().unwrap();
    let generator = RoutedCidGenerator::new(route).unwrap();
    let mut endpoint_config = EndpointConfig::default();
    endpoint_config.cid_generator(move || Box::new(generator.clone()));
    let sink = SwitchingSink(Arc::new(Mutex::new(tunnel.packet_sender())));
    let (socket, feed) = virtual_socket(DEVICE_ADDR, sink.clone());
    let endpoint = Endpoint::new_with_abstract_socket(
        endpoint_config,
        Some(server),
        socket,
        Arc::new(TokioRuntime),
    )
    .unwrap();
    let mut tasks = JoinSet::new();
    tasks.spawn(deliver(tunnel.take_packets().unwrap(), feed.clone()));
    let accepting = endpoint.clone();
    tasks.spawn(async move {
        while let Some(incoming) = accepting.accept().await {
            tokio::spawn(echo_streams(incoming));
        }
    });
    QuicDevice {
        tunnel,
        sink,
        feed,
        _endpoint: endpoint,
        tasks,
        negotiated,
    }
}

async fn echo_streams(incoming: Incoming) {
    let Ok(connection) = incoming.await else {
        return;
    };
    while let Ok((mut send, mut recv)) = connection.accept_bi().await {
        tokio::spawn(async move {
            if let Ok(received) = recv.read_to_end(PING.len()).await {
                let _ = send.write_all(&received).await;
                let _ = send.finish();
            }
        });
    }
}

/// A registered device with a certificate, serving QUIC through a tunnel of `kind`.
async fn quic_device_online(relay: &TestRelay, kind: TunnelKind) -> (Registered, QuicDevice) {
    quic_device_on(relay, kind, &crypto_provider()).await
}

/// [`quic_device_online`] with the device's TLS on `provider`.
async fn quic_device_on(
    relay: &TestRelay,
    kind: TunnelKind,
    provider: &CryptoProvider,
) -> (Registered, QuicDevice) {
    let registered = register(relay).await;
    let (key_pkcs8, status) = issue(&registered, None).await;
    let tunnel = kind.open(relay, &registered.key).await;
    let device = quic_device(tunnel, &status.chain_pem.unwrap(), key_pkcs8, provider);
    (registered, device)
}

/// A registered device online over a WebSocket tunnel, and the client packets it receives.
async fn raw_device(relay: &TestRelay) -> (Registered, Tunnel, PacketReceiver) {
    let registered = register(relay).await;
    let mut tunnel = relay.tunnel(&registered.key).await.unwrap();
    let packets = tunnel.take_packets().unwrap();
    (registered, tunnel, packets)
}

fn quic_client(relay: &TestRelay, address: Ipv4Addr) -> Endpoint {
    let mut endpoint = Endpoint::client(SocketAddr::from((address, 0))).unwrap();
    endpoint.set_default_client_config(client_config(relay));
    endpoint
}

async fn dial(relay: &TestRelay, host: &str) -> Result<(Endpoint, Connection), ConnectionError> {
    let client = quic_client(relay, Ipv4Addr::LOCALHOST);
    let connection = within(client.connect(relay.udp_addr(), host).unwrap()).await?;
    Ok((client, connection))
}

async fn echo(connection: &Connection) {
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    send.write_all(PING).await.unwrap();
    send.finish().unwrap();
    assert_eq!(recv.read_to_end(PING.len()).await.unwrap(), PING);
}

fn assert_access_denied(dialed: Result<(Endpoint, Connection), ConnectionError>) {
    match dialed {
        Err(ConnectionError::ConnectionClosed(close)) => {
            assert_eq!(close.error_code, TransportErrorCode::crypto(ACCESS_DENIED));
        }
        Err(other) => panic!("expected access_denied, got {other:?}"),
        Ok(_) => panic!("expected access_denied, got a connection"),
    }
}

/// Keeps what a client endpoint sends instead of sending it.
#[derive(Debug)]
struct Capture(mpsc::UnboundedSender<Bytes>);

impl DatagramSink for Capture {
    fn try_send_to(&self, datagram: &[u8], _: SocketAddr) -> io::Result<()> {
        let _ = self.0.send(Bytes::copy_from_slice(datagram));
        Ok(())
    }

    fn poll_writable(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A client of a build before post-quantum key exchange, whose whole ClientHello fits its first
/// Initial.
fn one_initial_client_config(relay: &TestRelay) -> ClientConfig {
    client_config_offering(relay, classical(), vec![TEST_ALPN.to_vec()])
}

/// The first datagram a client dialing `host` sends: its Initial with the whole ClientHello.
async fn client_initial(relay: &TestRelay, host: &str) -> Bytes {
    initials(
        EndpointConfig::default(),
        one_initial_client_config(relay),
        relay,
        host,
    )
    .await
    .0
}

/// The first two datagrams a client dialing `host` with `endpoint` and `config` sends.
async fn initials(
    endpoint: EndpointConfig,
    config: ClientConfig,
    relay: &TestRelay,
    host: &str,
) -> (Bytes, mpsc::UnboundedReceiver<Bytes>) {
    let (sent, mut captured) = mpsc::unbounded_channel();
    let (socket, _feed) = virtual_socket(CAPTURED_ADDR, Capture(sent));
    let endpoint =
        Endpoint::new_with_abstract_socket(endpoint, None, socket, Arc::new(TokioRuntime)).unwrap();
    let _connecting = endpoint
        .connect_with(config, relay.udp_addr(), host)
        .unwrap();
    let first = within(captured.recv()).await.unwrap();
    (first, captured)
}

/// Issues one connection ID, so a test picks the source connection ID of a client's Initials.
#[derive(Clone)]
struct FixedCid(ConnectionId);

impl ConnectionIdGenerator for FixedCid {
    fn generate_cid(&mut self) -> ConnectionId {
        self.0
    }

    fn cid_len(&self) -> usize {
        self.0.len()
    }

    fn cid_lifetime(&self) -> Option<Duration> {
        None
    }
}

/// The Initial a client dialing `host` sends to `dcid` from `scid`.
async fn addressed_initial(relay: &TestRelay, host: &str, dcid: &[u8], scid: &[u8]) -> Bytes {
    let mut endpoint = EndpointConfig::default();
    let scid = FixedCid(ConnectionId::new(scid));
    endpoint.cid_generator(move || Box::new(scid.clone()));
    let mut config = one_initial_client_config(relay);
    let dcid = ConnectionId::new(dcid);
    config.initial_dst_cid_provider(Arc::new(move || dcid));
    initials(endpoint, config, relay, host).await.0
}

/// A connection ID under `route`, ending in `suffix`.
fn routed_cid(route: &QuicRoute, suffix: u8) -> [u8; CONNECTION_ID_LEN] {
    let mut cid = [suffix; CONNECTION_ID_LEN];
    cid[..ROUTE_LEN].copy_from_slice(&route.0);
    cid
}

/// A long-header packet as a device's endpoint answers a client: to the client's connection
/// ID, from its own.
fn device_reply(client: &[u8], server: &[u8]) -> Bytes {
    let mut packet = vec![LONG_INITIAL];
    packet.extend_from_slice(&QUIC_V1);
    packet.push(client.len() as u8);
    packet.extend_from_slice(client);
    packet.push(server.len() as u8);
    packet.extend_from_slice(server);
    packet.resize(REPLY, 0);
    Bytes::from(packet)
}

async fn raw_client() -> UdpSocket {
    raw_client_on(Ipv4Addr::LOCALHOST).await
}

async fn raw_client_on(address: Ipv4Addr) -> UdpSocket {
    UdpSocket::bind((address, 0)).await.unwrap()
}

/// The next datagram `socket` receives.
async fn received(socket: &UdpSocket) -> Vec<u8> {
    let mut buffer = vec![0; RECEIVE_BUFFER];
    let length = within(socket.recv(&mut buffer)).await.unwrap();
    buffer.truncate(length);
    buffer
}

/// Whether `socket` holds no datagram right now.
fn nothing_arrived(socket: &UdpSocket) -> bool {
    let mut buffer = [0; RECEIVE_BUFFER];
    matches!(socket.try_recv(&mut buffer), Err(error) if error.kind() == ErrorKind::WouldBlock)
}

#[test_case(TunnelKind::WebSocket ; "websocket")]
#[test_case(TunnelKind::Quic ; "quic")]
#[tokio::test]
async fn client_quic_reaches_a_device_on_either_tunnel(kind: TunnelKind) {
    let relay = TestRelay::start().await.unwrap();
    let (registered, _device) = quic_device_online(&relay, kind).await;

    let (_client, connection) = dial(&relay, &registered.address()).await.unwrap();

    within(echo(&connection)).await;
    within(echo(&connection)).await;
}

/// The relay reads the client's hello without terminating it, so the device's TLS decides: a
/// post-quantum hello spans two Initials, and an end of an older build still connects.
#[test_case(crypto_provider(), crypto_provider(), NamedGroup::X25519MLKEM768 ; "both_upgraded")]
#[test_case(classical(), crypto_provider(), NamedGroup::X25519 ; "classical_client")]
#[test_case(crypto_provider(), classical(), NamedGroup::secp384r1 ; "classical_device")]
#[tokio::test]
async fn client_quic_through_the_relay_agrees_on(
    client: Arc<CryptoProvider>,
    device: Arc<CryptoProvider>,
    group: NamedGroup,
) {
    let relay = TestRelay::start().await.unwrap();
    let (registered, device) = quic_device_on(&relay, TunnelKind::Quic, &device).await;
    let mut endpoint = Endpoint::client(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    endpoint.set_default_client_config(client_config_offering(
        &relay,
        client,
        vec![TEST_ALPN.to_vec()],
    ));

    let connecting = endpoint
        .connect(relay.udp_addr(), &registered.address())
        .unwrap();
    let connection = within(connecting).await.unwrap();

    within(echo(&connection)).await;
    assert_eq!(device.negotiated.group(), Some(group));
}

#[test_case(TunnelKind::WebSocket, None ; "websocket")]
#[test_case(TunnelKind::Quic, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)) ; "quic")]
#[tokio::test]
async fn ready_names_the_address_a_quic_tunnel_arrived_from(
    kind: TunnelKind,
    observed: Option<IpAddr>,
) {
    let relay = TestRelay::start().await.unwrap();
    let registered = register(&relay).await;
    issue(&registered, None).await;

    let tunnel = kind.open(&relay, &registered.key).await;

    let seen = tunnel.ready().observed;
    assert_eq!(seen.map(|address| address.ip()), observed);
    assert!(seen.is_none_or(|address| address.port() != 0));
}

#[derive(Debug, Clone, Copy)]
enum Refused {
    WrongLabel,
    Offline,
    UnknownHost,
}

#[test_case(Refused::WrongLabel, Outcome::WrongLabel ; "wrong_label")]
#[test_case(Refused::Offline, Outcome::Offline ; "offline")]
#[test_case(Refused::UnknownHost, Outcome::UnknownHost ; "unknown_host")]
#[tokio::test]
async fn client_quic_to_a_refused_name_closes_with_access_denied(
    refused: Refused,
    outcome: Outcome,
) {
    let relay = TestRelay::start().await.unwrap();
    let (registered, _device) = quic_device_online(&relay, TunnelKind::WebSocket).await;
    let host = match refused {
        Refused::WrongLabel => Label::generate().unwrap().address(&registered.device.host),
        Refused::Offline => register(&relay).await.address(),
        Refused::UnknownHost => UNKNOWN_HOST.to_owned(),
    };

    assert_access_denied(dial(&relay, &host).await);
    relay.flows_ended(outcome, 1).await;
}

#[tokio::test]
async fn client_quic_from_a_network_past_the_cap_closes_with_access_denied() {
    let relay = TestRelay::start_with(one_network()).await.unwrap();
    let (registered, _device) = quic_device_online(&relay, TunnelKind::WebSocket).await;
    assert!(
        relay
            .admits_client(&registered.device.id, OTHER_LOOPBACK)
            .await
    );

    assert_access_denied(dial(&relay, &registered.address()).await);
    relay.flows_ended(Outcome::Capped, 1).await;
    assert_eq!(relay.client_network_refusals(), 1);
}

#[test_case(None ; "suspended")]
#[test_case(Some(BAN_DAYS) ; "banned")]
#[tokio::test]
async fn a_suspended_device_loses_its_flows_and_refuses_new_ones(ban_days: Option<u64>) {
    let relay = TestRelay::start().await.unwrap();
    let (registered, _device) = quic_device_online(&relay, TunnelKind::Quic).await;
    let (_client, connection) = dial(&relay, &registered.address()).await.unwrap();
    within(echo(&connection)).await;

    relay
        .authority()
        .registry()
        .suspend(
            stored_device(&relay, &registered).await,
            SuspensionReason::Phishing,
            None,
            ban_days,
            unix_now(),
        )
        .await
        .unwrap();
    relay.sync_mirror().await.unwrap();
    let (mut send, _recv) = connection.open_bi().await.unwrap();
    send.write_all(PING).await.unwrap();

    relay.datagrams_dropped(DatagramDrop::Offline, 1).await;
    assert_access_denied(dial(&relay, &registered.address()).await);
    relay.flows_ended(Outcome::Offline, 1).await;
}

fn one_network() -> Limits {
    Limits {
        client_networks_review_at: 1,
        client_networks_per_device_per_day: 1,
        ..Limits::default()
    }
}

#[test_case(Limits::default(), None ; "admitted")]
#[test_case(one_network(), Some(Outcome::Capped) ; "past_the_cap")]
#[tokio::test]
async fn a_migration_counts_its_network_against_the_cap(limits: Limits, refused: Option<Outcome>) {
    let relay = TestRelay::start_with(limits).await.unwrap();
    let (registered, _device) = quic_device_online(&relay, TunnelKind::WebSocket).await;
    let (client, connection) = dial(&relay, &registered.address()).await.unwrap();
    within(echo(&connection)).await;

    client
        .rebind(StdUdpSocket::bind((OTHER_LOOPBACK, 0)).unwrap())
        .unwrap();

    match refused {
        None => within(echo(&connection)).await,
        Some(outcome) => {
            let (mut send, _recv) = connection.open_bi().await.unwrap();
            send.write_all(PING).await.unwrap();
            relay.flows_ended(outcome, 1).await;
            assert_eq!(relay.client_network_refusals(), 1);
        }
    }
}

/// A short-header datagram to `cid`.
fn short_header(cid: &[u8]) -> Vec<u8> {
    let mut datagram = vec![SHORT_HEADER];
    datagram.extend_from_slice(cid);
    datagram.resize(MIN_CLIENT_DATAGRAM, 0);
    datagram
}

#[test_case(false ; "migration_alone")]
#[test_case(true ; "then_a_handshake_proves_the_address")]
#[tokio::test]
async fn a_migrated_address_records_its_network_only_once_a_handshake_proves_it(handshake: bool) {
    let relay = TestRelay::start_with(one_network()).await.unwrap();
    let (registered, tunnel, mut packets) = raw_device(&relay).await;
    let route = tunnel.ready().route.clone().unwrap();
    let spoofed = raw_client_on(OTHER_LOOPBACK).await;
    let migration = short_header(&routed_cid(&route, REPLY_SUFFIX));
    spoofed.send_to(&migration, relay.udp_addr()).await.unwrap();
    within(packets.recv()).await.unwrap();
    let reply = Packet {
        client: spoofed.local_addr().unwrap(),
        payload: Bytes::from(vec![SHORT_HEADER; REPLY]),
    };
    tunnel.packet_sender().send(&reply).unwrap();
    received(&spoofed).await;
    spoofed.send_to(&migration, relay.udp_addr()).await.unwrap();
    within(packets.recv()).await.unwrap();

    if handshake {
        let initial =
            addressed_initial(&relay, &registered.address(), &ORIGINAL_DCID, &CLIENT_SCID).await;
        spoofed.send_to(&initial, relay.udp_addr()).await.unwrap();
        assert_eq!(within(packets.recv()).await.unwrap().payload, initial);
        let server_cid = routed_cid(&route, OTHER_SUFFIX);
        let reply = Packet {
            client: spoofed.local_addr().unwrap(),
            payload: device_reply(&CLIENT_SCID, &server_cid),
        };
        tunnel.packet_sender().send(&reply).unwrap();
        received(&spoofed).await;
        let proof = short_header(&server_cid);
        spoofed.send_to(&proof, relay.udp_addr()).await.unwrap();
        relay
            .client_network_recorded(&registered.device.id, OTHER_LOOPBACK)
            .await;
    }
    relay.expire_flows();
    relay.flows_ended(Outcome::Spliced, 1).await;

    assert_eq!(
        relay
            .admits_client(&registered.device.id, Ipv4Addr::LOCALHOST)
            .await,
        !handshake
    );
}

#[tokio::test]
async fn a_device_reaches_only_the_addresses_of_its_flows() {
    let relay = TestRelay::start().await.unwrap();
    let (_registered, tunnel, _packets) = raw_device(&relay).await;
    let victim = raw_client().await;
    let packet = Packet {
        client: victim.local_addr().unwrap(),
        payload: Bytes::from(vec![SHORT_HEADER; MIN_CLIENT_DATAGRAM]),
    };

    tunnel.packet_sender().send(&packet).unwrap();

    relay.datagrams_dropped(DatagramDrop::Unroutable, 1).await;
    assert!(nothing_arrived(&victim));
}

#[tokio::test]
async fn a_device_route_outlasts_its_tunnel_and_is_its_own() {
    let relay = TestRelay::start().await.unwrap();
    let registered = register(&relay).await;
    let other = register(&relay).await;

    let first = relay.tunnel(&registered.key).await.unwrap();
    let route = first.ready().route.clone();
    drop(first);
    let again = relay.quic_tunnel(&registered.key).await.unwrap();
    let other_tunnel = relay.tunnel(&other.key).await.unwrap();

    assert!(route.is_some());
    assert_eq!(again.ready().route, route);
    assert_ne!(other_tunnel.ready().route, route);
}

#[tokio::test]
async fn client_initials_past_the_rate_limit_are_dropped() {
    let limits = Limits {
        initials_per_ip_per_minute: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let (registered, _tunnel, mut packets) = raw_device(&relay).await;
    let client = raw_client().await;

    for _ in 0..2 {
        let initial = client_initial(&relay, &registered.address()).await;
        client.send_to(&initial, relay.udp_addr()).await.unwrap();
    }

    let forwarded = within(packets.recv()).await.unwrap();
    assert_eq!(forwarded.client, client.local_addr().unwrap());
    relay.datagrams_dropped(DatagramDrop::RateLimited, 1).await;
}

#[tokio::test]
async fn an_unknown_version_hears_version_negotiation() {
    let relay = TestRelay::start().await.unwrap();
    let client = raw_client().await;
    let mut probe = vec![LONG_INITIAL];
    probe.extend_from_slice(&UNKNOWN_VERSION);
    probe.push(PROBE_DCID.len() as u8);
    probe.extend_from_slice(&PROBE_DCID);
    probe.push(PROBE_SCID.len() as u8);
    probe.extend_from_slice(&PROBE_SCID);
    probe.resize(MIN_CLIENT_DATAGRAM, 0);

    client.send_to(&probe, relay.udp_addr()).await.unwrap();
    let mut answer = vec![0; RECEIVE_BUFFER];
    let (length, _) = within(client.recv_from(&mut answer)).await.unwrap();
    answer.truncate(length);

    let mut expected = vec![0, 0, 0, 0, PROBE_SCID.len() as u8];
    expected.extend_from_slice(&PROBE_SCID);
    expected.push(PROBE_DCID.len() as u8);
    expected.extend_from_slice(&PROBE_DCID);
    assert_eq!(answer[1..=expected.len()], expected[..]);
    assert!(
        answer[1 + expected.len()..]
            .chunks(QUIC_V1.len())
            .any(|version| version == QUIC_V1)
    );
}

#[tokio::test]
async fn quic_flow_logs_name_the_transport_and_hold_no_label() {
    let logs = CapturedLogs::default();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new(RELAY_LOGS))
            .with_ansi(false)
            .with_writer(logs.clone())
            .finish(),
    );
    let relay = TestRelay::start().await.unwrap();
    let (registered, _device) = quic_device_online(&relay, TunnelKind::WebSocket).await;
    let (_client, connection) = dial(&relay, &registered.address()).await.unwrap();
    within(echo(&connection)).await;
    let wrong = Label::generate().unwrap();
    assert_access_denied(dial(&relay, &wrong.address(&registered.device.host)).await);

    relay.expire_flows();

    relay.flows_ended(Outcome::Spliced, 1).await;
    relay.flows_ended(Outcome::WrongLabel, 1).await;
    let logged = logs.text();
    let flow = logged
        .lines()
        .find(|line| line.contains(CLIENT_CONNECTION_LOG))
        .unwrap_or_else(|| panic!("{logged}"));
    assert!(flow.contains(QUIC_TRANSPORT_LOG), "{flow}");
    for label in [&registered.label, &wrong] {
        assert!(!logged.contains(label.as_str()), "{logged}");
    }
}

#[tokio::test]
async fn a_draining_relay_takes_no_new_quic_but_keeps_its_flows() {
    let mut relay = TestRelay::start().await.unwrap();
    let (registered, _device) = quic_device_online(&relay, TunnelKind::WebSocket).await;
    let (_client, connection) = dial(&relay, &registered.address()).await.unwrap();
    within(echo(&connection)).await;
    let initial = client_initial(&relay, &registered.address()).await;

    relay.shutdown().await;
    raw_client()
        .await
        .send_to(&initial, relay.udp_addr())
        .await
        .unwrap();

    relay.datagrams_dropped(DatagramDrop::Draining, 1).await;
    within(echo(&connection)).await;
    relay.expire_flows();
    within(relay.finished()).await;
}

#[tokio::test]
async fn an_unproven_address_gets_at_most_three_times_what_it_sent() {
    let relay = TestRelay::start().await.unwrap();
    let (registered, tunnel, mut packets) = raw_device(&relay).await;
    let client = raw_client().await;
    let initial = client_initial(&relay, &registered.address()).await;
    client.send_to(&initial, relay.udp_addr()).await.unwrap();
    within(packets.recv()).await.unwrap();
    let reply = Packet {
        client: client.local_addr().unwrap(),
        payload: Bytes::from(vec![SHORT_HEADER; initial.len()]),
    };

    for _ in 0..=AMPLIFICATION {
        tunnel.packet_sender().send(&reply).unwrap();
    }

    relay
        .datagrams_dropped(DatagramDrop::Amplification, 1)
        .await;
    let mut buffer = [0; RECEIVE_BUFFER];
    for _ in 0..AMPLIFICATION {
        assert_eq!(
            within(client.recv(&mut buffer)).await.unwrap(),
            initial.len()
        );
    }
    assert!(nothing_arrived(&client));
}

#[derive(Debug, Clone, Copy)]
enum Continuation {
    Exact,
    OtherScid,
    UnknownCid,
}

#[test_case(Continuation::Exact, None ; "exact")]
#[test_case(Continuation::OtherScid, Some(Outcome::WrongLabel) ; "other_scid")]
#[test_case(Continuation::UnknownCid, Some(Outcome::WrongLabel) ; "unknown_cid")]
#[tokio::test]
async fn only_the_exact_continuation_of_a_device_reply_skips_admission(
    continuation: Continuation,
    refused: Option<Outcome>,
) {
    let relay = TestRelay::start().await.unwrap();
    let (registered, tunnel, mut packets) = raw_device(&relay).await;
    let route = tunnel.ready().route.clone().unwrap();
    let client = raw_client().await;
    let first =
        addressed_initial(&relay, &registered.address(), &ORIGINAL_DCID, &CLIENT_SCID).await;
    client.send_to(&first, relay.udp_addr()).await.unwrap();
    within(packets.recv()).await.unwrap();
    let server_cid = routed_cid(&route, REPLY_SUFFIX);
    let reply = Packet {
        client: client.local_addr().unwrap(),
        payload: device_reply(&CLIENT_SCID, &server_cid),
    };
    tunnel.packet_sender().send(&reply).unwrap();
    assert_eq!(received(&client).await, reply.payload);
    let (dcid, scid) = match continuation {
        Continuation::Exact => (server_cid, CLIENT_SCID),
        Continuation::OtherScid => (server_cid, OTHER_SCID),
        Continuation::UnknownCid => (routed_cid(&route, OTHER_SUFFIX), CLIENT_SCID),
    };
    let wrong = Label::generate().unwrap().address(&registered.device.host);

    let next = addressed_initial(&relay, &wrong, &dcid, &scid).await;
    client.send_to(&next, relay.udp_addr()).await.unwrap();

    match refused {
        None => assert_eq!(within(packets.recv()).await.unwrap().payload, next),
        Some(outcome) => {
            relay.flows_ended(outcome, 1).await;
            received(&client).await;
        }
    }
}

#[tokio::test]
async fn a_relay_routed_initial_runs_admission_unless_it_continues_a_relay_reply() {
    let relay = TestRelay::start().await.unwrap();
    let dcid = routed_cid(&relay.relay_quic_route(), REPLY_SUFFIX);
    let initial = addressed_initial(&relay, UNKNOWN_HOST, &dcid, &CLIENT_SCID).await;

    raw_client()
        .await
        .send_to(&initial, relay.udp_addr())
        .await
        .unwrap();

    relay.flows_ended(Outcome::UnknownHost, 1).await;
}

#[tokio::test]
async fn client_quic_to_the_apex_host_closes_with_its_own_outcome() {
    let relay = apex_relay().await;

    assert_access_denied(dial(&relay, APEX_HOST).await);

    relay.flows_ended(Outcome::Apex, 1).await;
}

#[derive(Debug, Clone, Copy)]
enum Cap {
    Relay,
    Device,
    Client,
}

#[test_case(Cap::Relay ; "max_flows")]
#[test_case(Cap::Device ; "flows_per_device")]
#[test_case(Cap::Client ; "flows_per_ip")]
#[tokio::test]
async fn a_flow_past_a_cap_is_refused_as_overloaded(cap: Cap) {
    let mut limits = Limits::default();
    match cap {
        Cap::Relay => limits.max_flows = 1,
        Cap::Device => limits.flows_per_device = 1,
        Cap::Client => limits.flows_per_client = 1,
    }
    let relay = TestRelay::start_with(limits).await.unwrap();
    let (registered, _tunnel, mut packets) = raw_device(&relay).await;
    let (other, _other_tunnel, _other_packets) = raw_device(&relay).await;
    let first = raw_client().await;
    let initial = client_initial(&relay, &registered.address()).await;
    first.send_to(&initial, relay.udp_addr()).await.unwrap();
    within(packets.recv()).await.unwrap();
    let (second, host) = match cap {
        Cap::Relay => (raw_client_on(OTHER_LOOPBACK).await, other.address()),
        Cap::Device => (raw_client_on(OTHER_LOOPBACK).await, registered.address()),
        Cap::Client => (raw_client().await, other.address()),
    };

    let initial = client_initial(&relay, &host).await;
    second.send_to(&initial, relay.udp_addr()).await.unwrap();

    relay.flows_ended(Outcome::Overloaded, 1).await;
    received(&second).await;
}

#[tokio::test]
async fn a_live_connection_keeps_its_flow_across_a_device_reconnect() {
    let relay = TestRelay::start().await.unwrap();
    let (registered, mut device) = quic_device_online(&relay, TunnelKind::WebSocket).await;
    let (_client, connection) = dial(&relay, &registered.address()).await.unwrap();
    within(echo(&connection)).await;

    device.reconnect(relay.quic_tunnel(&registered.key).await.unwrap());

    within(echo(&connection)).await;
    within(echo(&connection)).await;
}

#[tokio::test]
async fn an_admission_answers_only_the_handshake_that_asked() {
    let relay = TestRelay::start().await.unwrap();
    let (registered, _tunnel, mut packets) = raw_device(&relay).await;
    let client = raw_client().await;
    let initial = client_initial(&relay, &registered.address()).await;
    relay.hold_admissions();
    client.send_to(&initial, relay.udp_addr()).await.unwrap();
    relay.admissions_running(1).await;

    relay.sweep_handshakes(HANDSHAKE_DEADLINE);
    relay.flows_ended(Outcome::Timeout, 1).await;
    relay.handshakes_waiting(0).await;
    client.send_to(&initial, relay.udp_addr()).await.unwrap();
    relay.admissions_running(2).await;
    relay.admit_one();
    relay.admissions_running(1).await;

    relay.handshakes_waiting(1).await;
    relay.admit_one();
    assert_eq!(within(packets.recv()).await.unwrap().payload, initial);
    relay.handshakes_waiting(0).await;
}

#[tokio::test]
async fn a_handshake_has_a_short_deadline_to_send_its_whole_client_hello() {
    let relay = TestRelay::start().await.unwrap();
    let (registered, _tunnel, _packets) = raw_device(&relay).await;
    let config = client_config_offering(
        &relay,
        crypto_provider(),
        vec![LONG_ALPN.to_vec(); LONG_ALPNS],
    );
    let (first, _rest) = initials(
        EndpointConfig::default(),
        config,
        &relay,
        &registered.address(),
    )
    .await;
    raw_client()
        .await
        .send_to(&first, relay.udp_addr())
        .await
        .unwrap();
    relay.handshakes_waiting(1).await;

    relay.sweep_handshakes(READING_DEADLINE - JUST_BEFORE);
    relay.handshakes_waiting(1).await;
    relay.sweep_handshakes(READING_DEADLINE);

    relay.flows_ended(Outcome::Timeout, 1).await;
    relay.handshakes_waiting(0).await;
}

#[tokio::test]
async fn a_handshake_while_every_admission_runs_is_dropped_unrefused() {
    let relay = TestRelay::start().await.unwrap();
    let (registered, _tunnel, mut packets) = raw_device(&relay).await;
    let client = raw_client().await;
    let initial = client_initial(&relay, &registered.address()).await;
    let busy = relay.occupy_admissions().unwrap();

    client.send_to(&initial, relay.udp_addr()).await.unwrap();
    relay
        .datagrams_dropped(DatagramDrop::AdmissionsBusy, 1)
        .await;
    relay.handshakes_waiting(0).await;
    assert!(nothing_arrived(&client));
    drop(busy);
    client.send_to(&initial, relay.udp_addr()).await.unwrap();

    assert_eq!(within(packets.recv()).await.unwrap().payload, initial);
}

#[tokio::test]
async fn one_device_s_flood_of_migrations_leaves_admission_to_the_others() {
    let relay = TestRelay::start().await.unwrap();
    let (_flooded, flooded_tunnel, _flooded_packets) = raw_device(&relay).await;
    let (registered, _tunnel, mut packets) = raw_device(&relay).await;
    let route = flooded_tunnel.ready().route.clone().unwrap();
    let migration = short_header(&routed_cid(&route, REPLY_SUFFIX));
    relay.hold_admissions();
    let mut spoofed = Vec::new();
    for address in [OTHER_LOOPBACK, THIRD_LOOPBACK]
        .into_iter()
        .cycle()
        .take(MAX_ADMISSIONS_PER_DEVICE + 1)
    {
        let socket = raw_client_on(address).await;
        socket.send_to(&migration, relay.udp_addr()).await.unwrap();
        spoofed.push(socket);
    }
    relay
        .datagrams_dropped(DatagramDrop::AdmissionsBusy, 1)
        .await;
    relay.admissions_running(MAX_ADMISSIONS_PER_DEVICE).await;

    let client = raw_client().await;
    let initial = client_initial(&relay, &registered.address()).await;
    client.send_to(&initial, relay.udp_addr()).await.unwrap();
    relay
        .admissions_running(MAX_ADMISSIONS_PER_DEVICE + 1)
        .await;
    for _ in 0..=MAX_ADMISSIONS_PER_DEVICE {
        relay.admit_one();
    }

    assert_eq!(within(packets.recv()).await.unwrap().payload, initial);
}

#[tokio::test]
async fn initials_that_never_authenticate_spend_no_handshake_budget() {
    let limits = Limits {
        initials_per_ip_per_minute: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let (registered, _tunnel, mut packets) = raw_device(&relay).await;
    let client = raw_client().await;
    let initial = client_initial(&relay, &registered.address()).await;
    let mut forged = initial.to_vec();
    *forged.last_mut().unwrap() ^= 1;

    client.send_to(&forged, relay.udp_addr()).await.unwrap();
    relay.datagrams_dropped(DatagramDrop::Invalid, 1).await;
    client.send_to(&initial, relay.udp_addr()).await.unwrap();

    assert_eq!(within(packets.recv()).await.unwrap().payload, initial);
}

#[tokio::test]
async fn an_idle_tcp_listener_leaves_its_connection_permit_to_a_quic_tunnel() {
    let limits = Limits {
        max_connections: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let Registered { key, client, .. } = register(&relay).await;
    drop(client);
    relay.connections_closed().await;

    relay.quic_tunnel(&key).await.unwrap();
}

#[tokio::test]
async fn devices_hear_of_no_route_while_udp_is_off() {
    let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
    config.udp = false;
    let relay = TestRelay::start_with_config(config).await.unwrap();
    let registered = register(&relay).await;

    let tunnel = relay.tunnel(&registered.key).await.unwrap();

    assert_eq!(tunnel.ready().route, None);
}

#[tokio::test]
async fn an_address_that_never_proves_itself_takes_no_place_in_the_network_cap() {
    let relay = TestRelay::start_with(one_network()).await.unwrap();
    let (registered, _device) = quic_device_online(&relay, TunnelKind::WebSocket).await;
    let spoofed = raw_client_on(OTHER_LOOPBACK).await;
    let initial = client_initial(&relay, &registered.address()).await;
    spoofed.send_to(&initial, relay.udp_addr()).await.unwrap();
    received(&spoofed).await;

    relay.expire_flows();
    relay.flows_ended(Outcome::Spliced, 1).await;

    let (_client, connection) = dial(&relay, &registered.address()).await.unwrap();
    within(echo(&connection)).await;
}
