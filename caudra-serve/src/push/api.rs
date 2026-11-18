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
//!
//! Only a device may call the last two, as the subscription goes with its
//! sign-in. While `[experimental] push` is off, every route answers 409.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use http::StatusCode;
use jiff::Timestamp;
use serde::Serialize;
use thiserror::Error;

use super::{Registration, WebPush};
use crate::auth::Principal;
use crate::devices::{DeviceId, off_workers};
use crate::lifetime::Lifetime;
use crate::routes::AppState;

pub(crate) const VAPID_PATH: &str = "/api/push/vapid";
pub(crate) const SELF_PUSH_PATH: &str = "/api/devices/self/push";
pub(crate) const PUSH_DISABLED: &str = "Push notifications are experimental and off on the running server. Set `push = true` under [experimental] in the global caudra.toml, then restart caudra serve.";
pub(crate) const PUSH_UNAVAILABLE: &str = "Push notifications could not start on the running server, whose output says why. Fix that, then restart caudra serve.";
pub(crate) const NOT_A_DEVICE: &str =
    "Only a signed-in device holds a push subscription; sign in from the app first\n";
pub(crate) const UNREADABLE_SUBSCRIPTION: &str =
    "Send a JSON object with endpoint, p256dh, auth, and kind (unifiedpush, fcm, or apns)\n";
const SIGNED_OUT: &str = "This device was signed out; sign in again\n";
const NOT_SAVED: &str = "The push subscription could not be saved; the server's log says why\n";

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
            Json(PushOffReply {
                reason: self,
                message: self.to_string(),
            }),
        )
            .into_response()
    }
}

#[derive(Serialize)]
struct PushOffReply {
    reason: PushOff,
    message: String,
}

#[derive(Serialize)]
struct VapidReply {
    public_key: String,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(VAPID_PATH, get(vapid))
        .route(SELF_PUSH_PATH, put(subscribe).delete(unsubscribe))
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
