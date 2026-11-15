//! `/api/connect`, where the command line and any signed-in device read
//! connect's status, enable it, disable it, and forget the device.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};

use super::{ConnectRefusal, ConnectStatus};
use crate::routes::AppState;

pub(crate) const CONNECT_PATH: &str = "/api/connect";
pub(crate) const CONNECT_DISABLE_PATH: &str = "/api/connect/disable";

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(CONNECT_PATH, get(status).post(enable).delete(forget))
        .route(CONNECT_DISABLE_PATH, post(disable))
}

async fn status(State(state): State<Arc<AppState>>) -> Json<ConnectStatus> {
    Json(state.connect.status())
}

/// `POST /api/connect`: starts connect, and answers once the tunnel is
/// online, failed, or took too long.
async fn enable(State(state): State<Arc<AppState>>) -> Response {
    answer(state.connect.enable().await)
}

/// `POST /api/connect/disable`: closes the tunnel and keeps the device.
async fn disable(State(state): State<Arc<AppState>>) -> Response {
    answer(state.connect.disable().await)
}

/// `DELETE /api/connect`: revokes the device at the relay and wipes it here.
async fn forget(State(state): State<Arc<AppState>>) -> Response {
    answer(state.connect.forget().await)
}

fn answer(result: Result<ConnectStatus, ConnectRefusal>) -> Response {
    match result {
        Ok(status) => Json(status).into_response(),
        Err(refusal) => {
            tracing::warn!(%refusal, "a connect request did nothing");
            (
                refusal.status(),
                format!("{}\n", refusal.to_string().trim_end()),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use http::{Method, StatusCode};
    use test_case::test_case;

    use super::*;
    use crate::connect::{ConnectState, UNAVAILABLE};
    use crate::test_server::TestServer;

    #[test]
    fn status_says_connect_is_unavailable_while_the_experiment_is_off() {
        let server = TestServer::start();

        let reply = server.send(Method::GET, CONNECT_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let status: ConnectStatus = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(status.state, ConnectState::Unavailable);
        assert_eq!(status.host, None);
    }

    #[test_case(Method::POST, CONNECT_PATH ; "enable")]
    #[test_case(Method::POST, CONNECT_DISABLE_PATH ; "disable")]
    #[test_case(Method::DELETE, CONNECT_PATH ; "forget")]
    fn every_change_says_how_to_turn_the_experiment_on(method: Method, path: &str) {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(method, path, |request| request.bearer_auth(&token));

        assert_eq!(reply.status, StatusCode::CONFLICT);
        assert_eq!(reply.body, UNAVAILABLE);
    }
}
