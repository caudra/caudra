//! `POST /api/direct/punch`: a punch round for the signed-in device that
//! asks over QUIC through the relay, so the app's QUIC endpoint and a hub
//! with `[connect] direct` punch through both NATs toward each other. The
//! hub answers as it answers a linked node's punch request, and punches
//! only toward addresses the relay saw the device's requests arrive from,
//! never one the device names:
//!
//! ```json
//! {"round": "81985529216486895", "key": "<32 bytes, base64url>",
//!  "seen": "198.51.100.4:51000",
//!  "candidates": [{"address": "203.0.113.7:51234", "via": "public"}],
//!  "targets": ["198.51.100.4:51000"],
//!  "in_ms": "50"}
//! ```
//!
//! It answers 409 unless direct connections are on, connect is online with
//! a candidate a punch may reach, and the request came over HTTP/3 through
//! the relay. It answers 429 while the device's last round still runs, or
//! once the device asked for [`ROUNDS_PER_WINDOW`] within [`ROUNDS_WINDOW`].
//!
//! A phone reaches the relay over IPv6 or IPv4, and its NAT maps each
//! family apart, so before it asks for a round it gathers: from the same
//! UDP socket, over a QUIC connection to the relay in each other family it
//! has, it sends `POST /api/direct/punch/gather`, which keeps the address
//! that request arrived from for the device's next round, and answers 204.
//! A round then punches toward `seen` and the addresses the device
//! gathered within [`GATHERED_FOR`], those of a family the hub has a
//! public candidate in, which `targets` lists. A linked node, which has no
//! bearer token, gathers at `POST /api/link/gather` naming in the
//! `caudra-punch-round` field the round it is about to ask for over its
//! link, whose number only it and the hub know. A device's round request
//! tells in the `caudra-punch-gather` field how its gather went, which the
//! hub only logs.

use std::collections::HashMap;
use std::hash::Hash;
use std::iter;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use caudra_h3::{MAX_PUNCH_GATHER, PUNCH_GATHER_HEADER, PUNCH_WITHIN};
use caudra_link::control::{Counter, DirectCandidate as OfferedCandidate, PunchKey};
use http::{HeaderMap, StatusCode, Version};
use serde::Serialize;

use super::direct::canonical;
use super::{Connect, PUNCH_IN, offered_candidates, punch_targets};
use crate::auth::Principal;
use crate::devices::DeviceId;
use crate::routes::AppState;
use crate::{ConnectPath, Peer};

pub(crate) const DIRECT_PUNCH_PATH: &str = "/api/direct/punch";
pub(crate) const DIRECT_GATHER_PATH: &str = "/api/direct/punch/gather";
pub(crate) const LINK_GATHER_PATH: &str = "/api/link/gather";
/// The field of a linked node's gather request that names its round.
pub(crate) const PUNCH_ROUND_HEADER: &str = "caudra-punch-round";
pub(crate) const NO_PUNCH: &str = "Direct connections are off on this server, or this request did not come over HTTP/3 through the relay";
pub(crate) const TOO_MANY_PUNCHES: &str =
    "This device asked for too many punch rounds. Try again in a minute";
const TOO_MANY_GATHERS: &str = "Too many gather requests. Try again in a minute";
const NO_ROUND_NAMED: &str = "This gather request names no punch round";
const NO_ROUND: &str = "This server could not start a punch round";
/// The punch rounds one device may ask for within [`ROUNDS_WINDOW`].
const ROUNDS_PER_WINDOW: usize = 3;
const ROUNDS_WINDOW: Duration = Duration::from_secs(60);
/// How long a round runs from its offer, during which its device gets no
/// other.
const ROUND_RUNS: Duration = PUNCH_IN.saturating_add(PUNCH_WITHIN);
/// How long a gathered address waits for the round that punches toward
/// it: far longer than the gather and the round request a moment later
/// take.
const GATHERED_FOR: Duration = Duration::from_secs(10);
/// The gather requests one device may make within [`ROUNDS_WINDOW`]: one
/// in each family for each round it may ask for.
const DEVICE_GATHERS: usize = 2 * ROUNDS_PER_WINDOW;
/// The gather requests one node round may take: one in each family.
const ROUND_GATHERS: usize = 2;
/// The node rounds that hold gathered addresses at once. Anyone may send
/// a node's gather request, so past this the hub keeps no more until the
/// ones it holds expire, and rounds punch as they did before gathering.
const MAX_GATHERING_ROUNDS: usize = 64;

/// Why the hub refused a gather request, as its log tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GatherRefusal {
    DirectOff,
    NoCandidate,
    NotRelayedHttp3,
    NotADevice,
    OverTheLimit,
}

impl GatherRefusal {
    fn as_str(self) -> &'static str {
        match self {
            Self::DirectOff => "direct off",
            Self::NoCandidate => "no punchable candidate",
            Self::NotRelayedHttp3 => "not relayed HTTP/3",
            Self::NotADevice => "not a device",
            Self::OverTheLimit => "over the limit",
        }
    }
}

/// The round a device may punch, as [`caudra_link::control::Message::PunchOffer`]
/// tells a linked node, and the addresses the hub punches toward.
#[derive(Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub(crate) struct PunchOffer {
    pub round: Counter,
    pub key: PunchKey,
    pub seen: SocketAddr,
    pub candidates: Vec<OfferedCandidate>,
    pub targets: Vec<SocketAddr>,
    pub in_ms: Counter,
}

/// The addresses the relay saw gather requests arrive from lately, by whom
/// they are for: the latest of each family, each for [`GATHERED_FOR`].
pub(crate) struct Gathered<K> {
    held: Mutex<HashMap<K, Gathering>>,
    /// The gather requests one key may make within `window`.
    per_key: usize,
    /// The keys held at once.
    keys: usize,
    window: Duration,
}

#[derive(Default)]
struct Gathering {
    addresses: Vec<(SocketAddr, Instant)>,
    asked: Vec<Instant>,
}

impl Default for Gathered<DeviceId> {
    fn default() -> Self {
        Self::new(DEVICE_GATHERS, usize::MAX, ROUNDS_WINDOW)
    }
}

impl Default for Gathered<u64> {
    fn default() -> Self {
        Self::new(ROUND_GATHERS, MAX_GATHERING_ROUNDS, GATHERED_FOR)
    }
}

impl<K: Eq + Hash + Clone> Gathered<K> {
    fn new(per_key: usize, keys: usize, window: Duration) -> Self {
        Self {
            held: Mutex::default(),
            per_key,
            keys,
            window,
        }
    }

    /// Keeps `seen`, where a gather request for `key` arrived from at
    /// `now`, in place of the address of its family `key` held. Whether
    /// it did: never past the requests a key may make, or a new key past
    /// the keys held.
    pub(crate) fn admit(&self, key: &K, seen: SocketAddr, now: Instant) -> bool {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.retain(|_, gathering| {
            gathering
                .addresses
                .retain(|(_, at)| now.saturating_duration_since(*at) < GATHERED_FOR);
            gathering
                .asked
                .retain(|at| now.saturating_duration_since(*at) < self.window);
            !gathering.asked.is_empty()
        });
        if !held.contains_key(key) && held.len() >= self.keys {
            return false;
        }
        let gathering = held.entry(key.clone()).or_default();
        if gathering.asked.len() >= self.per_key {
            return false;
        }
        gathering.asked.push(now);
        let seen = canonical(seen);
        gathering
            .addresses
            .retain(|(address, _)| address.is_ipv6() != seen.is_ipv6());
        gathering.addresses.push((seen, now));
        true
    }

    /// Takes the addresses gathered for `key` within [`GATHERED_FOR`] of
    /// `now`.
    pub(crate) fn take(&self, key: &K, now: Instant) -> Vec<SocketAddr> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(gathering) = held.get_mut(key) else {
            return Vec::new();
        };
        gathering
            .addresses
            .drain(..)
            .filter(|(_, at)| now.saturating_duration_since(*at) < GATHERED_FOR)
            .map(|(address, _)| address)
            .collect()
    }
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

/// The routes a signed-in device punches with.
pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(DIRECT_PUNCH_PATH, post(punch))
        .route(DIRECT_GATHER_PATH, post(gather))
}

/// The route a linked node gathers at, which takes no credential: only the
/// node and the hub know the round it names.
pub(crate) fn gather_routes() -> Router<Arc<AppState>> {
    Router::new().route(LINK_GATHER_PATH, post(gather_for_round))
}

/// Where a request from `peer` over `path`, speaking `version`, leaves a
/// punch to aim at: the address the relay saw its QUIC arrive from.
fn punch_target(peer: &Peer, path: Option<ConnectPath>, version: Version) -> Option<SocketAddr> {
    match (peer, path, version) {
        (Peer::Network(seen), Some(ConnectPath::Relayed), Version::HTTP_3) => Some(*seen),
        _ => None,
    }
}

/// Where a punch toward the sender of a request from `peer` over `path`,
/// speaking `version`, aims, while `connect` punches: direct connections
/// are on, with a candidate a punch may reach.
fn punchable_sender(
    connect: &Connect,
    peer: &Peer,
    path: Option<Extension<ConnectPath>>,
    version: Version,
) -> Result<SocketAddr, GatherRefusal> {
    let status = connect.status();
    if !status.direct {
        return Err(GatherRefusal::DirectOff);
    }
    if offered_candidates(&status.direct_candidates).is_empty() {
        return Err(GatherRefusal::NoCandidate);
    }
    punch_target(peer, path.map(|Extension(path)| path), version)
        .ok_or(GatherRefusal::NotRelayedHttp3)
}

/// What a device's punch request told of the gather before it, if that is
/// at most [`MAX_PUNCH_GATHER`] bytes of visible ASCII. The device chose
/// it, so the hub only logs it.
fn told_gather(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(PUNCH_GATHER_HEADER)
        .filter(|told| told.len() <= MAX_PUNCH_GATHER)
        .and_then(|told| told.to_str().ok())
        .filter(|told| {
            told.bytes()
                .all(|byte| byte == b' ' || byte.is_ascii_graphic())
        })
}

async fn punch(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Extension(peer): Extension<Peer>,
    path: Option<Extension<ConnectPath>>,
    version: Version,
    headers: HeaderMap,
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
    let now = Instant::now();
    if !connect.punch_rounds.admit(&device, now) {
        tracing::debug!(%device, "refused a punch round past the device's limit");
        return (StatusCode::TOO_MANY_REQUESTS, TOO_MANY_PUNCHES).into_response();
    }
    let (Ok(round), Ok(key)) = (getrandom::u64(), PunchKey::generate()) else {
        tracing::warn!(%device, "no randomness for a punch round");
        return (StatusCode::INTERNAL_SERVER_ERROR, NO_ROUND).into_response();
    };
    let gathered = connect.punch_gathers.take(&device, now);
    let targets = punch_targets(
        &status.direct_candidates,
        iter::once(seen).chain(gathered.iter().copied()),
    );
    let Some(punched) = connect
        .punches
        .listen(round, &key, targets.clone(), device.to_string())
    else {
        return (StatusCode::CONFLICT, NO_PUNCH).into_response();
    };
    tokio::spawn(punched);
    let phone_gather = told_gather(&headers);
    tracing::info!(
        %device,
        %seen,
        ?gathered,
        ?phone_gather,
        ?targets,
        "offered a device a punch round"
    );
    Json(PunchOffer {
        round: Counter(round),
        key,
        seen,
        candidates,
        targets,
        in_ms: Counter(PUNCH_IN.as_millis().try_into().unwrap_or(u64::MAX)),
    })
    .into_response()
}

/// `POST /api/direct/punch/gather`: keeps where the relay saw the request
/// arrive from for the signed-in device's next round.
async fn gather(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Extension(peer): Extension<Peer>,
    path: Option<Extension<ConnectPath>>,
    version: Version,
) -> Response {
    let connect = &state.connect;
    let refused = |reason: GatherRefusal| {
        tracing::info!(%peer, reason = reason.as_str(), "refused a device's gather");
        (StatusCode::CONFLICT, NO_PUNCH).into_response()
    };
    let seen = match punchable_sender(connect, &peer, path, version) {
        Ok(seen) => seen,
        Err(reason) => return refused(reason),
    };
    let Principal::Device(device) = principal else {
        return refused(GatherRefusal::NotADevice);
    };
    if !connect.punch_gathers.admit(&device, seen, Instant::now()) {
        let reason = GatherRefusal::OverTheLimit.as_str();
        tracing::info!(%device, %seen, reason, "refused a device's gather");
        return (StatusCode::TOO_MANY_REQUESTS, TOO_MANY_GATHERS).into_response();
    }
    tracing::debug!(%device, %seen, "a device gathered an address for its next punch round");
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/link/gather`: keeps where the relay saw the request arrive
/// from for the round its [`PUNCH_ROUND_HEADER`] names, which a linked node
/// asks for over its link next.
async fn gather_for_round(
    State(state): State<Arc<AppState>>,
    Extension(peer): Extension<Peer>,
    path: Option<Extension<ConnectPath>>,
    version: Version,
    headers: HeaderMap,
) -> Response {
    let Some(round) = headers
        .get(PUNCH_ROUND_HEADER)
        .and_then(|round| round.to_str().ok()?.parse::<u64>().ok())
    else {
        return (StatusCode::BAD_REQUEST, NO_ROUND_NAMED).into_response();
    };
    let connect = &state.connect;
    let seen = match punchable_sender(connect, &peer, path, version) {
        Ok(seen) => seen,
        Err(reason) => {
            tracing::debug!(%peer, reason = reason.as_str(), "refused a node's gather");
            return (StatusCode::CONFLICT, NO_PUNCH).into_response();
        }
    };
    if !connect
        .punches
        .round_gathers
        .admit(&round, seen, Instant::now())
    {
        let reason = GatherRefusal::OverTheLimit.as_str();
        tracing::debug!(%seen, reason, "refused a node's gather");
        return (StatusCode::TOO_MANY_REQUESTS, TOO_MANY_GATHERS).into_response();
    }
    tracing::debug!(%seen, "a node gathered an address for its next punch round");
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::time::Instant;

    use caudra_h3::PUNCH_GATHER_HEADER;
    use http::{HeaderMap, HeaderValue, Method, StatusCode, Version};
    use test_case::test_case;

    use super::{
        DEVICE_GATHERS, DIRECT_GATHER_PATH, DIRECT_PUNCH_PATH, GATHERED_FOR, Gathered,
        LINK_GATHER_PATH, MAX_GATHERING_ROUNDS, NO_PUNCH, NO_ROUND_NAMED, PUNCH_ROUND_HEADER,
        PunchRounds, ROUND_RUNS, ROUNDS_PER_WINDOW, ROUNDS_WINDOW, punch_target, told_gather,
    };
    use crate::devices::DeviceId;
    use crate::route::{DirectVia, RoutePath};
    use crate::test_server::TestServer;
    use crate::{ConnectPath, Peer};

    const SEEN: &str = "198.51.100.4:51000";
    const SEEN_V6: &str = "[2001:db8::7]:51000";
    const LATER: &str = "198.51.100.4:51002";
    const LATER_MAPPED: &str = "[::ffff:198.51.100.4]:51002";
    const OTHER_SEEN: &str = "203.0.113.9:40000";
    const DEVICE: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const OTHER_DEVICE: &str = "BBBBBBBBBBBBBBBBBBBBBA";

    fn device(id: &str) -> DeviceId {
        DeviceId::try_from(id.to_owned()).unwrap()
    }

    fn seen() -> SocketAddr {
        address(SEEN)
    }

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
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

    /// What a device tells of its gather is only logged, so the hub keeps
    /// no more than a short line of visible ASCII.
    #[test_case(Some(b"gathered v4"), Some("gathered v4") ; "a_token")]
    #[test_case(Some(&[b'a'; 64]), Some(str::from_utf8(&[b'a'; 64]).unwrap()) ; "the_longest")]
    #[test_case(Some(&[b'a'; 65]), None ; "an_oversized_one")]
    #[test_case(Some("gathered v\u{e4}".as_bytes()), None ; "non_ascii")]
    #[test_case(Some(b"gathered\tv4"), None ; "a_tab")]
    #[test_case(None, None ; "none_from_an_older_app")]
    fn a_device_tells_the_hub_a_bounded_gather_outcome(told: Option<&[u8]>, read: Option<&str>) {
        let mut headers = HeaderMap::new();
        if let Some(told) = told {
            headers.insert(PUNCH_GATHER_HEADER, HeaderValue::from_bytes(told).unwrap());
        }

        assert_eq!(told_gather(&headers), read);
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

    #[test]
    fn a_device_keeps_the_latest_address_of_each_family_it_gathered_until_a_round_takes_them() {
        let gathered = Gathered::<DeviceId>::default();
        let now = Instant::now();

        assert!(gathered.admit(&device(DEVICE), address(SEEN), now));
        assert!(gathered.admit(&device(DEVICE), address(SEEN_V6), now));
        assert!(gathered.admit(&device(DEVICE), address(LATER_MAPPED), now));
        assert!(gathered.admit(&device(OTHER_DEVICE), address(OTHER_SEEN), now));

        assert_eq!(
            gathered.take(&device(DEVICE), now),
            [address(SEEN_V6), address(LATER)]
        );
        assert!(gathered.take(&device(DEVICE), now).is_empty());
        assert_eq!(
            gathered.take(&device(OTHER_DEVICE), now),
            [address(OTHER_SEEN)]
        );
    }

    #[test]
    fn a_gathered_address_waits_only_so_long_for_its_round() {
        let gathered = Gathered::<DeviceId>::default();
        let now = Instant::now();

        assert!(gathered.admit(&device(DEVICE), address(SEEN), now));

        assert!(
            gathered
                .take(&device(DEVICE), now + GATHERED_FOR)
                .is_empty()
        );
    }

    #[test]
    fn a_device_gathers_a_bounded_number_of_times_each_window() {
        let gathered = Gathered::<DeviceId>::default();
        let now = Instant::now();

        for _ in 0..DEVICE_GATHERS {
            assert!(gathered.admit(&device(DEVICE), address(SEEN), now));
        }

        assert!(!gathered.admit(&device(DEVICE), address(SEEN), now));
        assert!(gathered.admit(&device(OTHER_DEVICE), address(SEEN), now));
        assert!(gathered.admit(&device(DEVICE), address(SEEN), now + ROUNDS_WINDOW));
    }

    /// Anyone may send a node's gather request, so the hub holds a bounded
    /// number of rounds, each with one address of each family, until they
    /// expire.
    #[test]
    fn the_rounds_holding_gathered_addresses_are_bounded() {
        let gathered = Gathered::<u64>::default();
        let now = Instant::now();
        let rounds = u64::try_from(MAX_GATHERING_ROUNDS).unwrap();

        for round in 0..rounds {
            assert!(gathered.admit(&round, address(SEEN), now));
        }

        assert!(!gathered.admit(&rounds, address(SEEN), now));
        assert!(gathered.admit(&0, address(SEEN_V6), now));
        assert!(!gathered.admit(&0, address(LATER), now));
        assert_eq!(gathered.take(&0, now), [address(SEEN), address(SEEN_V6)]);
        assert!(gathered.admit(&rounds, address(SEEN), now + GATHERED_FOR));
    }

    #[test_case(DIRECT_GATHER_PATH, true, None, StatusCode::CONFLICT, NO_PUNCH ; "a_device")]
    #[test_case(LINK_GATHER_PATH, false, Some("7"), StatusCode::CONFLICT, NO_PUNCH ; "a_node")]
    #[test_case(LINK_GATHER_PATH, false, None, StatusCode::BAD_REQUEST, NO_ROUND_NAMED ; "a_node_naming_no_round")]
    #[test_case(LINK_GATHER_PATH, false, Some("-1"), StatusCode::BAD_REQUEST, NO_ROUND_NAMED ; "a_node_naming_no_number")]
    fn a_server_without_direct_connections_keeps_no_gathered_address(
        path: &str,
        signed_in: bool,
        round: Option<&str>,
        status: StatusCode,
        said: &str,
    ) {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::POST, path, |mut request| {
            if signed_in {
                request = request.bearer_auth(&token);
            }
            if let Some(round) = round {
                request = request.header(PUNCH_ROUND_HEADER, round);
            }
            request
        });

        assert_eq!(reply.status, status, "{}", reply.body);
        assert_eq!(reply.body, said);
    }
}
