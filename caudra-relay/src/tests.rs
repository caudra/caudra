//! End-to-end tests against the in-process relay.

use std::{fmt::Debug, fs, io, net::Ipv4Addr, sync::Arc};

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use caudra_connect::{
    ConnectError, DeviceKey, RelayClient, Tunnel,
    api::{
        CertificateOrder, CertificateState, CertificateStatus, Device, ErrorBody, ErrorCode,
        PATH_DEVICES, PATH_HEALTH, RegisterRequest, device_path,
    },
    client::tunnel_request,
    wire::{RefuseCode, StreamOpen, websocket_config},
};
use rcgen::{KeyPair, PublicKeyData};
use reqwest::StatusCode;
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, pem::PemObject},
};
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
use x509_parser::parse_x509_certificate;

use crate::{
    DeferredIssuer, Limits, Registry, Relay, RelayConfig,
    certificates::key_and_csr,
    relay::MAX_TUNNEL_HANDSHAKES_PER_ADDRESS,
    testing::{TEST_DEVICE_ZONE, TEST_RELAY_HOST, TestRelay},
    tls::crypto_provider,
};

const PING: &[u8] = b"ping through the relay";
const UNKNOWN_HOST: &str = "example.com";
const OFFLINE_DEVICE: &str = "quiet-otter-zzzz.d.test";
const UNKNOWN_DEVICE: &str = "Vkdap1RjR0wChd9dvyvKtz";
const DB_FILE: &str = "relay.db";
/// More orders than the weekly quota allows, all refused while the CA is unreachable.
const REFUSED_ORDERS: usize = 2;

struct Registered {
    key: Arc<DeviceKey>,
    client: RelayClient,
    device: Device,
}

async fn register(relay: &TestRelay) -> Registered {
    let key = Arc::new(DeviceKey::generate().unwrap());
    let client = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::clone(&key),
    );
    let device = client.register().await.unwrap();
    Registered {
        key,
        client,
        device,
    }
}

fn order_for(host: &str, replaces: Option<String>) -> (Vec<u8>, CertificateOrder) {
    let (key_pkcs8, csr) = key_and_csr(host).unwrap();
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

#[tokio::test]
async fn registering_twice_returns_the_same_device() {
    let relay = TestRelay::start().await.unwrap();
    let registered = register(&relay).await;
    assert_eq!(
        registered.client.register().await.unwrap(),
        registered.device
    );
    assert_eq!(registered.client.device().await.unwrap(), registered.device);
    let device = &registered.device;
    assert_eq!(device.id, registered.key.device_id());
    assert_eq!(device.host, format!("{}.{TEST_DEVICE_ZONE}", device.name));
    assert_eq!(device.name.split('-').count(), 3);
}

#[tokio::test]
async fn unsigned_and_foreign_requests_are_refused() {
    let relay = TestRelay::start().await.unwrap();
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

#[tokio::test]
async fn health_needs_no_signature() {
    let relay = TestRelay::start().await.unwrap();
    let url = relay.relay_url().join(PATH_HEALTH).unwrap();
    let response = relay.http_client().unwrap().get(url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn registrations_per_address_are_capped() {
    let limits = Limits {
        registrations_per_ip_per_day: 1,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let first = register(&relay).await;
    assert_eq!(first.client.register().await.unwrap(), first.device);
    let second = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::new(DeviceKey::generate().unwrap()),
    );
    let tracked = relay.tracked_nonces();
    assert_eq!(
        api_error(second.register().await),
        (StatusCode::TOO_MANY_REQUESTS, ErrorCode::RegistrationQuota)
    );
    assert_eq!(relay.tracked_nonces(), tracked);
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
        api_error(registered.client.register().await),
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

#[tokio::test]
async fn a_revoked_key_is_named_only_to_a_request_it_signed() {
    let relay = TestRelay::start().await.unwrap();
    let registered = register(&relay).await;
    registered.client.forget().await.unwrap();
    let unsigned = relay
        .http_client()
        .unwrap()
        .post(relay.relay_url().join(PATH_DEVICES).unwrap())
        .json(&RegisterRequest {
            public_key: registered.key.public_key(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        api_error(registered.client.register().await),
        (StatusCode::GONE, ErrorCode::Revoked)
    );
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
    let relay = Relay::start(config, registry, Arc::new(DeferredIssuer::default()))
        .await
        .unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let health = format!("http://{}{PATH_HEALTH}", listener.local_addr().unwrap());
    tokio::spawn(axum::serve(listener, relay.metrics_router()).into_future());
    let response = reqwest::Client::new().get(health).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!*relay.listening().borrow());
}

#[tokio::test]
async fn csr_for_another_name_is_refused() {
    let relay = TestRelay::start().await.unwrap();
    let registered = register(&relay).await;
    let (_, order) = order_for(OFFLINE_DEVICE, None);
    assert_eq!(
        api_error(registered.client.order_certificate(&order).await),
        (StatusCode::BAD_REQUEST, ErrorCode::InvalidCsr)
    );
}

#[tokio::test]
async fn reusing_a_certificate_key_is_refused() {
    let relay = TestRelay::start().await.unwrap();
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
    let mut params = rcgen::CertificateParams::new(vec![other.device.host.clone()]).unwrap();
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

#[tokio::test]
async fn orders_issue_and_renew_only_the_current_certificate_in_its_window() {
    let relay = TestRelay::start().await.unwrap();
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

#[tokio::test]
async fn deleting_a_device_closes_its_tunnel_and_revokes_it() {
    let relay = TestRelay::start().await.unwrap();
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
    assert_eq!(relay.issuer().revoked(), vec![status.cert_id.unwrap()]);
    assert_eq!(
        api_error(registered.client.device().await),
        (StatusCode::GONE, ErrorCode::Revoked)
    );
}

#[tokio::test]
async fn unknown_device_tunnel_is_refused() {
    let relay = TestRelay::start().await.unwrap();
    let key = DeviceKey::generate().unwrap();
    match relay.tunnel(&key).await {
        Err(ConnectError::Refused { code, .. }) => assert_eq!(code, RefuseCode::UnknownDevice),
        Err(error) => panic!("expected an unknown device refusal, got {error}"),
        Ok(_) => panic!("expected an unknown device refusal, got a tunnel"),
    }
}

#[tokio::test]
async fn browser_tls_reaches_the_device_and_only_the_device_holds_the_key() {
    let relay = TestRelay::start().await.unwrap();
    let (registered, key_pkcs8, mut opened) = online_device(&relay).await;
    let mut stream = connect(&relay, &registered.device.host).await.unwrap();
    round_trip(&mut stream).await;

    let open = opened.recv().await.unwrap();
    assert_eq!(open.sni, registered.device.host);
    assert_eq!(open.client_addr, stream.get_ref().0.local_addr().unwrap());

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

#[test_case(UNKNOWN_HOST ; "unknown_host")]
#[test_case(OFFLINE_DEVICE ; "offline_device")]
#[tokio::test]
async fn connections_for_other_names_are_closed(sni: &str) {
    let relay = TestRelay::start().await.unwrap();
    online_device(&relay).await;
    assert!(connect(&relay, sni).await.is_err());
}

#[test_case(Limits { streams_per_device: 1, ..Limits::default() } ; "per_device")]
#[test_case(Limits { streams_per_client: 1, ..Limits::default() } ; "per_client")]
#[tokio::test]
async fn streams_beyond_the_limit_are_closed(limits: Limits) {
    let relay = TestRelay::start_with(limits).await.unwrap();
    let (registered, _, _opened) = online_device(&relay).await;
    let mut held = connect(&relay, &registered.device.host).await.unwrap();
    round_trip(&mut held).await;
    assert!(connect(&relay, &registered.device.host).await.is_err());
    round_trip(&mut held).await;
}

#[tokio::test]
async fn shutdown_stops_accepting_and_drains_open_streams() {
    let mut relay = TestRelay::start().await.unwrap();
    let (registered, _, _opened) = online_device(&relay).await;
    let mut stream = connect(&relay, &registered.device.host).await.unwrap();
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
