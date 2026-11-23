//! Connect end to end: a server's tunnel to an in-process relay on
//! loopback, with a fake DNS and a local CA, and browsers that reach the
//! server through it under the device's own name.

use std::borrow::Cow;
use std::fmt::Debug;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use caudra_config::ConnectConfig;
use caudra_config::connect::{LocationChoice, RelayChoice};
use caudra_connect::RelayClient;
use caudra_connect::location::{EU_LOCATION_ID, HOSTED_LOCATIONS, Location, US_LOCATION_ID};
use caudra_relay::testing::{TEST_DEVICE_ZONE, TEST_RELAY_HOST, TestRelay, Topology};
use caudra_relay::{Limits, RelayConfig};
use futures_util::{SinkExt, StreamExt};
use http::header::{
    AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST, ORIGIN, REFERRER_POLICY, SEC_WEBSOCKET_KEY,
    SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use http::{HeaderValue, Method, Request, StatusCode, Version};
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper::ext::Protocol;
use hyper_util::rt::{TokioExecutor, TokioIo};
use reqwest::{Client, RequestBuilder};
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use serde_json::{Value, json};
use test_case::test_case;
use tokio::net::{TcpSocket, TcpStream};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_util::sync::CancellationToken;

use super::api::Rotated;
use super::limits::PER_NETWORK;
use super::store::{CONNECT_DIRECTORY, LABEL_FILE, private_state};
use super::{
    CONNECT_PATH, CONNECT_ROTATE_PATH, Connect, ConnectState, ConnectStatus, HTTPS_SCHEME,
    Http3State, RelayNetwork,
};
use crate::Access;
use crate::acp_socket::{ACP_PROTOCOL, TICKET_PATH, TICKET_PROTOCOL_PREFIX};
use crate::addresses::{ADDRESSES_PATH, Address, AddressKind, Addresses};
use crate::auth::{FOREIGN_ORIGIN, LOGIN_FRAGMENT, TOO_MANY_SIGN_INS, UNKNOWN_HOST};
use crate::device_proof::CHALLENGE_PATH;
use crate::routes::{LOGIN_CODE_FIELD, LOGIN_PATH, NO_REFERRER};
use crate::terminal::TERMINAL_PROTOCOL;
use crate::test_server::{PAGE_PATH, Reply, TestServer, own_acp_path};
use crate::websocket::WEBSOCKET;

/// Long enough for the tunnel to come up and a certificate to be issued,
/// so a connect that never gets there fails the test instead of hanging it.
const WAIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const RELAY_THREADS: usize = 2;
const HOST_PLACEHOLDER: &str = "{host}";
const OWN_ORIGIN: &str = "https://{host}";
const PLAIN_ORIGIN: &str = "http://{host}";
pub(crate) const FOREIGN_SITE: &str = "https://elsewhere.example";
const LAN_HOST: &str = "192.168.1.2:8080";
const LOOPBACK_HOST: &str = "127.0.0.1";
const LOCALHOST: &str = "localhost";
const WRONG_CODE: &str = "not-a-login-code";
const TOKEN_FIELD: &str = "token";
/// Any well-formed device id gets a proof, signed in or not.
const CHALLENGE_DEVICE: &str = "AAAAAAAAAAAAAAAAAAAAAA";
const DEVICE_FIELD: &str = "device";
const NONCE_FIELD: &str = "nonce";
const CHALLENGE_NONCE: &str = "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk";
const NEVER_ONLINE: &str = "connect never came online";
const NEVER_CERTIFIED: &str = "connect never got its certificate";
const NEVER_HTTP3: &str = "connect never served HTTP/3";
const H2: &[u8] = b"h2";
const HTTP_1_1: &[u8] = b"http/1.1";
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
/// Another client network: the relay counts streams per IPv4 address.
#[cfg(target_os = "linux")]
const OTHER_NETWORK: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
const REQUESTS: usize = 3;
const BEARER: &str = "Bearer ";
const JSON: &str = "application/json";
pub(crate) const TICKET_FIELD: &str = "ticket";
pub(crate) const WEBSOCKET_VERSION: &str = "13";
const OLDER_WEBSOCKET_VERSION: &str = "8";
/// What a `CONNECT` no route takes gets: the page's fallback serves only
/// reads.
#[cfg(feature = "web-ui")]
const UNROUTED_CONNECT: StatusCode = StatusCode::METHOD_NOT_ALLOWED;
#[cfg(not(feature = "web-ui"))]
const UNROUTED_CONNECT: StatusCode = StatusCode::NOT_FOUND;
const WEBSOCKET_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
pub(crate) const FRAME: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
pub(crate) const ECHOES: usize = 2;
pub(crate) const WRONG_TICKET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
pub(crate) const LINK_SOCKET: &str = "/link";
pub(crate) const TERMINAL_SOCKET: &str = "/api/n/self/terminals/1/connect";
pub(crate) const WORKBENCH_SOCKET: &str =
    "/api/n/self/worktrees/AAAAAAAAAAAAAAAAAAAAAA/watch/connect";
pub(crate) const WORKBENCH_PROTOCOL: &str = "caudra.workbench";
pub(crate) const VIEWER_PROTOCOL: &str = "caudra.browser";
pub(crate) const VIEWER_SOCKET: &str = "/api/n/self/browser/project/viewer/screencast/connect";
pub(crate) const DEVTOOLS_SOCKET: &str =
    "/f/self/browser/project/devtools/tab/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
pub(crate) const NO_PROTOCOL: &str = "";

#[test_case((); "two_local_relays")]
fn moving_location_keeps_the_old_device_and_auto_keeps_the_new_one(_: ()) {
    let eu = LocalRelay::at_location(EU_LOCATION_ID);
    let us = LocalRelay::at_location(US_LOCATION_ID);
    let state = private_state();
    let locations = HOSTED_LOCATIONS
        .iter()
        .zip([&eu, &us])
        .map(|(location, relay)| Location {
            relay: Cow::Owned(format!("https://{LOCALHOST}:{}", relay.addr().port())),
            ..location.clone()
        })
        .collect();
    let config = ConnectConfig {
        enabled: true,
        relay: RelayChoice::Hosted(LocationChoice::Eu),
        device_zone: TEST_DEVICE_ZONE.to_owned(),
        http3: true,
        direct: false,
    };
    let network = RelayNetwork {
        roots_pem: Some(format!("{}\n{}", eu.relay.root_pem(), us.relay.root_pem())),
        ..RelayNetwork::default()
    };
    let connect = Arc::new(Connect::with_locations(
        Some(config),
        network,
        state.path(),
        None,
        locations,
    ));
    eu.runtime.block_on(async {
        let first = connect
            .register(&RelayChoice::Hosted(LocationChoice::Eu))
            .await
            .unwrap();
        assert_eq!(
            first.device.host,
            format!("{}.eu.{TEST_DEVICE_ZONE}", first.device.name)
        );
        connect.serve(Router::new(), CancellationToken::new(), Handle::current());
        let online = connect.enable().await.unwrap();
        assert_eq!(online.state, ConnectState::Online);
        let certified = polled(
            NEVER_CERTIFIED,
            || connect.status(),
            |status| status.certificate_valid_until.is_some(),
        );
        let moved = connect
            .enable_at(Some(LocationChoice::Us), online.device_id)
            .await
            .unwrap();
        assert_eq!(moved.state, ConnectState::Online);
        let second = connect.store.device().unwrap().unwrap();
        assert_eq!(
            second.host,
            format!("{}.us.{TEST_DEVICE_ZONE}", second.name)
        );
        assert_ne!(first.device.id, second.id);
        assert_ne!(
            first.key.public_key(),
            connect.store.device_key().unwrap().public_key()
        );
        assert!(!connect.retry_retirements().await.unwrap());
        first.client.device().await.unwrap();
        assert_eq!(moved.kept.len(), 1);
        assert_eq!(moved.kept[0].location, EU_LOCATION_ID);
        let running = Arc::clone(connect.running().as_ref().unwrap());
        let kept = connect
            .enable_at(Some(LocationChoice::Auto), moved.device_id)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(connect.running().as_ref().unwrap(), &running));
        assert_eq!(connect.store.device().unwrap().unwrap(), second);
        assert_eq!(kept.location.unwrap().id, US_LOCATION_ID);
        assert!(kept.location_auto);
        assert_eq!(kept.state, ConnectState::Online);
        eu.relay.issuer().hold_orders();
        let back = connect
            .enable_at(Some(LocationChoice::Eu), kept.device_id)
            .await
            .unwrap();
        assert_eq!(back.state, ConnectState::Online);
        assert_eq!(back.host, certified.host);
        assert_eq!(connect.store.device().unwrap().unwrap(), first.device);
        assert_eq!(back.kept.len(), 1);
        assert_eq!(back.kept[0].location, US_LOCATION_ID);
        let restored = polled(
            NEVER_CERTIFIED,
            || connect.status(),
            |status| status.certificate_valid_until.is_some(),
        );
        assert_eq!(
            restored.certificate_valid_until,
            certified.certificate_valid_until
        );
        let left = connect.store.kept(US_LOCATION_ID);
        let left_key = Arc::new(left.saved_device_key().unwrap().unwrap());
        let left_client = RelayClient::new(
            connect.http_client(&second.relay, false).await.unwrap(),
            second.relay.clone(),
            left_key,
        );
        left_client.device().await.unwrap();
        let rotated = connect.rotate().await.unwrap();
        assert!(rotated.kept.is_empty());
        assert!(connect.store.kept_locations().unwrap().is_empty());
        assert!(!connect.retry_retirements().await.unwrap());
        assert!(left_client.device().await.is_err());
        assert_eq!(connect.store.device().unwrap().unwrap().id, first.device.id);
        connect.disable().await.unwrap();
    });
}

/// A relay on loopback, on a runtime of its own, that servers reach and
/// browsers trust through [`LocalRelay::access`] and [`LocalRelay::browser`].
pub(crate) struct LocalRelay {
    relay: TestRelay,
    runtime: Runtime,
}

impl LocalRelay {
    fn at_location(id: &str) -> Self {
        let runtime = Builder::new_multi_thread()
            .worker_threads(RELAY_THREADS)
            .enable_all()
            .build()
            .unwrap();
        let config = RelayConfig::new(LOCALHOST, format!("{id}.{TEST_DEVICE_ZONE}"));
        let relay = runtime
            .block_on(TestRelay::start_with_config(config))
            .unwrap();
        Self { relay, runtime }
    }

    pub(crate) fn start() -> Self {
        Self::start_in(Topology::Local)
    }

    fn start_in(topology: Topology) -> Self {
        let runtime = Builder::new_multi_thread()
            .worker_threads(RELAY_THREADS)
            .enable_all()
            .build()
            .unwrap();
        let relay = runtime
            .block_on(TestRelay::start_in(topology, Limits::default()))
            .unwrap();
        Self { relay, runtime }
    }

    /// A relay whose CA keeps every certificate order pending.
    pub(crate) fn holding_orders() -> Self {
        let relay = Self::start();
        relay.relay.issuer().hold_orders();
        relay
    }

    /// Where every name the relay serves is reached.
    pub(crate) fn addr(&self) -> SocketAddr {
        self.relay.addr()
    }

    /// A relay that takes neither client QUIC nor QUIC tunnels.
    pub(crate) fn without_udp() -> Self {
        let runtime = Builder::new_multi_thread()
            .worker_threads(RELAY_THREADS)
            .enable_all()
            .build()
            .unwrap();
        let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
        config.udp = false;
        let relay = runtime
            .block_on(TestRelay::start_with_config(config))
            .unwrap();
        Self { relay, runtime }
    }

    pub(crate) fn relay(&self) -> &TestRelay {
        &self.relay
    }

    /// Connect on, against this relay.
    pub(crate) fn access(&self) -> Access {
        self.access_with(false, true)
    }

    /// [`Self::access`], with the tunnel kept on a WebSocket when
    /// `tcp_only`, and `http3` as `[connect] http3`.
    pub(crate) fn access_with(&self, tcp_only: bool, http3: bool) -> Access {
        Access {
            connect: Some(ConnectConfig {
                enabled: true,
                relay: RelayChoice::Own(self.relay.relay_url().clone()),
                device_zone: TEST_DEVICE_ZONE.to_owned(),
                http3,
                direct: false,
            }),
            connect_network: Some(RelayNetwork {
                roots_pem: Some(self.relay.root_pem().to_owned()),
                relay_address: Some(self.relay.addr()),
                relay_udp_address: Some(self.relay.udp_addr()),
                tcp_only,
                quic_retry_first: None,
                direct_nat: None,
                transparency: None,
            }),
            ..Access::default()
        }
    }

    /// `hub`'s connect status, as the command line reads it.
    pub(crate) fn status(&self, hub: &TestServer) -> ConnectStatus {
        let secret = hub.server.secret().expose().to_owned();
        let reply = hub.send_without_origin(Method::GET, CONNECT_PATH, |request| {
            request.bearer_auth(secret)
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    /// `hub`'s connect status once `wanted` holds, failing the test with
    /// `what` once [`WAIT`] has passed.
    pub(crate) fn until(
        &self,
        hub: &TestServer,
        what: &str,
        wanted: impl Fn(&ConnectStatus) -> bool,
    ) -> ConnectStatus {
        polled(what, || self.status(hub), wanted)
    }

    /// The host `hub` is reached at once its tunnel is online.
    pub(crate) fn online(&self, hub: &TestServer) -> String {
        let status = self.until(hub, NEVER_ONLINE, |status| {
            status.state == ConnectState::Online
        });
        status.host.unwrap()
    }

    /// [`Self::online`], once the server also takes QUIC.
    pub(crate) fn online_over_http3(&self, hub: &TestServer) -> String {
        let status = self.until(hub, NEVER_HTTP3, |status| {
            status.state == ConnectState::Online && status.http3 == Some(Http3State::On)
        });
        status.host.unwrap()
    }

    /// [`Self::online`], once a browser also trusts the certificate.
    pub(crate) fn certified(&self, hub: &TestServer) -> String {
        let status = self.until(hub, NEVER_CERTIFIED, |status| {
            status.state == ConnectState::Online && status.certificate_valid_until.is_some()
        });
        status.host.unwrap()
    }

    /// A browser that trusts the relay's CA alone, and finds `host` at the
    /// relay, as DNS would send it there.
    pub(crate) fn browser(&self, host: &str) -> Client {
        Client::builder()
            .tls_backend_preconfigured(ClientConfig::clone(&self.relay.client_config()))
            .resolve(host, self.relay.addr())
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap()
    }

    pub(crate) fn browse(&self, request: RequestBuilder) -> reqwest::Result<Reply> {
        self.runtime.block_on(async {
            let response = request.send().await?;
            Ok(Reply {
                status: response.status(),
                headers: response.headers().clone(),
                body: response.text().await?,
            })
        })
    }
}

impl LocalRelay {
    /// A TLS connection to `host` through the relay from `from`, offering
    /// `alpn`.
    async fn tls(&self, host: &str, alpn: &[u8], from: IpAddr) -> io::Result<TlsStream<TcpStream>> {
        let mut config = ClientConfig::clone(&self.relay.client_config());
        config.alpn_protocols = vec![alpn.to_vec()];
        let socket = TcpSocket::new_v4()?;
        socket.bind(SocketAddr::new(from, 0))?;
        let tcp = socket.connect(self.addr()).await?;
        let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
        TlsConnector::from(Arc::new(config))
            .connect(name, tcp)
            .await
    }

    /// One HTTP/2 connection to `host`, as a browser that speaks it holds,
    /// once the server's settings arrived with a first page.
    pub(crate) fn http2(&self, host: &str) -> http2::SendRequest<Body> {
        self.runtime.block_on(async {
            let tls = self.tls(host, H2, LOOPBACK).await.unwrap();
            let (mut sender, connection) =
                http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
                    .await
                    .unwrap();
            tokio::spawn(connection);
            let page = sender.send_request(get(host, PAGE_PATH)).await.unwrap();
            assert_eq!(page.status(), StatusCode::OK);
            sender
        })
    }

    pub(crate) fn exchange(
        &self,
        sender: &mut http2::SendRequest<Body>,
        request: Request<Body>,
    ) -> http::Response<Incoming> {
        self.runtime.block_on(sender.send_request(request)).unwrap()
    }

    /// Runs `future` where the relay's connections live.
    pub(crate) fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    fn reply(&self, response: http::Response<Incoming>) -> Reply {
        let (parts, body) = response.into_parts();
        let body = self
            .runtime
            .block_on(to_bytes(Body::new(body), usize::MAX))
            .unwrap();
        Reply {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8(body.to_vec()).unwrap(),
        }
    }
}

fn get(host: &str, path: &str) -> Request<Body> {
    Request::get(https_url(host, path))
        .body(Body::empty())
        .unwrap()
}

/// An HTTP/2 WebSocket opening for `protocol` at `path` from the page of
/// `host`, offering `ticket`, at WebSocket `version`.
pub(crate) fn opening(
    host: &str,
    path: &str,
    protocol: &str,
    ticket: &str,
    version: &str,
) -> Request<Body> {
    Request::builder()
        .method(Method::CONNECT)
        .uri(https_url(host, path))
        .extension(Protocol::from_static(WEBSOCKET))
        .header(ORIGIN, OWN_ORIGIN.replace(HOST_PLACEHOLDER, host))
        .header(SEC_WEBSOCKET_VERSION, version)
        .header(
            SEC_WEBSOCKET_PROTOCOL,
            format!("{protocol}, {TICKET_PROTOCOL_PREFIX}{ticket}"),
        )
        .body(Body::empty())
        .unwrap()
}

pub(crate) fn https_url(host: &str, path: &str) -> String {
    format!("{HTTPS_SCHEME}{host}{path}")
}

/// What `read` gives once `wanted` holds of it, failing the test with
/// `what` once [`WAIT`] has passed.
pub(crate) fn polled<T: Debug>(
    what: &str,
    mut read: impl FnMut() -> T,
    wanted: impl Fn(&T) -> bool,
) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        let value = read();
        if wanted(&value) {
            return value;
        }
        assert!(Instant::now() < deadline, "{what}: {value:?}");
        thread::sleep(POLL);
    }
}

fn sign_in(relay: &LocalRelay, host: &str, origin: &str, code: &str) -> Reply {
    let request = relay
        .browser(host)
        .post(https_url(host, LOGIN_PATH))
        .header(ORIGIN, origin)
        .json(&json!({ LOGIN_CODE_FIELD: code }));
    relay.browse(request).unwrap()
}

#[test_case(Topology::Local ; "local_issuer")]
#[test_case(Topology::Split ; "split_issuer")]
fn a_browser_reaches_the_server_through_the_relay_under_a_ca_certificate(topology: Topology) {
    let relay = LocalRelay::start_in(topology);
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);

    let reply = relay.browse(relay.browser(&host).get(https_url(&host, PAGE_PATH)));

    assert!(host.ends_with(&format!(".{TEST_DEVICE_ZONE}")), "{host}");
    let reply = reply.unwrap();
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
}

#[test]
fn the_device_name_without_its_label_never_reaches_the_server() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let (_, bare) = host.split_once('.').unwrap();

    let reply = relay.browse(relay.browser(bare).get(https_url(bare, PAGE_PATH)));

    assert!(reply.is_err(), "{:?}", reply.ok().map(|reply| reply.status));
}

#[test]
fn a_lost_label_is_replaced_and_only_the_new_address_reaches_the_server() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let lost = relay.certified(&hub);
    let label_file = hub
        .state_dir
        .persistent_path()
        .join(CONNECT_DIRECTORY)
        .join(LABEL_FILE);
    fs::remove_file(&label_file).unwrap();

    let hub = hub.restart_with_access(relay.access());
    let replaced = relay.certified(&hub);

    assert_ne!(replaced, lost);
    assert!(fs::read_to_string(&label_file).is_ok_and(|label| replaced.starts_with(&label)));
    let reply = relay
        .browse(
            relay
                .browser(&replaced)
                .get(https_url(&replaced, PAGE_PATH)),
        )
        .unwrap();
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let refused = relay.browse(relay.browser(&lost).get(https_url(&lost, PAGE_PATH)));
    assert!(
        refused.is_err(),
        "{:?}",
        refused.ok().map(|reply| reply.status)
    );
}

/// A device's challenge for the connect address gets a proof only on a connection the relay
/// carried, never at the server's own listener.
#[test_case(true ; "through_the_relay")]
#[test_case(false ; "at_a_listener")]
fn the_connect_address_is_proved_only_through_the_relay(relayed: bool) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let origin = OWN_ORIGIN.replace(HOST_PLACEHOLDER, &host);
    let challenge = json!({
        DEVICE_FIELD: CHALLENGE_DEVICE,
        NONCE_FIELD: CHALLENGE_NONCE,
    });

    let reply = if relayed {
        relay
            .browse(
                relay
                    .browser(&host)
                    .post(https_url(&host, CHALLENGE_PATH))
                    .header(ORIGIN, &origin)
                    .json(&challenge),
            )
            .unwrap()
    } else {
        hub.send(Method::POST, CHALLENGE_PATH, |request| {
            request.header(ORIGIN, &origin).json(&challenge)
        })
    };

    assert_eq!(reply.status == StatusCode::OK, relayed, "{}", reply.body);
}

/// Once the relay accepts the rotated label, the new address serves and the old one closes
/// before it reaches the server.
#[test]
fn a_rotated_address_serves_and_the_old_one_is_refused() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let old = relay.certified(&hub);
    let secret = hub.server.secret().expose().to_owned();

    let reply = hub.send_without_origin(Method::POST, CONNECT_ROTATE_PATH, |request| {
        request.bearer_auth(secret)
    });

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let Rotated {
        status: rotated,
        sign_in_url,
    } = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(sign_in_url, None);
    assert_eq!(rotated.rotation_pending, None);
    let new = rotated.host.unwrap();
    assert_ne!(new, old);
    assert_eq!(relay.status(&hub).host, Some(new.clone()));
    let label = fs::read_to_string(
        hub.state_dir
            .persistent_path()
            .join(CONNECT_DIRECTORY)
            .join(LABEL_FILE),
    )
    .unwrap();
    assert!(new.starts_with(&label), "{new}");
    let served = relay
        .browse(relay.browser(&new).get(https_url(&new, PAGE_PATH)))
        .unwrap();
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    let refused = relay.browse(relay.browser(&old).get(https_url(&old, PAGE_PATH)));
    assert!(
        refused.is_err(),
        "{:?}",
        refused.ok().map(|reply| reply.status)
    );
}

/// A browser that rotates through the old address can no longer reach the server there, so
/// the answer carries a one-time sign-in link at the new address, which signs it in.
#[test]
fn a_browser_that_rotates_through_the_old_address_signs_in_at_the_new_one() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let old = relay.certified(&hub);
    let origin = OWN_ORIGIN.replace(HOST_PLACEHOLDER, &old);
    let signed_in = sign_in(&relay, &old, &origin, &hub.login_code());
    let token: Value = serde_json::from_str(&signed_in.body).unwrap();

    let reply = relay
        .browse(
            relay
                .browser(&old)
                .post(https_url(&old, CONNECT_ROTATE_PATH))
                .header(ORIGIN, origin)
                .bearer_auth(token[TOKEN_FIELD].as_str().unwrap()),
        )
        .unwrap();

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let rotated: Rotated = serde_json::from_str(&reply.body).unwrap();
    let new = rotated.status.host.unwrap();
    let sign_in_url = rotated.sign_in_url.unwrap();
    let (address, code) = sign_in_url.split_once(LOGIN_FRAGMENT).unwrap();
    assert_eq!(address, https_url(&new, ""));
    let signed_in = sign_in(
        &relay,
        &new,
        &OWN_ORIGIN.replace(HOST_PLACEHOLDER, &new),
        code,
    );
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
}

/// A connection a browser opened before a rotation stays open, since the relay keeps the
/// tunnel, but once the new address replaced the old one, every request on it for the old
/// host is refused, a socket opening included.
#[test_case(H2 ; "h2")]
#[test_case(HTTP_1_1 ; "http_1_1")]
fn a_connection_opened_before_a_rotation_reaches_the_old_host_no_more(alpn: &[u8]) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let old = relay.certified(&hub);
    let mut held = relay.hold(&old, alpn);
    let page = relay.send_held(&mut held, page_request(&old, alpn));
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let secret = hub.server.secret().expose().to_owned();

    let rotated = hub.send_without_origin(Method::POST, CONNECT_ROTATE_PATH, |request| {
        request.bearer_auth(secret)
    });

    assert_eq!(rotated.status, StatusCode::OK, "{}", rotated.body);
    for request in [page_request(&old, alpn), socket_request(&old, alpn)] {
        let refused = relay.send_held(&mut held, request);
        assert_eq!(refused.status, StatusCode::MISDIRECTED_REQUEST);
        assert_eq!(refused.body, UNKNOWN_HOST);
    }
}

/// A connection to the server held open across requests.
enum Held {
    Http1(http1::SendRequest<Body>),
    Http2(http2::SendRequest<Body>),
}

impl LocalRelay {
    /// A connection to `host` speaking the HTTP version `alpn` names.
    fn hold(&self, host: &str, alpn: &[u8]) -> Held {
        if alpn == H2 {
            return Held::Http2(self.http2(host));
        }
        self.runtime.block_on(async {
            let tls = TokioIo::new(self.tls(host, alpn, LOOPBACK).await.unwrap());
            let (sender, connection) = http1::handshake(tls).await.unwrap();
            tokio::spawn(connection.with_upgrades());
            Held::Http1(sender)
        })
    }

    fn send_held(&self, held: &mut Held, request: Request<Body>) -> Reply {
        let response = self.runtime.block_on(async {
            match held {
                Held::Http1(sender) => {
                    sender.ready().await.unwrap();
                    sender.send_request(request).await
                }
                Held::Http2(sender) => sender.send_request(request).await,
            }
            .unwrap()
        });
        self.reply(response)
    }
}

/// A page request for `host`, which HTTP/1.1 names in its Host field.
fn page_request(host: &str, alpn: &[u8]) -> Request<Body> {
    if alpn == H2 {
        return get(host, PAGE_PATH);
    }
    Request::get(PAGE_PATH)
        .header(HOST, host)
        .body(Body::empty())
        .unwrap()
}

/// A WebSocket opening at `host`: an extended CONNECT over HTTP/2, an upgrade over HTTP/1.1.
fn socket_request(host: &str, alpn: &[u8]) -> Request<Body> {
    let extended = opening(
        host,
        &own_acp_path(),
        ACP_PROTOCOL,
        WRONG_TICKET,
        WEBSOCKET_VERSION,
    );
    if alpn == H2 {
        return extended;
    }
    let (parts, body) = extended.into_parts();
    let mut upgrade = Request::get(parts.uri.path())
        .header(HOST, host)
        .header(CONNECTION, UPGRADE.as_str())
        .header(UPGRADE, WEBSOCKET)
        .header(SEC_WEBSOCKET_KEY, WEBSOCKET_KEY)
        .body(body)
        .unwrap();
    upgrade.headers_mut().extend(parts.headers);
    upgrade
}

#[test_case(OWN_ORIGIN, StatusCode::OK ; "its_own_https_origin")]
#[test_case(PLAIN_ORIGIN, StatusCode::FORBIDDEN ; "its_host_over_plain_http")]
#[test_case(FOREIGN_SITE, StatusCode::FORBIDDEN ; "another_site")]
fn signing_in_through_the_relay_needs_the_https_origin_of_its_host(
    origin: &str,
    expected: StatusCode,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let origin = origin.replace(HOST_PLACEHOLDER, &host);

    let reply = sign_in(&relay, &host, &origin, &hub.login_code());

    assert_eq!(reply.status, expected, "{}", reply.body);
    if expected != StatusCode::OK {
        assert_eq!(reply.body, FOREIGN_ORIGIN);
        return;
    }
    let token: Value = serde_json::from_str(&reply.body).unwrap();
    let status = relay
        .browse(
            relay
                .browser(&host)
                .get(https_url(&host, CONNECT_PATH))
                .bearer_auth(token[TOKEN_FIELD].as_str().unwrap()),
        )
        .unwrap();
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
}

/// The mobile app sends its device token and the HTTPS origin of the
/// connect host it targets. Nothing stands in for an Origin it leaves out.
#[test_case(Some(OWN_ORIGIN), StatusCode::OK ; "its_targets_https_origin")]
#[test_case(None, StatusCode::FORBIDDEN ; "no_origin")]
fn device_token_changes_things_through_the_relay_only_with_its_targets_origin(
    origin: Option<&str>,
    expected: StatusCode,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let token = hub.device_token();
    let request = relay
        .browser(&host)
        .post(https_url(&host, TICKET_PATH))
        .bearer_auth(&token);
    let request = match origin {
        Some(origin) => request.header(ORIGIN, origin.replace(HOST_PLACEHOLDER, &host)),
        None => request,
    };

    let reply = relay.browse(request).unwrap();

    assert_eq!(reply.status, expected, "{}", reply.body);
    if origin.is_none() {
        assert_eq!(reply.body, FOREIGN_ORIGIN);
    }
}

#[test]
fn addresses_list_the_connect_host_while_it_is_on() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let token = hub.device_token();

    let reply = hub.send(Method::GET, ADDRESSES_PATH, |request| {
        request.bearer_auth(&token)
    });

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let listed: Addresses = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(
        listed.addresses,
        vec![Address {
            kind: AddressKind::Connect,
            url: https_url(&host, ""),
        }]
    );
    assert_eq!(listed.direct, []);
    assert_eq!(listed.direct_host, None);
}

#[test_case(LAN_HOST ; "a_lan_address")]
#[test_case(LOOPBACK_HOST ; "loopback")]
#[test_case(LOCALHOST ; "localhost")]
fn the_tunnel_answers_no_host_but_its_own(field: &str) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);

    let reply = relay
        .browse(
            relay
                .browser(&host)
                .get(https_url(&host, PAGE_PATH))
                .header(HOST, field),
        )
        .unwrap();

    assert_eq!(reply.status, StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(reply.body, UNKNOWN_HOST);
}

/// Past the limit even a good code is refused through the tunnel, and stays
/// unspent for a sign-in that reaches the server directly.
#[test]
fn sign_ins_through_the_relay_stop_at_the_limit_for_one_network() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let origin = OWN_ORIGIN.replace(HOST_PLACEHOLDER, &host);
    for _ in 0..PER_NETWORK {
        let reply = sign_in(&relay, &host, &origin, WRONG_CODE);
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
    }
    let code = hub.login_code();

    let refused = sign_in(&relay, &host, &origin, &code);

    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.body, TOO_MANY_SIGN_INS);
    assert_eq!(hub.redeem(&code).status, StatusCode::OK);
}

#[test_case(H2, Version::HTTP_2 ; "h2")]
#[test_case(HTTP_1_1, Version::HTTP_11 ; "http_1_1")]
fn the_tunnel_speaks_the_http_version_alpn_chose(alpn: &[u8], version: Version) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);

    let page = relay.runtime.block_on(async {
        let tls = TokioIo::new(relay.tls(&host, alpn, LOOPBACK).await.unwrap());
        if version == Version::HTTP_2 {
            let (mut sender, connection) =
                http2::handshake(TokioExecutor::new(), tls).await.unwrap();
            tokio::spawn(connection);
            sender.send_request(get(&host, PAGE_PATH)).await.unwrap()
        } else {
            let (mut sender, connection) = http1::handshake(tls).await.unwrap();
            tokio::spawn(connection);
            let request = Request::get(PAGE_PATH)
                .header(HOST, &host)
                .body(Body::empty())
                .unwrap();
            sender.send_request(request).await.unwrap()
        }
    });

    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(page.version(), version);
}

/// Every answer through the tunnel, a refusal included, tells browsers to send no referrer,
/// so a page never hands its secret address to a site it links to.
#[test_case(H2, None, StatusCode::OK ; "h2_page")]
#[test_case(H2, Some(LOCALHOST), StatusCode::MISDIRECTED_REQUEST ; "h2_refusal")]
#[test_case(HTTP_1_1, None, StatusCode::OK ; "http_1_1_page")]
#[test_case(HTTP_1_1, Some(LOCALHOST), StatusCode::MISDIRECTED_REQUEST ; "http_1_1_refusal")]
fn every_answer_through_the_tunnel_sends_no_referrer(
    alpn: &[u8],
    field: Option<&str>,
    expected: StatusCode,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);

    let answer = relay.runtime.block_on(async {
        let tls = TokioIo::new(relay.tls(&host, alpn, LOOPBACK).await.unwrap());
        let mut request = if alpn == H2 {
            get(&host, PAGE_PATH)
        } else {
            Request::get(PAGE_PATH)
                .header(HOST, &host)
                .body(Body::empty())
                .unwrap()
        };
        if let Some(field) = field {
            request
                .headers_mut()
                .insert(HOST, HeaderValue::from_str(field).unwrap());
        }
        if alpn == H2 {
            let (mut sender, connection) =
                http2::handshake(TokioExecutor::new(), tls).await.unwrap();
            tokio::spawn(connection);
            sender.send_request(request).await.unwrap()
        } else {
            let (mut sender, connection) = http1::handshake(tls).await.unwrap();
            tokio::spawn(connection);
            sender.send_request(request).await.unwrap()
        }
    });

    assert_eq!(answer.status(), expected);
    assert_eq!(answer.headers()[REFERRER_POLICY], NO_REFERRER);
}

/// A tab's pages, requests and socket share one HTTP/2 connection, which
/// takes one of the streams the relay allows the server.
#[test]
fn one_http2_connection_carries_requests_and_a_socket_as_one_relay_stream() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let token = hub.device_token();
    let mut browser = relay.http2(&host);
    for _ in 0..REQUESTS {
        let page = relay.exchange(&mut browser, get(&host, PAGE_PATH));
        assert_eq!(page.status(), StatusCode::OK);
    }
    let ticket = Request::post(https_url(&host, TICKET_PATH))
        .header(ORIGIN, OWN_ORIGIN.replace(HOST_PLACEHOLDER, &host))
        .header(AUTHORIZATION, format!("{BEARER}{token}"))
        .body(Body::empty())
        .unwrap();
    let ticket = relay.reply(relay.exchange(&mut browser, ticket));
    assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
    let ticket: Value = serde_json::from_str(&ticket.body).unwrap();
    let ticket = ticket[TICKET_FIELD].as_str().unwrap();

    let opened = relay.exchange(
        &mut browser,
        opening(
            &host,
            &own_acp_path(),
            ACP_PROTOCOL,
            ticket,
            WEBSOCKET_VERSION,
        ),
    );

    assert_eq!(opened.status(), StatusCode::OK);
    assert_eq!(opened.headers()[SEC_WEBSOCKET_PROTOCOL], ACP_PROTOCOL);
    relay.runtime.block_on(async {
        let upgraded = hyper::upgrade::on(opened).await.unwrap();
        let mut socket =
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Client, None).await;
        socket.send(Message::text(FRAME)).await.unwrap();
        for _ in 0..ECHOES {
            assert_eq!(socket.next().await.unwrap().unwrap(), Message::text(FRAME));
        }
    });
    assert_eq!(relay.relay.streams_open(), 1);
}

/// HTTP/2 names the host in `:authority` alone. A login with a wrong code
/// that passed the Host and Origin checks hears that the code is wrong.
#[test_case(None, None, StatusCode::UNAUTHORIZED ; "authority_alone")]
#[test_case(None, Some(LOCALHOST), StatusCode::MISDIRECTED_REQUEST ; "host_field_that_differs")]
#[test_case(Some(LOCALHOST), None, StatusCode::MISDIRECTED_REQUEST ; "unknown_authority")]
fn http2_requests_name_their_host_in_the_authority(
    authority: Option<&str>,
    field: Option<&str>,
    expected: StatusCode,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let mut browser = relay.http2(&host);
    let mut login = Request::post(https_url(authority.unwrap_or(&host), LOGIN_PATH))
        .header(ORIGIN, OWN_ORIGIN.replace(HOST_PLACEHOLDER, &host))
        .header(CONTENT_TYPE, JSON);
    if let Some(field) = field {
        login = login.header(HOST, field);
    }
    let login = login
        .body(Body::from(
            json!({ LOGIN_CODE_FIELD: WRONG_CODE }).to_string(),
        ))
        .unwrap();

    let reply = relay.reply(relay.exchange(&mut browser, login));

    assert_eq!(reply.status, expected, "{}", reply.body);
    if expected == StatusCode::MISDIRECTED_REQUEST {
        assert_eq!(reply.body, UNKNOWN_HOST);
    }
}

/// Every socket route takes an HTTP/2 opening through the same checks as
/// an HTTP/1.1 one: a ticket that is not fresh is refused once the opening
/// passed, and the link, which takes none, opens.
#[test_case(&own_acp_path(), ACP_PROTOCOL, StatusCode::UNAUTHORIZED ; "acp")]
#[test_case(LINK_SOCKET, NO_PROTOCOL, StatusCode::OK ; "link")]
#[test_case(TERMINAL_SOCKET, TERMINAL_PROTOCOL, StatusCode::UNAUTHORIZED ; "terminal")]
#[test_case(WORKBENCH_SOCKET, WORKBENCH_PROTOCOL, StatusCode::UNAUTHORIZED ; "workbench")]
#[test_case(VIEWER_SOCKET, VIEWER_PROTOCOL, StatusCode::UNAUTHORIZED ; "browser_viewer")]
#[test_case(DEVTOOLS_SOCKET, NO_PROTOCOL, StatusCode::UNAUTHORIZED ; "browser_devtools")]
fn every_socket_route_takes_an_http2_opening(path: &str, protocol: &str, expected: StatusCode) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let mut browser = relay.http2(&host);

    let reply = relay.exchange(
        &mut browser,
        opening(&host, path, protocol, WRONG_TICKET, WEBSOCKET_VERSION),
    );

    assert_eq!(reply.status(), expected);
}

/// A `CONNECT` without `:protocol` names an authority and no path, so no
/// route takes it.
#[test_case(None, WEBSOCKET_VERSION, UNROUTED_CONNECT ; "connect_without_a_protocol")]
#[test_case(Some(WEBSOCKET), OLDER_WEBSOCKET_VERSION, StatusCode::UPGRADE_REQUIRED ; "older_version")]
fn http2_openings_the_server_does_not_speak_are_refused(
    protocol: Option<&'static str>,
    version: &str,
    expected: StatusCode,
) {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);
    let mut browser = relay.http2(&host);
    let mut request = opening(&host, &own_acp_path(), ACP_PROTOCOL, WRONG_TICKET, version);
    if protocol.is_none() {
        request.extensions_mut().remove::<Protocol>();
    }

    let reply = relay.exchange(&mut browser, request);

    assert_eq!(reply.status(), expected);
}

/// The relay lets one client network hold its share of the server's
/// streams, and no more, so another network still gets through.
#[cfg(target_os = "linux")]
#[test]
fn one_network_at_its_stream_cap_leaves_room_for_another() {
    let relay = LocalRelay::start();
    let hub = TestServer::start_with_access(relay.access());
    let host = relay.certified(&hub);

    relay.runtime.block_on(async {
        let mut held = Vec::new();
        for _ in 0..Limits::default().streams_per_client {
            held.push(relay.tls(&host, HTTP_1_1, LOOPBACK).await.unwrap());
        }

        assert!(relay.tls(&host, HTTP_1_1, LOOPBACK).await.is_err());
        assert!(relay.tls(&host, HTTP_1_1, OTHER_NETWORK).await.is_ok());
    });
}
