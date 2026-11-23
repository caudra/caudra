//! `POST /api/direct/punch`: a punch round for the signed-in device that
//! asks over QUIC through the relay, so the app's QUIC endpoint and a hub
//! with `[connect] direct` punch through both NATs toward each other. The
//! hub answers as it answers a linked node's punch request, and punches
//! only toward the address the relay saw the request arrive from, never
//! one the device names:
//!
//! ```json
//! {"round": "81985529216486895", "key": "<32 bytes, base64url>",
//!  "seen": "198.51.100.4:51000",
//!  "candidates": [{"address": "203.0.113.7:51234", "via": "public"}],
//!  "in_ms": "50"}
//! ```
//!
//! It answers 409 unless direct connections are on, connect is online with
//! a candidate a punch may reach, and the request came over HTTP/3 through
//! the relay. It answers 429 while the device's last round still runs, or
//! once the device asked for [`ROUNDS_PER_WINDOW`] within [`ROUNDS_WINDOW`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use caudra_h3::PUNCH_WITHIN;
use caudra_link::control::{Counter, DirectCandidate as OfferedCandidate, PunchKey};
use http::{StatusCode, Version};
use serde::Serialize;

use super::{PUNCH_IN, offered_candidates};
use crate::auth::Principal;
use crate::devices::DeviceId;
use crate::routes::AppState;
use crate::{ConnectPath, Peer};

pub(crate) const DIRECT_PUNCH_PATH: &str = "/api/direct/punch";
pub(crate) const NO_PUNCH: &str = "Direct connections are off on this server, or this request did not come over HTTP/3 through the relay";
pub(crate) const TOO_MANY_PUNCHES: &str =
    "This device asked for too many punch rounds. Try again in a minute";
const NO_ROUND: &str = "This server could not start a punch round";
/// The punch rounds one device may ask for within [`ROUNDS_WINDOW`].
const ROUNDS_PER_WINDOW: usize = 3;
const ROUNDS_WINDOW: Duration = Duration::from_secs(60);
/// How long a round runs from its offer, during which its device gets no
/// other.
const ROUND_RUNS: Duration = PUNCH_IN.saturating_add(PUNCH_WITHIN);

/// The round a device may punch, as [`caudra_link::control::Message::PunchOffer`]
/// tells a linked node.
#[derive(Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub(crate) struct PunchOffer {
    pub round: Counter,
    pub key: PunchKey,
    pub seen: SocketAddr,
    pub candidates: Vec<OfferedCandidate>,
    pub in_ms: Counter,
}

/// When each device started the punch rounds it asked for lately.
#[derive(Default)]
pub(crate) struct PunchRounds(Mutex<HashMap<DeviceId, Vec<Instant>>>);

impl PunchRounds {
    /// Whether `device` may start a round at `now`, which then counts.
    fn admit(&self, device: &DeviceId, now: Instant) -> bool {
        let mut rounds = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        rounds.retain(|_, started| {
            started.retain(|at| now.saturating_duration_since(*at) < ROUNDS_WINDOW);
            !started.is_empty()
        });
        let started = rounds.entry(device.clone()).or_default();
        let running = started
            .last()
            .is_some_and(|last| now.saturating_duration_since(*last) < ROUND_RUNS);
        if running || started.len() >= ROUNDS_PER_WINDOW {
            return false;
        }
        started.push(now);
        true
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(DIRECT_PUNCH_PATH, post(punch))
}

/// Where a request from `peer` over `path`, speaking `version`, leaves a
/// punch to aim at: the address the relay saw its QUIC arrive from.
fn punch_target(peer: &Peer, path: Option<ConnectPath>, version: Version) -> Option<SocketAddr> {
    match (peer, path, version) {
        (Peer::Network(seen), Some(ConnectPath::Relayed), Version::HTTP_3) => Some(*seen),
        _ => None,
    }
}

async fn punch(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Extension(peer): Extension<Peer>,
    path: Option<Extension<ConnectPath>>,
    version: Version,
) -> Response {
    let connect = &state.connect;
    let status = connect.status();
    let candidates = offered_candidates(&status.direct_candidates);
    let target = punch_target(&peer, path.map(|Extension(path)| path), version);
    let (Principal::Device(device), Some(seen), true, false) =
        (principal, target, status.direct, candidates.is_empty())
    else {
        return (StatusCode::CONFLICT, NO_PUNCH).into_response();
    };
    if !connect.punch_rounds.admit(&device, Instant::now()) {
        tracing::debug!(%device, "refused a punch round past the device's limit");
        return (StatusCode::TOO_MANY_REQUESTS, TOO_MANY_PUNCHES).into_response();
    }
    let (Ok(round), Ok(key)) = (getrandom::u64(), PunchKey::generate()) else {
        tracing::warn!(%device, "no randomness for a punch round");
        return (StatusCode::INTERNAL_SERVER_ERROR, NO_ROUND).into_response();
    };
    let Some(punched) = connect
        .punches
        .listen(round, &key, vec![seen], device.to_string())
    else {
        return (StatusCode::CONFLICT, NO_PUNCH).into_response();
    };
    tokio::spawn(punched);
    tracing::debug!(%device, %seen, "offered a device a punch round");
    Json(PunchOffer {
        round: Counter(round),
        key,
        seen,
        candidates,
        in_ms: Counter(PUNCH_IN.as_millis().try_into().unwrap_or(u64::MAX)),
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::time::Instant;

    use http::{Method, StatusCode, Version};
    use test_case::test_case;

    use super::{
        DIRECT_PUNCH_PATH, NO_PUNCH, PunchRounds, ROUND_RUNS, ROUNDS_PER_WINDOW, ROUNDS_WINDOW,
        punch_target,
    };
    use crate::devices::DeviceId;
    use crate::route::{DirectVia, RoutePath};
    use crate::test_server::TestServer;
    use crate::{ConnectPath, Peer};

    const SEEN: &str = "198.51.100.4:51000";
    const DEVICE: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const OTHER_DEVICE: &str = "BBBBBBBBBBBBBBBBBBBBBA";

    fn device(id: &str) -> DeviceId {
        DeviceId::try_from(id.to_owned()).unwrap()
    }

    fn seen() -> SocketAddr {
        SEEN.parse().unwrap()
    }

    #[test_case(Some(ConnectPath::Relayed), Version::HTTP_3, true ; "relayed_http3")]
    #[test_case(None, Version::HTTP_2, false ; "through_the_tcp_tunnel_or_a_listener")]
    #[test_case(Some(ConnectPath::Relayed), Version::HTTP_2, false ; "relayed_http2")]
    #[test_case(Some(ConnectPath::Direct(DirectVia::Public)), Version::HTTP_3, false ; "already_direct")]
    #[test_case(Some(ConnectPath::Nearby(RoutePath::Tailscale)), Version::HTTP_3, false ; "nearby")]
    fn only_http3_through_the_relay_is_punched_toward(
        path: Option<ConnectPath>,
        version: Version,
        punched: bool,
    ) {
        let target = punch_target(&Peer::Network(seen()), path, version);

        assert_eq!(target, punched.then(seen));
    }

    #[test]
    fn a_device_gets_no_round_while_its_last_one_runs() {
        let rounds = PunchRounds::default();
        let now = Instant::now();

        assert!(rounds.admit(&device(DEVICE), now));
        assert!(!rounds.admit(&device(DEVICE), now + ROUND_RUNS / 2));
        assert!(rounds.admit(&device(OTHER_DEVICE), now));
        assert!(rounds.admit(&device(DEVICE), now + ROUND_RUNS));
    }

    #[test]
    fn a_device_gets_a_bounded_number_of_rounds_each_window() {
        let rounds = PunchRounds::default();
        let start = Instant::now();
        let at = |round: u32| start + ROUND_RUNS * round;
        let last = u32::try_from(ROUNDS_PER_WINDOW).unwrap();

        for round in 0..last {
            assert!(rounds.admit(&device(DEVICE), at(round)));
        }

        assert!(!rounds.admit(&device(DEVICE), at(last)));
        assert!(rounds.admit(&device(OTHER_DEVICE), at(last)));
        assert!(rounds.admit(&device(DEVICE), start + ROUNDS_WINDOW));
    }

    #[test]
    fn a_server_without_direct_connections_punches_no_hole() {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::POST, DIRECT_PUNCH_PATH, |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(reply.body, NO_PUNCH);
    }
}
