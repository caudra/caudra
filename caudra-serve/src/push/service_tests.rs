//! The push routes and triggers against a push service on loopback, which
//! reads each push as a subscribed app would.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_config::PushConfig;
use caudra_storage::id::SessionId;
use caudra_terminal_host::status::{BlockKind, PaneState};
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

use super::api::{
    NOT_A_DEVICE, PUSH_DISABLED, PUSH_UNAVAILABLE, PushOff, SELF_PUSH_PATH,
    UNREADABLE_SUBSCRIPTION, VAPID_PATH,
};
use super::encryption::tests::{UNCOMPRESSED_POINT, open};
use super::encryption::{AUTH_BYTES, PUBLIC_KEY_BYTES};
use super::triggers::{
    APP_URL_PREFIX, FINISHED_BODY, KEEP_FOR, PERMISSION_BODY, SESSION_SEGMENT, UNTITLED,
};
use super::vapid::KEY_DIRECTORY;
use super::{AES128GCM, TOPIC, TTL, URGENCY, URGENCY_HIGH};
use crate::Access;
use crate::connect::provider;
use crate::devices::DEVICES_PATH;
use crate::events::{Activity, StatusFeed};
use crate::instance::SERVE_DIRECTORY;
use crate::node::SELF_NODE;
use crate::test_server::{TestServer, no_status};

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
const PERMISSION: PaneState = PaneState::Blocked(Some(BlockKind::Permission));
const NO_PUSH: &str = "the push service received nothing";
const NEVER_FORGOTTEN: &str = "the gone subscription was kept";
const JSON_CONTENT_TYPE: &str = "application/json";
const REASON_FIELD: &str = "reason";
const MESSAGE_FIELD: &str = "message";
const DISABLED_REASON: &str = "disabled";
const UNAVAILABLE_REASON: &str = "unavailable";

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
            ServerConfig::builder_with_provider(provider())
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
#[test_case(Method::DELETE, SELF_PUSH_PATH, PushOff::Disabled ; "unsubscribe_disabled")]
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
