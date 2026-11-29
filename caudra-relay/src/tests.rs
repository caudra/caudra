//! End-to-end tests against the in-process relay.

use std::{
    fmt::Debug,
    fs, future,
    io::{self, Write},
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{body::Bytes, http::Request};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use caudra_connect::{
    ConnectError, DeviceKey, RelayClient, RequestParts, Tunnel,
    api::{
        CertificateOrder, CertificateState, CertificateStatus, Device, ErrorBody, ErrorCode,
        LABEL_CHANGES_PER_DAY, PATH_DEVICES, PATH_HEALTH, RegisterRequest, RegistrationWork,
        certificate_path, device_path, label_path,
    },
    client::tunnel_request,
    label::{Label, LabelHash, wildcard},
    signing::MAX_FUTURE_SKEW_SECS,
    wire::{RefuseCode, StreamOpen, websocket_config},
};
use rcgen::{KeyPair, PublicKeyData};
use reqwest::{
    Method, StatusCode,
    header::{CONTENT_TYPE, HeaderMap, HeaderValue, LOCATION, STRICT_TRANSPORT_SECURITY},
};
use rustls::{
    NamedGroup, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, pem::PemObject},
};
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, split},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, client::TlsStream};
use tokio_tungstenite::{WebSocketStream, client_async_with_config};
use tracing_subscriber::{EnvFilter, fmt::MakeWriter};
use x509_parser::parse_x509_certificate;

use crate::{
    CaRevocation, DEFAULT_INACTIVE_AFTER, DeferredIssuer, Limits, Registry, RelayConfig,
    Revocation, RevokeError,
    authority::{Authority, AuthorityConfig, HEADER_CLIENT, PATH_SYNC, SyncAnswer, SyncRequest},
    certificates::key_and_csr,
    forward::{DeviceAuthority, IssuerLink, issuer_http},
    identity::Identity,
    issuer_server::{IssuerServer, IssuerStartError, RelayPins},
    metrics::Outcome,
    registry::{Changes, DeviceRecord, DeviceState, Work},
    relay::SyncError,
    relay::{APEX_HSTS, MAX_TUNNEL_HANDSHAKES_PER_ADDRESS},
    revoke,
    testing::{
        FakeDns, LocalIssuer, RegionalIssuer, SplitIssuer, TEST_DEVICE_ZONE, TEST_RELAY_HOST,
        TestRelay, Topology, local_relay,
    },
    throttle::ClientKey,
    tls::crypto_provider,
    unix_now,
};

mod abuse;
mod udp;

const PING: &[u8] = b"ping through the relay";
const UNKNOWN_HOST: &str = "example.com";
const OFFLINE_DEVICE: &str = "quiet-otter-zzzz.d.test";
const UNKNOWN_DEVICE: &str = "Vkdap1RjR0wChd9dvyvKtz";
const DB_FILE: &str = "relay.db";
/// More orders than the weekly quota allows, all refused while the CA is unreachable.
const REFUSED_ORDERS: usize = 2;
const STRANGER: &str = "stranger";
const JSON: &str = "application/json";
const CLIENT_IP: &str = "192.0.2.1";
const ZERO_PIN: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const NONCE: &str = "EREREREREREREREREREREQ";
/// Old enough that a run before a restart could have accepted it, young enough for the skew.
const BEFORE_RESTART: u64 = 2 * MAX_FUTURE_SKEW_SECS;
const APEX_HOST: &str = "caudra.test";
const APEX_REDIRECT: &str = "https://caudra.ai/landing?from=relay#intro";
const APEX_PATH: &str = "/anything/nested?query=value";
const EU: &str = "eu";
const US: &str = "us";
const UNKNOWN_DEVICE_ANSWER: (StatusCode, ErrorCode) =
    (StatusCode::NOT_FOUND, ErrorCode::UnknownDevice);
/// When a device that expires in a test was last seen.
const LONG_AGO: u64 = 0;
/// A daily quota per address that the first registration uses up.
const ONE_REGISTRATION: u32 = 1;
const CLIENT_CONNECTION_LOG: &str = "client connection";
const RELAY_LOGS: &str = "caudra_relay=trace";

struct Registered {
    key: Arc<DeviceKey>,
    client: RelayClient,
    device: Device,
    label: Label,
}

impl Registered {
    /// `<label>.<host>`, where clients reach the device.
    fn address(&self) -> String {
        self.label.address(&self.device.host)
    }
}

fn new_label_hash() -> LabelHash {
    Label::generate().unwrap().hash()
}

/// How an operator names the device to revoke.
#[derive(Debug)]
enum Target {
    Id,
    Name,
}

impl Target {
    fn of(&self, device: &Device) -> String {
        match self {
            Self::Id => device.id.clone(),
            Self::Name => device.name.clone(),
        }
    }
}

async fn register(relay: &TestRelay) -> Registered {
    let key = Arc::new(DeviceKey::generate().unwrap());
    let client = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::clone(&key),
    );
    let label = Label::generate().unwrap();
    let device = client.register(&label.hash()).await.unwrap();
    Registered {
        key,
        client,
        device,
        label,
    }
}

/// An order for `*.<host>`, the name a device certificate holds.
fn order_for(host: &str, replaces: Option<String>) -> (Vec<u8>, CertificateOrder) {
    let (key_pkcs8, csr) = key_and_csr(&wildcard(host)).unwrap();
    let order = CertificateOrder {
        csr: BASE64_URL_SAFE_NO_PAD.encode(csr),
        replaces,
    };
    (key_pkcs8, order)
}

/// Orders a certificate for the device's host and returns its TLS key and the issued status.
async fn issue(registered: &Registered, replaces: Option<String>) -> (Vec<u8>, CertificateStatus) {
    let (key_pkcs8, order) = order_for(&registered.device.host, replaces);
    let status = registered.client.order_certificate(&order).await.unwrap();
    assert_eq!(status.state, CertificateState::Issued, "{status:?}");
    (key_pkcs8, status)
}

fn api_error<T: Debug>(result: caudra_connect::Result<T>) -> (StatusCode, ErrorCode) {
    match result {
        Err(ConnectError::Api { status, code, .. }) => {
            (StatusCode::from_u16(status).unwrap(), code)
        }
        other => panic!("expected an API error, got {other:?}"),
    }
}

/// Serves the device side: TLS with the device's own key, echoing every byte back.
fn serve_device(
    mut tunnel: Tunnel,
    chain_pem: &str,
    key_pkcs8: Vec<u8>,
) -> (JoinHandle<()>, mpsc::UnboundedReceiver<StreamOpen>) {
    let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let config = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            chain,
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pkcs8)),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let (opens, opened) = mpsc::unbounded_channel();
    let serving = tokio::spawn(async move {
        while let Ok((open, stream)) = tunnel.accept().await {
            let _ = opens.send(open);
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(stream).await {
                    let (mut reader, mut writer) = split(tls);
                    let _ = tokio::io::copy(&mut reader, &mut writer).await;
                    let _ = writer.shutdown().await;
                }
            });
        }
    });
    (serving, opened)
}

async fn connect(relay: &TestRelay, sni: &str) -> io::Result<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(relay.addr()).await?;
    let name = ServerName::try_from(sni.to_owned()).map_err(io::Error::other)?;
    TlsConnector::from(relay.client_config())
        .connect(name, tcp)
        .await
}

async fn round_trip(stream: &mut TlsStream<TcpStream>) {
    stream.write_all(PING).await.unwrap();
    let mut echoed = vec![0; PING.len()];
    stream.read_exact(&mut echoed).await.unwrap();
    assert_eq!(echoed, PING);
}

/// A registered device with a certificate, serving TLS through its tunnel.
async fn online_device(
    relay: &TestRelay,
) -> (Registered, Vec<u8>, mpsc::UnboundedReceiver<StreamOpen>) {
    let registered = register(relay).await;
    let (key_pkcs8, status) = issue(&registered, None).await;
    let tunnel = relay.tunnel(&registered.key).await.unwrap();
    let (_, opened) = serve_device(tunnel, &status.chain_pem.unwrap(), key_pkcs8.clone());
    (registered, key_pkcs8, opened)
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn registering_twice_returns_the_same_device(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    assert_eq!(
        registered
            .client
            .register(&registered.label.hash())
            .await
            .unwrap(),
        registered.device
    );
    assert_eq!(registered.client.device().await.unwrap(), registered.device);
    let device = &registered.device;
    assert_eq!(device.id, registered.key.device_id());
    assert_eq!(device.host, format!("{}.{TEST_DEVICE_ZONE}", device.name));
    assert_eq!(device.name.split('-').count(), 3);
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn unsigned_and_foreign_requests_are_refused(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let url = relay
        .relay_url()
        .join(&device_path(&registered.device.id))
        .unwrap();
    let unsigned = relay.http_client().unwrap().get(url).send().await.unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
    let impostor = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::new(DeviceKey::generate().unwrap()),
    );
    assert_eq!(
        api_error(impostor.device().await),
        (StatusCode::NOT_FOUND, ErrorCode::UnknownDevice)
    );
}

async fn apex_relay() -> TestRelay {
    let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
    config
        .set_apex(Some(APEX_HOST), Some(APEX_REDIRECT))
        .unwrap();
    TestRelay::start_with_config(config).await.unwrap()
}

#[test_case(Method::GET ; "get")]
#[test_case(Method::HEAD ; "head")]
#[test_case(Method::POST ; "post")]
#[test_case(Method::OPTIONS ; "options")]
#[test_case(Method::DELETE ; "delete")]
#[tokio::test]
async fn apex_redirects_every_request(method: Method) {
    assert_apex_redirects(&apex_relay().await, method).await;
}

#[tokio::test]
async fn apex_redirects_while_the_relay_is_not_ready() {
    let relay = apex_relay().await;
    relay.set_ready(false);
    assert_apex_redirects(&relay, Method::GET).await;
}

async fn assert_apex_redirects(relay: &TestRelay, method: Method) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(relay.root_pem().as_bytes()).unwrap())
        .resolve(APEX_HOST, relay.addr())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let url = format!("https://{APEX_HOST}:{}{APEX_PATH}", relay.addr().port());
    let response = client.request(method, url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(response.headers()[LOCATION], APEX_REDIRECT);
    assert_eq!(response.headers()[STRICT_TRANSPORT_SECURITY], APEX_HSTS);
    assert!(response.bytes().await.unwrap().is_empty());
}

#[test_case(UNKNOWN_HOST, false ; "unknown_without_apex")]
#[test_case(UNKNOWN_HOST, true ; "unknown_with_apex")]
#[test_case(APEX_HOST, false ; "apex_not_configured")]
#[tokio::test]
async fn unconfigured_hosts_are_closed(host: &str, apex: bool) {
    let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
    if apex {
        config
            .set_apex(Some(APEX_HOST), Some(APEX_REDIRECT))
            .unwrap();
    }
    let relay = TestRelay::start_with_config(config).await.unwrap();
    assert!(connect(&relay, host).await.is_err());
}

#[tokio::test]
async fn health_needs_no_signature() {
    let relay = TestRelay::start().await.unwrap();
    let url = relay.relay_url().join(PATH_HEALTH).unwrap();
    let response = relay.http_client().unwrap().get(url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn registrations_per_address_are_capped(topology: Topology) {
    let limits = Limits {
        registrations_per_ip_per_day: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_in(topology, limits).await.unwrap();
    let first = register(&relay).await;
    assert_eq!(
        first.client.register(&first.label.hash()).await.unwrap(),
        first.device
    );
    let second = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::new(DeviceKey::generate().unwrap()),
    );
    let tracked = relay.authority().tracked_nonces();
    assert_eq!(
        api_error(second.register(&new_label_hash()).await),
        (StatusCode::TOO_MANY_REQUESTS, ErrorCode::RegistrationQuota)
    );
    assert_eq!(relay.authority().tracked_nonces(), tracked);
}

#[tokio::test]
async fn requests_over_the_address_rate_are_refused_before_their_signature() {
    let limits = Limits {
        api_requests_per_ip_per_minute: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let http = relay.http_client().unwrap();
    let device = relay
        .relay_url()
        .join(&device_path(UNKNOWN_DEVICE))
        .unwrap();
    let first = http.get(device.clone()).send().await.unwrap();
    assert_eq!(first.status(), StatusCode::NOT_FOUND);
    let throttled = http.get(device).send().await.unwrap();
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        throttled.json::<ErrorBody>().await.unwrap().code,
        ErrorCode::RateLimited
    );
    let health = relay.relay_url().join(PATH_HEALTH).unwrap();
    assert_eq!(
        http.get(health).send().await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn registration_attempts_per_address_are_throttled() {
    let limits = Limits {
        registration_attempts_per_ip_per_hour: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let registered = register(&relay).await;
    assert_eq!(
        api_error(registered.client.register(&registered.label.hash()).await),
        (StatusCode::TOO_MANY_REQUESTS, ErrorCode::RateLimited)
    );
    assert_eq!(registered.client.device().await.unwrap(), registered.device);
}

#[tokio::test]
async fn connections_beyond_the_address_cap_are_closed() {
    let limits = Limits {
        connections_per_ip: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let _held = connect(&relay, TEST_RELAY_HOST).await.unwrap();
    assert!(connect(&relay, TEST_RELAY_HOST).await.is_err());
}

#[tokio::test]
async fn a_relay_with_a_stored_certificate_serves_while_its_ca_is_unreachable() {
    let limits = Limits {
        orders_per_week: 1,
        new_certificates_per_week: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with_unreachable_ca(limits).await.unwrap();
    let registered = register(&relay).await;
    assert_eq!(registered.client.device().await.unwrap(), registered.device);
    for _ in 0..REFUSED_ORDERS {
        let (_, order) = order_for(&registered.device.host, None);
        assert_eq!(
            api_error(registered.client.order_certificate(&order).await),
            (StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Busy)
        );
    }

    relay.reach_ca();

    issue(&registered, None).await;
}

#[tokio::test]
async fn an_order_that_fails_before_the_ca_gives_its_quota_back() {
    let limits = Limits {
        orders_per_week: 1,
        new_certificates_per_week: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let registered = register(&relay).await;
    relay.issuer().fail_next_before_ordering();
    let (_, order) = order_for(&registered.device.host, None);
    let failed = registered.client.order_certificate(&order).await.unwrap();
    assert_eq!(failed.state, CertificateState::Failed);

    issue(&registered, None).await;
}

#[test_case(true, false ; "ari_reachable")]
#[test_case(false, true ; "ari_unreachable")]
#[tokio::test]
async fn a_renewal_follows_a_window_the_ca_moved_earlier(ari_reachable: bool, too_early: bool) {
    let relay = TestRelay::start().await.unwrap();
    let registered = register(&relay).await;
    let (_, first) = issue(&registered, None).await;
    relay.issuer().renew_at_once();
    if !ari_reachable {
        relay.issuer().take_renewal_info_down();
    }

    let (_, renewal) = order_for(&registered.device.host, first.cert_id);
    let renewed = registered.client.order_certificate(&renewal).await;

    match too_early {
        true => assert_eq!(
            api_error(renewed),
            (StatusCode::CONFLICT, ErrorCode::TooEarly)
        ),
        false => assert_eq!(renewed.unwrap().state, CertificateState::Issued),
    }
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_revoked_key_is_named_only_to_a_request_it_signed(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    registered.client.forget().await.unwrap();
    let unsigned = relay
        .http_client()
        .unwrap()
        .post(relay.relay_url().join(PATH_DEVICES).unwrap())
        .json(&RegisterRequest {
            public_key: registered.key.public_key(),
            work: None,
            label_hash: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        api_error(registered.client.register(&registered.label.hash()).await),
        (StatusCode::GONE, ErrorCode::Revoked)
    );
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_new_device_names_its_label_hash_and_a_known_one_keeps_it(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let key = Arc::new(DeviceKey::generate().unwrap());
    let client = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::clone(&key),
    );
    let unlabelled_work = serde_json::to_vec(&RegisterRequest {
        public_key: key.public_key(),
        work: Some(RegistrationWork {
            nonce: NONCE.into(),
            counter: 0,
        }),
        label_hash: None,
    })
    .unwrap();

    let (status, body) =
        signed_answer(&relay, &key, Method::POST, PATH_DEVICES, unlabelled_work).await;

    assert_eq!(
        (
            status,
            serde_json::from_slice::<ErrorBody>(&body).unwrap().code
        ),
        (StatusCode::BAD_REQUEST, ErrorCode::LabelRequired)
    );
    assert_eq!(
        api_error(client.known_device().await),
        (StatusCode::BAD_REQUEST, ErrorCode::WorkRequired)
    );
    assert_eq!(api_error(client.device().await), UNKNOWN_DEVICE_ANSWER);
    let registered = register(&relay).await;
    assert!(registered.device.label_set);
    let (status, _) = signed_answer(
        &relay,
        &registered.key,
        Method::POST,
        PATH_DEVICES,
        serde_json::to_vec(&RegisterRequest {
            public_key: registered.key.public_key(),
            work: None,
            label_hash: None,
        })
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stored = stored_device(&relay, &registered).await;
    assert_eq!(stored.label_hash, Some(registered.label.hash()));
}

async fn stored_device(relay: &TestRelay, registered: &Registered) -> DeviceRecord {
    relay
        .authority()
        .registry()
        .device(registered.device.id.clone())
        .await
        .unwrap()
        .unwrap()
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_new_label_keeps_the_tunnel_and_only_it_reaches_the_device(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let (registered, _, _opened) = online_device(&relay).await;
    let mut open = connect(&relay, &registered.address()).await.unwrap();
    let label = Label::generate().unwrap();

    registered.client.set_label(&label.hash()).await.unwrap();
    relay.sync_mirror().await.unwrap();

    assert_eq!(
        stored_device(&relay, &registered).await.label_hash,
        Some(label.hash())
    );
    match relay
        .mirror()
        .mirrored(registered.device.id.clone())
        .await
        .unwrap()
    {
        DeviceState::Bound(binding) => assert_eq!(binding.label_hash, Some(label.hash())),
        state => panic!("expected a bound device, got {state:?}"),
    }
    assert!(connect(&relay, &registered.address()).await.is_err());
    let mut stream = connect(&relay, &label.address(&registered.device.host))
        .await
        .unwrap();
    round_trip(&mut stream).await;
    round_trip(&mut open).await;
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn only_a_live_device_sets_its_label_and_only_signed(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let path = label_path(&registered.device.id);
    let body = serde_json::to_vec(&json!({ "label_hash": new_label_hash() })).unwrap();
    let unsigned = relay
        .http_client()
        .unwrap()
        .put(relay.relay_url().join(&path).unwrap())
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
    let stranger = DeviceKey::generate().unwrap();
    let (status, _) = signed_answer(&relay, &stranger, Method::PUT, &path, body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        stored_device(&relay, &registered).await.label_hash,
        Some(registered.label.hash())
    );

    registered.client.forget().await.unwrap();
    assert_eq!(
        api_error(registered.client.set_label(&new_label_hash()).await),
        (StatusCode::GONE, ErrorCode::Revoked)
    );
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_device_past_its_daily_label_changes_keeps_its_label(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let mut current = registered.label.hash();
    for _ in 0..LABEL_CHANGES_PER_DAY {
        current = new_label_hash();
        registered.client.set_label(&current).await.unwrap();
    }

    assert_eq!(
        api_error(registered.client.set_label(&new_label_hash()).await),
        (StatusCode::TOO_MANY_REQUESTS, ErrorCode::LabelChangeLimit)
    );
    registered.client.set_label(&current).await.unwrap();
    assert_eq!(
        stored_device(&relay, &registered).await.label_hash,
        Some(current)
    );
}

/// Names a certificate order may hold besides `*.<device host>`, each refused.
fn bare_name(host: &str) -> Vec<String> {
    vec![host.to_owned()]
}

fn wildcard_and_bare_name(host: &str) -> Vec<String> {
    vec![wildcard(host), host.to_owned()]
}

fn labelled_address(host: &str) -> Vec<String> {
    vec![Label::generate().unwrap().address(host)]
}

fn deeper_wildcard(host: &str) -> Vec<String> {
    vec![wildcard(&Label::generate().unwrap().address(host))]
}

#[test_case(bare_name ; "bare_name")]
#[test_case(wildcard_and_bare_name ; "wildcard_and_bare_name")]
#[test_case(labelled_address ; "labelled_address")]
#[test_case(deeper_wildcard ; "deeper_wildcard")]
#[tokio::test]
async fn a_csr_must_name_only_the_wildcard_below_the_device(names: fn(&str) -> Vec<String>) {
    let relay = TestRelay::start().await.unwrap();
    let registered = register(&relay).await;
    let key = KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(names(&registered.device.host)).unwrap();
    params.distinguished_name = rcgen::DistinguishedName::new();
    let order = CertificateOrder {
        csr: BASE64_URL_SAFE_NO_PAD.encode(params.serialize_request(&key).unwrap().der()),
        replaces: None,
    };
    assert_eq!(
        api_error(registered.client.order_certificate(&order).await),
        (StatusCode::BAD_REQUEST, ErrorCode::InvalidCsr)
    );
}

/// Collects what the relay logs, for a test that checks what never reaches a log.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn connection_logs_hold_no_label() {
    let logs = CapturedLogs::default();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new(RELAY_LOGS))
            .with_ansi(false)
            .with_writer(logs.clone())
            .finish(),
    );
    let relay = TestRelay::start().await.unwrap();
    let (registered, _, _opened) = online_device(&relay).await;
    let mut stream = connect(&relay, &registered.address()).await.unwrap();
    round_trip(&mut stream).await;
    drop(stream);
    let wrong = Label::generate().unwrap();
    assert!(
        connect(&relay, &wrong.address(&registered.device.host))
            .await
            .is_err()
    );
    relay.connections_ended(Outcome::Spliced, 1).await;
    relay.connections_ended(Outcome::WrongLabel, 1).await;

    let logged = logs.text();
    assert!(logged.contains(CLIENT_CONNECTION_LOG), "{logged}");
    for label in [&registered.label, &wrong] {
        assert!(!logged.contains(label.as_str()), "{logged}");
    }
}

/// Upgrades to a device tunnel and stops before answering the relay's challenge.
async fn upgrade(
    relay: &TestRelay,
) -> caudra_connect::Result<WebSocketStream<TlsStream<TcpStream>>> {
    let tls = connect(relay, TEST_RELAY_HOST).await?;
    let request = tunnel_request(relay.relay_url())?;
    let (socket, _) = client_async_with_config(request, tls, Some(websocket_config())).await?;
    Ok(socket)
}

#[tokio::test]
async fn tunnel_handshakes_per_address_are_capped() {
    let relay = TestRelay::start().await.unwrap();
    let mut held = Vec::new();
    for _ in 0..MAX_TUNNEL_HANDSHAKES_PER_ADDRESS {
        held.push(upgrade(&relay).await.unwrap());
    }
    assert_eq!(
        api_error(upgrade(&relay).await.map(drop)),
        (StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Busy)
    );
}

#[tokio::test]
async fn an_upgraded_tunnel_holds_its_connection_until_it_closes() {
    let limits = Limits {
        connections_per_ip: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let Registered { key, client, .. } = register(&relay).await;
    drop(client);
    relay.connections_closed().await;

    let tunnel = relay.tunnel(&key).await.unwrap();
    assert!(connect(&relay, TEST_RELAY_HOST).await.is_err());

    drop(tunnel);
    relay.connections_closed().await;
    connect(&relay, TEST_RELAY_HOST).await.unwrap();
}

#[tokio::test]
async fn health_reports_not_ready_until_the_relay_has_a_certificate() {
    let db = TempDir::new().unwrap();
    let registry = Registry::open(&db.path().join(DB_FILE)).unwrap();
    let config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
    let relay = local_relay(config, registry, Arc::new(DeferredIssuer::default()))
        .await
        .unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let health = format!("http://{}{PATH_HEALTH}", listener.local_addr().unwrap());
    tokio::spawn(axum::serve(listener, relay.metrics_router()).into_future());
    let response = reqwest::Client::new().get(health).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!*relay.listening().borrow());
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn csr_for_another_name_is_refused(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let (_, order) = order_for(OFFLINE_DEVICE, None);
    assert_eq!(
        api_error(registered.client.order_certificate(&order).await),
        (StatusCode::BAD_REQUEST, ErrorCode::InvalidCsr)
    );
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn reusing_a_certificate_key_is_refused(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let (key_pkcs8, order) = order_for(&registered.device.host, None);
    let issued = registered.client.order_certificate(&order).await.unwrap();
    let renewal = CertificateOrder {
        replaces: issued.cert_id,
        ..order
    };
    assert_eq!(
        api_error(registered.client.order_certificate(&renewal).await),
        (StatusCode::CONFLICT, ErrorCode::KeyReused)
    );
    let other = register(&relay).await;
    let key = KeyPair::try_from(key_pkcs8.as_slice()).unwrap();
    let mut params = rcgen::CertificateParams::new(vec![wildcard(&other.device.host)]).unwrap();
    params.distinguished_name = rcgen::DistinguishedName::new();
    let csr = params.serialize_request(&key).unwrap();
    let stolen = CertificateOrder {
        csr: BASE64_URL_SAFE_NO_PAD.encode(csr.der()),
        replaces: None,
    };
    assert_eq!(
        api_error(other.client.order_certificate(&stolen).await),
        (StatusCode::CONFLICT, ErrorCode::KeyReused)
    );
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn orders_issue_and_renew_only_the_current_certificate_in_its_window(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let early = register(&relay).await;
    let (_, not_due) = issue(&early, None).await;
    let (_, too_early) = order_for(&early.device.host, not_due.cert_id);
    assert_eq!(
        api_error(early.client.order_certificate(&too_early).await),
        (StatusCode::CONFLICT, ErrorCode::TooEarly)
    );

    relay.issuer().renew_at_once();
    let registered = register(&relay).await;
    let (_, first) = issue(&registered, None).await;
    let first_id = first.cert_id.clone().unwrap();
    let renewal = first.renewal.unwrap();
    assert!(renewal.start < renewal.end);
    assert_eq!(registered.client.certificate().await.unwrap(), first);
    assert!(relay.dns().records().is_empty());
    assert!(relay.dns().created() > 0);

    let other = register(&relay).await;
    let (_, foreign) = issue(&other, None).await;
    let (_, stolen_replaces) = order_for(&registered.device.host, foreign.cert_id);
    assert_eq!(
        api_error(registered.client.order_certificate(&stolen_replaces).await),
        (StatusCode::CONFLICT, ErrorCode::NotCurrent)
    );

    let (_, second) = issue(&registered, Some(first_id.clone())).await;
    assert_ne!(second.cert_id.as_ref(), Some(&first_id));
    let (_, stale) = order_for(&registered.device.host, Some(first_id));
    assert_eq!(
        api_error(registered.client.order_certificate(&stale).await),
        (StatusCode::CONFLICT, ErrorCode::NotCurrent)
    );
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn deleting_a_device_closes_its_tunnel_and_revokes_it(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let (_, status) = issue(&registered, None).await;
    let mut tunnel = relay.tunnel(&registered.key).await.unwrap();
    registered.client.forget().await.unwrap();
    assert!(tunnel.accept().await.is_err());
    match relay.tunnel(&registered.key).await {
        Err(ConnectError::Refused { code, .. }) => assert_eq!(code, RefuseCode::Revoked),
        Err(error) => panic!("expected a revoked refusal, got {error}"),
        Ok(_) => panic!("expected a revoked refusal, got a tunnel"),
    }
    relay.issuer().revoked_soon(&status.cert_id.unwrap()).await;
    assert_eq!(
        api_error(registered.client.device().await),
        (StatusCode::GONE, ErrorCode::Revoked)
    );
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn deleting_a_device_closes_its_tunnel_before_the_ca_answers(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let (_, status) = issue(&registered, None).await;
    let cert_id = status.cert_id.unwrap();
    let mut tunnel = relay.tunnel(&registered.key).await.unwrap();
    relay.issuer().revocations().hold();

    registered.client.forget().await.unwrap();
    assert!(tunnel.accept().await.is_err());
    relay.issuer().revocations().arrived().await;
    assert!(relay.issuer().revoked().is_empty());

    relay.issuer().revocations().release();
    relay.issuer().revoked_soon(&cert_id).await;
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn unknown_device_tunnel_is_refused(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let key = DeviceKey::generate().unwrap();
    match relay.tunnel(&key).await {
        Err(ConnectError::Refused { code, .. }) => assert_eq!(code, RefuseCode::UnknownDevice),
        Err(error) => panic!("expected an unknown device refusal, got {error}"),
        Ok(_) => panic!("expected an unknown device refusal, got a tunnel"),
    }
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn browser_tls_reaches_the_device_and_only_the_device_holds_the_key(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let (registered, key_pkcs8, mut opened) = online_device(&relay).await;
    let mut stream = connect(&relay, &registered.address()).await.unwrap();
    round_trip(&mut stream).await;

    let open = opened.recv().await.unwrap();
    assert_eq!(open.sni, registered.address());
    assert_eq!(open.client_addr, stream.get_ref().0.local_addr().unwrap());
    assert_eq!(
        stream
            .get_ref()
            .1
            .negotiated_key_exchange_group()
            .map(|group| group.name()),
        Some(NamedGroup::X25519MLKEM768)
    );

    let presented = &stream.get_ref().1.peer_certificates().unwrap()[0];
    let (_, certificate) = parse_x509_certificate(presented).unwrap();
    let device_key = KeyPair::try_from(key_pkcs8.as_slice()).unwrap();
    assert_eq!(
        certificate.public_key().raw,
        device_key.subject_public_key_info()
    );
    for entry in fs::read_dir(relay.db_dir()).unwrap() {
        let stored = fs::read(entry.unwrap().path()).unwrap();
        assert!(
            !stored
                .windows(key_pkcs8.len())
                .any(|window| window == key_pkcs8)
        );
    }
}

#[test_case(UNKNOWN_HOST, Topology::Local ; "unknown_host")]
#[test_case(OFFLINE_DEVICE, Topology::Local ; "offline_device")]
#[test_case(UNKNOWN_HOST, Topology::Split ; "unknown_host_split")]
#[tokio::test]
async fn connections_for_other_names_are_closed(sni: &str, topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    online_device(&relay).await;
    assert!(connect(&relay, sni).await.is_err());
}

#[test_case(Limits { streams_per_device: 1, ..Limits::default() } ; "per_device")]
#[test_case(Limits { streams_per_client: 1, ..Limits::default() } ; "per_client")]
#[tokio::test]
async fn streams_beyond_the_limit_are_closed(limits: Limits) {
    let relay = TestRelay::start_with(limits).await.unwrap();
    let (registered, _, _opened) = online_device(&relay).await;
    let mut held = connect(&relay, &registered.address()).await.unwrap();
    round_trip(&mut held).await;
    assert!(connect(&relay, &registered.address()).await.is_err());
    round_trip(&mut held).await;
}

#[tokio::test]
async fn shutdown_stops_accepting_and_drains_open_streams() {
    let mut relay = TestRelay::start().await.unwrap();
    let (registered, _, _opened) = online_device(&relay).await;
    let mut stream = connect(&relay, &registered.address()).await.unwrap();
    round_trip(&mut stream).await;
    let addr = relay.addr();

    relay.shutdown().await;
    assert!(TcpStream::connect(addr).await.is_err());
    round_trip(&mut stream).await;

    stream.shutdown().await.unwrap();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).await.unwrap();
    relay.finished().await;
}

/// Who dials a split issuer.
#[derive(Debug, Clone, Copy)]
enum Caller {
    Relay,
    Stranger,
}

/// Headers `key` signs for `body` at `path`, plus what the relay adds when it forwards them.
fn forwarded_headers(key: &DeviceKey, method: &Method, path: &str, body: &[u8]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    RequestParts {
        method: method.as_str(),
        path_and_query: path,
        body,
    }
    .sign(key)
    .unwrap()
    .apply(&mut headers)
    .unwrap();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(JSON));
    headers.insert(HEADER_CLIENT, HeaderValue::from_static(CLIENT_IP));
    headers
}

async fn error_code(response: reqwest::Response) -> (StatusCode, ErrorCode) {
    let status = response.status();
    (status, response.json::<ErrorBody>().await.unwrap().code)
}

/// A sync from the first cursor that reports `seen` online.
fn sync_body(seen: Vec<String>) -> Vec<u8> {
    serde_json::to_vec(&SyncRequest {
        seen,
        since: 0,
        capped: Vec::new(),
        flagged: Vec::new(),
    })
    .unwrap()
}

#[test_case(Caller::Relay, true, true ; "pinned_both_ways")]
#[test_case(Caller::Stranger, true, false ; "unpinned_relay")]
#[test_case(Caller::Relay, false, false ; "unpinned_issuer")]
#[tokio::test]
async fn the_issuer_and_the_relay_admit_only_the_peer_they_pin(
    caller: Caller,
    trusts_issuer: bool,
    admitted: bool,
) {
    let relay = TestRelay::start_in(Topology::Split, Limits::default())
        .await
        .unwrap();
    let split = relay.split().unwrap();
    let (stranger, _) = Identity::generate(STRANGER).unwrap();
    let identity = match caller {
        Caller::Relay => split.relay_identity(),
        Caller::Stranger => &stranger,
    };
    let trusted = match trusts_issuer {
        true => split.issuer_identity.pin(),
        false => stranger.pin(),
    };
    let answer = issuer_http(identity, trusted)
        .unwrap()
        .post(split.url().join(PATH_SYNC).unwrap())
        .header(CONTENT_TYPE, JSON)
        .body(sync_body(Vec::new()))
        .send()
        .await;
    assert_eq!(
        answer.map(|answer| answer.status()).ok(),
        admitted.then_some(StatusCode::OK)
    );
}

#[tokio::test]
async fn the_issuer_answers_a_sync_from_a_relay_that_predates_flags() {
    let relay = TestRelay::start_in(Topology::Split, Limits::default())
        .await
        .unwrap();
    let split = relay.split().unwrap();
    let answer = issuer_http(split.relay_identity(), split.issuer_identity.pin())
        .unwrap()
        .post(split.url().join(PATH_SYNC).unwrap())
        .json(&json!({ "seen": [], "since": 0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    assert!(
        answer
            .json::<SyncAnswer>()
            .await
            .unwrap()
            .flags_recorded
            .is_empty()
    );
}

#[tokio::test]
async fn an_issuer_with_an_all_zero_pin_starts_and_admits_no_relay() {
    let db = TempDir::new().unwrap();
    let registry = Registry::open(&db.path().join(DB_FILE)).unwrap();
    let config = AuthorityConfig::new(
        TEST_DEVICE_ZONE.to_owned(),
        &Limits::default(),
        DEFAULT_INACTIVE_AFTER,
    );
    let issuer = Arc::new(LocalIssuer::new(Arc::new(FakeDns::default())).unwrap());
    let authority = Authority::start(config, registry, issuer).await.unwrap();
    let (issuer_identity, _) = Identity::generate(STRANGER).unwrap();
    let (relay_identity, _) = Identity::generate(STRANGER).unwrap();
    let server = IssuerServer::new(
        authority,
        &issuer_identity,
        ZERO_PIN.parse().unwrap(),
        Duration::ZERO,
    )
    .await
    .unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("https://{}{PATH_SYNC}", listener.local_addr().unwrap());
    tokio::spawn(server.serve(listener, future::pending()));

    let answer = issuer_http(&relay_identity, issuer_identity.pin())
        .unwrap()
        .post(url)
        .header(CONTENT_TYPE, JSON)
        .body(sync_body(Vec::new()))
        .send()
        .await;

    assert!(answer.is_err());
}

#[tokio::test]
async fn a_relay_with_an_all_zero_issuer_pin_starts_and_answers_busy() {
    let relay = TestRelay::start_split_trusting(ZERO_PIN.parse().unwrap())
        .await
        .unwrap();
    let client = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::new(DeviceKey::generate().unwrap()),
    );
    assert_eq!(
        api_error(client.register(&new_label_hash()).await),
        (StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Busy)
    );
}

#[tokio::test]
async fn a_relay_can_neither_forge_nor_replay_a_device_request() {
    let relay = TestRelay::start_in(Topology::Split, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let path = certificate_path(&registered.device.id);
    let (_, signed) = order_for(&registered.device.host, None);
    let (_, swapped) = order_for(&registered.device.host, None);
    let signed = serde_json::to_vec(&signed).unwrap();
    let swapped = serde_json::to_vec(&swapped).unwrap();
    let split = relay.split().unwrap();
    let as_relay = issuer_http(split.relay_identity(), split.issuer_identity.pin()).unwrap();
    let url = split.url().join(&path).unwrap();
    let send = |headers: HeaderMap, body: Vec<u8>| {
        as_relay
            .post(url.clone())
            .headers(headers)
            .body(body)
            .send()
    };

    let forged = forwarded_headers(&registered.key, &Method::POST, &path, &signed);
    assert_eq!(
        error_code(send(forged, swapped).await.unwrap()).await,
        (StatusCode::UNAUTHORIZED, ErrorCode::Unauthorized)
    );
    let genuine = forwarded_headers(&registered.key, &Method::POST, &path, &signed);
    let issued = send(genuine.clone(), signed.clone()).await.unwrap();
    assert!(issued.status().is_success(), "{}", issued.status());
    assert_eq!(
        error_code(send(genuine, signed).await.unwrap()).await,
        (StatusCode::UNAUTHORIZED, ErrorCode::Unauthorized)
    );
}

#[tokio::test]
async fn a_name_is_never_bound_to_another_key() {
    let relay = TestRelay::start_in(Topology::Split, Limits::default())
        .await
        .unwrap();
    let owner = register(&relay).await;
    issue(&owner, None).await;
    owner.client.forget().await.unwrap();
    assert_eq!(
        api_error(owner.client.register(&owner.label.hash()).await),
        (StatusCode::GONE, ErrorCode::Revoked)
    );

    let intruder = register(&relay).await;
    assert_ne!(intruder.device.name, owner.device.name);
    let (_, order) = order_for(&owner.device.host, None);
    assert_eq!(
        api_error(intruder.client.order_certificate(&order).await),
        (StatusCode::BAD_REQUEST, ErrorCode::InvalidCsr)
    );
    let impersonated = relay
        .http_client()
        .unwrap()
        .post(
            relay
                .relay_url()
                .join(&certificate_path(&owner.device.id))
                .unwrap(),
        )
        .headers(forwarded_headers(
            &intruder.key,
            &Method::POST,
            &certificate_path(&owner.device.id),
            &serde_json::to_vec(&order).unwrap(),
        ))
        .body(serde_json::to_vec(&order).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(
        error_code(impersonated).await,
        (StatusCode::UNAUTHORIZED, ErrorCode::Unauthorized)
    );
}

#[tokio::test]
async fn an_unreachable_issuer_answers_busy_and_spends_no_quota() {
    let limits = Limits {
        registrations_per_ip_per_day: 1,
        orders_per_week: 1,
        new_certificates_per_week: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_in(Topology::Split, limits).await.unwrap();
    let key = Arc::new(DeviceKey::generate().unwrap());
    let client = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::clone(&key),
    );
    relay.split().unwrap().stop().await;
    assert_eq!(
        api_error(client.register(&new_label_hash()).await),
        (StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Busy)
    );
    relay.split().unwrap().restart().await.unwrap();
    let label = Label::generate().unwrap();
    let device = client.register(&label.hash()).await.unwrap();
    let registered = Registered {
        key,
        client,
        device,
        label,
    };

    relay.split().unwrap().stop().await;
    let (_, order) = order_for(&registered.device.host, None);
    assert_eq!(
        api_error(registered.client.order_certificate(&order).await),
        (StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Busy)
    );
    relay.split().unwrap().restart().await.unwrap();
    issue(&registered, None).await;
}

#[tokio::test]
async fn a_replaced_relay_mirrors_its_devices_from_the_issuer() {
    let relay = TestRelay::start_in(Topology::Split, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let (key_pkcs8, status) = issue(&registered, None).await;
    let forgotten = register(&relay).await;
    forgotten.client.forget().await.unwrap();

    let relay = relay.replace().await.unwrap();
    relay.mirrored(1).await;

    let tunnel = relay.tunnel(&registered.key).await.unwrap();
    let (_serving, _opened) = serve_device(tunnel, &status.chain_pem.unwrap(), key_pkcs8);
    let mut stream = connect(&relay, &registered.address()).await.unwrap();
    round_trip(&mut stream).await;
    match relay.tunnel(&forgotten.key).await {
        Err(ConnectError::Refused { code, .. }) => assert_eq!(code, RefuseCode::Revoked),
        Err(error) => panic!("expected a revoked refusal, got {error}"),
        Ok(_) => panic!("expected a revoked refusal, got a tunnel"),
    }
}

#[test_case(Topology::Local, Target::Name ; "local_by_name")]
#[test_case(Topology::Split, Target::Name ; "split_by_name")]
#[test_case(Topology::Split, Target::Id ; "split_by_id")]
#[tokio::test]
async fn a_revoked_certificate_is_reported_and_only_a_fresh_order_replaces_it(
    topology: Topology,
    target: Target,
) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registry = relay.authority().registry();
    let registered = register(&relay).await;
    let target = target.of(&registered.device);
    assert!(matches!(
        revoke(
            registry,
            relay.issuer(),
            UNKNOWN_DEVICE.to_owned(),
            Revocation::Certificate
        )
        .await,
        Err(RevokeError::UnknownDevice(_))
    ));
    assert!(matches!(
        revoke(
            registry,
            relay.issuer(),
            target.clone(),
            Revocation::Certificate
        )
        .await,
        Err(RevokeError::NoCertificate(_))
    ));
    let (_, first) = issue(&registered, None).await;
    let first_id = first.cert_id.unwrap();
    relay.issuer().renew_at_once();

    let revoked = revoke(registry, relay.issuer(), target, Revocation::Certificate)
        .await
        .unwrap();

    assert_eq!(revoked.device.id, registered.device.id);
    assert!(revoked.marked);
    assert_eq!(confirmed(&revoked.answers), vec![first_id.clone()]);
    assert_eq!(relay.issuer().revoked(), vec![first_id.clone()]);
    assert_eq!(
        registered.client.certificate().await.unwrap().state,
        CertificateState::Revoked
    );
    let (_, renewal) = order_for(&registered.device.host, Some(first_id));
    assert_eq!(
        api_error(registered.client.order_certificate(&renewal).await),
        (StatusCode::CONFLICT, ErrorCode::CertificateRevoked)
    );
    issue(&registered, None).await;
}

/// The cert ids of the revocations the CA confirmed.
fn confirmed(answers: &[CaRevocation]) -> Vec<String> {
    answers
        .iter()
        .filter(|answer| answer.outcome.is_ok())
        .map(|answer| answer.cert_id.clone())
        .collect()
}

#[tokio::test]
async fn a_retry_finishes_the_revocation_the_ca_refused_and_selects_no_new_certificate() {
    let relay = TestRelay::start_in(Topology::Split, Limits::default())
        .await
        .unwrap();
    let registry = relay.authority().registry();
    let registered = register(&relay).await;
    let name = registered.device.name.clone();
    let (_, first) = issue(&registered, None).await;
    let first_id = first.cert_id.unwrap();
    relay.issuer().take_revocations_down(true);

    let refused = revoke(
        registry,
        relay.issuer(),
        name.clone(),
        Revocation::Certificate,
    )
    .await
    .unwrap();

    assert!(refused.marked);
    assert_eq!(refused.answers.len(), 1);
    assert_eq!(refused.answers[0].cert_id, first_id);
    assert!(refused.answers[0].outcome.is_err());
    let (_, second) = issue(&registered, None).await;
    relay.issuer().take_revocations_down(false);

    let retried = revoke(registry, relay.issuer(), name, Revocation::Certificate)
        .await
        .unwrap();

    assert!(!retried.marked);
    assert_eq!(confirmed(&retried.answers), vec![first_id.clone()]);
    assert_eq!(relay.issuer().revoked(), vec![first_id]);
    let current = registered.client.certificate().await.unwrap();
    assert_eq!(current.state, CertificateState::Issued);
    assert_eq!(current.cert_id, second.cert_id);
}

#[tokio::test]
async fn a_device_an_operator_revokes_loses_its_tunnel_at_the_next_sync() {
    let relay = TestRelay::start_in(Topology::Split, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let (_, issued) = issue(&registered, None).await;
    let mut tunnel = relay.tunnel(&registered.key).await.unwrap();

    let revoked = revoke(
        relay.authority().registry(),
        relay.issuer(),
        registered.device.name.clone(),
        Revocation::Device,
    )
    .await
    .unwrap();

    assert_eq!(confirmed(&revoked.answers), vec![issued.cert_id.unwrap()]);
    assert_eq!(relay.tunnels_kicked(), 0);
    relay.sync_mirror().await.unwrap();
    assert!(tunnel.accept().await.is_err());
    assert_eq!(relay.tunnels_kicked(), 1);
    assert_eq!(
        api_error(registered.client.device().await),
        (StatusCode::GONE, ErrorCode::Revoked)
    );
    match relay.tunnel(&registered.key).await {
        Err(ConnectError::Refused { code, .. }) => assert_eq!(code, RefuseCode::Revoked),
        Err(error) => panic!("expected a revoked refusal, got {error}"),
        Ok(_) => panic!("expected a revoked refusal, got a tunnel"),
    }
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_certificate_issued_after_its_device_was_revoked_is_revoked_with_the_ca(
    topology: Topology,
) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registry = relay.authority().registry();
    let registered = register(&relay).await;
    let (_, order) = order_for(&registered.device.host, None);
    let orders = relay.issuer().orders();
    orders.hold();

    let ordering = registered.client.order_certificate(&order);
    let revoking = async {
        orders.arrived().await;
        revoke(
            registry,
            relay.issuer(),
            registered.device.id.clone(),
            Revocation::Device,
        )
        .await
        .unwrap();
        orders.release();
    };
    let (_, ()) = tokio::join!(ordering, revoking);

    let status = registry
        .certificate(registered.device.id.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.state, CertificateState::Revoked);
    relay.issuer().revoked_soon(&status.cert_id.unwrap()).await;
}

#[tokio::test]
async fn a_restarted_issuer_refuses_requests_signed_before_it_started() {
    let relay = TestRelay::start_in(Topology::Split, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let path = device_path(&registered.device.id);
    let restarted = Authority::start(
        AuthorityConfig::new(
            TEST_DEVICE_ZONE.to_owned(),
            &Limits::default(),
            DEFAULT_INACTIVE_AFTER,
        ),
        relay.authority().registry().clone(),
        Arc::new(DeferredIssuer::default()),
    )
    .await
    .unwrap();
    let link = IssuerLink::from(DeviceAuthority::Local(restarted));
    let signed = |timestamp: u64| {
        let mut request = Request::new(Bytes::new());
        *request.uri_mut() = path.parse().unwrap();
        RequestParts {
            method: Method::GET.as_str(),
            path_and_query: &path,
            body: b"",
        }
        .sign_at(&registered.key, timestamp, NONCE)
        .apply(request.headers_mut())
        .unwrap();
        request
    };

    let replayed = link
        .send(signed(unix_now() - BEFORE_RESTART))
        .await
        .unwrap();
    let fresh = link.send(signed(unix_now())).await.unwrap();

    assert_eq!(replayed.status, StatusCode::UNAUTHORIZED);
    assert_eq!(fresh.status, StatusCode::OK);
}

/// Asks `split` for every device, as the relay of `location` with `seen` online.
async fn sync_as(split: &SplitIssuer, location: &str, seen: Vec<String>) -> reqwest::Response {
    issuer_http(
        split.identity_of(location).unwrap(),
        split.issuer_identity.pin(),
    )
    .unwrap()
    .post(split.url().join(PATH_SYNC).unwrap())
    .header(CONTENT_TYPE, JSON)
    .body(sync_body(seen))
    .send()
    .await
    .unwrap()
}

/// The same device key, asking `relay` instead of the relay that registered it.
fn client_at(relay: &TestRelay, registered: &Registered) -> RelayClient {
    RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::clone(&registered.key),
    )
}

#[tokio::test]
async fn a_device_lives_only_in_the_location_whose_relay_registered_it() {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let america = regions.relay(US).await.unwrap();

    let (registered, _, _) = online_device(&europe).await;
    let host = &registered.device.host;
    assert_eq!(
        *host,
        format!("{}.{EU}.{TEST_DEVICE_ZONE}", registered.device.name)
    );
    let address = registered.address();
    round_trip(&mut connect(&europe, &address).await.unwrap()).await;

    america.sync_mirror().await.unwrap();
    assert_eq!(
        america
            .mirror()
            .mirrored(registered.device.id.clone())
            .await
            .unwrap(),
        DeviceState::Unknown
    );
    assert!(connect(&america, &address).await.is_err());
    let elsewhere = client_at(&america, &registered);
    let (_, order) = order_for(host, None);
    assert_eq!(api_error(elsewhere.device().await), UNKNOWN_DEVICE_ANSWER);
    assert_eq!(
        api_error(elsewhere.order_certificate(&order).await),
        UNKNOWN_DEVICE_ANSWER
    );
    assert_eq!(
        api_error(elsewhere.certificate().await),
        UNKNOWN_DEVICE_ANSWER
    );
    assert_eq!(api_error(elsewhere.forget().await), UNKNOWN_DEVICE_ANSWER);
    assert_eq!(
        api_error(elsewhere.register(&new_label_hash()).await),
        UNKNOWN_DEVICE_ANSWER
    );
    match america.tunnel(&registered.key).await {
        Err(ConnectError::Refused { code, .. }) => assert_eq!(code, RefuseCode::UnknownDevice),
        Err(error) => panic!("expected an unknown device refusal, got {error}"),
        Ok(_) => panic!("expected an unknown device refusal, got a tunnel"),
    }
    assert_eq!(registered.client.device().await.unwrap(), registered.device);
}

#[test_case(EU, true ; "the_registering_location")]
#[test_case(US, false ; "another_location")]
#[tokio::test]
async fn the_issuer_answers_a_relays_sync_for_the_location_its_pin_names(
    location: &str,
    listed: bool,
) {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let registered = register(&europe).await;

    let answer: Changes = sync_as(regions.split(), location, Vec::new())
        .await
        .json()
        .await
        .unwrap();

    assert_eq!(answer.location, location);
    let ids: Vec<String> = answer.changes.into_iter().map(|change| change.id).collect();
    assert_eq!(ids.contains(&registered.device.id), listed);
}

#[tokio::test]
async fn a_relay_pinned_for_another_location_mirrors_nothing() {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let america = regions.relay(US).await.unwrap();
    let registered = register(&america).await;
    let misplaced = regions.relay_for(US, EU).await.unwrap();

    assert!(matches!(
        misplaced.sync_mirror().await,
        Err(SyncError::Location { location, .. }) if location == US
    ));
    assert_eq!(
        misplaced
            .mirror()
            .mirrored(registered.device.id)
            .await
            .unwrap(),
        DeviceState::Unknown
    );
}

/// Retires the device of `location`, as its authority does once it goes unseen for too long.
async fn expire(registry: &Registry, device: &Device, location: &str) {
    registry
        .touch(vec![device.id.clone()], location.into(), LONG_AGO)
        .await
        .unwrap();
    let now = unix_now();
    let retired = registry.expire(now, now).await.unwrap();
    assert!(retired.contains(&device.name));
}

#[test_case(true ; "after_its_certificate_was_issued")]
#[test_case(false ; "while_its_order_is_outstanding")]
#[tokio::test]
async fn an_expired_key_cannot_move_to_another_location(completed: bool) {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let america = regions.relay(US).await.unwrap();
    let registered = register(&europe).await;
    match completed {
        true => {
            issue(&registered, None).await;
        }
        false => {
            let orders = europe.issuer().orders();
            orders.hold();
            let client = client_at(&europe, &registered);
            let host = registered.device.host.clone();
            tokio::spawn(async move {
                let (_, order) = order_for(&host, None);
                client.order_certificate(&order).await
            });
            orders.arrived().await;
        }
    }
    let registry = europe.authority().registry();

    expire(registry, &registered.device, EU).await;

    let elsewhere = client_at(&america, &registered);
    let (_, order) = order_for(&registered.device.host, None);
    assert_eq!(
        api_error(elsewhere.register(&new_label_hash()).await),
        UNKNOWN_DEVICE_ANSWER
    );
    assert_eq!(
        api_error(elsewhere.certificate().await),
        UNKNOWN_DEVICE_ANSWER
    );
    assert_eq!(
        api_error(elsewhere.order_certificate(&order).await),
        UNKNOWN_DEVICE_ANSWER
    );
    assert_eq!(
        registry.device(registered.device.id.clone()).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_relay_mirrors_the_expiry_of_its_device_whatever_another_location_tries() {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let america = regions.relay(US).await.unwrap();
    let registered = register(&europe).await;
    europe.sync_mirror().await.unwrap();
    let mirrored = || europe.mirror().mirrored(registered.device.id.clone());
    assert!(matches!(mirrored().await.unwrap(), DeviceState::Bound(_)));

    expire(europe.authority().registry(), &registered.device, EU).await;
    assert_eq!(
        api_error(
            client_at(&america, &registered)
                .register(&new_label_hash())
                .await
        ),
        UNKNOWN_DEVICE_ANSWER
    );
    europe.sync_mirror().await.unwrap();

    assert_eq!(mirrored().await.unwrap(), DeviceState::Unknown);
}

/// The status and body of a request `signer` signs, through `relay`.
async fn signed_answer(
    relay: &TestRelay,
    signer: &DeviceKey,
    method: Method,
    path: &str,
    body: Vec<u8>,
) -> (StatusCode, Bytes) {
    let answer = relay
        .http_client()
        .unwrap()
        .request(method.clone(), relay.relay_url().join(path).unwrap())
        .headers(forwarded_headers(signer, &method, path, &body))
        .body(body)
        .send()
        .await
        .unwrap();
    (answer.status(), answer.bytes().await.unwrap())
}

/// The status and body of registering `key` through `relay`, signed by `signer`.
async fn registration_answer(
    relay: &TestRelay,
    key: &DeviceKey,
    signer: &DeviceKey,
) -> (StatusCode, Bytes) {
    let body = serde_json::to_vec(&RegisterRequest {
        public_key: key.public_key(),
        work: None,
        label_hash: Some(new_label_hash()),
    })
    .unwrap();
    signed_answer(relay, signer, Method::POST, PATH_DEVICES, body).await
}

/// How a registration for a key is tried.
#[derive(Debug, Clone, Copy)]
enum Attempt {
    /// Once the address registered as many devices today as it may.
    OverQuota,
    /// Signed by another key.
    BadSignature,
    /// Signed by the key.
    Signed,
}

#[test_case(Attempt::OverQuota, StatusCode::TOO_MANY_REQUESTS ; "over_quota")]
#[test_case(Attempt::BadSignature, StatusCode::UNAUTHORIZED ; "bad_signature")]
#[test_case(Attempt::Signed, StatusCode::NOT_FOUND ; "signed")]
#[tokio::test]
async fn a_key_of_another_location_answers_as_one_that_does_not_exist(
    attempt: Attempt,
    status: StatusCode,
) {
    let limits = match attempt {
        Attempt::OverQuota => Limits {
            registrations_per_ip_per_day: ONE_REGISTRATION,
            ..Limits::default()
        },
        Attempt::BadSignature | Attempt::Signed => Limits::default(),
    };
    let regions = RegionalIssuer::start_with(&[EU, US], limits).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let america = regions.relay(US).await.unwrap();
    let foreign = register(&europe).await;
    let absent = DeviceKey::generate().unwrap();
    let stranger = DeviceKey::generate().unwrap();

    let (foreign_answer, absent_answer) = match attempt {
        Attempt::OverQuota => (
            registration_answer(&america, &foreign.key, &foreign.key).await,
            registration_answer(&america, &absent, &absent).await,
        ),
        Attempt::BadSignature => (
            registration_answer(&america, &foreign.key, &stranger).await,
            registration_answer(&america, &absent, &stranger).await,
        ),
        Attempt::Signed => (
            registration_answer(&america, &foreign.key, &foreign.key).await,
            signed_answer(
                &america,
                &absent,
                Method::GET,
                &device_path(&absent.device_id()),
                Vec::new(),
            )
            .await,
        ),
    };

    assert_eq!(foreign_answer.0, status);
    assert_eq!(foreign_answer, absent_answer);
}

async fn assert_unknown_and_refused(relay: &TestRelay, registered: &Registered) {
    assert_eq!(
        relay
            .mirror()
            .mirrored(registered.device.id.clone())
            .await
            .unwrap(),
        DeviceState::Unknown
    );
    match relay.tunnel(&registered.key).await {
        Err(ConnectError::Refused { code, .. }) => assert_eq!(code, RefuseCode::UnknownDevice),
        Err(error) => panic!("expected an unknown device refusal, got {error}"),
        Ok(_) => panic!("expected an unknown device refusal, got a tunnel"),
    }
    assert!(connect(relay, &registered.address()).await.is_err());
}

#[tokio::test]
async fn a_relay_pinned_for_another_location_closes_the_tunnels_it_admitted_before_its_sync() {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let (registered, key_pkcs8, _) = online_device(&europe).await;
    let chain = registered.client.certificate().await.unwrap().chain_pem;
    regions.split().stop().await;
    let misplaced = europe.reconfigure(US, EU).await.unwrap();
    let tunnel = misplaced.tunnel(&registered.key).await.unwrap();
    let (serving, _) = serve_device(tunnel, &chain.unwrap(), key_pkcs8);
    regions.split().restart().await.unwrap();

    assert!(matches!(
        misplaced.sync_mirror().await,
        Err(SyncError::Location { .. })
    ));

    serving.await.unwrap();
    assert_unknown_and_refused(&misplaced, &registered).await;
}

#[test_case(EU, US ; "zone_changed")]
#[test_case(US, US ; "pin_and_zone_changed")]
#[tokio::test]
async fn a_relay_restarted_for_another_zone_forgets_its_mirror_before_it_syncs(
    location: &str,
    zone_location: &str,
) {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let (registered, _, _) = online_device(&europe).await;
    regions.split().stop().await;

    let moved = europe.reconfigure(location, zone_location).await.unwrap();

    assert_unknown_and_refused(&moved, &registered).await;
}

#[tokio::test]
async fn a_relay_answered_for_another_location_syncs_only_in_the_background() {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let misplaced = regions.relay_for(US, EU).await.unwrap();
    misplaced.zone_mismatched().await;
    let mismatches = misplaced.mirror_zone_mismatches();

    register(&misplaced).await;

    assert_eq!(misplaced.mirror_zone_mismatches(), mismatches);
}

/// Whether a relay's pin is set at the issuer, or a placeholder of zeros.
#[derive(Debug, Clone, Copy)]
enum Pin {
    Set,
    Unset,
}

#[test_case(&[(EU, Pin::Set)], &[(US, 2)] ; "a_location_without_a_relay")]
#[test_case(&[(EU, Pin::Set), (US, Pin::Unset)], &[(US, 2)] ; "a_location_with_an_unset_pin")]
#[test_case(&[(EU, Pin::Set), (US, Pin::Set)], &[] ; "a_relay_for_every_location")]
#[tokio::test]
async fn an_issuer_starts_only_with_a_relay_for_every_location_its_devices_live_in(
    pinned: &[(&str, Pin)],
    stranded: &[(&str, u64)],
) {
    let db = TempDir::new().unwrap();
    let registry = Registry::open(&db.path().join(DB_FILE)).unwrap();
    let config = AuthorityConfig::new(
        TEST_DEVICE_ZONE.to_owned(),
        &Limits::default(),
        DEFAULT_INACTIVE_AFTER,
    );
    let register_in = |location: &str| {
        registry.register(
            DeviceKey::generate().unwrap().public_key().into(),
            location.into(),
            ClientKey::new(Ipv4Addr::LOCALHOST.into()),
            config.registrations,
            Work::Exempt,
            unix_now(),
        )
    };
    for location in [EU, US, US] {
        register_in(location).await.unwrap();
    }
    let revoked = register_in(US).await.unwrap();
    registry.revoke(revoked.id, unix_now()).await.unwrap();
    let issuer = Arc::new(LocalIssuer::new(Arc::new(FakeDns::default())).unwrap());
    let authority = Authority::start(config, registry, issuer).await.unwrap();
    let (identity, _) = Identity::generate(STRANGER).unwrap();
    let pins = pinned
        .iter()
        .map(|&(location, pin)| {
            let pin = match pin {
                Pin::Set => Identity::generate(STRANGER).unwrap().0.pin(),
                Pin::Unset => ZERO_PIN.parse().unwrap(),
            };
            (location.to_owned(), pin)
        })
        .collect();
    let relays = RelayPins::new(pins).unwrap();

    let refused = match IssuerServer::new(authority, &identity, relays, Duration::ZERO).await {
        Ok(_) => Vec::new(),
        Err(IssuerStartError::Stranded(stranded)) => stranded,
        Err(error) => panic!("expected a refusal for stranded devices, got {error}"),
    };

    let stranded: Vec<(String, u64)> = stranded
        .iter()
        .map(|&(location, count)| (location.to_owned(), count))
        .collect();
    assert_eq!(refused, stranded);
}

#[test_case(EU, false ; "its_own_relay")]
#[test_case(US, true ; "another_locations_relay")]
#[tokio::test]
async fn only_the_relay_of_a_devices_location_keeps_it_alive(seen_by: &str, expired: bool) {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let registered = register(&europe).await;
    let registry = europe.authority().registry();
    let id = registered.device.id.clone();
    registry
        .touch(vec![id.clone()], EU.into(), LONG_AGO)
        .await
        .unwrap();
    let synced_from = unix_now();

    let answer = sync_as(regions.split(), seen_by, vec![id]).await;

    assert_eq!(answer.status(), StatusCode::OK);
    let retired = registry.expire(synced_from, unix_now()).await.unwrap();
    assert_eq!(retired.contains(&registered.device.name), expired);
}
