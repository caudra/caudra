//! The push routes a signed-in app calls:
//!
//! - `GET /api/push/vapid` answers `{"public_key": "<base64url>"}`, the
//!   uncompressed P-256 key the app hands its push service as the
//!   application server key.
//! - `PUT /api/devices/self/push` takes `{"endpoint", "p256dh", "auth",
//!   "kind"}`, `kind` one of `unifiedpush`, `fcm` or `apns`, and keeps it as
//!   the calling device's one subscription: 204, or 400 with why the
//!   subscription was refused.
//! - `DELETE /api/devices/self/push` drops it: 204, whether there was one or
//!   not.
//! - `PUT /api/devices/self/follows/{node}/{session}` follows the session
//!   for the live card and answers `{"generation": N}`: 404 for a session
//!   the server does not know, 409 once the device follows
//!   [`MAX_FOLLOWS`](super::follows::MAX_FOLLOWS) others.
//! - `DELETE /api/devices/self/follows/{node}/{session}?generation=N` ends
//!   that follow: 204, or 412 when a newer generation holds the session.
//!   Without `generation`, it ends whichever holds it.
//! - `GET /api/devices/self/follows` lists the device's follows as
//!   `{"follows": [{"node", "session", "generation"}]}`.
//!
//! - `GET /api/devices/self/push` answers `{"last_accepted", "endpoint"}`:
//!   when the push service last accepted a test, and the endpoint the server
//!   holds for the device, or null.
//! - `POST /api/devices/self/push/test` sends the device a test push. An
//!   optional body `{"probe": "<id>"}` puts the id in the push, so the app
//!   can tell that this test arrived.
//! - `GET /api/devices/self/push/missed?after=<seq>` answers `{"cursor",
//!   "alerts": [{"seq", "at", "resolved", "payload"}]}`: the alerts pushed
//!   to the device after `seq`, oldest first, each payload as it was
//!   pushed, and the `seq` to ask after next time. Without `after`, only
//!   the cursor, so an app starts from now.
//!
//! Only a device may call all but the first, as the subscription and the
//! follows go with its sign-in. While `[experimental] push` is off, every
//! route answers 409.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::answers::Choice;
use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use caudra_storage::id::SessionId;
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use super::follows::{FollowKey, Followed, Unfollowed};
use super::{Delivery, Message, Registration, Urgency, WebPush};
use crate::auth::Principal;
use crate::devices::{DeviceId, off_workers};
use crate::lifetime::Lifetime;
use crate::routes::AppState;

pub(crate) const VAPID_PATH: &str = "/api/push/vapid";
pub(crate) const SELF_PUSH_PATH: &str = "/api/devices/self/push";
pub(crate) const TEST_PUSH_PATH: &str = "/api/devices/self/push/test";
pub(super) const TEST_BODY: &str = "Your Caudra server sent this notification.";
pub(crate) const ANSWER_PATH: &str = "/api/devices/self/push/answer/{session}";
pub(crate) const MISSED_PATH: &str = "/api/devices/self/push/missed";
const TEST_INTERVAL: Duration = Duration::from_secs(10);
const TEST_TTL: Duration = Duration::from_secs(60);
const TEST_TITLE: &str = "Caudra test notification";
pub(super) const TEST_URL: &str = "/settings";
const TEST_ID: &str = "push-test";
const NOT_REGISTERED: &str = "Turn on notifications for this server first.";
const MISSING_SUBSCRIPTION: &str = "not_registered";
const LIMITED: &str = "Wait ten seconds before sending another test.";
const MAX_PROBE_LEN: usize = 64;
pub(super) const UNREADABLE_PROBE: &str = "Send no body, or a JSON object with a probe of 1 to 64 letters, digits, dashes or underscores\n";
pub(crate) const FOLLOWS_PATH: &str = "/api/devices/self/follows";
pub(crate) const FOLLOW_PATH: &str = "/api/devices/self/follows/{node}/{session}";
pub(crate) const PUSH_DISABLED: &str = "Push notifications are experimental and off on the running server. Set `push = true` under [experimental] in the global caudra.toml, then restart caudra serve.";
pub(crate) const PUSH_UNAVAILABLE: &str = "Push notifications could not start on the running server, whose output says why. Fix that, then restart caudra serve.";
pub(crate) const NOT_A_DEVICE: &str =
    "Only a signed-in device holds a push subscription; sign in from the app first\n";
pub(crate) const UNREADABLE_SUBSCRIPTION: &str =
    "Send a JSON object with endpoint, p256dh, auth, and kind (unifiedpush, fcm, or apns)\n";
const SIGNED_OUT: &str = "This device was signed out; sign in again\n";
const NOT_SAVED: &str = "The push subscription could not be saved; the server's log says why\n";
pub(crate) const UNKNOWN_SESSION: &str = "No session by that id is open on that node\n";
pub(crate) const NEWER_FOLLOW: &str = "A newer follow holds this session, so it was kept\n";
pub(crate) const TOO_MANY_FOLLOWS: &str = "too_many_follows";

/// Why the server sends no push.
#[derive(Clone, Copy, Debug, Error, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PushOff {
    #[error("{PUSH_DISABLED}")]
    Disabled,
    #[error("{PUSH_UNAVAILABLE}")]
    Unavailable,
}

impl IntoResponse for PushOff {
    fn into_response(self) -> Response {
        (
            StatusCode::CONFLICT,
            Json(Refusal {
                reason: self,
                message: self.to_string(),
            }),
        )
            .into_response()
    }
}

#[derive(Serialize)]
struct Refusal<R> {
    reason: R,
    message: String,
}

#[derive(Serialize)]
struct FollowReply {
    generation: u64,
}

#[derive(Deserialize)]
struct UnfollowQuery {
    generation: Option<u64>,
}

#[derive(Serialize)]
struct FollowsReply {
    follows: Vec<FollowView>,
}

#[derive(Serialize)]
struct FollowView {
    node: String,
    session: SessionId,
    generation: u64,
}

impl From<Followed> for FollowView {
    fn from(followed: Followed) -> Self {
        Self {
            node: followed.node,
            session: followed.session,
            generation: followed.generation,
        }
    }
}

#[derive(Deserialize)]
struct MissedQuery {
    after: Option<u64>,
}

#[derive(Serialize)]
struct MissedReply<'a> {
    cursor: u64,
    alerts: Vec<MissedAlertView<'a>>,
}

#[derive(Serialize)]
struct MissedAlertView<'a> {
    seq: u64,
    at: i64,
    resolved: bool,
    payload: &'a RawValue,
}

#[derive(Serialize)]
struct VapidReply {
    public_key: String,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(VAPID_PATH, get(vapid))
        .route(
            SELF_PUSH_PATH,
            get(push_status).put(subscribe).delete(unsubscribe),
        )
        .route(ANSWER_PATH, post(answer))
        .route(TEST_PUSH_PATH, post(test_push))
        .route(MISSED_PATH, get(missed))
        .route(FOLLOWS_PATH, get(follows))
        .route(FOLLOW_PATH, put(follow).delete(unfollow))
}

fn sender(state: &AppState) -> Result<&Arc<WebPush>, PushOff> {
    state.push.as_ref().map_err(|off| *off)
}

#[derive(Default)]
pub(super) struct TestDeliveries(Mutex<HashMap<DeviceId, TestAttempt>>);

struct TestAttempt {
    signed_out: CancellationToken,
    started: Instant,
    accepted: Option<Timestamp>,
}

impl TestDeliveries {
    fn reserve(&self, id: &DeviceId, signed_out: CancellationToken) -> bool {
        let mut devices = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        devices.retain(|_, attempt| !attempt.signed_out.is_cancelled());
        let now = Instant::now();
        if let Some(last) = devices.get_mut(id) {
            if now.duration_since(last.started) < TEST_INTERVAL {
                return false;
            }
            last.started = now;
        } else {
            devices.insert(
                id.clone(),
                TestAttempt {
                    signed_out,
                    started: now,
                    accepted: None,
                },
            );
        }
        true
    }

    fn accepted(&self, id: &DeviceId) {
        if let Some(attempt) = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(id)
        {
            attempt.accepted = Some(Timestamp::now());
        }
    }

    fn last(&self, id: &DeviceId) -> Option<Timestamp> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)?
            .accepted
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct PushStatus {
    pub(super) last_accepted: Option<Timestamp>,
    /// The endpoint the server holds for the device, which the app compares
    /// with its own.
    pub(super) endpoint: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestRequest {
    probe: String,
}

/// The probe an optional test body names: `Ok(None)` for no body.
fn test_probe(body: &[u8]) -> Result<Option<String>, ()> {
    if body.is_empty() {
        return Ok(None);
    }
    let TestRequest { probe } = serde_json::from_slice(body).map_err(|_| ())?;
    let readable = (1..=MAX_PROBE_LEN).contains(&probe.len())
        && probe
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    readable.then_some(Some(probe)).ok_or(())
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TestOutcome {
    Accepted,
    Gone,
    Retry,
    TooLarge,
    Rejected,
    Failed,
}

#[derive(Serialize, Deserialize)]
pub(super) struct TestReceipt {
    pub(super) status: TestOutcome,
    pub(super) last_accepted: Option<Timestamp>,
}

async fn answer(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path(session): Path<SessionId>,
    Json(answer): Json<Choice>,
) -> Response {
    if let Err(reason) = sender(&state) {
        return reason.into_response();
    }
    if let Err(reason) = device(principal) {
        return reason.into_response();
    }
    let Some(session) = state.host.mobile_session(session).await else {
        return StatusCode::CONFLICT.into_response();
    };
    match tokio::task::spawn_blocking(move || session.answer(answer)).await {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::CONFLICT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
    .into_response()
}

async fn push_status(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let push = match sender(&state) {
        Ok(push) => push,
        Err(off) => return off.into_response(),
    };
    match device(principal) {
        Ok(id) => Json(PushStatus {
            last_accepted: push.tests.last(&id),
            endpoint: state
                .auth
                .devices()
                .push_registration(&id, Timestamp::now())
                .map(|registration| registration.endpoint),
        })
        .into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn test_push(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let push = match sender(&state) {
        Ok(push) => push,
        Err(off) => return off.into_response(),
    };
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(probe) = test_probe(&body) else {
        return (StatusCode::BAD_REQUEST, UNREADABLE_PROBE).into_response();
    };
    let devices = state.auth.devices();
    let now = Timestamp::now();
    let Some(signed_out) = devices.closer(&Principal::Device(id.clone()), now) else {
        return (StatusCode::UNAUTHORIZED, SIGNED_OUT).into_response();
    };
    let Some(registration) = devices.push_registration(&id, now) else {
        return (
            StatusCode::CONFLICT,
            Json(Refusal {
                reason: MISSING_SUBSCRIPTION,
                message: NOT_REGISTERED.to_owned(),
            }),
        )
            .into_response();
    };
    if !push.tests.reserve(&id, signed_out.clone()) {
        return (StatusCode::TOO_MANY_REQUESTS, LIMITED).into_response();
    }
    let mut payload =
        serde_json::json!({"id": TEST_ID, "title": TEST_TITLE, "body": TEST_BODY, "url": TEST_URL});
    if let Some(probe) = probe {
        payload["probe"] = probe.into();
    }
    let payload = payload.to_string();
    let message = Message {
        payload: payload.as_bytes(),
        ttl: TEST_TTL,
        topic: None,
        urgency: Urgency::High,
    };
    let delivery = match registration.subscription() {
        Ok(sub) => tokio::select! {
            biased;
            () = signed_out.cancelled() => return (StatusCode::UNAUTHORIZED, SIGNED_OUT).into_response(),
            delivery = push.send(&sub, &message) => delivery,
        },
        Err(error) => Err(error),
    };
    let status = match delivery {
        Ok(Delivery::Delivered) => {
            push.tests.accepted(&id);
            TestOutcome::Accepted
        }
        Ok(Delivery::Gone) => {
            devices.forget_push(&id, &registration.endpoint);
            TestOutcome::Gone
        }
        Ok(Delivery::Retry { .. }) => TestOutcome::Retry,
        Ok(Delivery::TooLarge) => TestOutcome::TooLarge,
        Ok(Delivery::Rejected { .. }) => TestOutcome::Rejected,
        Err(error) => {
            tracing::warn!(%id, %error, "could not send test push");
            TestOutcome::Failed
        }
    };
    Json(TestReceipt {
        status,
        last_accepted: push.tests.last(&id),
    })
    .into_response()
}

async fn missed(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<MissedQuery>,
) -> Response {
    let push = match sender(&state) {
        Ok(push) => push,
        Err(off) => return off.into_response(),
    };
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let now = Timestamp::now();
    let endpoint = state
        .auth
        .devices()
        .push_registration(&id, now)
        .map(|registration| registration.endpoint);
    let missed = push
        .ledger
        .book()
        .missed(&id, endpoint.as_deref(), query.after, now);
    let alerts = missed
        .alerts
        .iter()
        .filter_map(|alert| match serde_json::from_slice(&alert.payload) {
            Ok(payload) => Some(MissedAlertView {
                seq: alert.stamp.seq,
                at: alert.stamp.at,
                resolved: alert.resolved,
                payload,
            }),
            Err(error) => {
                tracing::error!(device = %id, seq = alert.stamp.seq, %error, "a logged push is not JSON");
                None
            }
        })
        .collect();
    Json(MissedReply {
        cursor: missed.cursor,
        alerts,
    })
    .into_response()
}

fn device(principal: Principal) -> Result<DeviceId, (StatusCode, &'static str)> {
    match principal {
        Principal::Device(id) => Ok(id),
        Principal::Cli | Principal::Hub(_) => Err((StatusCode::FORBIDDEN, NOT_A_DEVICE)),
    }
}

async fn vapid(State(state): State<Arc<AppState>>) -> Response {
    match sender(&state) {
        Ok(push) => Json(VapidReply {
            public_key: push.public_key(),
        })
        .into_response(),
        Err(off) => off.into_response(),
    }
}

async fn subscribe(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Extension(lifetime): Extension<Lifetime>,
    registration: Result<Json<Registration>, JsonRejection>,
) -> Response {
    let push = match sender(&state) {
        Ok(push) => push,
        Err(off) => return off.into_response(),
    };
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(Json(registration)) = registration else {
        return (StatusCode::BAD_REQUEST, UNREADABLE_SUBSCRIPTION).into_response();
    };
    let checked = match registration.subscription() {
        Ok(subscription) => push.admits(&subscription).await,
        Err(error) => Err(error),
    };
    if let Err(error) = checked {
        tracing::debug!(device = %id, %error, "refused a push subscription");
        return (StatusCode::BAD_REQUEST, format!("{error}\n")).into_response();
    }
    let service = registration.service();
    let kind = registration.kind;
    let saved = save(&state, &lifetime, id.clone(), Some(registration)).await;
    if saved.status() == StatusCode::NO_CONTENT {
        tracing::info!(device = %id, ?kind, service, "a device subscribed to push");
    }
    saved
}

async fn unsubscribe(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Extension(lifetime): Extension<Lifetime>,
) -> Response {
    if let Err(off) = sender(&state) {
        return off.into_response();
    }
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let saved = save(&state, &lifetime, id.clone(), None).await;
    if saved.status() == StatusCode::NO_CONTENT {
        tracing::info!(device = %id, "a device unsubscribed from push");
    }
    saved
}

/// Why a caller holds no follows.
enum NoFollower {
    Off(PushOff),
    Refused((StatusCode, &'static str)),
}

impl IntoResponse for NoFollower {
    fn into_response(self) -> Response {
        match self {
            Self::Off(off) => off.into_response(),
            Self::Refused(refusal) => refusal.into_response(),
        }
    }
}

/// The calling device, while push is on.
fn follower(state: &AppState, principal: Principal) -> Result<DeviceId, NoFollower> {
    sender(state).map_err(NoFollower::Off)?;
    device(principal).map_err(NoFollower::Refused)
}

async fn follow(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path((node, session)): Path<(String, String)>,
) -> Response {
    let device = match follower(&state, principal) {
        Ok(device) => device,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(session) = session.parse::<SessionId>() else {
        return (StatusCode::NOT_FOUND, UNKNOWN_SESSION).into_response();
    };
    if !state.live.knows(&node, session).await {
        return (StatusCode::NOT_FOUND, UNKNOWN_SESSION).into_response();
    }
    let key = FollowKey {
        device: device.clone(),
        node,
        session,
    };
    match state.live.follow(key) {
        Ok(generation) => {
            tracing::debug!(%device, %session, generation, "a device follows a session");
            Json(FollowReply { generation }).into_response()
        }
        Err(refused) => (
            StatusCode::CONFLICT,
            Json(Refusal {
                reason: TOO_MANY_FOLLOWS,
                message: refused.to_string(),
            }),
        )
            .into_response(),
    }
}

async fn unfollow(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path((node, session)): Path<(String, String)>,
    Query(query): Query<UnfollowQuery>,
) -> Response {
    let device = match follower(&state, principal) {
        Ok(device) => device,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(session) = session.parse() else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let key = FollowKey {
        device,
        node,
        session,
    };
    match state.live.unfollow(&key, query.generation) {
        Unfollowed::Removed | Unfollowed::Absent => StatusCode::NO_CONTENT.into_response(),
        Unfollowed::Newer => (StatusCode::PRECONDITION_FAILED, NEWER_FOLLOW).into_response(),
    }
}

async fn follows(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    match follower(&state, principal) {
        Ok(device) => Json(FollowsReply {
            follows: state
                .live
                .followed(&device)
                .into_iter()
                .map(FollowView::from)
                .collect(),
        })
        .into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// Keeps `registration` for device `id` and writes the device list off the
/// runtime's workers.
async fn save(
    state: &Arc<AppState>,
    lifetime: &Lifetime,
    id: DeviceId,
    registration: Option<Registration>,
) -> Response {
    let devices = Arc::clone(state.auth.devices());
    let saved = off_workers(lifetime, move || {
        devices.set_push(&id, registration, Timestamp::now())
    })
    .await;
    match saved {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => (StatusCode::UNAUTHORIZED, SIGNED_OUT).into_response(),
        Ok(Err(error)) => {
            tracing::error!(%error, "could not save a push subscription");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
        Err(error) => {
            tracing::error!(%error, "saving a push subscription did not finish");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
    }
}
