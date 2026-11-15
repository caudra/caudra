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
    use std::fs;

    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION, load_global_config};
    use http::{Method, StatusCode};
    use test_case::test_case;

    use super::{CONNECT_DISABLE_PATH, CONNECT_PATH, ConnectStatus};
    use crate::connect::relay_tests::LocalRelay;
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

    #[test_case(true ; "enable")]
    #[test_case(false ; "disable")]
    fn api_changes_persist_the_global_setting(enabled: bool) {
        let relay = LocalRelay::start();
        let mut access = relay.access();
        access.connect.as_mut().unwrap().enabled = !enabled;
        let server = TestServer::start_with_access(access);
        let config_path = server.state_dir.persistent_path().join(CONFIG_FILE);
        fs::write(
            &config_path,
            format!(
                "version = {CONFIG_VERSION}\n[connect]\nenabled = {}\n",
                !enabled
            ),
        )
        .unwrap();
        let path = if enabled {
            CONNECT_PATH
        } else {
            CONNECT_DISABLE_PATH
        };
        let reply = server.send(Method::POST, path, |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let saved = load_global_config(&config_path).unwrap();
        assert_eq!(
            saved.settings.into_config(false).unwrap().connect.enabled,
            enabled
        );
    }

    #[test]
    fn enable_then_forget_does_not_register_again_after_restart() {
        let relay = LocalRelay::start();
        let mut access = relay.access();
        let config = access.connect.as_mut().unwrap();
        config.enabled = false;
        let contents = format!(
            "version = {CONFIG_VERSION}\n[connect]\nenabled = false\nrelay = \"{}\"\ndevice_zone = \"{}\"\n",
            config.relay, config.device_zone
        );
        let server = TestServer::start_with_access(access);
        let config_path = server.state_dir.persistent_path().join(CONFIG_FILE);
        fs::write(&config_path, contents).unwrap();
        let enabled = server.send(Method::POST, CONNECT_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        assert_eq!(enabled.status, StatusCode::OK, "{}", enabled.body);
        let enabled: ConnectStatus = serde_json::from_str(&enabled.body).unwrap();
        assert_eq!(enabled.state, ConnectState::Online);
        assert!(enabled.host.is_some());
        let forgotten = server.send(Method::DELETE, CONNECT_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        assert_eq!(forgotten.status, StatusCode::OK, "{}", forgotten.body);
        let saved = load_global_config(&config_path)
            .unwrap()
            .settings
            .into_config(false)
            .unwrap()
            .connect;
        assert!(!saved.enabled);
        let mut access = relay.access();
        access.connect = Some(saved);
        let restarted = server.restart_with_access(access);
        let status = relay.status(&restarted);
        assert_eq!(status.state, ConnectState::Off);
        assert_eq!(status.host, None);
    }
}
