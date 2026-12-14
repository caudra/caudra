//! Direct QUIC from clients to this server, past the relay: with
//! `[connect] direct`, the UDP socket of the QUIC tunnel also takes client
//! connections, which reach it at the addresses its candidates name. Each
//! is served as one through the relay: on the connect host alone, with the
//! address it came from as its peer. The endpoint's socket also punches
//! holes toward linked nodes behind NATs that filter, and a connection from
//! an address a punch verified lately counts as punched. Clients on the
//! hub's tailnet or local network reach it at its Tailscale and private
//! addresses too, which punches never aim at.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use caudra_connect::wire::HANDSHAKE_DEADLINE;
use caudra_h3::{
    Families, PUNCH_WITHIN, PunchKey as RoundKey, PunchRole, Puncher, punch, punching_endpoint,
};
use caudra_link::control::{
    DirectCandidate as OfferedCandidate, DirectVia as OfferedVia, MAX_DIRECT_CANDIDATES, PunchKey,
};
use quinn::crypto::rustls::HandshakeData;
use quinn::{AsyncUdpSocket, Connection, Endpoint, Incoming, Runtime, ServerConfig, TokioRuntime};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

use super::punch::Gathered;
use super::quic::{DRAIN_SLACK, handshake};
use super::{Connect, RelayNetwork};
use crate::http3::serve_http3;
use crate::interfaces::{is_private, is_tailscale, is_unique_local, nearby, route_sources};
use crate::route::{DirectVia, RoutePath};
use crate::{ConnectPath, DRAIN_BUDGET, SERVE_LIMITS};

/// Direct connections one client address may hold at once.
const DIRECT_PER_IP: usize = 8;
const NO_ERROR: u32 = 0;
/// `H3_REQUEST_REJECTED`: the connection named a host this server is not.
pub(super) const REQUEST_REJECTED: u32 = 0x10b;
const WRONG_SERVER_NAME: &[u8] = b"not this server's connect host";
/// How long an address a punch verified counts a connection from it as
/// punched.
const PUNCHED_FOR: Duration = Duration::from_secs(60);
/// How long after its offer the hub starts punching: about the time the
/// offer takes to cross the relay, so both ends start together.
pub(crate) const PUNCH_IN: Duration = Duration::from_millis(50);
pub(crate) const TUNNEL_NOT_QUIC: &str = "No public address, because the tunnel runs over a WebSocket and the relay sees no UDP address for this server.";
pub(crate) const RELAY_UNREPORTED: &str =
    "No public address, because the relay did not report one. The relay may need an update.";
pub(crate) const NO_IPV6: &str =
    "No IPv6 address, because this machine has no global IPv6 address.";

/// An address the direct endpoint may answer clients at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DirectCandidate {
    pub address: SocketAddr,
    pub via: DirectVia,
}

/// Why the direct endpoint names no address of one public kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectMissing {
    /// The tunnel runs over WebSocket, so the relay saw no UDP mapping.
    TunnelNotQuic,
    /// The QUIC tunnel is up, yet the relay reported no public address.
    RelayUnreported,
    /// No interface has a global IPv6 address the endpoint takes.
    NoIpv6,
}

impl DirectMissing {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::TunnelNotQuic => TUNNEL_NOT_QUIC,
            Self::RelayUnreported => RELAY_UNREPORTED,
            Self::NoIpv6 => NO_IPV6,
        }
    }
}

impl DirectCandidate {
    /// The candidate as a linked node is told it, `None` for one only a
    /// punch reaches, which a node cannot dial unasked.
    pub(crate) fn offered(&self) -> Option<OfferedCandidate> {
        let via = match self.via {
            DirectVia::Ipv6 => OfferedVia::Ipv6,
            DirectVia::Public => OfferedVia::Public,
            DirectVia::Tailscale => OfferedVia::Tailscale,
            DirectVia::Lan => OfferedVia::Lan,
            DirectVia::Punched => return None,
        };
        Some(OfferedCandidate {
            address: self.address,
            via,
        })
    }

    /// Whether a punch may aim at the candidate: one the internet reaches,
    /// never one on a tailnet or local network.
    fn punchable(&self) -> bool {
        matches!(self.via, DirectVia::Ipv6 | DirectVia::Public)
    }
}

/// What a linked node is told it may dial: the candidates it can dial
/// unasked, at most [`MAX_DIRECT_CANDIDATES`].
pub(crate) fn told_candidates(candidates: &[DirectCandidate]) -> Vec<OfferedCandidate> {
    candidates
        .iter()
        .filter_map(DirectCandidate::offered)
        .take(MAX_DIRECT_CANDIDATES)
        .collect()
}

/// What a punch round offers its peer to punch toward: the candidates the
/// internet reaches, at most [`MAX_DIRECT_CANDIDATES`].
pub(crate) fn offered_candidates(candidates: &[DirectCandidate]) -> Vec<OfferedCandidate> {
    candidates
        .iter()
        .filter(|candidate| candidate.punchable())
        .filter_map(DirectCandidate::offered)
        .take(MAX_DIRECT_CANDIDATES)
        .collect()
}

/// Where a round punches toward a peer the relay saw at each of `seen`,
/// each once, and only those of a family a punchable candidate is in: a
/// server with no public address of a family has no route a punch toward
/// that family leaves by. A global IPv6 candidate, or a public one the
/// relay saw over IPv6, lets a round punch toward IPv6, and a public IPv4
/// one toward IPv4.
pub(crate) fn punch_targets(
    candidates: &[DirectCandidate],
    seen: impl IntoIterator<Item = SocketAddr>,
) -> Vec<SocketAddr> {
    let reached = Families::of(
        candidates
            .iter()
            .filter(|candidate| candidate.punchable())
            .map(|candidate| candidate.address),
    );
    let mut targets = Vec::new();
    for address in seen.into_iter().map(canonical) {
        if reached.holds(address) && !targets.contains(&address) {
            targets.push(address);
        }
    }
    targets
}

/// What punches from the direct endpoint's socket while it is up, the
/// addresses a punch verified lately, and the addresses linked nodes
/// gathered for the rounds they are about to ask for.
#[derive(Default)]
pub(crate) struct Punches {
    puncher: Mutex<Option<Puncher>>,
    punched: Mutex<HashMap<SocketAddr, Instant>>,
    pub(crate) round_gathers: Gathered<u64>,
}

impl Punches {
    pub(crate) fn puncher(&self) -> Option<Puncher> {
        self.puncher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn serve(&self, puncher: Option<Puncher>) {
        *self.puncher.lock().unwrap_or_else(PoisonError::into_inner) = puncher;
    }

    /// Counts connections from `address` as punched for [`PUNCHED_FOR`].
    pub(crate) fn verified(&self, address: SocketAddr) {
        let now = Instant::now();
        let mut punched = self.punched.lock().unwrap_or_else(PoisonError::into_inner);
        punched.retain(|_, until| *until > now);
        punched.insert(canonical(address), now + PUNCHED_FOR);
    }

    /// Whether a connection from `address` came through a hole a punch
    /// verified within [`PUNCHED_FOR`], or that a connection counted as
    /// punched within it kept in use. If so, it counts connections from
    /// `address` as punched for another [`PUNCHED_FOR`].
    fn punched(&self, address: SocketAddr) -> bool {
        let now = Instant::now();
        let mut punched = self.punched.lock().unwrap_or_else(PoisonError::into_inner);
        match punched.get_mut(&canonical(address)) {
            Some(until) if *until > now => {
                *until = now + PUNCHED_FOR;
                true
            }
            Some(_) | None => false,
        }
    }

    /// Listens for punch round `round` now and, once polled, [`PUNCH_IN`]
    /// later punches toward `targets` from the direct endpoint's socket as
    /// the round's listener, counting each address a punch of `peer`'s
    /// verifies from as punched. `None` without the endpoint, or while
    /// another listens for `round`.
    pub(crate) fn listen(
        self: &Arc<Self>,
        round: u64,
        key: &PunchKey,
        targets: Vec<SocketAddr>,
        peer: String,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        let puncher = self.puncher()?;
        let mut heard = puncher.listen(round)?;
        let (punches, key) = (Arc::clone(self), RoundKey::new(key.bytes()));
        Some(async move {
            time::sleep(PUNCH_IN).await;
            tracing::info!(%peer, ?targets, "punching toward a peer");
            let mut through = false;
            punch(
                &puncher,
                &mut heard,
                &key,
                PunchRole::Listener,
                &targets,
                PUNCH_WITHIN,
                |from| {
                    tracing::info!(%peer, %from, "a punch from a peer got through");
                    punches.verified(from);
                    through = true;
                    ControlFlow::Continue(())
                },
            )
            .await;
            if !through {
                tracing::info!(%peer, ?targets, "no punch from a peer got through");
            }
        })
    }
}

/// The tunnel's QUIC endpoint while `[connect] direct` is on: the tunnel
/// dials from it, and clients connect to it. It outlives a tunnel redial,
/// and dropping it closes it, with the tunnel and every direct connection on
/// it, and withdraws its candidates.
pub(super) struct DirectEndpoint {
    endpoint: Endpoint,
    accepting: JoinHandle<()>,
    candidates: watch::Sender<Vec<DirectCandidate>>,
    missing: watch::Sender<Vec<DirectMissing>>,
    punches: Arc<Punches>,
}

impl DirectEndpoint {
    pub(super) fn open(
        connect: &Arc<Connect>,
        config: ServerConfig,
        router: Router,
        stop: CancellationToken,
        slots: Arc<Semaphore>,
    ) -> io::Result<Self> {
        let (endpoint, puncher) = punching_endpoint(socket(&connect.network)?, Some(config))?;
        let local = endpoint.local_addr()?;
        let accepting = tokio::spawn(accept(
            endpoint.clone(),
            Arc::clone(connect),
            router,
            stop,
            slots,
        ));
        tracing::info!(%local, "direct QUIC endpoint up");
        connect.punches.serve(Some(puncher));
        Ok(Self {
            endpoint,
            accepting,
            candidates: connect.direct.clone(),
            missing: connect.direct_missing.clone(),
            punches: Arc::clone(&connect.punches),
        })
    }

    pub(super) fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Names where clients reach the endpoint while a QUIC tunnel runs on it,
    /// which the relay saw arrive from `observed`.
    pub(super) fn publish(&self, observed: Option<SocketAddr>) {
        let local = match self.endpoint.local_addr() {
            Ok(local) => local,
            Err(error) => {
                tracing::warn!(%error, "the direct endpoint has no local address");
                return self.withdraw();
            }
        };
        let interfaces: Vec<(String, IpAddr)> = if_addrs::get_if_addrs()
            .inspect_err(|error| tracing::warn!(%error, "no interface addresses for direct QUIC"))
            .unwrap_or_default()
            .into_iter()
            .map(|interface| {
                let ip = interface.ip();
                (interface.name, ip)
            })
            .collect();
        let found = candidates(local, &interfaces, &route_sources(), observed);
        let missing = missing(&found, observed);
        tracing::info!(?found, ?missing, "direct QUIC candidates");
        self.candidates.send_replace(found);
        self.missing.send_replace(missing);
    }

    /// Takes the candidates back while no QUIC tunnel runs on the endpoint.
    pub(super) fn withdraw(&self) {
        self.candidates.send_replace(Vec::new());
        self.missing.send_replace(Vec::new());
    }

    /// Waits for direct connections a stop asked to wind down, within the
    /// drain budget, then closes the endpoint.
    pub(super) async fn drain(mut self) {
        self.withdraw();
        if time::timeout(DRAIN_BUDGET + DRAIN_SLACK, &mut self.accepting)
            .await
            .is_err()
        {
            tracing::debug!("direct QUIC connections outlived the drain budget");
        }
        let endpoint = self.endpoint.clone();
        drop(self);
        if time::timeout(DRAIN_SLACK, endpoint.wait_idle())
            .await
            .is_err()
        {
            tracing::debug!("direct QUIC connections closed without their peers hearing it");
        }
    }
}

impl Drop for DirectEndpoint {
    fn drop(&mut self) {
        self.accepting.abort();
        self.endpoint.close(NO_ERROR.into(), &[]);
        self.withdraw();
        self.punches.serve(None);
    }
}

/// The socket the direct endpoint runs on: one that dials from any
/// address, or in a debug build, one behind the NAT a test put it behind.
fn socket(network: &RelayNetwork) -> io::Result<Arc<dyn AsyncUdpSocket>> {
    #[cfg(debug_assertions)]
    if let Some(nat) = network.direct_nat {
        return Ok(caudra_h3::nat::NatSocket::bind(nat)?);
    }
    #[cfg(not(debug_assertions))]
    let _ = network;
    TokioRuntime.wrap_udp_socket(caudra_h3::client_socket()?)
}

/// Where a client reaches an endpoint bound at `local`, each address once:
/// each global IPv6 address among `interfaces` at its port, when it takes
/// IPv6, then `observed`, then the Tailscale and private addresses among
/// `interfaces` of a family it takes at its port, ranked with
/// `route_sources` as [`nearby`] ranks them.
fn candidates(
    local: SocketAddr,
    interfaces: &[(String, IpAddr)],
    route_sources: &[IpAddr],
    observed: Option<SocketAddr>,
) -> Vec<DirectCandidate> {
    let ipv6 = interfaces
        .iter()
        .filter(|(_, ip)| local.is_ipv6() && is_global_ipv6(*ip))
        .map(|(_, ip)| DirectCandidate {
            address: SocketAddr::new(*ip, local.port()),
            via: DirectVia::Ipv6,
        });
    let public = observed.map(|address| DirectCandidate {
        address: canonical(address),
        via: DirectVia::Public,
    });
    let near = nearby(interfaces, route_sources)
        .into_iter()
        .filter(|(_, ip)| ip.is_ipv4() || local.is_ipv6())
        .map(|(via, ip)| DirectCandidate {
            address: SocketAddr::new(ip, local.port()),
            via,
        });
    let mut found: Vec<DirectCandidate> = Vec::new();
    for candidate in ipv6.chain(public).chain(near) {
        if found.iter().all(|kept| kept.address != candidate.address) {
            found.push(candidate);
        }
    }
    found
}

/// Why `found`, built with what the relay `observed`, names no address of
/// a public kind.
fn missing(found: &[DirectCandidate], observed: Option<SocketAddr>) -> Vec<DirectMissing> {
    let relay_unreported = observed.is_none().then_some(DirectMissing::RelayUnreported);
    let no_ipv6 = found
        .iter()
        .all(|candidate| candidate.via != DirectVia::Ipv6)
        .then_some(DirectMissing::NoIpv6);
    relay_unreported.into_iter().chain(no_ipv6).collect()
}

fn is_global_ipv6(ip: IpAddr) -> bool {
    let IpAddr::V6(ip) = ip else {
        return false;
    };
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_unicast_link_local()
        && !ip.is_multicast()
        && !is_unique_local(ip)
        && !is_tailscale(IpAddr::V6(ip))
        && ip.to_ipv4_mapped().is_none()
}

/// `address` with an IPv4-mapped IPv6 address as the IPv4 one, as a
/// dual-stack socket reports an IPv4 client.
pub(super) fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

/// Counts the direct connections of each client address.
#[derive(Clone, Default)]
struct PerIp(Arc<Mutex<HashMap<IpAddr, usize>>>);

impl PerIp {
    fn admit(&self, ip: IpAddr) -> Option<IpHold> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = held.entry(ip).or_default();
        if *count >= DIRECT_PER_IP {
            return None;
        }
        *count += 1;
        Some(IpHold {
            per_ip: self.clone(),
            ip,
        })
    }
}

/// One direct connection's place in its address's count.
struct IpHold {
    per_ip: PerIp,
    ip: IpAddr,
}

impl Drop for IpHold {
    fn drop(&mut self) {
        let mut held = self.per_ip.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = held.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.ip);
            }
        }
    }
}

/// Accepts direct connections from addresses that proved themselves with a
/// retry, each holding one of the tunnel's stream slots and a place in its
/// address's count, until a stop, then waits for them to wind down.
async fn accept(
    endpoint: Endpoint,
    connect: Arc<Connect>,
    router: Router,
    stop: CancellationToken,
    slots: Arc<Semaphore>,
) {
    let per_ip = PerIp::default();
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            () = stop.cancelled() => break,
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else {
                    break;
                };
                if !incoming.remote_address_validated() {
                    if let Err(error) = incoming.retry() {
                        error.into_incoming().ignore();
                    }
                    continue;
                }
                let client = canonical(incoming.remote_address());
                let Some(hold) = per_ip.admit(client.ip()) else {
                    tracing::debug!(%client, "refused a direct QUIC connection past the per-address limit");
                    incoming.refuse();
                    continue;
                };
                let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                    tracing::debug!(%client, "refused a direct QUIC connection past the limit");
                    incoming.refuse();
                    continue;
                };
                connections.spawn(serve(
                    incoming,
                    client,
                    Arc::clone(&connect),
                    router.clone(),
                    stop.clone(),
                    (slot, hold),
                ));
            }
            Some(_) = connections.join_next() => {}
        }
    }
    while connections.join_next().await.is_some() {}
}

/// Serves one direct client once its handshake named the connect host.
async fn serve(
    incoming: Incoming,
    client: SocketAddr,
    connect: Arc<Connect>,
    router: Router,
    stop: CancellationToken,
    _held: (OwnedSemaphorePermit, IpHold),
) {
    let Some(connection) = handshake(incoming, client, true, &stop).await else {
        return;
    };
    let server_name = server_name(&connection);
    if !server_name
        .as_deref()
        .is_some_and(|name| connect.admits_host(name))
    {
        tracing::debug!(%client, ?server_name, "closed a direct QUIC connection to another host");
        connection.close(REQUEST_REJECTED.into(), WRONG_SERVER_NAME);
        return;
    }
    let path = connect_path(client, connect.punches.punched(client));
    tracing::debug!(%client, ?path, "a direct QUIC connection is up");
    serve_http3(
        connection,
        client,
        path,
        router,
        SERVE_LIMITS.lifetime,
        HANDSHAKE_DEADLINE,
        stop,
    )
    .await;
    tracing::debug!(%client, ?path, "a direct QUIC connection ended");
}

/// The path of a direct connection from `client`: its tailnet or local
/// network when its address is on one, else how it crossed the internet,
/// `punched` when a punch verified its address lately.
fn connect_path(client: SocketAddr, punched: bool) -> ConnectPath {
    let ip = client.ip();
    if is_tailscale(ip) {
        ConnectPath::Nearby(RoutePath::Tailscale)
    } else if is_private(ip) || matches!(ip, IpAddr::V6(ip) if ip.is_unicast_link_local()) {
        ConnectPath::Nearby(RoutePath::Lan)
    } else if punched {
        ConnectPath::Direct(DirectVia::Punched)
    } else if client.is_ipv6() {
        ConnectPath::Direct(DirectVia::Ipv6)
    } else {
        ConnectPath::Direct(DirectVia::Public)
    }
}

fn server_name(connection: &Connection) -> Option<String> {
    connection
        .handshake_data()?
        .downcast::<HandshakeData>()
        .ok()?
        .server_name
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::net::{IpAddr, SocketAddr};
    use std::time::Duration;

    use caudra_link::control::{DirectCandidate as OfferedCandidate, DirectVia as OfferedVia};
    use test_case::test_case;
    use tokio::time;

    use super::{
        DirectCandidate, DirectMissing, PUNCHED_FOR, Punches, candidates, connect_path, missing,
        offered_candidates, punch_targets, told_candidates,
    };
    use crate::ConnectPath;
    use crate::route::{DirectVia, RoutePath};

    const DUAL_STACK: &str = "[::]:41641";
    const IPV4_ONLY: &str = "0.0.0.0:41641";
    const OBSERVED: &str = "203.0.113.7:51234";
    const GLOBAL: &str = "2001:db8:1::22";
    const PUNCHED_V4: &str = "198.51.100.4:41641";
    const PUNCHED_MAPPED: &str = "[::ffff:198.51.100.4]:41641";
    const SEEN_V6: &str = "[2001:db8:7::9]:51000";
    const TAILSCALE_V4: &str = "100.64.0.2";
    const TAILSCALE_V6: &str = "fd7a:115c:a1e0::2";
    const LAN_V4: &str = "192.168.1.20";
    const LAN_V6: &str = "fd00::4";
    const INTERFACE: &str = "eth0";

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn named(ips: &[&str]) -> Vec<(String, IpAddr)> {
        ips.iter()
            .map(|text| (INTERFACE.to_owned(), ip(text)))
            .collect()
    }

    #[test_case("::1", None ; "loopback")]
    #[test_case("::", None ; "unspecified")]
    #[test_case("fe80::1", None ; "link_local")]
    #[test_case("fd00::4", Some(DirectVia::Lan) ; "unique_local")]
    #[test_case("fd7a:115c:a1e0::2", Some(DirectVia::Tailscale) ; "tailscale")]
    #[test_case("ff02::1", None ; "multicast")]
    #[test_case("::ffff:198.51.100.4", None ; "ipv4_mapped")]
    #[test_case("198.51.100.4", None ; "public_ipv4")]
    #[test_case("192.168.1.20", Some(DirectVia::Lan) ; "private_ipv4")]
    #[test_case("100.64.0.2", Some(DirectVia::Tailscale) ; "tailscale_ipv4")]
    #[test_case(GLOBAL, Some(DirectVia::Ipv6) ; "global")]
    fn each_interface_address_is_a_candidate_of_its_kind(interface: &str, via: Option<DirectVia>) {
        let found = candidates(address(DUAL_STACK), &named(&[interface]), &[], None);

        let expected: Vec<DirectCandidate> = via
            .map(|via| DirectCandidate {
                address: SocketAddr::new(ip(interface), address(DUAL_STACK).port()),
                via,
            })
            .into_iter()
            .collect();
        assert_eq!(found, expected);
    }

    #[test_case(DUAL_STACK, &[("tailscale0", TAILSCALE_V4, DirectVia::Tailscale), ("tailscale0", TAILSCALE_V6, DirectVia::Tailscale), ("wlan0", LAN_V4, DirectVia::Lan), ("wlan0", LAN_V6, DirectVia::Lan)] ; "both_families_on_a_dual_stack_socket")]
    #[test_case(IPV4_ONLY, &[("tailscale0", TAILSCALE_V4, DirectVia::Tailscale), ("wlan0", LAN_V4, DirectVia::Lan)] ; "ipv4_on_an_ipv4_socket")]
    fn nearby_candidates_follow_the_public_ones_without_loopback_or_virtual_interfaces(
        local: &str,
        expected: &[(&str, &str, DirectVia)],
    ) {
        let interfaces: Vec<(String, IpAddr)> = [
            ("lo", "127.0.0.1"),
            ("docker0", "172.17.0.1"),
            ("veth3", "10.1.0.1"),
            ("wlan0", LAN_V4),
            ("wlan0", LAN_V6),
            ("tailscale0", TAILSCALE_V6),
            ("tailscale0", TAILSCALE_V4),
        ]
        .iter()
        .map(|(name, text)| ((*name).to_owned(), ip(text)))
        .collect();

        let found = candidates(
            address(local),
            &interfaces,
            &[ip(LAN_V4)],
            Some(address(OBSERVED)),
        );

        let port = address(local).port();
        let expected: Vec<DirectCandidate> = iter::once(DirectCandidate {
            address: address(OBSERVED),
            via: DirectVia::Public,
        })
        .chain(expected.iter().map(|(_, host, via)| DirectCandidate {
            address: SocketAddr::new(ip(host), port),
            via: *via,
        }))
        .collect();
        assert_eq!(found, expected);
    }

    #[test_case("100.64.0.2:50000", false, ConnectPath::Nearby(RoutePath::Tailscale) ; "tailscale_ipv4")]
    #[test_case("[fd7a:115c:a1e0::2]:50000", false, ConnectPath::Nearby(RoutePath::Tailscale) ; "tailscale_ipv6")]
    #[test_case("192.168.1.20:50000", false, ConnectPath::Nearby(RoutePath::Lan) ; "private_ipv4")]
    #[test_case("169.254.10.20:50000", false, ConnectPath::Nearby(RoutePath::Lan) ; "ipv4_link_local")]
    #[test_case("[fd00::4]:50000", false, ConnectPath::Nearby(RoutePath::Lan) ; "unique_local")]
    #[test_case("[fe80::1]:50000", false, ConnectPath::Nearby(RoutePath::Lan) ; "ipv6_link_local")]
    #[test_case("192.168.1.20:50000", true, ConnectPath::Nearby(RoutePath::Lan) ; "private_even_when_punched")]
    #[test_case(PUNCHED_V4, true, ConnectPath::Direct(DirectVia::Punched) ; "punched")]
    #[test_case("[2001:db8::7]:50000", false, ConnectPath::Direct(DirectVia::Ipv6) ; "global_ipv6")]
    #[test_case(PUNCHED_V4, false, ConnectPath::Direct(DirectVia::Public) ; "public_ipv4")]
    #[test_case("127.0.0.1:50000", false, ConnectPath::Direct(DirectVia::Public) ; "loopback_as_test_nats_send")]
    fn a_connection_takes_the_path_of_its_source(client: &str, punched: bool, path: ConnectPath) {
        assert_eq!(connect_path(address(client), punched), path);
    }

    #[test]
    fn nearby_candidates_are_told_to_nodes_and_never_offered_to_punch() {
        let found = candidates(
            address(DUAL_STACK),
            &named(&[GLOBAL, "100.64.0.2", "192.168.1.20"]),
            &[],
            Some(address(OBSERVED)),
        );

        let vias = |offered: Vec<OfferedCandidate>| -> Vec<OfferedVia> {
            offered.into_iter().map(|candidate| candidate.via).collect()
        };
        assert_eq!(
            vias(told_candidates(&found)),
            [
                OfferedVia::Ipv6,
                OfferedVia::Public,
                OfferedVia::Tailscale,
                OfferedVia::Lan
            ]
        );
        assert_eq!(
            vias(offered_candidates(&found)),
            [OfferedVia::Ipv6, OfferedVia::Public]
        );
    }

    #[test_case(DUAL_STACK, Some(OBSERVED), &[(GLOBAL, 41641, DirectVia::Ipv6), ("203.0.113.7", 51234, DirectVia::Public)] ; "ipv6_then_observed")]
    #[test_case(IPV4_ONLY, Some(OBSERVED), &[("203.0.113.7", 51234, DirectVia::Public)] ; "no_ipv6_on_an_ipv4_socket")]
    #[test_case(DUAL_STACK, Some("[::ffff:203.0.113.7]:51234"), &[(GLOBAL, 41641, DirectVia::Ipv6), ("203.0.113.7", 51234, DirectVia::Public)] ; "mapped_observed_is_ipv4")]
    #[test_case(DUAL_STACK, Some("[2001:db8:1::22]:41641"), &[(GLOBAL, 41641, DirectVia::Ipv6)] ; "observed_ipv6_once")]
    #[test_case(DUAL_STACK, None, &[(GLOBAL, 41641, DirectVia::Ipv6)] ; "nothing_observed")]
    fn candidates_name_ipv6_then_what_the_relay_saw(
        local: &str,
        observed: Option<&str>,
        expected: &[(&str, u16, DirectVia)],
    ) {
        let found = candidates(
            address(local),
            &named(&[GLOBAL, GLOBAL, "::1"]),
            &[],
            observed.map(address),
        );

        let expected: Vec<DirectCandidate> = expected
            .iter()
            .map(|(host, port, via)| DirectCandidate {
                address: SocketAddr::new(ip(host), *port),
                via: *via,
            })
            .collect();
        assert_eq!(found, expected);
    }

    #[test_case(&[GLOBAL], Some(OBSERVED), &[] ; "nothing_missing")]
    #[test_case(&[GLOBAL], None, &[DirectMissing::RelayUnreported] ; "relay_unreported")]
    #[test_case(&["::1"], Some(OBSERVED), &[DirectMissing::NoIpv6] ; "no_ipv6")]
    #[test_case(&[], None, &[DirectMissing::RelayUnreported, DirectMissing::NoIpv6] ; "neither")]
    fn missing_names_each_public_kind_the_candidates_lack(
        interfaces: &[&str],
        observed: Option<&str>,
        expected: &[DirectMissing],
    ) {
        let observed = observed.map(address);
        let found = candidates(address(DUAL_STACK), &named(interfaces), &[], observed);

        assert_eq!(missing(&found, observed), expected);
    }

    /// A hub reached over IPv4 alone, as one with no global IPv6 address
    /// is, never punches toward the IPv6 mapping a phone reached the relay
    /// over, and one with IPv6 alone never toward IPv4.
    #[test_case(&[OBSERVED], &[PUNCHED_V4, SEEN_V6], &[PUNCHED_V4] ; "ipv4_hub_drops_ipv6")]
    #[test_case(&["[2001:db8:1::22]:41641"], &[PUNCHED_V4, SEEN_V6], &[SEEN_V6] ; "ipv6_hub_drops_ipv4")]
    #[test_case(&[OBSERVED, "[2001:db8:1::22]:41641"], &[SEEN_V6, PUNCHED_MAPPED, PUNCHED_V4], &[SEEN_V6, PUNCHED_V4] ; "both_each_once")]
    #[test_case(&["[2001:db8:1::22]:41641"], &[PUNCHED_MAPPED], &[] ; "mapped_is_ipv4")]
    #[test_case(&[], &[PUNCHED_V4, SEEN_V6], &[] ; "no_public_candidate")]
    fn a_round_punches_only_toward_families_a_public_candidate_is_in(
        public: &[&str],
        seen: &[&str],
        expected: &[&str],
    ) {
        let mut found: Vec<DirectCandidate> = public
            .iter()
            .map(|text| DirectCandidate {
                address: address(text),
                via: if address(text).is_ipv6() {
                    DirectVia::Ipv6
                } else {
                    DirectVia::Public
                },
            })
            .collect();
        found.push(DirectCandidate {
            address: SocketAddr::new(ip(TAILSCALE_V6), 41641),
            via: DirectVia::Tailscale,
        });
        found.push(DirectCandidate {
            address: SocketAddr::new(ip(LAN_V4), 41641),
            via: DirectVia::Lan,
        });

        let targets = punch_targets(&found, seen.iter().map(|text| address(text)));

        let expected: Vec<SocketAddr> = expected.iter().map(|text| address(text)).collect();
        assert_eq!(targets, expected);
    }

    #[test_case(PUNCHED_V4, PUNCHED_V4, Duration::ZERO, true ; "verified")]
    #[test_case(PUNCHED_MAPPED, PUNCHED_V4, Duration::ZERO, true ; "verified_as_mapped")]
    #[test_case(PUNCHED_V4, OBSERVED, Duration::ZERO, false ; "another_address")]
    #[test_case(PUNCHED_V4, PUNCHED_V4, PUNCHED_FOR, false ; "expired")]
    #[tokio::test(start_paused = true)]
    async fn a_connection_counts_as_punched_from_an_address_a_punch_verified_lately(
        verified: &str,
        from: &str,
        after: Duration,
        punched: bool,
    ) {
        let punches = Punches::default();
        punches.verified(address(verified));

        time::advance(after).await;

        assert_eq!(punches.punched(address(from)), punched);
    }

    /// Connections that keep a punched hole in use count as punched well
    /// past [`PUNCHED_FOR`] from the punch.
    #[tokio::test(start_paused = true)]
    async fn a_connection_through_a_hole_kept_in_use_counts_as_punched() {
        let punches = Punches::default();
        punches.verified(address(PUNCHED_V4));
        let mut counted = Vec::new();

        for _ in 0..3 {
            time::advance(PUNCHED_FOR - Duration::from_secs(1)).await;
            counted.push(punches.punched(address(PUNCHED_V4)));
        }
        time::advance(PUNCHED_FOR).await;
        counted.push(punches.punched(address(PUNCHED_V4)));

        assert_eq!(counted, [true, true, true, false]);
    }
}
