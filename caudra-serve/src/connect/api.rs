//! `/api/connect`, where the command line and any signed-in device read
//! connect's status, enable it, disable it, rotate its address, and forget
//! the device.

use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_config::connect::LocationChoice;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::task::JoinError;
use tokio::time;

use super::{
    Connect, ConnectLink, ConnectRefusal, ConnectState, ConnectStatus, ENABLE_ANSWER_WITHIN,
    ENABLE_WAIT, PeerPaths, ROTATE_ANSWER_WITHIN, RefusalReason,
};
use crate::Ingress;
use crate::auth::{Auth, Principal};
use crate::lifetime::Lifetime;
use crate::routes::AppState;

pub(crate) const CONNECT_PATH: &str = "/api/connect";
pub(crate) const CONNECT_DISABLE_PATH: &str = "/api/connect/disable";
pub(crate) const CONNECT_ROTATE_PATH: &str = "/api/connect/rotate";

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectChange {
    pub location: Option<LocationChoice>,
    pub expected_device_id: Option<String>,
}

/// What a refused connect route answers with: what to show, and which
/// refusal it is.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Refusal {
    pub error: String,
    pub reason: RefusalReason,
}

/// What rotating answers: connect's status, and for a browser that asked
/// through the old address, a link that signs it in at the new one.
#[derive(Deserialize, Serialize)]
pub(crate) struct Rotated {
    #[serde(flatten)]
    pub status: ConnectStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_url: Option<String>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(CONNECT_PATH, get(status).post(enable).delete(forget))
        .route(CONNECT_DISABLE_PATH, post(disable))
        .route(CONNECT_ROTATE_PATH, post(rotate))
}

async fn status(State(state): State<Arc<AppState>>) -> Json<ConnectStatus> {
    let mut status = state.connect.status();
    if status.direct && status.state == ConnectState::Online {
        status.peers = Some(peer_paths(&state).await);
    }
    Json(status)
}

/// How the nodes linked now and the devices with a socket or an event
/// stream open reach the hub, each by its best route.
async fn peer_paths(state: &AppState) -> PeerPaths {
    let nodes = match state.nodes.links() {
        Ok(links) => links.views().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "connect status counts no linked nodes");
            Vec::new()
        }),
        Err(_) => Vec::new(),
    };
    let node_paths = nodes.iter().filter_map(|node| {
        node.instances
            .iter()
            .filter_map(|instance| instance.route.as_ref())
            .map(|route| route.path)
            .min()
    });
    PeerPaths::counted(node_paths.chain(state.auth.devices().routes().best_paths()))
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
    let answer_by = time::Instant::now() + ENABLE_WAIT;
    let started = detached(connect, |connect| async move {
        connect
            .start_at(change.location, change.expected_device_id)
            .await
    })
    .await;
    match started {
        Ok(Ok(())) => answer(connect.settled(answer_by).await),
        Ok(Err(refusal)) => answer(Err(refusal)),
        Err(error) => ended_uncleanly(&error),
    }
}

/// `POST /api/connect/disable`: closes the tunnel and keeps the device.
async fn disable(State(state): State<Arc<AppState>>) -> Response {
    answer_detached(
        &state.connect,
        |connect| async move { connect.disable().await },
    )
    .await
}

/// `POST /api/connect/rotate`: gives the device a new secret address, once
/// the relay answers, which can outlast the connection's lifetime.
async fn rotate(
    State(state): State<Arc<AppState>>,
    Extension(lifetime): Extension<Lifetime>,
    Extension(ingress): Extension<Ingress>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let _hold = lifetime.hold(ROTATE_ANSWER_WITHIN);
    answer_rotation(
        &state.auth,
        state.connect.rotate(),
        || state.connect.link(),
        ingress,
        &principal,
    )
    .await
}

/// Answers `rotation` once it ends. A browser that asked through the old
/// address, which no longer reaches this server, also gets a one-time
/// sign-in link at `link`, the new one, but only while it is still signed
/// in then, so a browser signed out while the relay answered gets none. The
/// link signs nobody in once that browser is signed out.
async fn answer_rotation(
    auth: &Auth,
    rotation: impl Future<Output = Result<ConnectStatus, ConnectRefusal>>,
    link: impl FnOnce() -> Option<ConnectLink>,
    ingress: Ingress,
    principal: &Principal,
) -> Response {
    let status = match rotation.await {
        Ok(status) => status,
        Err(refusal) => return answer(Err(refusal)),
    };
    let moved = ingress == Ingress::Connect
        && matches!(principal, Principal::Device(_))
        && status.rotation_pending.is_none();
    let sign_in_url = moved
        .then(link)
        .flatten()
        .and_then(|link| sign_in_link(auth, &link, principal));
    Json(Rotated {
        status,
        sign_in_url,
    })
    .into_response()
}

fn sign_in_link(auth: &Auth, link: &ConnectLink, principal: &Principal) -> Option<String> {
    match auth.mint_login_code_by(principal, Instant::now()) {
        Ok(Some(minted)) => {
            tracing::info!(
                ?principal,
                "minted a sign-in code at the rotated connect address"
            );
            Some(minted.code.connect_url(link))
        }
        Ok(None) => {
            tracing::info!(
                ?principal,
                "a device signed out while it rotated the connect address gets no sign-in code"
            );
            None
        }
        Err(error) => {
            tracing::error!(%error, "could not mint a sign-in code at the rotated connect address");
            None
        }
    }
}

/// `DELETE /api/connect`: revokes the device at the relay and wipes it here.
async fn forget(State(state): State<Arc<AppState>>) -> Response {
    answer_detached(
        &state.connect,
        |connect| async move { connect.forget().await },
    )
    .await
}

async fn answer_detached<F>(
    connect: &Arc<Connect>,
    change: impl FnOnce(Arc<Connect>) -> F,
) -> Response
where
    F: Future<Output = Result<ConnectStatus, ConnectRefusal>> + Send + 'static,
{
    match detached(connect, change).await {
        Ok(changed) => answer(changed),
        Err(error) => ended_uncleanly(&error),
    }
}

/// Stopping connect drains the connection a request came in on, which waits
/// for that request and then drops it, so a change that can stop connect
/// runs in a task of its own and is saved whether or not its answer gets
/// out. One such task runs at a time, and a change asked for meanwhile is
/// refused as busy, so requests cannot pile them up.
async fn detached<T, F>(
    connect: &Arc<Connect>,
    change: impl FnOnce(Arc<Connect>) -> F,
) -> Result<Result<T, ConnectRefusal>, JoinError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ConnectRefusal>> + Send + 'static,
{
    let Ok(slot) = Arc::clone(&connect.detached).try_lock_owned() else {
        return Ok(Err(ConnectRefusal::Busy));
    };
    let change = change(Arc::clone(connect));
    let detached = async move {
        let changed = change.await;
        drop(slot);
        changed
    };
    tokio::spawn(detached).await
}

fn ended_uncleanly(error: &JoinError) -> Response {
    tracing::error!(%error, "a connect change ended uncleanly");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn answer(result: Result<ConnectStatus, ConnectRefusal>) -> Response {
    match result {
        Ok(status) => Json(status).into_response(),
        Err(refusal) => {
            tracing::warn!(%refusal, "a connect request did nothing");
            (
                refusal.status(),
                Json(Refusal {
                    error: refusal.to_string().trim_end().to_owned(),
                    reason: refusal.reason(),
                }),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::net::{Ipv4Addr, SocketAddr, TcpListener};
    use std::pin::pin;
    use std::sync::Arc;
    use std::time::Instant;

    use axum::body::{Body, to_bytes};
    use axum::response::Response;
    use axum::routing::post;
    use axum::{Extension, Router};
    use caudra_config::ConnectConfig;
    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION, load_global_config};
    use caudra_config::connect::{OWN_LOCATION_CONFLICT, RelayChoice};
    use caudra_connect::api::{DEFAULT_DEVICE_ZONE, SuspensionReason};
    use caudra_connect::location::EU_LOCATION_ID;
    use futures_util::poll;
    use http::header::HOST;
    use http::{Method, Request, StatusCode};
    use hyper::client::conn::http1;
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use test_case::test_case;
    use tokio::io::duplex;
    use tokio::runtime::Handle;
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;

    use super::{
        CONNECT_DISABLE_PATH, CONNECT_PATH, CONNECT_ROTATE_PATH, ConnectChange, ConnectLink,
        ConnectStatus, PeerPaths, Refusal, RefusalReason, Rotated, answer_detached,
        answer_rotation, enable_holding,
    };
    use crate::auth::tests::{auth, redeemable_codes, signed_in};
    use crate::auth::{LOCALHOST, Principal};
    use crate::connect::relay_tests::LocalRelay;
    use crate::connect::store::{Store, private_state};
    use crate::connect::{
        CONNECT_BUSY, Connect, ConnectRefusal, ConnectState, ROTATION_OFF, RelayNetwork,
        STALE_CONNECT, SUSPENDED_DEVICE, Suspension, UNAVAILABLE,
    };
    use crate::lifetime::Lifetime;
    use crate::route::RoutePath;
    use crate::test_server::TestServer;
    use crate::{Ingress, Peer, SERVE_LIMITS, serve_connection};

    const CONTACT: &str = "abuse@example.test";
    const MESSAGE: &str = "This device was reported for abuse.";
    const LOOPBACK: &str = "127.0.0.1:0";
    const BUFFER: usize = 64 * 1024;
    const PEER_PORT: u16 = 1;
    const NEW_HOST: &str = "fresh-label.quiet-otter-7f3k.d.example.test";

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
        let refusal = refusal(&reply.body);
        assert_eq!(refusal.reason, RefusalReason::Suspended);
        assert_eq!(refusal.error, suspension.to_string());
        assert!(refusal.error.contains(CONTACT));
        assert!(refusal.error.contains(MESSAGE));
        assert!(refusal.error.contains(SUSPENDED_DEVICE));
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
            let refusal = refusal(&reply.body);
            assert_eq!(
                (refusal.reason, refusal.error.as_str()),
                (RefusalReason::OwnLocation, OWN_LOCATION_CONFLICT)
            );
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
            http3: true,
            direct: false,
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
            None,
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

    fn refusal(body: &str) -> Refusal {
        serde_json::from_str(body).unwrap()
    }

    async fn refused(response: Response) -> (StatusCode, RefusalReason, String) {
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let refusal: Refusal = serde_json::from_slice(&body).unwrap();
        (status, refusal.reason, refusal.error)
    }

    #[tokio::test]
    async fn a_change_that_stops_connect_is_refused_while_another_runs() {
        let state = private_state();
        let connect = Arc::new(Connect::new(
            None,
            RelayNetwork::default(),
            state.path(),
            None,
        ));
        let (release, released) = oneshot::channel::<()>();
        let mut first = pin!(answer_detached(&connect, |_| async move {
            let _ = released.await;
            Err(ConnectRefusal::Unavailable)
        }));
        assert!(poll!(first.as_mut()).is_pending());

        let busy =
            answer_detached(&connect, |connect| async move { connect.disable().await }).await;
        release.send(()).unwrap();
        let first = first.await;
        let next =
            answer_detached(&connect, |connect| async move { connect.disable().await }).await;

        let unavailable = (
            StatusCode::CONFLICT,
            RefusalReason::Unavailable,
            UNAVAILABLE.trim_end().to_owned(),
        );
        assert_eq!(
            refused(busy).await,
            (
                StatusCode::CONFLICT,
                RefusalReason::Busy,
                CONNECT_BUSY.to_owned()
            )
        );
        assert_eq!(refused(first).await, unavailable);
        assert_eq!(refused(next).await, unavailable);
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
            let refusal = refusal(&reply.body);
            assert_eq!(
                (refusal.reason, refusal.error.as_str()),
                (RefusalReason::Stale, STALE_CONNECT)
            );
        }
        assert_eq!(relay.status(&server).device_id, before.device_id);
    }

    #[test_case(Method::POST, CONNECT_PATH ; "enable")]
    #[test_case(Method::POST, CONNECT_DISABLE_PATH ; "disable")]
    #[test_case(Method::DELETE, CONNECT_PATH ; "forget")]
    #[test_case(Method::POST, CONNECT_ROTATE_PATH ; "rotate")]
    fn every_change_says_how_to_turn_the_experiment_on(method: Method, path: &str) {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(method, path, |request| request.bearer_auth(&token));

        assert_eq!(reply.status, StatusCode::CONFLICT);
        let refusal = refusal(&reply.body);
        assert_eq!(
            (refusal.reason, refusal.error.as_str()),
            (RefusalReason::Unavailable, UNAVAILABLE.trim_end())
        );
    }

    #[test_case((); "connect_off")]
    fn rotating_while_connect_is_off_says_to_turn_it_on(_: ()) {
        let relay = LocalRelay::start();
        let mut access = relay.access();
        access.connect.as_mut().unwrap().enabled = false;
        let server = TestServer::start_with_access(access);

        let reply = server.send(Method::POST, CONNECT_ROTATE_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        assert_eq!(reply.status, StatusCode::CONFLICT);
        let refusal = refusal(&reply.body);
        assert_eq!(
            (refusal.reason, refusal.error.as_str()),
            (RefusalReason::Off, ROTATION_OFF)
        );
    }

    enum SignOut {
        Nobody,
        TheDevice,
        EveryDevice,
    }

    /// A browser signed out while the relay answers its rotation must not
    /// get a sign-in link at the new address, nor leave a code behind.
    #[test_case(SignOut::Nobody, true ; "still_signed_in")]
    #[test_case(SignOut::TheDevice, false ; "device_signed_out")]
    #[test_case(SignOut::EveryDevice, false ; "every_device_signed_out")]
    #[tokio::test]
    async fn a_rotation_links_only_a_browser_still_signed_in(sign_out: SignOut, linked: bool) {
        let (_dir, auth) = auth();
        let principal = signed_in(&auth, Instant::now());
        let Principal::Device(device) = principal.clone() else {
            unreachable!("a sign-in makes a device")
        };
        let state = private_state();
        let connect = Connect::new(None, RelayNetwork::default(), state.path(), None);
        let (arrived, put_arrived) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let rotation = async {
            arrived.send(()).unwrap();
            released.await.unwrap();
            Ok(connect.status())
        };
        let link = || {
            Some(ConnectLink {
                host: NEW_HOST.to_owned(),
                certified: true,
            })
        };
        let signing_out = async {
            put_arrived.await.unwrap();
            match sign_out {
                SignOut::Nobody => {}
                SignOut::TheDevice => assert!(auth.devices().sign_out(&device).unwrap()),
                SignOut::EveryDevice => auth.sign_out_all().unwrap(),
            }
            release.send(()).unwrap();
        };

        let (reply, ()) = tokio::join!(
            answer_rotation(&auth, rotation, link, Ingress::Connect, &principal),
            signing_out
        );

        assert_eq!(reply.status(), StatusCode::OK);
        let body = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
        let rotated: Rotated = serde_json::from_slice(&body).unwrap();
        assert_eq!(rotated.sign_in_url.is_some(), linked);
        assert_eq!(redeemable_codes(&auth, Instant::now()), usize::from(linked));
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

    #[test]
    fn peers_count_only_routes_past_the_relay_and_through_it() {
        let counted = PeerPaths::counted([
            RoutePath::Direct,
            RoutePath::Relay,
            RoutePath::Direct,
            RoutePath::Lan,
            RoutePath::Local,
            RoutePath::Tailscale,
        ]);

        assert_eq!(
            counted,
            PeerPaths {
                direct: 2,
                relayed: 1
            }
        );
    }
}
