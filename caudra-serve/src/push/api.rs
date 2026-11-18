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
//! Only a device may call all but the first, as the subscription and the
//! follows go with its sign-in. While `[experimental] push` is off, every
//! route answers 409.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use caudra_storage::id::SessionId;
use http::StatusCode;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::follows::{FollowKey, Followed, Unfollowed};
use super::{Registration, WebPush};
use crate::auth::Principal;
use crate::devices::{DeviceId, off_workers};
use crate::lifetime::Lifetime;
use crate::routes::AppState;

pub(crate) const VAPID_PATH: &str = "/api/push/vapid";
pub(crate) const SELF_PUSH_PATH: &str = "/api/devices/self/push";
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

#[derive(Serialize)]
struct VapidReply {
    public_key: String,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(VAPID_PATH, get(vapid))
        .route(SELF_PUSH_PATH, put(subscribe).delete(unsubscribe))
        .route(FOLLOWS_PATH, get(follows))
        .route(FOLLOW_PATH, put(follow).delete(unfollow))
}

fn sender(state: &AppState) -> Result<&Arc<WebPush>, PushOff> {
    state.push.as_ref().map_err(|off| *off)
}

fn device(principal: Principal) -> Result<DeviceId, (StatusCode, &'static str)> {
    match principal {
        Principal::Device(id) => Ok(id),
        Principal::Cli | Principal::Node(_) => Err((StatusCode::FORBIDDEN, NOT_A_DEVICE)),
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
