//! `/api/connect`, where the command line and any signed-in device read
//! connect's status, enable it, disable it, and forget the device.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_config::connect::LocationChoice;
use serde::{Deserialize, Serialize};

use super::{Connect, ConnectRefusal, ConnectStatus, ENABLE_ANSWER_WITHIN};
use crate::lifetime::Lifetime;
use crate::routes::AppState;

pub(crate) const CONNECT_PATH: &str = "/api/connect";
pub(crate) const CONNECT_DISABLE_PATH: &str = "/api/connect/disable";

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectChange {
    pub location: Option<LocationChoice>,
    pub expected_device_id: Option<String>,
}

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
async fn enable(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    change: Option<Json<ConnectChange>>,
) -> Response {
    let change = change.map(|Json(change)| change).unwrap_or_default();
    enable_holding(&state.connect, &lifetime, change).await
}

/// Registering a new device solves proof of work first, which can outlast
/// the connection's lifetime, so the request holds its connection until
/// enabling answers.
async fn enable_holding(
    connect: &Arc<Connect>,
    lifetime: &Lifetime,
    change: ConnectChange,
) -> Response {
    let _hold = lifetime.hold(ENABLE_ANSWER_WITHIN);
    answer(
        connect
            .enable_at(change.location, change.expected_device_id)
            .await,
    )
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
    use std::net::{Ipv4Addr, SocketAddr, TcpListener};
    use std::sync::Arc;

    use axum::body::{Body, to_bytes};
    use axum::routing::post;
    use axum::{Extension, Router};
    use caudra_config::ConnectConfig;
    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION, load_global_config};
    use caudra_config::connect::{OWN_LOCATION_CONFLICT, RelayChoice};
    use caudra_connect::api::{DEFAULT_DEVICE_ZONE, SuspensionReason};
    use caudra_connect::location::EU_LOCATION_ID;
    use http::header::HOST;
    use http::{Method, Request, StatusCode};
    use hyper::client::conn::http1;
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use test_case::test_case;
    use tokio::io::duplex;
    use tokio::runtime::Handle;
    use tokio_util::sync::CancellationToken;

    use super::{CONNECT_DISABLE_PATH, CONNECT_PATH, ConnectChange, ConnectStatus, enable_holding};
    use crate::auth::LOCALHOST;
    use crate::connect::relay_tests::LocalRelay;
    use crate::connect::store::{Store, private_state};
    use crate::connect::{
        Connect, ConnectState, RelayNetwork, STALE_CONNECT, SUSPENDED_DEVICE, Suspension,
        UNAVAILABLE,
    };
    use crate::lifetime::Lifetime;
    use crate::test_server::TestServer;
    use crate::{Ingress, Peer, SERVE_LIMITS, Tailnet, serve_connection};

    const CONTACT: &str = "abuse@example.test";
    const MESSAGE: &str = "This device was reported for abuse.";
    const LOOPBACK: &str = "127.0.0.1:0";
    const BUFFER: usize = 64 * 1024;
    const PEER_PORT: u16 = 1;

    #[test_case((); "suspension_conflict")]
    fn enabling_a_suspended_device_returns_its_reason_and_contact(_: ()) {
        let relay = LocalRelay::start();
        let mut access = relay.access();
        access.connect.as_mut().unwrap().enabled = false;
        let server = TestServer::start_with_access(access);
        let suspension = Suspension {
            reason: SuspensionReason::Report,
            contact: CONTACT.into(),
            message: MESSAGE.into(),
            time: 0,
        };
        Store::new(server.state_dir.persistent_path())
            .save_suspension(&suspension)
            .unwrap();
        let reply = server.send(Method::POST, CONNECT_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        assert_eq!(reply.status, StatusCode::CONFLICT);
        assert_eq!(reply.body.trim(), suspension.to_string());
        assert!(reply.body.contains(CONTACT));
        assert!(reply.body.contains(MESSAGE));
        assert!(reply.body.contains(SUSPENDED_DEVICE));
        let reply = server.send(Method::GET, CONNECT_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        let status: ConnectStatus = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(status.suspended, Some(suspension));
    }

    #[test_case("asia", StatusCode::UNPROCESSABLE_ENTITY; "unknown_location")]
    #[test_case(EU_LOCATION_ID, StatusCode::BAD_REQUEST; "own_relay")]
    fn location_changes_validate_before_writing(location: &str, expected: StatusCode) {
        let relay = LocalRelay::start();
        let mut access = relay.access();
        access.connect.as_mut().unwrap().enabled = false;
        let server = TestServer::start_with_access(access);
        let reply = server.send(Method::POST, CONNECT_PATH, |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .json(&json!({"location": location}))
        });
        assert_eq!(reply.status, expected, "{}", reply.body);
        if expected == StatusCode::BAD_REQUEST {
            assert_eq!(reply.body.trim(), OWN_LOCATION_CONFLICT);
        }
        assert!(
            !server
                .state_dir
                .persistent_path()
                .join(CONFIG_FILE)
                .exists()
        );
    }

    /// A relay that takes the registration and never answers it, as one
    /// does while the device solves its proof of work, keeps the enable
    /// request open past the connection's lifetime, which then answers that
    /// connect is still registering.
    #[test_case((); "registration_outlasting_the_connection")]
    #[tokio::test(start_paused = true)]
    async fn enabling_answers_while_registration_outlasts_the_connection(_: ()) {
        let relay = TcpListener::bind(LOOPBACK).unwrap();
        let state = private_state();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Own(
                format!("http://{}", relay.local_addr().unwrap())
                    .parse()
                    .unwrap(),
            ),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
        };
        let connect = Arc::new(Connect::new(
            Some(config),
            RelayNetwork::default(),
            state.path(),
            None,
        ));
        let stop = CancellationToken::new();
        connect.serve(Router::new(), stop.clone(), Handle::current());
        let router = Router::new().route(
            CONNECT_PATH,
            post(move |Extension(lifetime): Extension<Lifetime>| async move {
                enable_holding(&connect, &lifetime, ConnectChange::default()).await
            }),
        );
        let (client, server) = duplex(BUFFER);
        tokio::spawn(serve_connection(
            TokioIo::new(server),
            router,
            Peer::from(SocketAddr::from((Ipv4Addr::LOCALHOST, PEER_PORT))),
            Tailnet(false),
            Ingress::Direct,
            SERVE_LIMITS.lifetime,
            stop.clone(),
        ));
        let (mut sender, connection) = http1::handshake(TokioIo::new(client)).await.unwrap();
        tokio::spawn(connection);
        let request = Request::post(CONNECT_PATH)
            .header(HOST, LOCALHOST)
            .body(Body::empty())
            .unwrap();

        let reply = sender.send_request(request).await.unwrap();

        assert_eq!(reply.status(), StatusCode::OK);
        let body = to_bytes(Body::new(reply.into_body()), usize::MAX)
            .await
            .unwrap();
        let status: ConnectStatus = serde_json::from_slice(&body).unwrap();
        assert_eq!(status.state, ConnectState::Registering);
        assert_eq!(status.tunnel_error, None);
        stop.cancel();
    }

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

    #[test_case(true, Some("stale"); "stale_move")]
    #[test_case(true, None; "unconfirmed_move")]
    #[test_case(false, Some("stale"); "no_move")]
    #[test_case(false, None; "old_bundle")]
    fn enabling_checks_staleness_only_for_moves(moves: bool, expected: Option<&str>) {
        let relay = LocalRelay::start();
        let server = TestServer::start_with_access(relay.access());
        relay.online(&server);
        let before = relay.status(&server);
        if moves {
            let store = Store::new(server.state_dir.persistent_path());
            let mut device = store.device().unwrap().unwrap();
            device.relay.set_path("/old-relay");
            store.save_device(&device).unwrap();
        }
        let reply = server.send(Method::POST, CONNECT_PATH, |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .json(&json!({"expected_device_id": expected}))
        });
        assert_eq!(
            reply.status,
            if moves {
                StatusCode::CONFLICT
            } else {
                StatusCode::OK
            }
        );
        if moves {
            assert_eq!(reply.body.trim(), STALE_CONNECT);
        }
        assert_eq!(relay.status(&server).device_id, before.device_id);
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

    #[test_case((); "forget_receipt")]
    fn forget_reports_a_retirement_only_when_it_queued_one(_: ()) {
        let relay = LocalRelay::start();
        let server = TestServer::start_with_access(relay.access());
        relay.online(&server);
        for retired in [true, false] {
            let reply = server.send(Method::DELETE, CONNECT_PATH, |request| {
                request.bearer_auth(server.server.secret().expose())
            });
            assert_eq!(reply.status, StatusCode::OK);
            let status: ConnectStatus = serde_json::from_str(&reply.body).unwrap();
            assert_eq!(status.retirement_queued, retired);
        }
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
            match &config.relay {
                RelayChoice::Own(url) => url.as_str(),
                _ => "",
            },
            config.device_zone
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
