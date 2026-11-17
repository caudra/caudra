//! End-to-end tests of the abuse controls: the client network cap, registration work,
//! suspensions, bans, closed locations, the abuse checks, and the apex's `security.txt`.

use std::{
    fmt::Debug,
    net::Ipv4Addr,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use caudra_connect::{
    ConnectError, DeviceKey, RelayClient, Result as ConnectResult,
    api::{
        ErrorBody, ErrorCode, PATH_DEVICES, RegisterRequest, RegistrationWork, SuspensionReason,
    },
    label::{Label, LabelHash, REDACTED_LABEL},
    wire::RefuseCode,
};
use reqwest::{
    Method, StatusCode,
    header::{CONTENT_TYPE, LOCATION},
};
use rustls::{ClientConnection, pki_types::ServerName};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tracing_subscriber::EnvFilter;
use url::Url;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param, query_param_is_missing},
};

use super::{
    APEX_HOST, APEX_REDIRECT, CapturedLogs, RELAY_LOGS, Registered, api_error, connect, issue,
    new_label_hash, online_device, order_for, register, registration_answer, round_trip,
    serve_device, signed_answer, stored_device,
};
use crate::{
    AUTO_SUSPEND_MAX_PER_HOUR, AbuseAction, AbuseSource, AlertWebhook, DEFAULT_ABUSE_CONTACT,
    DEFAULT_INACTIVE_AFTER, DeferredIssuer, Limits, Registry, RelayConfig,
    abuse_monitor::{AbuseMonitor, MonitorConfig, URLSCAN_MAX_PAGES},
    authority::{Authority, AuthorityConfig},
    metrics::Outcome,
    network_cap::ACCESS_DENIED_ALERT,
    registry::{
        Applicant, DAY_SECS, HOUR_SECS, Hit, RegistrationLimits, Reported, Work, capped_detail,
        flagged_detail,
    },
    relay::{PATH_SECURITY_TXT, SECURITY_TXT_VALIDITY, TEXT_PLAIN, security_txt},
    revoke_queued,
    testing::{RegionalIssuer, TEST_DEVICE_ZONE, TEST_RELAY_HOST, TestRelay, Topology},
    throttle::ClientKey,
    unix_now,
};

const LOCALHOST: &str = "127.0.0.1";
/// A label below a device name that no label encodes to.
const MALFORMED_LABEL: &str = "not-a-label";
const NON_CANONICAL_LABEL: &str = "login";
/// SHA-256 of [`NON_CANONICAL_LABEL`].
const NON_CANONICAL_LABEL_HASH: &str =
    "428821350e9691491f616b754cd8315fb86d797ab35d843479e732ef90665324";
/// A client network no test connection comes from.
const OTHER_NETWORK: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const NO_LOCATION: &str = "";
/// The device zone of a relay the test relay was once configured as.
const OTHER_DEVICE_ZONE: &str = "eu.d.test";
const OTHER_NETWORK_MAC: &str = "other-network-mac";
const BAN_DAYS: u64 = 1;
const FORGED_NONCE: &str = "forged";
const WEB_RISK_KEY: &str = "web-risk-key";
const URLSCAN_KEY: &str = "urlscan-key";
const WEB_RISK_PATH: &str = "/v1/uris:search";
const URLSCAN_PATH: &str = "/api/v1/search/";
const FEED_PATH: &str = "/feed.txt";
const WEBHOOK_PATH: &str = "/alerts";
const URLSCAN_KEY_HEADER: &str = "API-Key";
const WEB_RISK_KEY_HEADER: &str = "X-Goog-Api-Key";
const WEB_RISK_KEY_PARAM: &str = "key";
const URLSCAN_QUERY: &str = "q";
const SEARCH_AFTER: &str = "search_after";
const FIRST_SCAN: &str = "0193a1b2-first";
const SECOND_SCAN: &str = "0193a1b3-second";
const FIRST_SORT: u64 = 1_731_536_000_000;
const SECOND_SORT: u64 = 1_731_535_999_000;
const SCAN_TIME: &str = "2024-11-13T22:13:20.000Z";
/// A minute after `SCAN_TIME`.
const SCANNED_AT: u64 = 1_731_536_060;
/// `SCAN_TIME` less the overlap a search starts with, escaped for the query.
const SEARCH_SINCE: &str = "date:>2024-11-13T22\\:03\\:20Z";
const EU: &str = "eu";
const US: &str = "us";
const FOREIGN_HOST: &str = "phish.example.com";
const LOGIN_PATH: &str = "login";
const SECURITY_CONTACT: &str = "security@caudra.test";
const SECURITY_TXT_AT: u64 = 1_700_000_000;
const SECURITY_TXT: &str = "Contact: mailto:security@caudra.test\nPolicy: https://caudra.ai/connect-abuse/\nPreferred-Languages: en\nExpires: 2024-11-13T22:13:20Z\n";
const EXPIRES_FIELD: &str = "Expires: ";
const WEBHOOK_FAILURES: u64 = 1;
const DETAIL: &str = "https://example.test/report";
const REGISTRATIONS: RegistrationLimits = RegistrationLimits {
    per_ip: 100,
    total: 100,
};
const PAUSED_ON: &str = "caudra_issuer_auto_suspend_paused 1";
const PAUSED_OFF: &str = "caudra_issuer_auto_suspend_paused 0";

fn http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn base(server: &MockServer) -> Url {
    Url::parse(&format!("{}/", server.uri())).unwrap()
}

/// The first flight of a TLS handshake for `host`.
fn client_hello(relay: &TestRelay, host: &str) -> Vec<u8> {
    let name = ServerName::try_from(host.to_owned()).unwrap();
    let mut connection = ClientConnection::new(relay.client_config(), name).unwrap();
    let mut hello = Vec::new();
    connection.write_tls(&mut hello).unwrap();
    hello
}

fn error_code(body: &[u8]) -> ErrorCode {
    serde_json::from_slice::<ErrorBody>(body).unwrap().code
}

fn suspension(result: ConnectResult<impl Debug>) -> (SuspensionReason, String) {
    match result {
        Err(ConnectError::Suspended {
            reason, contact, ..
        }) => (reason, contact),
        other => panic!("expected a suspension, got {other:?}"),
    }
}

/// A cap a device fills with one network.
fn one_network() -> Limits {
    Limits {
        client_networks_review_at: 1,
        client_networks_per_device_per_day: 1,
        ..Limits::default()
    }
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_device_at_the_review_threshold_is_flagged_once_and_still_takes_clients(
    topology: Topology,
) {
    let limits = Limits {
        client_networks_review_at: 1,
        client_networks_per_device_per_day: 2,
        ..Limits::default()
    };
    let relay = TestRelay::start_in(topology, limits).await.unwrap();
    let (registered, _, _) = online_device(&relay).await;

    for _ in 0..2 {
        let mut client = connect(&relay, &registered.address()).await.unwrap();
        round_trip(&mut client).await;
    }
    assert!(
        relay
            .admits_client(&registered.device.id, OTHER_NETWORK)
            .await
    );
    relay.sync_mirror().await.unwrap();

    assert_eq!(
        (
            relay.client_network_reviews(),
            relay.client_network_refusals()
        ),
        (1, 0)
    );
    let status = registered.client.device().await.unwrap();
    assert_eq!(status.client_networks_capped_until, None);
    assert_eq!(cap_events(&relay).await, vec![flagged_detail(1)]);
}

#[test_case(false ; "after_a_failed_sync")]
#[test_case(true ; "after_a_restart")]
#[tokio::test]
async fn a_flag_stays_pending_until_the_authority_records_it(restart: bool) {
    let relay = TestRelay::start_in(Topology::Split, one_network())
        .await
        .unwrap();
    let (registered, _, _) = online_device(&relay).await;
    relay.split().unwrap().stop().await;
    assert!(
        relay
            .admits_client(&registered.device.id, OTHER_NETWORK)
            .await
    );
    assert!(relay.sync_mirror().await.is_err());
    let relay = match restart {
        true => relay.restart().await.unwrap(),
        false => relay,
    };
    assert_eq!(pending_flags(&relay).await, 1);

    relay.split().unwrap().restart().await.unwrap();
    relay.sync_mirror().await.unwrap();

    assert_eq!(pending_flags(&relay).await, 0);
    assert_eq!(cap_events(&relay).await, vec![flagged_detail(1)]);
}

#[tokio::test]
async fn an_answer_from_an_authority_that_predates_flags_leaves_them_pending() {
    let relay = TestRelay::start_in(Topology::Split, one_network())
        .await
        .unwrap();
    let (registered, _, _) = online_device(&relay).await;
    let split = relay.split().unwrap();
    split.answer_as_before_flags(true);
    assert!(
        relay
            .admits_client(&registered.device.id, OTHER_NETWORK)
            .await
    );
    relay.sync_mirror().await.unwrap();
    assert_eq!(
        (pending_flags(&relay).await, cap_events(&relay).await),
        (1, Vec::new())
    );

    split.answer_as_before_flags(false);
    relay.sync_mirror().await.unwrap();
    assert_eq!(
        (pending_flags(&relay).await, cap_events(&relay).await),
        (0, vec![flagged_detail(1)])
    );
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn flags_raised_for_another_device_zone_are_neither_sent_nor_acknowledged(
    topology: Topology,
) {
    let limits = one_network();
    let relay = TestRelay::start_in(topology, limits.clone()).await.unwrap();
    let (registered, _, _) = online_device(&relay).await;
    let mirror = relay.mirror();
    mirror
        .admit_client_network(
            OTHER_DEVICE_ZONE.into(),
            registered.device.id.clone(),
            OTHER_NETWORK_MAC.into(),
            limits.client_networks_review_at,
            limits.client_networks_per_device_per_day,
            unix_now(),
        )
        .await
        .unwrap();
    relay.sync_mirror().await.unwrap();

    let elsewhere = mirror
        .pending_client_network_flags(OTHER_DEVICE_ZONE.into())
        .await
        .unwrap();
    assert_eq!((elsewhere.len(), pending_flags(&relay).await), (1, 0));
    assert!(cap_events(&relay).await.is_empty());
}

#[tokio::test]
async fn a_flag_for_a_device_of_another_location_stays_pending() {
    let regions = RegionalIssuer::start(&[EU, US]).await.unwrap();
    let europe = regions.relay(EU).await.unwrap();
    let america = regions.relay(US).await.unwrap();
    let own = register(&europe).await;
    let foreign = register(&america).await;
    let zone = format!("{EU}.{TEST_DEVICE_ZONE}");
    let limits = one_network();
    for registered in [&own, &foreign] {
        europe
            .mirror()
            .admit_client_network(
                zone.clone(),
                registered.device.id.clone(),
                OTHER_NETWORK_MAC.into(),
                limits.client_networks_review_at,
                limits.client_networks_per_device_per_day,
                unix_now(),
            )
            .await
            .unwrap();
    }

    europe.sync_mirror().await.unwrap();

    let pending = europe
        .mirror()
        .pending_client_network_flags(zone)
        .await
        .unwrap();
    let ids: Vec<String> = pending.into_iter().map(|flag| flag.id).collect();
    assert_eq!(ids, vec![foreign.device.id.clone()]);
    assert_eq!(cap_events(&europe).await, vec![flagged_detail(1)]);
}

async fn pending_flags(relay: &TestRelay) -> usize {
    relay
        .mirror()
        .pending_client_network_flags(TEST_DEVICE_ZONE.into())
        .await
        .unwrap()
        .len()
}

/// The details of the cap events waiting for review, oldest first.
async fn cap_events(relay: &TestRelay) -> Vec<String> {
    let events = relay
        .authority()
        .registry()
        .abuse_events(true, 0)
        .await
        .unwrap();
    events
        .into_iter()
        .filter(|event| event.source == AbuseSource::Cap && event.action == AbuseAction::Review)
        .map(|event| event.detail)
        .collect()
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_capped_device_answers_new_networks_with_an_alert_and_hears_until_when(
    topology: Topology,
) {
    let relay = TestRelay::start_in(topology, one_network()).await.unwrap();
    let (registered, _, _) = online_device(&relay).await;
    let id = &registered.device.id;
    let started = unix_now();
    assert!(relay.admits_client(id, OTHER_NETWORK).await);

    let mut client = TcpStream::connect(relay.addr()).await.unwrap();
    client
        .write_all(&client_hello(&relay, &registered.address()))
        .await
        .unwrap();
    let mut answer = Vec::new();
    client.read_to_end(&mut answer).await.unwrap();

    assert_eq!(answer, ACCESS_DENIED_ALERT);
    assert_eq!(relay.client_network_refusals(), 1);
    assert!(relay.admits_client(id, OTHER_NETWORK).await);
    relay.sync_mirror().await.unwrap();
    let until = registered
        .client
        .device()
        .await
        .unwrap()
        .client_networks_capped_until
        .unwrap();
    assert!((started + DAY_SECS..=unix_now() + DAY_SECS).contains(&until));
    assert_eq!(
        cap_events(&relay).await,
        vec![flagged_detail(1), capped_detail(until)]
    );
}

#[tokio::test]
async fn a_capped_device_still_takes_clients_from_its_own_network() {
    let relay = TestRelay::start_with(one_network()).await.unwrap();
    let (registered, _, _) = online_device(&relay).await;
    let mut first = connect(&relay, &registered.address()).await.unwrap();
    round_trip(&mut first).await;

    assert!(
        !relay
            .admits_client(&registered.device.id, OTHER_NETWORK)
            .await
    );

    let mut again = connect(&relay, &registered.address()).await.unwrap();
    round_trip(&mut again).await;
    assert_eq!(relay.client_network_refusals(), 1);
}

/// Every address but `<label>.<name>` closes on the client before the relay counts its network
/// or opens a stream to the device.
#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn an_address_without_the_devices_label_closes_before_the_cap_and_the_device(
    topology: Topology,
) {
    let relay = TestRelay::start_in(topology, one_network()).await.unwrap();
    let (registered, _, mut opened) = online_device(&relay).await;
    let other = register(&relay).await;
    let host = &registered.device.host;
    let wrong = [
        host.clone(),
        Label::generate().unwrap().address(host),
        other.label.address(host),
        format!("{MALFORMED_LABEL}.{host}"),
    ];
    for address in &wrong {
        assert!(connect(&relay, address).await.is_err(), "{address}");
    }
    relay
        .connections_ended(Outcome::WrongLabel, u64::try_from(wrong.len()).unwrap())
        .await;

    assert!(opened.try_recv().is_err());
    assert_eq!(
        (
            relay.client_network_reviews(),
            relay.client_network_refusals()
        ),
        (0, 0)
    );
    assert!(
        relay
            .admits_client(&registered.device.id, OTHER_NETWORK)
            .await
    );
}

/// A modified client can register the hash of any text, but the relay hashes only a canonical
/// label, so `<word>.<name>` never reaches a device and every address it serves is a labelled
/// one that abuse reports attribute. It closes before the cap and the tunnel, while a canonical
/// label on the same relay still reaches its device.
#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_device_registered_with_a_non_canonical_label_is_never_reached_by_it(topology: Topology) {
    let relay = TestRelay::start_in(topology, one_network()).await.unwrap();
    let word_hash = LabelHash::parse(NON_CANONICAL_LABEL_HASH).unwrap();
    assert!(word_hash.matches(NON_CANONICAL_LABEL));
    let key = Arc::new(DeviceKey::generate().unwrap());
    let client = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::clone(&key),
    );
    let device = client.register(&word_hash).await.unwrap();
    let registered = Registered {
        key,
        client,
        device,
        label: Label::generate().unwrap(),
    };
    let (key_pkcs8, status) = issue(&registered, None).await;
    let tunnel = relay.tunnel(&registered.key).await.unwrap();
    let (_, mut opened) = serve_device(tunnel, &status.chain_pem.unwrap(), key_pkcs8);
    let host = &registered.device.host;

    for address in [
        format!("{NON_CANONICAL_LABEL}.{host}"),
        format!("{}.{host}", NON_CANONICAL_LABEL.to_uppercase()),
    ] {
        assert!(connect(&relay, &address).await.is_err(), "{address}");
    }
    relay.connections_ended(Outcome::WrongLabel, 2).await;
    assert!(opened.try_recv().is_err());
    assert_eq!(
        (
            relay.client_network_reviews(),
            relay.client_network_refusals()
        ),
        (0, 0)
    );
    assert!(
        relay
            .admits_client(&registered.device.id, OTHER_NETWORK)
            .await
    );

    let (canonical, _, _) = online_device(&relay).await;
    let mut stream = connect(&relay, &canonical.address()).await.unwrap();
    round_trip(&mut stream).await;
}

async fn forged_answer(relay: &TestRelay, key: &DeviceKey) -> (StatusCode, ErrorCode) {
    let forged = serde_json::to_vec(&RegisterRequest {
        public_key: key.public_key(),
        work: Some(RegistrationWork {
            nonce: FORGED_NONCE.into(),
            counter: 0,
        }),
        label_hash: Some(new_label_hash()),
    })
    .unwrap();
    let (status, body) = signed_answer(relay, key, Method::POST, PATH_DEVICES, forged).await;
    (status, error_code(&body))
}

#[tokio::test]
async fn a_new_key_registers_only_with_work_and_only_missing_work_is_free() {
    let limits = Limits {
        registrations_per_ip_per_day: 1,
        registration_attempts_per_ip_per_hour: 2,
        ..Limits::default()
    };
    let relay = TestRelay::start_with(limits).await.unwrap();
    let key = DeviceKey::generate().unwrap();
    for _ in 0..3 {
        let (status, body) = registration_answer(&relay, &key, &key).await;
        assert_eq!(
            (status, error_code(&body)),
            (StatusCode::BAD_REQUEST, ErrorCode::WorkRequired)
        );
    }
    assert_eq!(
        forged_answer(&relay, &key).await,
        (StatusCode::BAD_REQUEST, ErrorCode::InvalidWork)
    );

    register(&relay).await;

    assert_eq!(
        forged_answer(&relay, &key).await,
        (StatusCode::TOO_MANY_REQUESTS, ErrorCode::RateLimited)
    );
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_suspended_device_hears_why_and_its_network_registers_nothing_until_unbanned(
    topology: Topology,
) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let (_, status) = issue(&registered, None).await;
    let registry = relay.authority().registry();

    let suspended = registry
        .suspend(
            stored_device(&relay, &registered).await,
            SuspensionReason::Phishing,
            None,
            Some(BAN_DAYS),
            unix_now(),
        )
        .await
        .unwrap();
    revoke_queued(registry, relay.issuer(), Some(registered.device.id.clone()))
        .await
        .unwrap();

    assert_eq!(suspended.banned.as_deref(), Some(LOCALHOST));
    assert_eq!(
        relay.issuer().revoked(),
        vec![status.cert_id.clone().unwrap()]
    );
    let expected = (SuspensionReason::Phishing, DEFAULT_ABUSE_CONTACT.to_owned());
    assert_eq!(suspension(registered.client.device().await), expected);
    assert_eq!(
        suspension(registered.client.register(&registered.label.hash()).await),
        expected
    );
    assert_eq!(
        suspension(registered.client.set_label(&new_label_hash()).await),
        expected
    );
    let (_, renewal) = order_for(&registered.device.host, status.cert_id.clone());
    assert_eq!(
        suspension(registered.client.order_certificate(&renewal).await),
        expected
    );
    relay.sync_mirror().await.unwrap();
    match relay.tunnel(&registered.key).await {
        Err(ConnectError::Refused { code, .. }) => assert_eq!(code, RefuseCode::Revoked),
        Err(error) => panic!("expected a revoked refusal, got {error}"),
        Ok(_) => panic!("expected a revoked refusal, got a tunnel"),
    }
    let stranger = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::new(DeviceKey::generate().unwrap()),
    );
    assert_eq!(
        api_error(stranger.register(&new_label_hash()).await),
        (StatusCode::FORBIDDEN, ErrorCode::Banned)
    );
    assert!(registry.unban(LOCALHOST.into()).await.unwrap());
    stranger.register(&new_label_hash()).await.unwrap();
}

#[test_case(Topology::Local ; "local")]
#[test_case(Topology::Split ; "split")]
#[tokio::test]
async fn a_closed_location_refuses_only_new_keys_until_it_opens(topology: Topology) {
    let relay = TestRelay::start_in(topology, Limits::default())
        .await
        .unwrap();
    let registered = register(&relay).await;
    let registry = relay.authority().registry();
    let newcomer = RelayClient::new(
        relay.http_client().unwrap(),
        relay.relay_url().clone(),
        Arc::new(DeviceKey::generate().unwrap()),
    );

    registry
        .set_registrations(NO_LOCATION.into(), false, unix_now())
        .await
        .unwrap();

    assert_eq!(
        api_error(newcomer.register(&new_label_hash()).await),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::RegistrationClosed
        )
    );
    assert_eq!(
        registered
            .client
            .register(&registered.label.hash())
            .await
            .unwrap(),
        registered.device
    );
    registry
        .set_registrations(NO_LOCATION.into(), true, unix_now())
        .await
        .unwrap();
    newcomer.register(&new_label_hash()).await.unwrap();
}

/// A monitor of `relay`'s authority whose services are `server`.
fn monitor(relay: &TestRelay, server: &MockServer, feeds: Vec<Url>) -> AbuseMonitor {
    let config = MonitorConfig {
        web_risk_key: Some(WEB_RISK_KEY.into()),
        urlscan_key: Some(URLSCAN_KEY.into()),
        feeds,
        web_risk_base: base(server),
        urlscan_base: base(server),
    };
    AbuseMonitor::new(Arc::clone(relay.authority()), config, http())
}

fn page(host: &str) -> String {
    format!("https://{host}/")
}

/// The address `registered` answers at, with its label.
fn address(registered: &Registered) -> String {
    registered.label.address(&registered.device.host)
}

#[tokio::test]
async fn web_risk_suspends_a_listed_device_and_goes_on_past_a_failed_lookup() {
    let relay = TestRelay::start().await.unwrap();
    let listed = register(&relay).await;
    let (_, listed_status) = issue(&listed, None).await;
    let clean = register(&relay).await;
    issue(&clean, None).await;
    let failing = register(&relay).await;
    issue(&failing, None).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(WEB_RISK_PATH))
        .and(query_param("uri", page(&failing.device.host)))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(WEB_RISK_PATH))
        .and(header(WEB_RISK_KEY_HEADER, WEB_RISK_KEY))
        .and(query_param_is_missing(WEB_RISK_KEY_PARAM))
        .and(query_param("uri", page(&listed.device.host)))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "threat": {"threatTypes": ["SOCIAL_ENGINEERING"], "expireTime": "2030-01-01T00:00:00Z"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(WEB_RISK_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"threat": null})))
        .mount(&server)
        .await;
    let monitor = monitor(&relay, &server, Vec::new());

    let looked_up = monitor
        .check_web_risk(unix_now() + 2 * HOUR_SECS)
        .await
        .unwrap();

    assert_eq!(looked_up, 2);
    assert_eq!(
        suspension(listed.client.device().await).0,
        SuspensionReason::Phishing
    );
    clean.client.device().await.unwrap();
    relay
        .issuer()
        .revoked_soon(&listed_status.cert_id.unwrap())
        .await;
    assert!(
        relay.authority().render_metrics().contains(
            "caudra_issuer_abuse_events_total{source=\"web_risk\",action=\"suspended\"} 1"
        )
    );
    assert_eq!(
        monitor
            .check_web_risk(unix_now() + 3 * HOUR_SECS)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn urlscan_suspends_malicious_verdicts_flags_tags_and_ignores_foreign_hosts() {
    let relay = TestRelay::start().await.unwrap();
    let malicious = register(&relay).await;
    let tagged = register(&relay).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(URLSCAN_PATH))
        .and(header(URLSCAN_KEY_HEADER, URLSCAN_KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {
                    "page": {"domain": address(&malicious)},
                    "task": {"url": page(&address(&malicious))},
                    "verdicts": {"overall": {"malicious": true}},
                },
                {
                    "page": {"domain": address(&tagged)},
                    "task": {"url": page(&address(&tagged)), "tags": ["Phishing"]},
                    "verdicts": {"overall": {"malicious": false}},
                },
                {
                    "page": {"domain": FOREIGN_HOST},
                    "verdicts": {"overall": {"malicious": true}},
                },
            ]
        })))
        .mount(&server)
        .await;

    let read = monitor(&relay, &server, Vec::new())
        .check_urlscan(unix_now(), URLSCAN_MAX_PAGES)
        .await
        .unwrap();

    assert_eq!(read, 3);
    assert_eq!(
        suspension(malicious.client.device().await).0,
        SuspensionReason::Other
    );
    tagged.client.device().await.unwrap();
    let events = relay
        .authority()
        .registry()
        .abuse_events(false, 0)
        .await
        .unwrap();
    let summary: Vec<_> = events
        .iter()
        .map(|event| (event.device_id.as_str(), event.action, event.reason))
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                malicious.device.id.as_str(),
                AbuseAction::Suspended,
                SuspensionReason::Other
            ),
            (
                tagged.device.id.as_str(),
                AbuseAction::Review,
                SuspensionReason::Phishing
            ),
        ]
    );
}

fn scan(id: &str, host: &str, sort: u64) -> Value {
    json!({
        "_id": id,
        "page": {"domain": host},
        "task": {"url": page(host), "time": SCAN_TIME, "tags": ["phishing"]},
        "verdicts": {"overall": {"malicious": false}},
        "sort": [sort, id],
    })
}

fn scans(results: Vec<Value>, more: bool) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"results": results, "has_more": more}))
}

#[tokio::test]
async fn urlscan_pages_through_a_search_across_ticks_and_reads_each_scan_once() {
    let relay = TestRelay::start().await.unwrap();
    let first = register(&relay).await;
    let second = register(&relay).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(URLSCAN_PATH))
        .and(query_param_is_missing(SEARCH_AFTER))
        .respond_with(scans(
            vec![scan(FIRST_SCAN, &address(&first), FIRST_SORT)],
            true,
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(URLSCAN_PATH))
        .and(query_param(
            SEARCH_AFTER,
            format!("{FIRST_SORT},{FIRST_SCAN}"),
        ))
        .respond_with(scans(
            vec![scan(SECOND_SCAN, &address(&second), SECOND_SORT)],
            false,
        ))
        .mount(&server)
        .await;
    let monitor = monitor(&relay, &server, Vec::new());
    let registry = relay.authority().registry();
    let reviewed = || async {
        let events = registry.abuse_events(true, 0).await.unwrap();
        events
            .into_iter()
            .map(|event| event.device_id)
            .collect::<Vec<_>>()
    };

    assert_eq!(monitor.check_urlscan(SCANNED_AT, 1).await.unwrap(), 1);
    assert_eq!(reviewed().await, vec![first.device.id.clone()]);
    assert_eq!(monitor.check_urlscan(SCANNED_AT, 1).await.unwrap(), 1);
    let both = vec![first.device.id.clone(), second.device.id.clone()];
    assert_eq!(reviewed().await, both);
    assert_eq!(
        monitor
            .check_urlscan(SCANNED_AT, URLSCAN_MAX_PAGES)
            .await
            .unwrap(),
        2
    );

    assert_eq!(reviewed().await, both);
    let requests = server.received_requests().await.unwrap();
    let query = requests[2]
        .url
        .query_pairs()
        .find_map(|(name, value)| (name == URLSCAN_QUERY).then(|| value.into_owned()))
        .unwrap();
    assert!(query.ends_with(SEARCH_SINCE), "{query}");
}

#[test_case("{label}.{name}.eu.{zone}", true ; "own_location")]
#[test_case("{LABEL}.{NAME}.EU.{ZONE}", true ; "upper_case")]
#[test_case("{label}.{name}.eu.{zone}.", true ; "trailing_dot")]
#[test_case("{former}.{name}.eu.{zone}", true ; "former_label")]
#[test_case("{other}.{name}.eu.{zone}", false ; "another_label")]
#[test_case("{name}.eu.{zone}", false ; "bare_name")]
#[test_case("www.{label}.{name}.eu.{zone}", false ; "nested_part")]
#[test_case("{label}.www.{name}.eu.{zone}", false ; "part_between")]
#[test_case("{label}.{name}.us.{zone}", false ; "another_location")]
#[test_case("{label}.{name}.{zone}", false ; "no_location")]
#[test_case("{zone}", false ; "the_zone_itself")]
#[test_case("{label}.eu.{zone}", false ; "a_location_zone")]
#[test_case("{label}.{name}.eu.x{zone}", false ; "zone_lookalike")]
#[test_case("{label}.{name}.eu.example.com", false ; "foreign_host")]
#[tokio::test]
async fn a_host_names_a_live_device_only_with_its_label_in_its_own_location(
    template: &str,
    found: bool,
) {
    let (_directory, authority) = alerting_authority(None).await;
    let former = Label::generate().unwrap();
    let label = Label::generate().unwrap();
    let device = authority
        .registry()
        .register(
            Applicant {
                public_key: DeviceKey::generate().unwrap().public_key(),
                label_hash: Some(former.hash()),
            },
            EU.into(),
            ClientKey::new(LOCALHOST.parse().unwrap()),
            REGISTRATIONS,
            Work::Exempt,
            unix_now(),
        )
        .await
        .unwrap();
    assert!(
        authority
            .registry()
            .set_label(device.id.clone(), label.hash(), unix_now())
            .await
            .unwrap()
    );
    let host = template
        .replace("{label}", label.as_str())
        .replace("{former}", former.as_str())
        .replace("{LABEL}", &label.as_str().to_ascii_uppercase())
        .replace("{other}", Label::generate().unwrap().as_str())
        .replace("{name}", &device.name)
        .replace("{NAME}", &device.name.to_ascii_uppercase())
        .replace("{zone}", TEST_DEVICE_ZONE)
        .replace("{ZONE}", &TEST_DEVICE_ZONE.to_ascii_uppercase());
    let config = MonitorConfig::new(None, None, Vec::new()).unwrap();
    let monitor = AbuseMonitor::new(Arc::clone(&authority), config, http());

    let live = monitor.live_device(&host).await.unwrap();

    assert_eq!(live.map(|live| live.id), found.then_some(device.id));
}

#[tokio::test]
async fn a_feed_listing_a_device_suspends_it() {
    let relay = TestRelay::start().await.unwrap();
    let listed = register(&relay).await;
    let unlisted = register(&relay).await;
    let server = MockServer::start().await;
    let feed = format!(
        "# urls\n{}{LOGIN_PATH}\n{}\n{}\nhttps://{FOREIGN_HOST}/\n",
        page(&address(&listed)),
        page(&unlisted.device.host),
        page(&Label::generate().unwrap().address(&unlisted.device.host)),
    );
    Mock::given(method("GET"))
        .and(path(FEED_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed))
        .mount(&server)
        .await;
    let feeds = vec![base(&server).join(&FEED_PATH[1..]).unwrap()];
    let logs = CapturedLogs::default();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new(RELAY_LOGS))
            .with_ansi(false)
            .with_writer(logs.clone())
            .finish(),
    );

    monitor(&relay, &server, feeds).check_feeds().await;

    assert_eq!(
        suspension(listed.client.device().await).0,
        SuspensionReason::Report
    );
    unlisted.client.device().await.unwrap();
    let logged = logs.text();
    assert!(logged.contains(REDACTED_LABEL), "{logged}");
    assert!(!logged.contains(listed.label.as_str()), "{logged}");
}

/// A device that changes its label after serving a page is still the one a later report of the
/// page names, while a label it never held names nobody.
#[tokio::test]
async fn a_feed_listing_an_address_a_device_left_suspends_it() {
    let relay = TestRelay::start().await.unwrap();
    let listed = register(&relay).await;
    let unlisted = register(&relay).await;
    for registered in [&listed, &unlisted] {
        registered
            .client
            .set_label(&new_label_hash())
            .await
            .unwrap();
    }
    let server = MockServer::start().await;
    let feed = format!(
        "{}{LOGIN_PATH}\n{}\n",
        page(&address(&listed)),
        page(&Label::generate().unwrap().address(&unlisted.device.host)),
    );
    Mock::given(method("GET"))
        .and(path(FEED_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed))
        .mount(&server)
        .await;
    let feeds = vec![base(&server).join(&FEED_PATH[1..]).unwrap()];

    monitor(&relay, &server, feeds).check_feeds().await;

    assert_eq!(
        suspension(listed.client.device().await).0,
        SuspensionReason::Report
    );
    unlisted.client.device().await.unwrap();
}

/// An authority on its own registry that tells `webhook` of each abuse event.
async fn alerting_authority(webhook: Option<Url>) -> (TempDir, Arc<Authority>) {
    let directory = TempDir::new().unwrap();
    let registry = Registry::open(&directory.path().join(super::DB_FILE)).unwrap();
    let config = AuthorityConfig {
        abuse_webhook: webhook.map(|url| AlertWebhook {
            url,
            http: http(),
            backoff: Duration::ZERO,
        }),
        ..AuthorityConfig::new(
            TEST_DEVICE_ZONE.into(),
            &Limits::default(),
            DEFAULT_INACTIVE_AFTER,
        )
    };
    let authority = Authority::start(config, registry, Arc::new(DeferredIssuer::default()))
        .await
        .unwrap();
    (directory, authority)
}

async fn hit(authority: &Authority, suspend: bool) -> Hit {
    let device = authority
        .registry()
        .register(
            DeviceKey::generate().unwrap().public_key().into(),
            NO_LOCATION.into(),
            ClientKey::new(LOCALHOST.parse().unwrap()),
            REGISTRATIONS,
            Work::Exempt,
            unix_now(),
        )
        .await
        .unwrap();
    Hit {
        device,
        source: AbuseSource::Feed,
        detail: DETAIL.into(),
        reason: SuspensionReason::Report,
        suspend,
        reference: None,
    }
}

async fn report(authority: &Arc<Authority>, hit: Hit) -> Reported {
    authority.report(hit).await.unwrap().unwrap()
}

#[tokio::test]
async fn the_webhook_hears_each_event_after_retrying_a_failure() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(WEBHOOK_PATH))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(WEBHOOK_FAILURES)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(WEBHOOK_PATH))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let (_directory, authority) =
        alerting_authority(Some(base(&server).join(&WEBHOOK_PATH[1..]).unwrap())).await;
    let hit = hit(&authority, false).await;
    let name = hit.device.name.clone();

    let reported = report(&authority, hit).await;
    authority.alerts_delivered(1).await;

    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len() as u64, WEBHOOK_FAILURES + 1);
    let alert: Value = received.last().unwrap().body_json().unwrap();
    assert_eq!(
        alert,
        json!({
            "event": reported.event.id,
            "device": name,
            "source": "feed",
            "detail": DETAIL,
            "action": "review",
        })
    );
}

#[tokio::test]
async fn the_breaker_pauses_automatic_suspensions_until_an_operator_resumes_them() {
    let (_directory, authority) = alerting_authority(None).await;
    for _ in 0..AUTO_SUSPEND_MAX_PER_HOUR {
        let reported = report(&authority, hit(&authority, true).await).await;
        assert_eq!(reported.event.action, AbuseAction::Suspended);
    }
    assert!(authority.render_metrics().contains(PAUSED_OFF));

    let tripping = report(&authority, hit(&authority, true).await).await;

    assert!(tripping.tripped);
    assert_eq!(tripping.event.action, AbuseAction::Review);
    assert!(authority.render_metrics().contains(PAUSED_ON));
    let held = report(&authority, hit(&authority, true).await).await;
    assert_eq!(held.event.action, AbuseAction::Review);
    assert!(authority.registry().resume_auto_suspend().await.unwrap());
    assert!(!authority.refresh_paused().await.unwrap());
    assert!(authority.render_metrics().contains(PAUSED_OFF));
    let resumed = report(&authority, hit(&authority, true).await).await;
    assert_eq!(resumed.event.action, AbuseAction::Suspended);
    assert!(authority.render_metrics().contains(PAUSED_OFF));
}

#[test]
fn security_txt_names_the_contact_policy_and_a_year_of_validity() {
    let at = UNIX_EPOCH + Duration::from_secs(SECURITY_TXT_AT);
    assert_eq!(security_txt(SECURITY_CONTACT, at), SECURITY_TXT);
}

#[tokio::test]
async fn the_apex_serves_security_txt_and_redirects_everything_else() {
    let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
    config
        .set_apex(Some(APEX_HOST), Some(APEX_REDIRECT))
        .unwrap();
    config.set_security_contact(Some(SECURITY_CONTACT)).unwrap();
    let before = unix_now();
    let relay = TestRelay::start_with_config(config).await.unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(relay.root_pem().as_bytes()).unwrap())
        .resolve(APEX_HOST, relay.addr())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let url = format!(
        "https://{APEX_HOST}:{}{PATH_SECURITY_TXT}",
        relay.addr().port()
    );

    let answer = client.get(&url).send().await.unwrap();

    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.headers()[CONTENT_TYPE], TEXT_PLAIN);
    let text = answer.text().await.unwrap();
    assert!(text.starts_with(&format!("Contact: mailto:{SECURITY_CONTACT}\n")));
    let expires = text
        .lines()
        .find_map(|line| line.strip_prefix(EXPIRES_FIELD))
        .unwrap();
    let expires = humantime::parse_rfc3339(expires)
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let validity = SECURITY_TXT_VALIDITY.as_secs();
    assert!((before + validity..=unix_now() + validity).contains(&expires));
    let posted = client.post(&url).send().await.unwrap();
    assert_eq!(posted.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(posted.headers()[LOCATION], APEX_REDIRECT);
}
