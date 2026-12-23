//! HTTP/3 end to end: a browser's QUIC through an in-process relay to the
//! server's endpoint behind its tunnel, over either kind of tunnel.

use std::cell::Cell;
use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION, load_global_config};
use caudra_mobile_transport::{Dialer, QuicSocket, SocketEvent};
use caudra_proxy::tls::testing::{classical, post_quantum_only};
use caudra_relay::testing::TestRelay;
use futures_util::{SinkExt, StreamExt};
use h3::client::{RequestStream, SendRequest};
use h3::error::{ConnectionError, StreamError};
use h3_quinn::{BidiStream, OpenStreams};
use http::header::{ALT_SVC, AUTHORIZATION, CONTENT_TYPE, ORIGIN, REFERRER_POLICY};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use hyper::body::{Buf, Bytes};
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{
    ClientConfig as QuinnClientConfig, Connection, ConnectionError as QuicConnectionError,
    Endpoint, TransportErrorCode,
};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, NamedGroup, RootCertStore};
use serde_json::{Value, json};
use test_case::test_case;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

#[cfg(target_os = "linux")]
use super::DIRECT_GATHER_PATH;
use super::api::{CONNECT_DISABLE_PATH, CONNECT_PATH};
use super::direct::REQUEST_REJECTED;
use super::limits::PER_NETWORK;
use super::quic::{ALT_SVC_H3, Http3State, TunnelTransport};
use super::relay_tests::{
    DEVTOOLS_SOCKET, ECHOES, FOREIGN_SITE, FRAME, LINK_SOCKET, LocalRelay, NO_PROTOCOL,
    TERMINAL_SOCKET, TICKET_FIELD, VIEWER_PROTOCOL, VIEWER_SOCKET, WORKBENCH_PROTOCOL,
    WORKBENCH_SOCKET, WRONG_TICKET, https_url, polled,
};
use super::{
    ConnectState, ConnectStatus, DIRECT_PUNCH_PATH, HTTPS_PORT, LINK_GATHER_PATH, PUNCH_IN,
    PUNCH_ROUND_HEADER, PeerPaths, PunchOffer, TOO_MANY_PUNCHES, offered_candidates,
};
use crate::acp_socket::{ACP_PROTOCOL, TICKET_PATH, TICKET_PROTOCOL_PREFIX};
use crate::addresses::{ADDRESSES_PATH, Addresses};
use crate::auth::{TOO_MANY_SIGN_INS, UNKNOWN_HOST};
use crate::devices::DEVICES_PATH;
use crate::events::EVENTS_PATH;
use crate::http3::H3_ALPN;
use crate::http3::native_socket_tests::{Listener, next};
use crate::http3::test_client::{self, Opened, Requests};
use crate::http3::udp_gate::{Gate, UdpGate};
use crate::route::DirectVia;
use crate::routes::{INFO_PATH, LOGIN_CODE_FIELD, LOGIN_PATH, NO_REFERRER};
use crate::terminal::TERMINAL_PROTOCOL;
use crate::test_server::{PAGE_PATH, Reply, TestServer, own_acp_path};

const WAIT: Duration = Duration::from_secs(20);
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const NEVER_CARRIED: &str = "connect never came online over the expected tunnel";
const BEARER: &str = "Bearer ";
const EVENT_STREAM: &str = "text/event-stream";
const NONCE_ATTRIBUTE: &str = "nonce=\"";
#[cfg(feature = "web-ui")]
const WEBTRANSPORT_OFFERED: &str = "<meta name=\"caudra-http3\" content=\"on\"";
/// The first wait before QUIC is tried again, short for a test.
const QUIC_RETRY_FIRST: Duration = Duration::from_secs(1);
const NEVER_UPGRADED: &str = "the tunnel never moved to QUIC";
const NEVER_FELL_BACK: &str = "the tunnel never fell back to a WebSocket";
const NOT_SEAMLESS: &str = "connect left Online while its tunnel moved to QUIC";
const NEVER_SAVED: &str = "connect was never saved as off";
const NEVER_STOPPED: &str = "connect never stopped";
const NEVER_DIRECT: &str = "connect never named the address the relay saw";
const NEVER_COUNTED: &str = "connect never counted one device direct and one through the relay";
const GATHERED_ROUND: u64 = 81_985_529_216_486_895;
/// A label of the device's zone that is not the server's.
const OTHER_LABEL: &str = "someone-else";
const LOCALHOST: &str = "localhost";
const WRONG_CODE: &str = "not-a-login-code";
const JSON: &str = "application/json";
/// Another client network: sign-ins count per IPv4 address.
#[cfg(target_os = "linux")]
const OTHER_NETWORK: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));

/// What moves under a live HTTP/3 connection.
#[derive(Debug)]
enum Move {
    /// The relay drops the tunnel and the server dials it again.
    TunnelReconnect,
    /// The client sends from another address.
    ClientRebind,
}

/// A browser's HTTP/3 connection to one host through the relay.
struct H3Client {
    endpoint: Endpoint,
    requests: SendRequest<OpenStreams, Bytes>,
    closed: JoinHandle<ConnectionError>,
}

impl H3Client {
    async fn connect(relay: &TestRelay, host: &str) -> Self {
        Self::connect_at(relay, relay.udp_addr(), host).await
    }

    async fn connect_at(relay: &TestRelay, address: SocketAddr, host: &str) -> Self {
        Self::connect_from(relay, LOOPBACK, address, host).await
    }

    async fn connect_from(
        relay: &TestRelay,
        from: IpAddr,
        address: SocketAddr,
        host: &str,
    ) -> Self {
        let (endpoint, connection) = quic_connect_from(relay, from, address, host).await.unwrap();
        Self::over(endpoint, connection).await
    }

    async fn over(endpoint: Endpoint, connection: Connection) -> Self {
        let (mut driver, requests) = h3::client::new(h3_quinn::Connection::new(connection))
            .await
            .unwrap();
        let closed = tokio::spawn(async move { driver.wait_idle().await });
        Self {
            endpoint,
            requests,
            closed,
        }
    }

    async fn open(
        &mut self,
        host: &str,
        path: &str,
        token: Option<&str>,
    ) -> (Response<()>, RequestStream<BidiStream<Bytes>, Bytes>) {
        self.request(Method::GET, host, path, token).await.unwrap()
    }

    async fn request(
        &mut self,
        method: Method,
        host: &str,
        path: &str,
        token: Option<&str>,
    ) -> Result<(Response<()>, RequestStream<BidiStream<Bytes>, Bytes>), StreamError> {
        let mut request = Request::builder()
            .method(method)
            .uri(https_url(host, path))
            .header(ORIGIN, https_url(host, ""));
        if let Some(token) = token {
            request = request.header(AUTHORIZATION, format!("{BEARER}{token}"));
        }
        let mut stream = self
            .requests
            .send_request(request.body(()).unwrap())
            .await?;
        // A server that already answered stops reading the request, which the answer outlives.
        let _ = stream.finish().await;
        let response = stream.recv_response().await?;
        Ok((response, stream))
    }

    async fn get(&mut self, host: &str, path: &str, token: Option<&str>) -> Reply {
        let (response, stream) = self.open(host, path, token).await;
        replied(response, stream).await
    }

    async fn post(&mut self, host: &str, path: &str, token: &str) -> Reply {
        let (response, stream) = self
            .request(Method::POST, host, path, Some(token))
            .await
            .unwrap();
        replied(response, stream).await
    }

    /// Gathers for punch round `round` at `host`, as a linked node does.
    async fn gather_for(&mut self, host: &str, round: u64) -> Reply {
        let request = Request::post(https_url(host, LINK_GATHER_PATH))
            .header(PUNCH_ROUND_HEADER, round.to_string())
            .body(())
            .unwrap();
        let mut stream = self.requests.send_request(request).await.unwrap();
        let _ = stream.finish().await;
        let response = stream.recv_response().await.unwrap();
        replied(response, stream).await
    }

    /// Posts `body` as JSON to `path` at `host`, from a page of its own.
    async fn post_json(&mut self, host: &str, path: &str, body: &Value) -> Reply {
        let request = Request::post(https_url(host, path))
            .header(ORIGIN, https_url(host, ""))
            .header(CONTENT_TYPE, JSON)
            .body(())
            .unwrap();
        let mut stream = self.requests.send_request(request).await.unwrap();
        stream
            .send_data(Bytes::from(body.to_string()))
            .await
            .unwrap();
        let _ = stream.finish().await;
        let response = stream.recv_response().await.unwrap();
        replied(response, stream).await
    }
}

async fn replied(
    response: Response<()>,
    mut stream: RequestStream<BidiStream<Bytes>, Bytes>,
) -> Reply {
    let mut body = Vec::new();
    while let Some(mut chunk) = stream.recv_data().await.unwrap() {
        body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
    }
    Reply {
        status: response.status(),
        headers: response.headers().clone(),
        body: String::from_utf8(body).unwrap(),
    }
}

/// The client QUIC connection a browser opens to `host` at the relay.
async fn quic_connect(
    relay: &TestRelay,
    host: &str,
) -> Result<(Endpoint, Connection), QuicConnectionError> {
    quic_connect_at(relay, relay.udp_addr(), host).await
}

/// A client QUIC connection to `host` at `address`, trusting the relay's CA.
async fn quic_connect_at(
    relay: &TestRelay,
    address: SocketAddr,
    host: &str,
) -> Result<(Endpoint, Connection), QuicConnectionError> {
    quic_connect_from(relay, LOOPBACK, address, host).await
}

/// [`quic_connect_at`] from a socket at `from`.
async fn quic_connect_from(
    relay: &TestRelay,
    from: IpAddr,
    address: SocketAddr,
    host: &str,
) -> Result<(Endpoint, Connection), QuicConnectionError> {
    let mut tls = ClientConfig::clone(&relay.client_config());
    tls.alpn_protocols = vec![H3_ALPN.to_vec()];
    let config = QuinnClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
    let endpoint = Endpoint::client(SocketAddr::new(from, 0)).unwrap();
    let connection = endpoint
        .connect_with(config, address, host)
        .unwrap()
        .await?;
    Ok((endpoint, connection))
}

/// The name the relay knows the device `status` reports by.
fn device_name(status: &ConnectStatus) -> String {
    let device_host = status.device_host.as_deref().unwrap();
    device_host.split_once('.').unwrap().0.to_owned()
}

/// `hub`'s status once its certified tunnel runs over `transport` with
/// HTTP/3 `http3`.
fn carried(
    relay: &LocalRelay,
    hub: &TestServer,
    transport: TunnelTransport,
    http3: Http3State,
) -> ConnectStatus {
    relay.until(hub, NEVER_CARRIED, |status| {
        status.state == ConnectState::Online
            && status.certificate_valid_until.is_some()
            && status.tunnel_transport == Some(transport)
            && status.http3 == Some(http3)
    })
}

fn alt_svc(headers: &HeaderMap) -> Option<&str> {
    headers.get(ALT_SVC).and_then(|value| value.to_str().ok())
}

/// `page` without its nonces, which differ from response to response.
fn without_nonces(page: &str) -> String {
    let mut parts = page.split(NONCE_ATTRIBUTE);
    let first = parts.next().unwrap_or_default();
    parts.fold(first.to_owned(), |kept, part| {
        kept + part.split_once('"').map_or(part, |(_, rest)| rest)
    })
}

#[test_case(false, TunnelTransport::Quic ; "quic_tunnel")]
#[test_case(true, TunnelTransport::WebSocket ; "websocket_tunnel")]
fn a_browser_reaches_the_server_over_http3_through_either_tunnel(
    tcp_only: bool,
    transport: TunnelTransport,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access_with(tcp_only, true));
    let host = carried(&relay, &hub, transport, Http3State::On)
        .host
        .unwrap();

    let tcp = relay
        .browse(relay.browser(&host).get(https_url(&host, PAGE_PATH)))
        .unwrap();
    let page = relay.block_on(async {
        H3Client::connect(relay.relay(), &host)
            .await
            .get(&host, PAGE_PATH, None)
            .await
    });

    assert_eq!(alt_svc(&tcp.headers), Some(ALT_SVC_H3));
    let direct = hub.send(Method::GET, PAGE_PATH, |request| request);
    assert_eq!(alt_svc(&direct.headers), None);
    #[cfg(feature = "web-ui")]
    {
        assert!(tcp.body.contains(WEBTRANSPORT_OFFERED));
        assert!(!direct.body.contains(WEBTRANSPORT_OFFERED));
    }
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert_eq!(page.headers[REFERRER_POLICY], NO_REFERRER);
    assert_eq!(without_nonces(&page.body), without_nonces(&tcp.body));
}

/// The relay forwards a client's TLS and QUIC to the server unopened, so the server's own TLS
/// decides the key exchange. quinn does not say which it agreed on, so the post-quantum client
/// offers nothing else.
#[test_case(post_quantum_only(), NamedGroup::X25519MLKEM768 ; "post_quantum_only_client")]
#[test_case(classical(), NamedGroup::X25519 ; "classical_client")]
fn a_client_reaches_the_server_through_the_relay_agreeing_on(
    client: Arc<CryptoProvider>,
    group: NamedGroup,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On)
        .host
        .unwrap();
    let mut roots = RootCertStore::empty();
    for root in CertificateDer::pem_slice_iter(relay.relay().root_pem().as_bytes()) {
        roots.add(root.unwrap()).unwrap();
    }
    let mut tls = ClientConfig::builder_with_provider(client)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from(host.clone()).unwrap();

    let agreed = relay.block_on(async {
        let tcp = TcpStream::connect(relay.addr()).await.unwrap();
        let stream = TlsConnector::from(Arc::new(tls.clone()))
            .connect(name, tcp)
            .await
            .unwrap();
        stream
            .get_ref()
            .1
            .negotiated_key_exchange_group()
            .unwrap()
            .name()
    });
    tls.alpn_protocols = vec![H3_ALPN.to_vec()];
    let config = QuinnClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
    let page = relay.block_on(async {
        let endpoint = Endpoint::client(SocketAddr::new(LOOPBACK, 0)).unwrap();
        let connection = endpoint
            .connect_with(config, relay.relay().udp_addr(), &host)
            .unwrap()
            .await
            .unwrap();
        H3Client::over(endpoint, connection)
            .await
            .get(&host, PAGE_PATH, None)
            .await
    });

    assert_eq!(agreed, group);
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
}

#[test_case(true ; "relay_without_udp")]
#[test_case(false ; "http3_off")]
fn no_http3_is_advertised_while_it_is_off(relay_without_udp: bool) {
    let (relay, carrier) = match relay_without_udp {
        true => (
            LocalRelay::without_udp(),
            (TunnelTransport::WebSocket, Http3State::RelayWithoutUdp),
        ),
        false => (
            LocalRelay::start(),
            (TunnelTransport::Quic, Http3State::OffByConfig),
        ),
    };
    let hub = TestServer::start_with_access(relay.access_with(false, relay_without_udp));
    let host = carried(&relay, &hub, carrier.0, carrier.1).host.unwrap();

    let tcp = relay
        .browse(relay.browser(&host).get(https_url(&host, PAGE_PATH)))
        .unwrap();

    assert_eq!(tcp.status, StatusCode::OK, "{}", tcp.body);
    assert_eq!(alt_svc(&tcp.headers), None);
    #[cfg(feature = "web-ui")]
    assert!(!tcp.body.contains(WEBTRANSPORT_OFFERED));
}

/// A server with `[connect] direct` on, its status once it names the
/// address the relay saw, and that address.
fn direct_hub(relay: &LocalRelay) -> (TestServer, ConnectStatus, SocketAddr) {
    let mut access = relay.access();
    access.connect.direct = true;
    let hub = TestServer::start_with_access(access);
    let status = relay.until(&hub, NEVER_DIRECT, |status| {
        status.state == ConnectState::Online
            && status.certificate_valid_until.is_some()
            && status
                .direct_candidates
                .iter()
                .any(|candidate| candidate.via == DirectVia::Public)
    });
    let public = status
        .direct_candidates
        .iter()
        .find(|candidate| candidate.via == DirectVia::Public)
        .unwrap()
        .address;
    (hub, status, public)
}

#[test]
fn a_client_reaches_the_server_directly_at_the_address_the_relay_saw() {
    let relay = LocalRelay::start();
    let (_hub, status, public) = direct_hub(&relay);
    let host = status.host.unwrap();
    let other_host = format!("{OTHER_LABEL}.{}", status.device_host.unwrap());

    let (page, refused) = relay.block_on(async {
        let page = H3Client::connect_at(relay.relay(), public, &host)
            .await
            .get(&host, PAGE_PATH, None)
            .await;
        let (_endpoint, connection) = quic_connect_at(relay.relay(), public, &other_host)
            .await
            .unwrap();
        (
            page,
            time::timeout(WAIT, connection.closed()).await.unwrap(),
        )
    });

    assert!(status.direct);
    assert_eq!(public.ip(), LOOPBACK);
    assert_ne!(public, relay.relay().udp_addr());
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(
        matches!(&refused, QuicConnectionError::ApplicationClosed(close) if close.error_code == REQUEST_REJECTED.into()),
        "{refused}"
    );
}

#[test]
fn a_direct_connection_answers_only_the_connect_host_and_shows_as_direct() {
    let relay = LocalRelay::start();
    let (hub, status, public) = direct_hub(&relay);
    let host = status.host.unwrap();
    let token = hub.device_token();

    let (misdirected, devices) = relay.block_on(async {
        let mut client = H3Client::connect_at(relay.relay(), public, &host).await;
        (
            client.get(LOCALHOST, PAGE_PATH, None).await,
            client.get(&host, DEVICES_PATH, Some(&token)).await,
        )
    });

    assert_eq!(misdirected.status, StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(misdirected.body, UNKNOWN_HOST);
    assert_eq!(devices.status, StatusCode::OK, "{}", devices.body);
    let devices: Value = serde_json::from_str(&devices.body).unwrap();
    let route = devices
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["current"] == true)
        .map(|device| &device["last_route"])
        .unwrap();
    assert_eq!(
        (&route["path"], &route["direct_via"], &route["transport"]),
        (&json!("direct"), &json!("public"), &json!("quic"))
    );
}

/// Past the limit even a good code is refused from that client's address,
/// as through the relay, while another address still signs in.
#[test]
fn direct_sign_ins_stop_at_the_limit_for_the_clients_network() {
    let relay = LocalRelay::start();
    let (hub, status, public) = direct_hub(&relay);
    let host = status.host.unwrap();
    let code = hub.login_code();

    let (failed, refused) = relay.block_on(async {
        let mut client = H3Client::connect_at(relay.relay(), public, &host).await;
        let mut failed = Vec::new();
        for _ in 0..PER_NETWORK {
            let reply = client
                .post_json(&host, LOGIN_PATH, &json!({ LOGIN_CODE_FIELD: WRONG_CODE }))
                .await;
            failed.push(reply.status);
        }
        let refused = client
            .post_json(&host, LOGIN_PATH, &json!({ LOGIN_CODE_FIELD: code }))
            .await;
        (failed, refused)
    });

    assert!(
        failed
            .iter()
            .all(|status| *status == StatusCode::UNAUTHORIZED),
        "{failed:?}"
    );
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.body, TOO_MANY_SIGN_INS);
    #[cfg(target_os = "linux")]
    {
        let elsewhere = relay.block_on(async {
            H3Client::connect_from(relay.relay(), OTHER_NETWORK, public, &host)
                .await
                .post_json(&host, LOGIN_PATH, &json!({ LOGIN_CODE_FIELD: code }))
                .await
        });
        assert_eq!(elsewhere.status, StatusCode::OK, "{}", elsewhere.body);
    }
}

#[test]
fn addresses_name_the_direct_candidates_and_their_host() {
    let relay = LocalRelay::start();
    let (hub, status, _) = direct_hub(&relay);
    let token = hub.device_token();

    let reply = hub.send(Method::GET, ADDRESSES_PATH, |request| {
        request.bearer_auth(&token)
    });

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let listed: Addresses = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(listed.direct, status.direct_candidates);
    assert_eq!(listed.direct_host, status.host);
}

/// A device asking over HTTP/3 through the relay gets a round aimed at the
/// address the relay saw, and no second one while the first runs. Through
/// the TCP tunnel, or past the relay, it gets none.
#[test]
fn a_device_gets_a_punch_round_only_over_http3_through_the_relay() {
    let relay = LocalRelay::start();
    let (hub, status, public) = direct_hub(&relay);
    let host = status.host.clone().unwrap();
    let token = hub.device_token();

    let (seen, offered, again, direct) = relay.block_on(async {
        let mut relayed = H3Client::connect(relay.relay(), &host).await;
        let offered = relayed.post(&host, DIRECT_PUNCH_PATH, &token).await;
        let again = relayed.post(&host, DIRECT_PUNCH_PATH, &token).await;
        let direct = H3Client::connect_at(relay.relay(), public, &host)
            .await
            .post(&host, DIRECT_PUNCH_PATH, &token)
            .await;
        (
            relayed.endpoint.local_addr().unwrap(),
            offered,
            again,
            direct,
        )
    });
    let tunnelled = relay
        .browse(
            relay
                .browser(&host)
                .post(https_url(&host, DIRECT_PUNCH_PATH))
                .header(ORIGIN, https_url(&host, ""))
                .bearer_auth(&token),
        )
        .unwrap();

    assert_eq!(offered.status, StatusCode::OK, "{}", offered.body);
    let offer: PunchOffer = serde_json::from_str(&offered.body).unwrap();
    assert_eq!(offer.seen, seen);
    assert_eq!(
        offer.candidates,
        offered_candidates(&status.direct_candidates)
    );
    assert_eq!(offer.in_ms.0, u64::try_from(PUNCH_IN.as_millis()).unwrap());
    assert_eq!(
        (again.status, again.body.as_str()),
        (StatusCode::TOO_MANY_REQUESTS, TOO_MANY_PUNCHES)
    );
    assert_eq!(direct.status, StatusCode::CONFLICT, "{}", direct.body);
    assert_eq!(tunnelled.status, StatusCode::CONFLICT, "{}", tunnelled.body);
}

/// A device that gathered over another connection through the relay, as
/// a phone does over its other address family, gets a round aimed at the
/// address the relay saw each request arrive from. Through the TCP tunnel
/// it gathers nothing.
#[cfg(target_os = "linux")]
#[test]
fn a_devices_round_punches_toward_the_address_it_gathered_too() {
    let relay = LocalRelay::start();
    let (hub, status, _) = direct_hub(&relay);
    let host = status.host.clone().unwrap();
    let token = hub.device_token();

    let (gathering, gathered, asking, offered) = relay.block_on(async {
        let mut gathering = H3Client::connect_from(
            relay.relay(),
            OTHER_NETWORK,
            relay.relay().udp_addr(),
            &host,
        )
        .await;
        let gathered = gathering.post(&host, DIRECT_GATHER_PATH, &token).await;
        let mut asking = H3Client::connect(relay.relay(), &host).await;
        let offered = asking.post(&host, DIRECT_PUNCH_PATH, &token).await;
        (
            gathering.endpoint.local_addr().unwrap(),
            gathered,
            asking.endpoint.local_addr().unwrap(),
            offered,
        )
    });
    let tunnelled = relay
        .browse(
            relay
                .browser(&host)
                .post(https_url(&host, DIRECT_GATHER_PATH))
                .header(ORIGIN, https_url(&host, ""))
                .bearer_auth(&token),
        )
        .unwrap();

    assert_eq!(gathered.status, StatusCode::NO_CONTENT, "{}", gathered.body);
    assert_eq!(offered.status, StatusCode::OK, "{}", offered.body);
    let offer: PunchOffer = serde_json::from_str(&offered.body).unwrap();
    assert_eq!(offer.seen, asking);
    assert_eq!(offer.targets, [asking, gathering]);
    assert_eq!(tunnelled.status, StatusCode::CONFLICT, "{}", tunnelled.body);
}

/// A linked node's gather takes no credential, and keeps where the relay
/// saw it arrive from for the round it names alone.
#[test]
fn a_node_gathers_for_the_round_it_names() {
    let relay = LocalRelay::start();
    let (hub, status, _) = direct_hub(&relay);
    let host = status.host.clone().unwrap();
    let links = Arc::clone(hub.server.links().unwrap());

    let (gathering, gathered) = relay.block_on(async {
        let mut gathering = H3Client::connect(relay.relay(), &host).await;
        let gathered = gathering.gather_for(&host, GATHERED_ROUND).await;
        (gathering.endpoint.local_addr().unwrap(), gathered)
    });

    assert_eq!(gathered.status, StatusCode::NO_CONTENT, "{}", gathered.body);
    let round_gathers = &links.punches().round_gathers;
    assert!(
        round_gathers
            .take(&(GATHERED_ROUND + 1), Instant::now())
            .is_empty()
    );
    assert_eq!(
        round_gathers.take(&GATHERED_ROUND, Instant::now()),
        [gathering]
    );
}

#[test]
fn status_counts_the_devices_held_open_directly_and_through_the_relay() {
    let relay = LocalRelay::start();
    let (hub, status, public) = direct_hub(&relay);
    let host = status.host.unwrap();
    let tokens = [hub.device_token(), hub.device_token()];

    let _held = relay.block_on(async {
        let mut direct = H3Client::connect_at(relay.relay(), public, &host).await;
        let mut relayed = H3Client::connect(relay.relay(), &host).await;
        let mut streams = Vec::new();
        for (client, token) in [(&mut direct, &tokens[0]), (&mut relayed, &tokens[1])] {
            let (response, mut events) = client.open(&host, EVENTS_PATH, Some(token)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(events.recv_data().await.unwrap().is_some());
            streams.push(events);
        }
        (direct, relayed, streams)
    });
    let counted = relay.until(&hub, NEVER_COUNTED, |status| {
        status.peers
            == Some(PeerPaths {
                direct: 1,
                relayed: 1,
            })
    });

    assert!(counted.direct);
}

#[test]
fn without_direct_the_server_names_no_direct_address() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());

    let status = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On);

    assert!(!status.direct);
    assert_eq!(status.direct_candidates, []);
}

#[test]
fn an_event_stream_over_http3_ends_when_its_device_signs_out() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On)
        .host
        .unwrap();
    let leaving = hub.device_token();
    let staying = hub.device_token();
    let id = hub.device_id(&leaving);
    let (mut client, mut events) = relay.block_on(async {
        let mut client = H3Client::connect(relay.relay(), &host).await;
        let (response, mut events) = client.open(&host, EVENTS_PATH, Some(&leaving)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], EVENT_STREAM);
        assert!(events.recv_data().await.unwrap().is_some());
        (client, events)
    });

    let signed_out = hub.send(Method::DELETE, &format!("{DEVICES_PATH}/{id}"), |request| {
        request.bearer_auth(&staying)
    });

    assert_eq!(
        signed_out.status,
        StatusCode::NO_CONTENT,
        "{}",
        signed_out.body
    );
    relay.block_on(async {
        time::timeout(WAIT, async {
            while let Ok(Some(_)) = events.recv_data().await {}
        })
        .await
        .unwrap();
        let after = client.get(&host, INFO_PATH, Some(&leaving)).await;
        assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn disabling_connect_closes_its_http3_connections() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On)
        .host
        .unwrap();
    let mut client = relay.block_on(async {
        let mut client = H3Client::connect(relay.relay(), &host).await;
        assert_eq!(
            client.get(&host, PAGE_PATH, None).await.status,
            StatusCode::OK
        );
        client
    });
    let secret = hub.server.secret().expose().to_owned();

    let disabled = hub.send_without_origin(Method::POST, CONNECT_DISABLE_PATH, |request| {
        request.bearer_auth(secret)
    });

    assert_eq!(disabled.status, StatusCode::OK, "{}", disabled.body);
    relay.block_on(async {
        time::timeout(WAIT, &mut client.closed)
            .await
            .unwrap()
            .unwrap();
    });
}

#[test_case(Move::TunnelReconnect ; "tunnel_reconnect")]
#[test_case(Move::ClientRebind ; "client_rebind")]
fn an_http3_connection_outlives_a_move_beneath_it(moved: Move) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let status = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On);
    let name = device_name(&status);
    let host = status.host.unwrap();

    let page = relay.block_on(async {
        let mut client = H3Client::connect(relay.relay(), &host).await;
        assert_eq!(
            client.get(&host, PAGE_PATH, None).await.status,
            StatusCode::OK
        );
        match moved {
            Move::TunnelReconnect => {
                relay.relay().kick(&name);
                relay.relay().online(&name).await;
            }
            Move::ClientRebind => client
                .endpoint
                .rebind(UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).unwrap())
                .unwrap(),
        }
        time::timeout(WAIT, client.get(&host, PAGE_PATH, None))
            .await
            .unwrap()
    });

    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
}

#[test_case(false ; "upgrade_then_websocket_end")]
#[test_case(true ; "websocket_end_while_quic_dials")]
fn a_websocket_tunnel_moves_to_quic_under_a_live_http3_connection(websocket_ends_first: bool) {
    let relay = LocalRelay::start();
    let gate = relay.block_on(UdpGate::start(relay.relay().udp_addr(), Gate::Closed));
    let mut access = relay.access();
    let network = access.connect_network.as_mut().unwrap();
    network.relay_udp_address = Some(gate.address);
    network.quic_retry_first = Some(QUIC_RETRY_FIRST);
    let hub = TestServer::start_with_access(access);
    let status = carried(&relay, &hub, TunnelTransport::WebSocket, Http3State::On);
    let name = device_name(&status);
    let host = status.host.unwrap();
    let mut client = relay.block_on(async {
        let mut client = H3Client::connect(relay.relay(), &host).await;
        assert_eq!(
            client.get(&host, PAGE_PATH, None).await.status,
            StatusCode::OK
        );
        client
    });

    if websocket_ends_first {
        gate.set(Gate::Holding);
        relay.block_on(gate.forwarded(1));
        relay.relay().kick(&name);
    }
    gate.set(Gate::Open);
    let interrupted = Cell::new(false);
    relay.until(&hub, NEVER_UPGRADED, |status| {
        interrupted.set(interrupted.get() || status.state != ConnectState::Online);
        status.tunnel_transport == Some(TunnelTransport::Quic)
    });
    let page =
        relay.block_on(async { time::timeout(WAIT, client.get(&host, PAGE_PATH, None)).await });

    assert!(!interrupted.get(), "{NOT_SEAMLESS}");
    assert_eq!(page.unwrap().status, StatusCode::OK);
}

#[test]
fn a_quic_tunnel_that_keeps_dropping_falls_back_ever_longer() {
    let relay = LocalRelay::start();
    let mut access = relay.access();
    access.connect_network.as_mut().unwrap().quic_retry_first = Some(QUIC_RETRY_FIRST);
    let hub = TestServer::start_with_access(access);
    let name = device_name(&carried(
        &relay,
        &hub,
        TunnelTransport::Quic,
        Http3State::On,
    ));
    let on = |transport| {
        move |status: &ConnectStatus| {
            status.state == ConnectState::Online && status.tunnel_transport == Some(transport)
        }
    };
    relay.relay().kick(&name);
    relay.until(&hub, NEVER_UPGRADED, on(TunnelTransport::Quic));

    let waits: Vec<Duration> = (0..2)
        .map(|_| {
            let kicked = Instant::now();
            relay.relay().kick(&name);
            relay.until(&hub, NEVER_FELL_BACK, on(TunnelTransport::WebSocket));
            relay.until(&hub, NEVER_UPGRADED, on(TunnelTransport::Quic));
            kicked.elapsed()
        })
        .collect();

    assert!(waits[0] >= QUIC_RETRY_FIRST, "{waits:?}");
    assert!(waits[1] >= 2 * QUIC_RETRY_FIRST, "{waits:?}");
}

#[test]
fn a_browser_is_refused_at_once_while_http3_is_off() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access_with(false, false));
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::OffByConfig)
        .host
        .unwrap();

    let refused =
        relay.block_on(async { time::timeout(WAIT, quic_connect(relay.relay(), &host)).await });

    assert!(
        matches!(
            refused,
            Ok(Err(QuicConnectionError::ConnectionClosed(ref close)))
                if close.error_code == TransportErrorCode::CONNECTION_REFUSED
        ),
        "{:?}",
        refused.map(|connected| connected.map(|_| ()))
    );
}

#[test_case(Method::POST, CONNECT_DISABLE_PATH, false ; "disable")]
#[test_case(Method::DELETE, CONNECT_PATH, true ; "forget")]
fn a_change_over_http3_that_stops_connect_is_saved(method: Method, path: &str, forgets: bool) {
    let relay = LocalRelay::start();
    let access = relay.access();
    let config = access.connect.clone();
    let hub = TestServer::start_with_access(access);
    let config_path = hub.state_dir.persistent_path().join(CONFIG_FILE);
    fs::write(
        &config_path,
        format!(
            "version = {CONFIG_VERSION}\n[connect]\nenabled = true\nrelay = \"{}\"\ndevice_zone = \"{}\"\n",
            relay.relay().relay_url(),
            config.device_zone
        ),
    )
    .unwrap();
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On)
        .host
        .unwrap();
    let token = hub.device_token();

    relay.block_on(async {
        let mut client = H3Client::connect(relay.relay(), &host).await;
        let _ = time::timeout(WAIT, client.request(method, &host, path, Some(&token))).await;
    });

    let saved = || {
        load_global_config(&config_path)
            .unwrap()
            .settings
            .into_config(false)
            .unwrap()
            .connect
    };
    polled(NEVER_SAVED, saved, |connect| !connect.enabled);
    let status = relay.until(&hub, NEVER_STOPPED, |status| {
        status.state == ConnectState::Off && (!forgets || status.device_id.is_none())
    });
    if forgets {
        let mut access = relay.access();
        access.connect = saved();
        let restarted = hub.restart_with_access(access);
        assert_eq!(relay.status(&restarted).host, None);
    } else {
        assert!(status.device_id.is_some());
    }
}

/// What a page offers to open a socket with `ticket`.
fn offered(protocol: &str, ticket: &str) -> String {
    format!("{protocol}, {TICKET_PROTOCOL_PREFIX}{ticket}")
}

async fn acp_echoes<S: AsyncRead + AsyncWrite + Unpin>(mut socket: WebSocketStream<S>) {
    socket.send(Message::text(FRAME)).await.unwrap();
    for _ in 0..ECHOES {
        let echoed = time::timeout(WAIT, socket.next()).await.unwrap();
        assert_eq!(echoed.unwrap().unwrap(), Message::text(FRAME));
    }
}

/// A page's socket over HTTP/3 needs a fresh ticket as one over HTTP/2 does,
/// and carries the same frames.
#[test_case(false ; "rfc_9220")]
#[test_case(true ; "webtransport")]
fn an_acp_socket_opens_over_http3_with_a_fresh_ticket(webtransport: bool) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On)
        .host
        .unwrap();
    let token = hub.device_token();

    relay.block_on(async {
        let (_endpoint, connection) = quic_connect(relay.relay(), &host).await.unwrap();
        let mut requests = test_client::requests(connection.clone()).await;
        let ticket = fresh_ticket(&mut requests, &host, &token).await;

        let (response, opened) = test_client::open(
            &mut requests,
            &https_url(&host, &own_acp_path()),
            &https_url(&host, ""),
            &offered(ACP_PROTOCOL, &ticket),
            webtransport,
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        opened_echoes(&connection, opened, webtransport).await;
    });
}

/// A ticket the hub mints over HTTP/3 for the device holding `token`.
async fn fresh_ticket(requests: &mut Requests, host: &str, token: &str) -> String {
    let mut ticket = requests
        .send_request(
            Request::post(https_url(host, TICKET_PATH))
                .header(ORIGIN, https_url(host, ""))
                .header(AUTHORIZATION, format!("{BEARER}{token}"))
                .body(())
                .unwrap(),
        )
        .await
        .unwrap();
    ticket.finish().await.unwrap();
    assert_eq!(
        ticket.recv_response().await.unwrap().status(),
        StatusCode::OK
    );
    let mut body = Vec::new();
    while let Some(mut chunk) = ticket.recv_data().await.unwrap() {
        body.extend_from_slice(&chunk.copy_to_bytes(chunk.remaining()));
    }
    let ticket: Value = serde_json::from_slice(&body).unwrap();
    ticket[TICKET_FIELD].as_str().unwrap().to_owned()
}

async fn opened_echoes(connection: &Connection, opened: Opened, webtransport: bool) {
    if webtransport {
        acp_echoes(test_client::webtransport_socket(connection, &opened).await).await;
    } else {
        acp_echoes(test_client::request_socket(opened).await).await;
    }
}

/// An opening from another site is refused before it spends its ticket, so
/// the page's own opening with the same ticket still opens.
#[test_case(false ; "rfc_9220")]
#[test_case(true ; "webtransport")]
fn an_http3_opening_from_another_site_keeps_its_ticket(webtransport: bool) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On)
        .host
        .unwrap();
    let token = hub.device_token();

    relay.block_on(async {
        let (_endpoint, connection) = quic_connect(relay.relay(), &host).await.unwrap();
        let mut requests = test_client::requests(connection.clone()).await;
        let ticket = fresh_ticket(&mut requests, &host, &token).await;
        let path = https_url(&host, &own_acp_path());
        let protocols = offered(ACP_PROTOCOL, &ticket);

        let (foreign, _) =
            test_client::open(&mut requests, &path, FOREIGN_SITE, &protocols, webtransport).await;
        let (own, opened) = test_client::open(
            &mut requests,
            &path,
            &https_url(&host, ""),
            &protocols,
            webtransport,
        )
        .await;

        assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
        assert_eq!(own.status(), StatusCode::OK);
        opened_echoes(&connection, opened, webtransport).await;
    });
}

/// Every socket route takes an HTTP/3 opening through the same checks as
/// one over HTTP/2: a ticket that is not fresh is refused, and the link,
/// which takes none, opens.
#[test_case(&own_acp_path(), ACP_PROTOCOL, StatusCode::UNAUTHORIZED, false ; "acp_rfc_9220")]
#[test_case(&own_acp_path(), ACP_PROTOCOL, StatusCode::UNAUTHORIZED, true ; "acp_webtransport")]
#[test_case(TERMINAL_SOCKET, TERMINAL_PROTOCOL, StatusCode::UNAUTHORIZED, false ; "terminal_rfc_9220")]
#[test_case(TERMINAL_SOCKET, TERMINAL_PROTOCOL, StatusCode::UNAUTHORIZED, true ; "terminal_webtransport")]
#[test_case(LINK_SOCKET, NO_PROTOCOL, StatusCode::OK, false ; "link_rfc_9220")]
#[test_case(LINK_SOCKET, NO_PROTOCOL, StatusCode::OK, true ; "link_webtransport")]
#[test_case(WORKBENCH_SOCKET, WORKBENCH_PROTOCOL, StatusCode::UNAUTHORIZED, false ; "workbench_rfc_9220")]
#[test_case(WORKBENCH_SOCKET, WORKBENCH_PROTOCOL, StatusCode::UNAUTHORIZED, true ; "workbench_webtransport")]
#[test_case(VIEWER_SOCKET, VIEWER_PROTOCOL, StatusCode::UNAUTHORIZED, false ; "browser_viewer_rfc_9220")]
#[test_case(VIEWER_SOCKET, VIEWER_PROTOCOL, StatusCode::UNAUTHORIZED, true ; "browser_viewer_webtransport")]
#[test_case(DEVTOOLS_SOCKET, NO_PROTOCOL, StatusCode::UNAUTHORIZED, false ; "browser_devtools_rfc_9220")]
#[test_case(DEVTOOLS_SOCKET, NO_PROTOCOL, StatusCode::UNAUTHORIZED, true ; "browser_devtools_webtransport")]
fn every_socket_route_takes_an_http3_opening(
    path: &str,
    protocol: &str,
    expected: StatusCode,
    webtransport: bool,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On)
        .host
        .unwrap();

    let status = relay.block_on(async {
        let (_endpoint, connection) = quic_connect(relay.relay(), &host).await.unwrap();
        let mut requests = test_client::requests(connection).await;
        let (response, _opened) = test_client::open(
            &mut requests,
            &https_url(&host, path),
            &https_url(&host, ""),
            &offered(protocol, WRONG_TICKET),
            webtransport,
        )
        .await;
        response.status()
    });

    assert_eq!(status, expected);
}

/// The app's native socket opens a hub's ACP over HTTP/3 through the relay,
/// trusting the hub's certificate as it trusts a public one, and carries
/// the same frames.
#[test]
fn a_native_socket_reaches_acp_through_the_relay() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = carried(&relay, &hub, TunnelTransport::Quic, Http3State::On)
        .host
        .unwrap();
    let token = hub.device_token();

    relay.block_on(async {
        let (_endpoint, connection) = quic_connect(relay.relay(), &host).await.unwrap();
        let ticket =
            fresh_ticket(&mut test_client::requests(connection).await, &host, &token).await;
        let mut roots = RootCertStore::empty();
        for root in CertificateDer::pem_slice_iter(relay.relay().root_pem().as_bytes()) {
            roots.add(root.unwrap()).unwrap();
        }
        let dialer = Dialer::trusting(roots, Handle::current())
            .unwrap()
            .reaching(vec![relay.relay().udp_addr()]);
        let (tell, mut told) = mpsc::unbounded_channel();

        let socket = QuicSocket::open_with(
            &dialer,
            &format!("wss://{host}{}", own_acp_path()),
            vec![
                ACP_PROTOCOL.to_owned(),
                format!("{TICKET_PROTOCOL_PREFIX}{ticket}"),
            ],
            &HashMap::new(),
            Box::new(Listener(tell)),
        )
        .unwrap();
        assert_eq!(
            next(&mut told).await,
            SocketEvent::Opened {
                protocol: ACP_PROTOCOL.to_owned(),
                direct: false,
            }
        );
        socket.send_text(FRAME.to_owned()).unwrap();

        for _ in 0..ECHOES {
            assert_eq!(
                next(&mut told).await,
                SocketEvent::Text {
                    text: FRAME.to_owned()
                }
            );
        }
    });
}

/// The app's native sockets punch through to a hub that takes direct
/// connections, asking over the connection they share through the relay,
/// and a later socket opens at the candidate the punch reached, past the
/// relay, under the hub's name, on a route the hub counts as punched. The
/// app unpins the host before each socket that has no nearby route, which
/// leaves the hole alone.
#[test]
fn a_native_socket_opens_past_the_relay_once_a_punch_got_through() {
    let relay = LocalRelay::start();
    let (hub, status, _public) = direct_hub(&relay);
    let host = status.host.unwrap();
    let token = hub.device_token();

    let _socket = relay.block_on(async {
        let (_endpoint, connection) = quic_connect(relay.relay(), &host).await.unwrap();
        let ticket =
            fresh_ticket(&mut test_client::requests(connection).await, &host, &token).await;
        let mut roots = RootCertStore::empty();
        for root in CertificateDer::pem_slice_iter(relay.relay().root_pem().as_bytes()) {
            roots.add(root.unwrap()).unwrap();
        }
        let dialer = Dialer::trusting(roots, Handle::current())
            .unwrap()
            .reaching(vec![relay.relay().udp_addr()]);
        let headers = HashMap::from([(AUTHORIZATION.to_string(), format!("{BEARER}{token}"))]);

        time::timeout(
            WAIT,
            dialer.punch(&https_url(&host, DIRECT_PUNCH_PATH), &headers),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        dialer.pin(&host, HTTPS_PORT, Vec::new());
        let (tell, mut told) = mpsc::unbounded_channel();
        let socket = QuicSocket::open_with(
            &dialer,
            &format!("wss://{host}{}", own_acp_path()),
            vec![
                ACP_PROTOCOL.to_owned(),
                format!("{TICKET_PROTOCOL_PREFIX}{ticket}"),
            ],
            &HashMap::new(),
            Box::new(Listener(tell)),
        )
        .unwrap();

        assert_eq!(
            next(&mut told).await,
            SocketEvent::Opened {
                protocol: ACP_PROTOCOL.to_owned(),
                direct: true,
            }
        );
        socket.send_text(FRAME.to_owned()).unwrap();
        assert_eq!(
            next(&mut told).await,
            SocketEvent::Text {
                text: FRAME.to_owned()
            }
        );
        socket
    });
    let devices = hub.send(Method::GET, DEVICES_PATH, |request| {
        request.bearer_auth(&token)
    });

    let devices: Value = serde_json::from_str(&devices.body).unwrap();
    let routes = devices
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["current"] == true)
        .map(|device| device["routes"].as_array().unwrap())
        .unwrap();
    assert!(
        routes.iter().any(|route| route["direct_via"] == "punched"),
        "{routes:?}"
    );
}
