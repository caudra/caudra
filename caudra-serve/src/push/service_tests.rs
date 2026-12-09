//! The push routes and triggers against a push service on loopback, which
//! reads each push as a subscribed app would.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::fs;
use std::iter;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_config::PushConfig;
use caudra_link::todos::{TodoState, TodoSummary};
use caudra_storage::id::SessionId;
use caudra_terminal_host::status::{BlockKind, PaneShell, PaneState};
use http::header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, RETRY_AFTER};
use http::{HeaderMap, Method, Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use jiff::Timestamp;
use rcgen::generate_simple_self_signed;
use ring::agreement::{ECDH_P256, EphemeralPrivateKey};
use ring::rand::SystemRandom;
use rustls::ServerConfig;
use rustls::pki_types::PrivatePkcs8KeyDer;
use serde_json::{Value, json};
use test_case::test_case;
use tokio::net::TcpListener;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use super::TEST_PUSH_PATH;
use super::api::{
    FOLLOW_PATH, FOLLOWS_PATH, MISSED_PATH, NEWER_FOLLOW, NOT_A_DEVICE, PUSH_DISABLED,
    PUSH_UNAVAILABLE, PushOff, PushStatus, SELF_PUSH_PATH, TEST_BODY, TEST_URL, TOO_MANY_FOLLOWS,
    TestOutcome, TestReceipt, UNKNOWN_SESSION, UNREADABLE_PROBE, UNREADABLE_SUBSCRIPTION,
    VAPID_PATH,
};
use super::encryption::tests::{UNCOMPRESSED_POINT, open};
use super::encryption::{AUTH_BYTES, PUBLIC_KEY_BYTES};
use super::follows::{FollowKey, MAX_FOLLOWS, Timing};
use super::ledger::Missed;
use super::ledger::wire::{ALERT_FIELD, AT_FIELD, SEQ_FIELD};
use super::live::{LIVE_KIND, LIVE_TTL, topic};
use super::triggers::{
    APP_URL_PREFIX, ASK_BURST, FINISH_GRACE, FINISHED_BODY, KEEP_FOR, PERMISSION_BODY,
    ROUTINE_BURST, SESSION_SEGMENT, UNTITLED,
};
use super::vapid::KEY_DIRECTORY;
use super::{
    AES128GCM, AppNotice, AppNotices, Live, LiveNotifier, NoticeTitle, Notifier, Registration,
    TOPIC, TTL, Topic, URGENCY, URGENCY_HIGH, URGENCY_NORMAL, WebPush,
};
use crate::Access;
use crate::acp_socket::{SOCKET_LIMITS, Sockets};
use crate::auth::Principal;
use crate::device_sessions::DeviceSessions;
use crate::devices::{DEVICES_PATH, DeviceId, Devices};
use crate::events::{Activity, StatusFeed};
use crate::instance::SERVE_DIRECTORY;
use crate::node::SELF_NODE;
use crate::notification_policy::{
    DevicePolicy, NOTIFICATIONS_PATH, SESSION_NOTIFICATIONS_PATH, SessionPolicy,
};
use crate::test_server::{TestServer, echo, no_status, projects_of};
use caudra_proxy::tls::crypto_provider;

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const CAPABILITY: &str = "capability";
/// Never dialled: the routes check a subscription where the policy admits
/// it, which a test service on loopback skips.
const NTFY_ENDPOINT: &str = "https://ntfy.sh/up/capability";
const NTFY_HOST: &str = "ntfy.sh";
const PLAIN_ENDPOINT: &str = "http://ntfy.sh/up/capability";
const UNIFIED_PUSH: &str = "unifiedpush";
const UNKNOWN_KIND: &str = "pigeon";
const GARBLED: &str = "not base64!";
const AUTH: [u8; AUTH_BYTES] = [7; AUTH_BYTES];
pub(super) const WAIT: Duration = Duration::from_secs(10);
const RETRY_IMMEDIATELY: &str = "0";
const POLL: Duration = Duration::from_millis(20);
const TOPIC_CHARS: usize = 32;
const VAPID_SCHEME: &str = "vapid t=";
const PUBLIC_KEY_FIELD: &str = "public_key";
const ENDPOINT_FIELD: &str = "endpoint";
const P256DH_FIELD: &str = "p256dh";
const AUTH_FIELD: &str = "auth";
const KIND_FIELD: &str = "kind";
const PUSH_FIELD: &str = "push";
const CURRENT_FIELD: &str = "current";
const ID_FIELD: &str = "id";
const TITLE_FIELD: &str = "title";
const BODY_FIELD: &str = "body";
const URL_FIELD: &str = "url";
const PROBE_FIELD: &str = "probe";
const PROBE: &str = "check-0123_abc";
const PERMISSION: PaneState = PaneState::Blocked(Some(BlockKind::Permission));
const PERMISSION_REASON: &str = "permission";
const NO_PUSH: &str = "the push service received nothing";
const NEVER_FORGOTTEN: &str = "the gone subscription was kept";
const JSON_CONTENT_TYPE: &str = "application/json";
const REASON_FIELD: &str = "reason";
const MESSAGE_FIELD: &str = "message";
const DISABLED_REASON: &str = "disabled";
const UNAVAILABLE_REASON: &str = "unavailable";
const LIVE_FIELD: &str = "live";
const LIVE_SCHEMA: u32 = 1;
const KIND_OF_PUSH: &str = "kind";
const GENERATION_FIELD: &str = "generation";
const GEN_FIELD: &str = "gen";
const REV_FIELD: &str = "rev";
const STATE_FIELD: &str = "state";
const REASON_OF_BLOCK: &str = "reason";
const EXPIRES_FIELD: &str = "expires";
const SHELLS_FIELD: &str = "shells";
const TODOS_FIELD: &str = "todos";
const DONE_FIELD: &str = "done";
const FOLLOWS_FIELD: &str = "follows";
const NODE_FIELD: &str = "node";
const SESSION_FIELD: &str = "session";
const WORKING: &str = "working";
const BLOCKED: &str = "blocked";
const ENDED: &str = "ended";
const NODE_PLACEHOLDER: &str = "{node}";
const SESSION_PLACEHOLDER: &str = "{session}";
const LINKED_NODE: &str = "laptop";
const GENERATION_QUERY: &str = "generation";
const NOW_SECONDS: i64 = 1_795_000_000;
const NOW_MILLIS: u64 = 1_795_000_000_000;
const TODO_TEXT: &str = "step";
const TODOS: usize = 3;
const SECONDS_PER_DAY: i64 = 24 * 60 * 60;
const SECONDS_PER_MINUTE: i64 = 60;
const MINUTES_PER_DAY: i64 = 24 * 60;
const QUIET_MARGIN_MINUTES: i64 = 60;
const SNOOZE_MILLIS: i64 = 60 * 60 * 1000;
const START_FIELD: &str = "start";
const END_FIELD: &str = "end";
const TIME_ZONE_FIELD: &str = "time_zone";
const UTC: &str = "UTC";
const QUIET_HOURS_FIELD: &str = "quiet_hours";
const COMPLETIONS_FIELD: &str = "completions";
const DIGEST: &str = "digest";
const SILENT: &str = "silent";
const MUTED_FIELD: &str = "muted";
const SNOOZED_UNTIL_FIELD: &str = "snoozed_until";
const QUIET_FIELD: &str = "quiet";
const CURSOR_FIELD: &str = "cursor";
const ALERTS_FIELD: &str = "alerts";
const RESOLVED_FIELD: &str = "resolved";
const PAYLOAD_FIELD: &str = "payload";
const PERMISSION_ALERT: &str = "permission";
const FAILED_ALERT: &str = "failed";
const APP_ALERT: &str = "app";
const NOTICE_APP: &str = "ci";
const NOTICE_TITLE: &str = "main";
const NOTICE_HEADLINE: &str = "ci · main";
const NOTICE_TEXT: &str = "main is green again\nAll 3 checks passed.";
const NOTICE_URL: &str = "caudra://app/ci";
const AFTER_QUERY: &str = "after";
const SECOND_DEVICE_PATH: &str = "/second";
/// Every change is sent at once, and a turn ends soon after it rests.
const FAST: Timing = Timing {
    spacing: Duration::ZERO,
    end_grace: Duration::from_millis(50),
    ..Timing::STANDARD
};

/// A push as the service received it.
pub(super) struct Received {
    headers: HeaderMap,
    body: Vec<u8>,
    _respond: Option<oneshot::Sender<()>>,
}

/// A push service on loopback under a certificate of its own.
pub(super) struct PushService {
    pub(super) endpoint: String,
    pub(super) roots: String,
    pub(super) received: Receiver<Received>,
    _runtime: Runtime,
}

impl PushService {
    /// Answers each push with the next of `answers`, then with 201.
    fn start(answers: Vec<StatusCode>) -> Self {
        Self::start_with_hold(answers, false)
    }

    pub(super) fn start_held(answers: Vec<StatusCode>) -> Self {
        Self::start_with_hold(answers, true)
    }

    fn start_with_hold(answers: Vec<StatusCode>, hold: bool) -> Self {
        let certificate = generate_simple_self_signed(vec![LOOPBACK.to_string()]).unwrap();
        let config = Arc::new(
            ServerConfig::builder_with_provider(crypto_provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![certificate.cert.der().clone()],
                    PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
                )
                .unwrap(),
        );
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime.block_on(TcpListener::bind((LOOPBACK, 0))).unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, received) = mpsc::channel();
        let answers = Arc::new(Mutex::new(VecDeque::from(answers)));
        runtime.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = TlsAcceptor::from(Arc::clone(&config));
                let (sent, answers) = (sent.clone(), Arc::clone(&answers));
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let service = service_fn(move |request: Request<Incoming>| {
                        let (sent, answers) = (sent.clone(), Arc::clone(&answers));
                        async move {
                            let (parts, body) = request.into_parts();
                            let body = to_bytes(Body::new(body), usize::MAX).await.unwrap();
                            let status = answers
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .pop_front()
                                .unwrap_or(StatusCode::CREATED);
                            let (respond, resume) = oneshot::channel();
                            sent.send(Received {
                                headers: parts.headers,
                                body: body.to_vec(),
                                _respond: hold.then_some(respond),
                            })
                            .unwrap();
                            if hold {
                                let _ = resume.await;
                            }
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(status)
                                    .header(RETRY_AFTER, RETRY_IMMEDIATELY)
                                    .body(Body::empty())
                                    .unwrap(),
                            )
                        }
                    });
                    http1::Builder::new()
                        .serve_connection(TokioIo::new(tls), service)
                        .await
                        .unwrap();
                });
            }
        });
        Self {
            endpoint: format!("https://{address}/push/{CAPABILITY}"),
            roots: certificate.cert.pem(),
            received,
            _runtime: runtime,
        }
    }

    fn access(&self) -> Access {
        Access {
            push: Some(PushConfig::default()),
            push_roots: Some(self.roots.clone()),
            ..Access::default()
        }
    }
}

/// An app's half of a subscription: the key and secret a push is
/// encrypted to.
pub(super) struct Subscriber {
    private: EphemeralPrivateKey,
    public: Vec<u8>,
}

impl Subscriber {
    pub(super) fn new() -> Self {
        let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public = private.compute_public_key().unwrap().as_ref().to_vec();
        Self { private, public }
    }

    pub(super) fn registration(&self, endpoint: &str) -> Value {
        registration(
            endpoint,
            &URL_SAFE_NO_PAD.encode(&self.public),
            UNIFIED_PUSH,
        )
    }

    /// A registration whose app renders the live card.
    fn live_registration(&self, endpoint: &str) -> Value {
        let mut registration = self.registration(endpoint);
        registration[LIVE_FIELD] = json!(LIVE_SCHEMA);
        registration
    }

    /// The payload of `pushed`, as the app reads it.
    fn read(self, pushed: &Received) -> Value {
        serde_json::from_slice(&open(&pushed.body, self.private, &self.public, &AUTH)).unwrap()
    }
}

fn registration(endpoint: &str, p256dh: &str, kind: &str) -> Value {
    json!({
        ENDPOINT_FIELD: endpoint,
        P256DH_FIELD: p256dh,
        AUTH_FIELD: URL_SAFE_NO_PAD.encode(AUTH),
        KIND_FIELD: kind,
    })
}

fn fresh_key() -> String {
    URL_SAFE_NO_PAD.encode(Subscriber::new().public)
}

fn subscribe(server: &TestServer, token: &str, registration: &Value) {
    let reply = server.send(Method::PUT, SELF_PUSH_PATH, |request| {
        request.bearer_auth(token).json(registration)
    });
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
}

/// The push service host the device list shows for the device of `token`.
fn listed_service(server: &TestServer, token: &str) -> Value {
    let reply = server.send(Method::GET, DEVICES_PATH, |request| {
        request.bearer_auth(token)
    });
    let listed: Vec<Value> = serde_json::from_str(&reply.body).unwrap();
    listed
        .into_iter()
        .find(|device| device[CURRENT_FIELD] == Value::Bool(true))
        .unwrap()[PUSH_FIELD]
        .clone()
}

fn working(status: &StatusFeed, session: SessionId, state: PaneState) {
    status.hosted(session, Activity::new(state, Vec::new(), Vec::new()));
}

#[test_case(())]
fn alert_answer_to_a_closed_session_is_stale(_: ()) {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let path = super::ANSWER_PATH.replace("{session}", &SessionId::generate().to_string());
    let token = server.device_token();
    let answer = json!({"action": "deny", "request": caudra_storage::id::RequestId::generate()});
    let reply = server.send(Method::POST, &path, |request| {
        request.bearer_auth(&token).json(&answer)
    });
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
}

#[test_case(false, StatusCode::UNAUTHORIZED; "signed_out")]
#[test_case(true, StatusCode::CONFLICT; "not_registered")]
fn test_push_requires_subscription(signed_in: bool, expected: StatusCode) {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let token = signed_in.then(|| server.device_token());
    let reply = server.send(Method::POST, TEST_PUSH_PATH, |request| match token {
        Some(ref token) => request.bearer_auth(token),
        None => request,
    });
    assert_eq!(reply.status, expected, "{}", reply.body);
}

#[test_case(StatusCode::CREATED, TestOutcome::Accepted, true; "accepted")]
#[test_case(StatusCode::BAD_REQUEST, TestOutcome::Rejected, false; "rejected")]
fn test_push_reports_acceptance_and_limits_repeats(
    upstream: StatusCode,
    outcome: TestOutcome,
    accepted: bool,
) {
    let service = PushService::start(vec![upstream]);
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();
    let held_endpoint = || {
        let status = server.send(Method::GET, SELF_PUSH_PATH, |request| {
            request.bearer_auth(&token)
        });
        serde_json::from_str::<PushStatus>(&status.body).unwrap()
    };
    assert_eq!(held_endpoint().endpoint, None);
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));
    let send = || {
        server.send(Method::POST, TEST_PUSH_PATH, |request| {
            request
                .bearer_auth(&token)
                .json(&json!({PROBE_FIELD: PROBE}))
        })
    };
    let reply = send();
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let receipt: TestReceipt = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(receipt.status, outcome);
    assert_eq!(receipt.last_accepted.is_some(), accepted);
    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    let payload = subscriber.read(&pushed);
    assert_eq!(payload[BODY_FIELD], TEST_BODY);
    assert_eq!(payload[URL_FIELD], TEST_URL);
    assert_eq!(payload[PROBE_FIELD], PROBE);
    let status = held_endpoint();
    assert_eq!(status.last_accepted, receipt.last_accepted);
    assert_eq!(status.endpoint.as_deref(), Some(service.endpoint.as_str()));
    assert_eq!(send().status, StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn test_push_without_a_body_carries_no_probe() {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));
    let reply = server.send(Method::POST, TEST_PUSH_PATH, |request| {
        request.bearer_auth(&token)
    });
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    assert_eq!(subscriber.read(&pushed).get(PROBE_FIELD), None);
}

#[test_case(json!({PROBE_FIELD: ""}) ; "empty")]
#[test_case(json!({PROBE_FIELD: "a".repeat(65)}) ; "too_long")]
#[test_case(json!({PROBE_FIELD: "no spaces"}) ; "outside_the_alphabet")]
#[test_case(json!({PROBE_FIELD: 7}) ; "not_a_string")]
#[test_case(json!({PROBE_FIELD: PROBE, "extra": true}) ; "unknown_field")]
fn test_push_refuses_an_unreadable_probe(body: Value) {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();
    subscribe(
        &server,
        &token,
        &Subscriber::new().registration(&service.endpoint),
    );
    let reply = server.send(Method::POST, TEST_PUSH_PATH, |request| {
        request.bearer_auth(&token).json(&body)
    });
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.body, UNREADABLE_PROBE);
    assert!(service.received.try_recv().is_err());
}

#[test]
fn push_permission_ask_reaches_a_device_without_an_open_socket() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let session = SessionId::generate();
    working(&status, session, PaneState::Working);
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));

    working(&status, session, PERMISSION);

    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    let headers = &pushed.headers;
    assert_eq!(headers[TTL], KEEP_FOR.as_secs().to_string().as_str());
    assert_eq!(headers[URGENCY], URGENCY_HIGH);
    assert_eq!(headers[CONTENT_ENCODING], AES128GCM);
    assert_eq!(headers[TOPIC].len(), TOPIC_CHARS);
    assert!(
        headers[AUTHORIZATION]
            .to_str()
            .unwrap()
            .starts_with(VAPID_SCHEME)
    );
    let payload = subscriber.read(&pushed);
    assert_eq!(payload[ID_FIELD], session.to_string());
    assert_eq!(payload[TITLE_FIELD], UNTITLED);
    assert_eq!(payload[BODY_FIELD], PERMISSION_BODY);
    assert_eq!(
        payload[URL_FIELD],
        format!("{APP_URL_PREFIX}{SELF_NODE}{SESSION_SEGMENT}{session}")
    );
}

#[test]
fn push_turn_finished_reaches_a_device_however_fast_the_turn_ran() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let session = SessionId::generate();
    working(&status, session, PaneState::Idle);
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));

    working(&status, session, PaneState::Working);
    working(&status, session, PaneState::Idle);

    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    assert_eq!(subscriber.read(&pushed)[BODY_FIELD], FINISHED_BODY);
}

/// The session rests a moment as its last background job ends, before the
/// run that delivers the job's result starts, which ends no turn.
#[test]
fn push_turn_finished_waits_for_the_run_its_last_background_job_starts() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let session = SessionId::generate();
    working(&status, session, PaneState::Idle);
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));

    doing(&status, session, PaneState::Working, 1, 0);
    working(&status, session, PaneState::Idle);
    working(&status, session, PaneState::Working);
    working(&status, session, PaneState::Idle);

    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    assert_eq!(subscriber.read(&pushed)[BODY_FIELD], FINISHED_BODY);
    assert!(service.received.recv_timeout(FINISH_GRACE * 2).is_err());
}

/// An app paired twice with one server registers the same endpoint for both
/// of its devices, as the iOS relay hands out one endpoint per phone and
/// server key. The later registration takes the endpoint, so the phone hears
/// each event once, encrypted to the keys it registered last.
#[test]
fn push_reaches_an_endpoint_two_devices_share_once() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let session = SessionId::generate();
    working(&status, session, PaneState::Idle);
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let (earlier, later) = (server.device_token(), server.device_token());
    subscribe(
        &server,
        &earlier,
        &Subscriber::new().registration(&service.endpoint),
    );
    let subscriber = Subscriber::new();
    subscribe(&server, &later, &subscriber.registration(&service.endpoint));

    working(&status, session, PaneState::Working);
    working(&status, session, PaneState::Idle);

    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    assert_eq!(subscriber.read(&pushed)[BODY_FIELD], FINISHED_BODY);
    assert!(listed_service(&server, &earlier).is_null());
    assert_eq!(
        server
            .server
            .auth
            .devices()
            .push_registrations(Timestamp::now())
            .len(),
        1
    );
}

#[test]
fn push_gone_forgets_the_subscription() {
    let service = PushService::start(vec![StatusCode::GONE]);
    let status = no_status();
    let session = SessionId::generate();
    working(&status, session, PaneState::Working);
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    subscribe(
        &server,
        &token,
        &Subscriber::new().registration(&service.endpoint),
    );

    working(&status, session, PaneState::Done);

    service.received.recv_timeout(WAIT).expect(NO_PUSH);
    let deadline = Instant::now() + WAIT;
    while !listed_service(&server, &token).is_null() {
        assert!(Instant::now() < deadline, "{NEVER_FORGOTTEN}");
        thread::sleep(POLL);
    }
}

#[test]
fn push_subscription_goes_with_its_device() {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();
    let registration = Subscriber::new().registration(NTFY_ENDPOINT);

    subscribe(&server, &token, &registration);
    let restarted = server.restart_with_access(service.access());
    assert_eq!(listed_service(&restarted, &token), NTFY_HOST);
    let dropped = restarted.send(Method::DELETE, SELF_PUSH_PATH, |request| {
        request.bearer_auth(&token)
    });
    assert_eq!(dropped.status, StatusCode::NO_CONTENT, "{}", dropped.body);
    assert!(listed_service(&restarted, &token).is_null());
    subscribe(&restarted, &token, &registration);
    restarted.sign_out(&restarted.device_id(&token));

    let devices = restarted.server.auth.devices();
    assert!(devices.push_registrations(Timestamp::now()).is_empty());
}

#[test_case(registration(PLAIN_ENDPOINT, &fresh_key(), UNIFIED_PUSH), None ; "plain_http_endpoint")]
#[test_case(registration(NTFY_ENDPOINT, GARBLED, UNIFIED_PUSH), None ; "garbled_key")]
#[test_case(registration(NTFY_ENDPOINT, &fresh_key(), UNKNOWN_KIND), Some(UNREADABLE_SUBSCRIPTION) ; "unknown_kind")]
#[test_case(json!({ ENDPOINT_FIELD: NTFY_ENDPOINT }), Some(UNREADABLE_SUBSCRIPTION) ; "missing_keys")]
fn push_subscription_refused(registration: Value, said: Option<&str>) {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();

    let reply = server.send(Method::PUT, SELF_PUSH_PATH, |request| {
        request.bearer_auth(&token).json(&registration)
    });

    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    if let Some(said) = said {
        assert_eq!(reply.body, said);
    }
    assert!(listed_service(&server, &token).is_null());
}

#[test]
fn push_subscription_needs_a_device() {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let secret = server.server.secret().expose().to_owned();

    let reply = server.send(Method::PUT, SELF_PUSH_PATH, |request| {
        request
            .bearer_auth(secret)
            .json(&Subscriber::new().registration(NTFY_ENDPOINT))
    });

    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.body, NOT_A_DEVICE);
}

#[test]
fn push_vapid_key_is_an_uncompressed_point() {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();

    let reply = server.send(Method::GET, VAPID_PATH, |request| {
        request.bearer_auth(&token)
    });

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    let key = URL_SAFE_NO_PAD
        .decode(body[PUBLIC_KEY_FIELD].as_str().unwrap())
        .unwrap();
    assert_eq!(key.len(), PUBLIC_KEY_BYTES);
    assert_eq!(key[0], UNCOMPRESSED_POINT);
}

#[test_case(Method::GET, VAPID_PATH, PushOff::Disabled ; "vapid_disabled")]
#[test_case(Method::PUT, SELF_PUSH_PATH, PushOff::Disabled ; "subscribe_disabled")]
#[test_case(Method::POST, TEST_PUSH_PATH, PushOff::Disabled ; "test_push_disabled")]
#[test_case(Method::DELETE, SELF_PUSH_PATH, PushOff::Disabled ; "unsubscribe_disabled")]
#[test_case(Method::GET, FOLLOWS_PATH, PushOff::Disabled ; "follows_disabled")]
#[test_case(Method::PUT, FOLLOW_PATH, PushOff::Disabled ; "follow_disabled")]
#[test_case(Method::DELETE, FOLLOW_PATH, PushOff::Disabled ; "unfollow_disabled")]
#[test_case(Method::GET, MISSED_PATH, PushOff::Disabled ; "missed_disabled")]
#[test_case(Method::GET, MISSED_PATH, PushOff::Unavailable ; "missed_unavailable")]
#[test_case(Method::GET, VAPID_PATH, PushOff::Unavailable ; "vapid_unavailable")]
#[test_case(Method::PUT, SELF_PUSH_PATH, PushOff::Unavailable ; "subscribe_unavailable")]
#[test_case(Method::DELETE, SELF_PUSH_PATH, PushOff::Unavailable ; "unsubscribe_unavailable")]
fn push_routes_answer_off(method: Method, path: &str, off: PushOff) {
    let server = TestServer::start();
    let token = server.device_token();
    let keys = server
        .state_dir
        .persistent_path()
        .join(SERVE_DIRECTORY)
        .join(KEY_DIRECTORY);
    let (server, reason, message) = match off {
        PushOff::Disabled => (server, DISABLED_REASON, PUSH_DISABLED),
        PushOff::Unavailable => {
            fs::write(&keys, GARBLED).unwrap();
            (
                server.restart_with_access(Access {
                    push: Some(PushConfig::default()),
                    ..Access::default()
                }),
                UNAVAILABLE_REASON,
                PUSH_UNAVAILABLE,
            )
        }
    };

    let reply = server.send(method, path, |request| {
        request
            .bearer_auth(&token)
            .json(&Subscriber::new().registration(NTFY_ENDPOINT))
    });

    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(reply.headers[CONTENT_TYPE], JSON_CONTENT_TYPE);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        json!({
            REASON_FIELD: reason,
            MESSAGE_FIELD: message,
        })
    );
    if matches!(off, PushOff::Disabled) {
        assert!(!keys.exists());
    }
}

fn fixed_clock() -> Timestamp {
    Timestamp::from_second(NOW_SECONDS).unwrap()
}

fn follow_path(node: &str, session: SessionId) -> String {
    FOLLOW_PATH
        .replace(NODE_PLACEHOLDER, node)
        .replace(SESSION_PLACEHOLDER, &session.to_string())
}

fn follow(server: &TestServer, token: &str, node: &str, session: SessionId) -> (StatusCode, Value) {
    let reply = server.send(Method::PUT, &follow_path(node, session), |request| {
        request.bearer_auth(token)
    });
    let body = serde_json::from_str(&reply.body).unwrap_or(Value::String(reply.body));
    (reply.status, body)
}

fn followed(server: &TestServer, token: &str) -> Value {
    let reply = server.send(Method::GET, FOLLOWS_PATH, |request| {
        request.bearer_auth(token)
    });
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str::<Value>(&reply.body).unwrap()[FOLLOWS_FIELD].clone()
}

fn todos(done: usize) -> TodoSummary {
    let states: Vec<TodoState> = (0..TODOS)
        .map(|index| {
            if index < done {
                TodoState::Completed
            } else {
                TodoState::Pending
            }
        })
        .collect();
    TodoSummary::of(&states, |state| (TODO_TEXT, *state))
}

/// `count` shell commands a turn runs.
fn running_shells(count: usize) -> Vec<PaneShell> {
    (0..count)
        .map(|call| PaneShell {
            call_id: format!("call-{call}"),
            subagent: None,
            task: None,
            started_at_ms: 0,
        })
        .collect()
}

fn doing(status: &StatusFeed, session: SessionId, state: PaneState, shells: usize, done: usize) {
    status.hosted(
        session,
        Activity {
            todos: Some(todos(done)),
            ..Activity::new(state, Vec::new(), running_shells(shells))
        },
    );
}

/// A live notifier on its own follows, paced by [`FAST`] and dated by
/// [`fixed_clock`], pushing to `service`.
fn live_notifier(
    server: &TestServer,
    service: &PushService,
    feed: &StatusFeed,
    stop: &CancellationToken,
) -> (Arc<Live>, Runtime) {
    let live = Arc::new(Live::new(
        feed.clone(),
        None,
        server.state_dir.clone(),
        FAST,
        fixed_clock,
    ));
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let push = WebPush::local(server.state_dir.persistent_path(), service.roots.clone()).unwrap();
    let _context = runtime.enter();
    LiveNotifier::new(
        Arc::clone(&live),
        Arc::new(push),
        Arc::clone(server.server.auth.devices()),
    )
    .start(stop.clone());
    (live, runtime)
}

/// Gives device `device` a fresh subscription, as each can open one push.
fn resubscribe(server: &TestServer, device: &DeviceId, endpoint: &str) -> Subscriber {
    let subscriber = Subscriber::new();
    let registration: Registration =
        serde_json::from_value(subscriber.live_registration(endpoint)).unwrap();
    assert!(
        server
            .server
            .auth
            .devices()
            .set_push(device, Some(registration), Timestamp::now())
            .unwrap()
    );
    subscriber
}

#[test]
fn live_push_follows_a_turn_to_its_end() {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();
    let device = DeviceId::try_from(server.device_id(&token)).unwrap();
    let feed = no_status();
    let stop = CancellationToken::new();
    let (live, _runtime) = live_notifier(&server, &service, &feed, &stop);
    let session = SessionId::generate();
    let subscriber = resubscribe(&server, &device, &service.endpoint);
    doing(&feed, session, PaneState::Idle, 0, 0);
    let generation = live
        .follow(FollowKey {
            device: device.clone(),
            node: SELF_NODE.to_owned(),
            session,
        })
        .unwrap();

    doing(&feed, session, PaneState::Working, 1, 0);
    let first = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    let started = subscriber.read(&first);
    let subscriber = resubscribe(&server, &device, &service.endpoint);
    doing(&feed, session, PERMISSION, 1, 1);
    let second = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    let progressed = subscriber.read(&second);
    let subscriber = resubscribe(&server, &device, &service.endpoint);
    doing(&feed, session, PaneState::Idle, 0, TODOS);
    let last = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    let ended = subscriber.read(&last);

    let live_topic = topic(SELF_NODE, session);
    for (pushed, urgency) in [
        (&first, URGENCY_HIGH),
        (&second, URGENCY_HIGH),
        (&last, URGENCY_HIGH),
    ] {
        assert_eq!(pushed.headers[TTL], LIVE_TTL.as_secs().to_string().as_str());
        assert_eq!(pushed.headers[URGENCY], urgency);
        assert_eq!(pushed.headers[TOPIC], live_topic.0.as_str());
    }
    assert_ne!(live_topic, Topic::of(&session.to_string()));
    assert_eq!(started[KIND_OF_PUSH], LIVE_KIND);
    assert_eq!(started[GEN_FIELD], generation);
    assert_eq!(started[REV_FIELD], NOW_MILLIS);
    assert_eq!(
        started[EXPIRES_FIELD],
        NOW_SECONDS + i64::try_from(FAST.lease.as_secs()).unwrap()
    );
    assert_eq!(started[STATE_FIELD], WORKING);
    assert_eq!(started[SHELLS_FIELD], 1);
    assert_eq!(started[TITLE_FIELD], UNTITLED);
    assert_eq!(started[TODOS_FIELD][DONE_FIELD], 0);
    assert_eq!(progressed[REV_FIELD], NOW_MILLIS + 1);
    assert_eq!(progressed[STATE_FIELD], BLOCKED);
    assert_eq!(progressed[REASON_OF_BLOCK], PERMISSION_REASON);
    assert_eq!(progressed[TODOS_FIELD][DONE_FIELD], 1);
    assert_eq!(ended[STATE_FIELD], ENDED);
    assert_eq!(ended[GEN_FIELD], generation);
    assert_eq!(ended[TODOS_FIELD][DONE_FIELD], TODOS);
    assert!(live.followed(&device).is_empty());
    stop.cancel();
}

#[test]
fn live_pushes_leave_the_alert_budget_alone() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let sessions = [SessionId::generate(), SessionId::generate()];
    for session in sessions {
        doing(&status, session, PaneState::Working, 0, 0);
    }
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();
    let device = DeviceId::try_from(server.device_id(&token)).unwrap();
    let stop = CancellationToken::new();
    let rig = Rig::start(&server, &service, &status, &stop);
    let live = rig.push_live(&stop);
    let subscriber = Subscriber::new();
    subscribe(
        &server,
        &token,
        &subscriber.live_registration(&service.endpoint),
    );
    for session in sessions {
        live.follow(FollowKey {
            device: device.clone(),
            node: SELF_NODE.to_owned(),
            session,
        })
        .unwrap();
    }

    for shells in 1..=ASK_BURST + 1 {
        for session in sessions {
            doing(&status, session, PaneState::Working, shells, 0);
            let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
            assert_eq!(pushed.headers[TTL], LIVE_TTL.as_secs().to_string().as_str());
        }
    }
    doing(&status, sessions[0], PERMISSION, 0, 0);

    let alert = iter::from_fn(|| service.received.recv_timeout(WAIT).ok())
        .find(|pushed| pushed.headers[TTL] == KEEP_FOR.as_secs().to_string().as_str())
        .expect(NO_PUSH);
    assert_eq!(subscriber.read(&alert)[BODY_FIELD], PERMISSION_BODY);
    stop.cancel();
}

#[test]
fn follow_api_follows_a_known_session_and_unfollows_by_generation() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let session = SessionId::generate();
    doing(&status, session, PaneState::Idle, 0, 0);
    let server = TestServer::start_with_access_and_status(service.access(), status);
    let token = server.device_token();

    let (unknown, said) = follow(&server, &token, SELF_NODE, SessionId::generate());
    let (unlinked, _) = follow(&server, &token, LINKED_NODE, session);
    let (first, older) = follow(&server, &token, SELF_NODE, session);
    let (again, newer) = follow(&server, &token, SELF_NODE, session);
    let listed = followed(&server, &token);
    let unfollow = |generation: &Value| {
        let path = format!(
            "{}?{GENERATION_QUERY}={generation}",
            follow_path(SELF_NODE, session)
        );
        server.send(Method::DELETE, &path, |request| request.bearer_auth(&token))
    };
    let stale = unfollow(&older[GENERATION_FIELD]);
    let current = unfollow(&newer[GENERATION_FIELD]);

    assert_eq!(unknown, StatusCode::NOT_FOUND);
    assert_eq!(said, UNKNOWN_SESSION);
    assert_eq!(unlinked, StatusCode::NOT_FOUND);
    assert_eq!(first, StatusCode::OK);
    assert_eq!(again, StatusCode::OK);
    assert!(newer[GENERATION_FIELD].as_u64() > older[GENERATION_FIELD].as_u64());
    assert_eq!(
        listed,
        json!([{
            NODE_FIELD: SELF_NODE,
            SESSION_FIELD: session.to_string(),
            GENERATION_FIELD: newer[GENERATION_FIELD],
        }])
    );
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(stale.body, NEWER_FOLLOW);
    assert_eq!(current.status, StatusCode::NO_CONTENT);
    assert_eq!(followed(&server, &token), json!([]));
}

#[test]
fn follow_api_holds_a_device_to_its_follows() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let sessions: Vec<SessionId> = (0..=MAX_FOLLOWS).map(|_| SessionId::generate()).collect();
    for &session in &sessions {
        doing(&status, session, PaneState::Idle, 0, 0);
    }
    let server = TestServer::start_with_access_and_status(service.access(), status);
    let token = server.device_token();
    let other = server.device_token();

    for &session in &sessions[..MAX_FOLLOWS] {
        assert_eq!(
            follow(&server, &token, SELF_NODE, session).0,
            StatusCode::OK
        );
    }
    let (refused, said) = follow(&server, &token, SELF_NODE, sessions[MAX_FOLLOWS]);
    let (elsewhere, _) = follow(&server, &other, SELF_NODE, sessions[MAX_FOLLOWS]);

    assert_eq!(refused, StatusCode::CONFLICT);
    assert_eq!(said[REASON_FIELD], TOO_MANY_FOLLOWS);
    assert_eq!(elsewhere, StatusCode::OK);
    assert_eq!(followed(&server, &other).as_array().unwrap().len(), 1);
}

#[test_case(Method::PUT ; "follow")]
#[test_case(Method::GET ; "list")]
#[test_case(Method::DELETE ; "unfollow")]
fn follow_api_needs_a_device(method: Method) {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let session = SessionId::generate();
    doing(&status, session, PaneState::Idle, 0, 0);
    let server = TestServer::start_with_access_and_status(service.access(), status);
    let secret = server.server.secret().expose().to_owned();
    let path = match method {
        Method::GET => FOLLOWS_PATH.to_owned(),
        _ => follow_path(SELF_NODE, session),
    };

    let reply = server.send(method, &path, |request| request.bearer_auth(secret));

    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.body, NOT_A_DEVICE);
}

/// Quiet hours in UTC from an hour before now to an hour after.
fn quiet_hours_around_now() -> Value {
    let minute = Timestamp::now().as_second().rem_euclid(SECONDS_PER_DAY) / SECONDS_PER_MINUTE;
    json!({
        START_FIELD: (minute + MINUTES_PER_DAY - QUIET_MARGIN_MINUTES) % MINUTES_PER_DAY,
        END_FIELD: (minute + QUIET_MARGIN_MINUTES) % MINUTES_PER_DAY,
        TIME_ZONE_FIELD: UTC,
    })
}

fn set_notifications(server: &TestServer, token: &str, path: &str, body: &Value) {
    let reply = server.send(Method::PUT, path, |request| {
        request.bearer_auth(token).json(body)
    });
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
}

#[test_case(json!({QUIET_HOURS_FIELD: quiet_hours_around_now()}) ; "quiet_hours")]
#[test_case(json!({COMPLETIONS_FIELD: DIGEST}) ; "digest")]
fn an_ask_after_a_burst_of_finished_turns_comes_through_first(policy: Value) {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let finishing: Vec<SessionId> = iter::repeat_with(SessionId::generate)
        .take(ASK_BURST)
        .collect();
    let asking = SessionId::generate();
    for session in finishing.iter().chain([&asking]) {
        working(&status, *session, PaneState::Idle);
    }
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));
    set_notifications(&server, &token, NOTIFICATIONS_PATH, &policy);

    for session in &finishing {
        working(&status, *session, PaneState::Working);
        working(&status, *session, PaneState::Idle);
    }
    working(&status, asking, PaneState::Working);
    working(&status, asking, PERMISSION);

    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    assert_eq!(pushed.headers[URGENCY], URGENCY_HIGH);
    let payload = subscriber.read(&pushed);
    assert_eq!(payload[ID_FIELD], asking.to_string());
    assert_eq!(payload[BODY_FIELD], PERMISSION_BODY);
}

#[test]
fn asks_between_finished_turns_all_come_through() {
    const ROUNDS: usize = 3;
    const FINISHED_PER_ROUND: usize = 2;
    let service = PushService::start(Vec::new());
    let status = no_status();
    let rounds: Vec<(Vec<SessionId>, SessionId)> = iter::repeat_with(|| {
        (
            iter::repeat_with(SessionId::generate)
                .take(FINISHED_PER_ROUND)
                .collect(),
            SessionId::generate(),
        )
    })
    .take(ROUNDS)
    .collect();
    for (finishing, asking) in &rounds {
        for session in finishing.iter().chain([asking]) {
            working(&status, *session, PaneState::Working);
        }
    }
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));

    for (finishing, asking) in &rounds {
        for session in finishing {
            working(&status, *session, PaneState::Idle);
        }
        working(&status, *asking, PERMISSION);
    }

    let asked: Vec<Topic> = rounds
        .iter()
        .map(|(_, asking)| Topic::of(&asking.to_string()))
        .collect();
    let asks = iter::from_fn(|| service.received.recv_timeout(WAIT).ok())
        .take(ROUTINE_BURST + ROUNDS)
        .filter(|pushed| {
            asked
                .iter()
                .any(|topic| pushed.headers[TOPIC] == topic.0.as_str())
        })
        .count();
    assert_eq!(asks, ROUNDS);
}

#[test_case(json!({MUTED_FIELD: true}) ; "muted")]
#[test_case(json!({SNOOZED_UNTIL_FIELD: Timestamp::now().as_millisecond() + SNOOZE_MILLIS}) ; "snoozed")]
fn a_silenced_session_never_pushes(setting: Value) {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let silenced = SessionId::generate();
    let other = SessionId::generate();
    for session in [silenced, other] {
        working(&status, session, PaneState::Working);
    }
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));
    let path = SESSION_NOTIFICATIONS_PATH
        .replace(NODE_PLACEHOLDER, SELF_NODE)
        .replace(SESSION_PLACEHOLDER, &silenced.to_string());
    set_notifications(&server, &token, &path, &setting);

    working(&status, silenced, PERMISSION);
    working(&status, other, PERMISSION);

    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    assert_eq!(subscriber.read(&pushed)[ID_FIELD], other.to_string());
}

#[test]
fn a_quiet_finish_is_marked_and_not_urgent() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let session = SessionId::generate();
    working(&status, session, PaneState::Idle);
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));
    set_notifications(
        &server,
        &token,
        NOTIFICATIONS_PATH,
        &json!({COMPLETIONS_FIELD: SILENT}),
    );

    working(&status, session, PaneState::Working);
    working(&status, session, PaneState::Idle);

    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    assert_eq!(pushed.headers[URGENCY], URGENCY_NORMAL);
    let payload = subscriber.read(&pushed);
    assert_eq!(payload[BODY_FIELD], FINISHED_BODY);
    assert_eq!(payload[QUIET_FIELD], true);
}

/// The alerts the server logged for the device of `token`, after `after`.
fn missed(server: &TestServer, token: &str, after: Option<u64>) -> Value {
    let path = match after {
        Some(after) => format!("{MISSED_PATH}?{AFTER_QUERY}={after}"),
        None => MISSED_PATH.to_owned(),
    };
    let reply = server.send(Method::GET, &path, |request| request.bearer_auth(token));
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

#[test]
fn missed_push_api_lists_what_was_pushed_after_the_cursor() {
    let service = PushService::start(Vec::new());
    let status = no_status();
    let session = SessionId::generate();
    working(&status, session, PaneState::Working);
    let server = TestServer::start_with_access_and_status(service.access(), status.clone());
    let token = server.device_token();
    let subscriber = Subscriber::new();
    subscribe(&server, &token, &subscriber.registration(&service.endpoint));
    let start = missed(&server, &token, None);
    let before = Timestamp::now().as_second();

    working(&status, session, PERMISSION);

    let pushed = subscriber.read(&service.received.recv_timeout(WAIT).expect(NO_PUSH));
    let cursor = start[CURSOR_FIELD].as_u64().unwrap();
    let listed = missed(&server, &token, Some(cursor));
    let again = missed(&server, &token, None);
    let seq = pushed[SEQ_FIELD].as_u64().unwrap();
    assert_eq!(start[ALERTS_FIELD], json!([]));
    assert!(seq > cursor);
    assert!(pushed[AT_FIELD].as_i64().unwrap() >= before);
    assert_eq!(pushed[ALERT_FIELD], PERMISSION_ALERT);
    assert_eq!(
        listed,
        json!({
            CURSOR_FIELD: seq,
            ALERTS_FIELD: [{
                SEQ_FIELD: seq,
                AT_FIELD: pushed[AT_FIELD],
                RESOLVED_FIELD: false,
                PAYLOAD_FIELD: pushed.clone(),
            }],
        })
    );
    assert_eq!(again, json!({CURSOR_FIELD: seq, ALERTS_FIELD: []}));
    assert_eq!(missed(&server, &token, Some(seq))[ALERTS_FIELD], json!([]));
}

#[test]
fn missed_push_api_without_a_subscription_answers_the_clock() {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let token = server.device_token();
    let now = u64::try_from(Timestamp::now().as_microsecond()).unwrap();

    let answered = missed(&server, &token, Some(0));

    assert!(answered[CURSOR_FIELD].as_u64().unwrap() >= now);
    assert_eq!(answered[ALERTS_FIELD], json!([]));
}

#[test_case(true, StatusCode::FORBIDDEN ; "command_line")]
#[test_case(false, StatusCode::UNAUTHORIZED ; "nobody")]
fn missed_push_api_needs_a_device(command_line: bool, expected: StatusCode) {
    let service = PushService::start(Vec::new());
    let server = TestServer::start_with_access(service.access());
    let secret = server.server.secret().expose().to_owned();

    let reply = server.send(Method::GET, MISSED_PATH, |request| {
        if command_line {
            request.bearer_auth(&secret)
        } else {
            request
        }
    });

    assert_eq!(reply.status, expected);
    if command_line {
        assert_eq!(reply.body, NOT_A_DEVICE);
    }
}

/// A notifier of its own that pushes what `feed` tells to `service`, with
/// the sockets and session settings it reads.
struct Rig {
    push: Arc<WebPush>,
    devices: Arc<Devices>,
    sockets: Arc<Sockets>,
    settings: Arc<DeviceSessions>,
    live: Arc<Live>,
    notices: AppNotices,
    runtime: Runtime,
}

impl Rig {
    fn start(
        server: &TestServer,
        service: &PushService,
        feed: &StatusFeed,
        stop: &CancellationToken,
    ) -> Self {
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let push = Arc::new(
            WebPush::local(server.state_dir.persistent_path(), service.roots.clone()).unwrap(),
        );
        let sockets = Arc::new(Sockets::new(SOCKET_LIMITS));
        let settings = Arc::new(DeviceSessions::load(server.state_dir.persistent_path()));
        let live = Arc::new(Live::new(
            feed.clone(),
            None,
            server.state_dir.clone(),
            FAST,
            Timestamp::now,
        ));
        let _context = runtime.enter();
        let (notices, waiting) = AppNotices::channel();
        Notifier {
            host: echo(),
            live: Arc::clone(&live),
            push: Arc::clone(&push),
            devices: Arc::clone(server.server.auth.devices()),
            device_sessions: Arc::clone(&settings),
            sockets: Arc::clone(&sockets),
            feed: feed.clone(),
            links: None,
            browsers: projects_of(&server.state_dir).browsers(),
        }
        .start(waiting, stop.clone());
        Self {
            push,
            devices: Arc::clone(server.server.auth.devices()),
            sockets,
            settings,
            live,
            notices,
            runtime,
        }
    }

    /// Starts pushing the live card of each session the returned follows
    /// name, through the push and follows the notifier uses, as a server
    /// wires them. Each feed wakes one live notifier per change, so the
    /// server's own must wait on another feed than this one.
    fn push_live(&self, stop: &CancellationToken) -> Arc<Live> {
        let _context = self.runtime.enter();
        LiveNotifier::new(
            Arc::clone(&self.live),
            Arc::clone(&self.push),
            Arc::clone(&self.devices),
        )
        .start(stop.clone());
        Arc::clone(&self.live)
    }

    /// What was logged for `device` at the subscription it holds.
    fn missed(&self, device: &DeviceId) -> Missed {
        self.push
            .ledger
            .missed(&self.devices, device, Some(0), Timestamp::now())
    }

    /// The `(alert, resolved)` of each alert logged for `device`, oldest
    /// first.
    fn logged(&self, device: &DeviceId) -> Vec<(Value, bool)> {
        self.missed(device)
            .alerts
            .into_iter()
            .map(|alert| {
                let payload: Value = serde_json::from_slice(&alert.payload).unwrap();
                (payload[ALERT_FIELD].clone(), alert.resolved)
            })
            .collect()
    }
}

/// A device of `server` subscribed at `endpoint`, as its app is.
fn subscribed_device(server: &TestServer, endpoint: &str) -> (DeviceId, Subscriber) {
    let token = server.device_token();
    let device = DeviceId::try_from(server.device_id(&token)).unwrap();
    let subscriber = resubscribe(server, &device, endpoint);
    (device, subscriber)
}

#[test]
fn alerts_carry_a_growing_seq_and_each_is_logged_as_pushed() {
    let service = PushService::start(Vec::new());
    let server = TestServer::start();
    let feed = no_status();
    let session = SessionId::generate();
    working(&feed, session, PaneState::Working);
    let stop = CancellationToken::new();
    let rig = Rig::start(&server, &service, &feed, &stop);
    let (device, subscriber) = subscribed_device(&server, &service.endpoint);
    let before = Timestamp::now().as_second();

    working(&feed, session, PERMISSION);
    let asked = subscriber.read(&service.received.recv_timeout(WAIT).expect(NO_PUSH));
    working(&feed, session, PaneState::Error);
    service.received.recv_timeout(WAIT).expect(NO_PUSH);

    let missed = rig.missed(&device);
    let logged: Vec<Value> = missed
        .alerts
        .iter()
        .map(|alert| serde_json::from_slice(&alert.payload).unwrap())
        .collect();
    let seqs: Vec<u64> = missed.alerts.iter().map(|alert| alert.stamp.seq).collect();
    assert_eq!(logged[0], asked);
    assert_eq!(
        logged
            .iter()
            .map(|pushed| pushed[SEQ_FIELD].as_u64().unwrap())
            .collect::<Vec<_>>(),
        seqs
    );
    assert!(seqs[0] < seqs[1]);
    assert!(asked[AT_FIELD].as_i64().unwrap() >= before);
    assert!(logged[1][AT_FIELD].as_i64() >= asked[AT_FIELD].as_i64());
    assert_eq!(
        rig.logged(&device),
        [
            (json!(PERMISSION_ALERT), true),
            (json!(FAILED_ALERT), false)
        ]
    );
    stop.cancel();
}

#[derive(Clone, Copy, Debug)]
enum Skipped {
    OpenSocket,
    Muted,
}

/// A device the alert skips gets nothing logged, while another device
/// gets the push.
#[test_case(Skipped::OpenSocket ; "open_socket")]
#[test_case(Skipped::Muted ; "withheld")]
fn nothing_is_logged_for_a_device_an_alert_skips(skipped: Skipped) {
    let service = PushService::start(Vec::new());
    let server = TestServer::start();
    let feed = no_status();
    let session = SessionId::generate();
    working(&feed, session, PaneState::Working);
    let stop = CancellationToken::new();
    let rig = Rig::start(&server, &service, &feed, &stop);
    let (skipping, _) = subscribed_device(&server, &service.endpoint);
    let second = format!("{}{SECOND_DEVICE_PATH}", service.endpoint);
    let (reached, _) = subscribed_device(&server, &second);
    let _socket = match skipped {
        Skipped::OpenSocket => rig
            .sockets
            .held_by(Some(&Principal::Device(skipping.clone()))),
        Skipped::Muted => {
            rig.settings
                .set_session(
                    skipping.clone(),
                    SELF_NODE.to_owned(),
                    session,
                    SessionPolicy {
                        muted: true,
                        snoozed_until: None,
                    },
                    Timestamp::now(),
                    |_| true,
                )
                .unwrap();
            None
        }
    };

    working(&feed, session, PERMISSION);

    service.received.recv_timeout(WAIT).expect(NO_PUSH);
    assert!(rig.logged(&skipping).is_empty());
    assert_eq!(rig.logged(&reached), [(json!(PERMISSION_ALERT), false)]);
    assert!(service.received.try_recv().is_err());
    stop.cancel();
}

#[test_case(false ; "loud")]
#[test_case(true ; "in_quiet_hours")]
fn an_apps_notice_reaches_each_device_under_the_apps_name(quiet: bool) {
    let service = PushService::start(Vec::new());
    let server = TestServer::start();
    let feed = no_status();
    let stop = CancellationToken::new();
    let rig = Rig::start(&server, &service, &feed, &stop);
    let (device, subscriber) = subscribed_device(&server, &service.endpoint);
    if quiet {
        let policy: DevicePolicy =
            serde_json::from_value(json!({QUIET_HOURS_FIELD: quiet_hours_around_now()})).unwrap();
        rig.settings
            .set_policy(device.clone(), policy, Timestamp::now(), |_| true)
            .unwrap();
    }

    rig.notices
        .send(AppNotice {
            app: NOTICE_APP.to_owned(),
            title: NoticeTitle::Handler(Some(NOTICE_TITLE.to_owned())),
            text: NOTICE_TEXT.to_owned(),
        })
        .unwrap();

    let pushed = service.received.recv_timeout(WAIT).expect(NO_PUSH);
    let urgency = if quiet { URGENCY_NORMAL } else { URGENCY_HIGH };
    assert_eq!(pushed.headers[URGENCY], urgency);
    let payload = subscriber.read(&pushed);
    assert_eq!(
        [TITLE_FIELD, BODY_FIELD, URL_FIELD, ALERT_FIELD].map(|field| payload[field].clone()),
        [
            json!(NOTICE_HEADLINE),
            json!(NOTICE_TEXT),
            json!(NOTICE_URL),
            json!(APP_ALERT)
        ]
    );
    assert_eq!(payload[QUIET_FIELD].as_bool().unwrap_or_default(), quiet);
    assert_eq!(rig.logged(&device), [(json!(APP_ALERT), false)]);
    stop.cancel();
}

#[test]
fn nothing_is_logged_for_an_ask_past_the_rate() {
    let service = PushService::start(Vec::new());
    let server = TestServer::start();
    let feed = no_status();
    let asking: Vec<SessionId> = iter::repeat_with(SessionId::generate)
        .take(ASK_BURST + 1)
        .collect();
    let failing = SessionId::generate();
    for session in asking.iter().chain([&failing]) {
        working(&feed, *session, PaneState::Working);
    }
    let stop = CancellationToken::new();
    let rig = Rig::start(&server, &service, &feed, &stop);
    let (device, _) = subscribed_device(&server, &service.endpoint);

    for session in &asking {
        working(&feed, *session, PERMISSION);
    }
    working(&feed, failing, PaneState::Error);

    for _ in 0..=ASK_BURST {
        service.received.recv_timeout(WAIT).expect(NO_PUSH);
    }
    let logged = rig.logged(&device);
    let asks = logged
        .iter()
        .filter(|(alert, _)| *alert == json!(PERMISSION_ALERT))
        .count();
    assert_eq!(asks, ASK_BURST);
    assert_eq!(logged.len(), ASK_BURST + 1);
    stop.cancel();
}
