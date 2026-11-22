//! Direct QUIC from clients to this server, past the relay: with
//! `[connect] direct`, the UDP socket of the QUIC tunnel also takes client
//! connections, which reach it at the addresses its candidates name. Each
//! is served as one through the relay: on the connect host alone, with the
//! address it came from as its peer.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use caudra_connect::wire::HANDSHAKE_DEADLINE;
use caudra_link::control::{DirectCandidate as OfferedCandidate, DirectVia as OfferedVia};
use quinn::crypto::rustls::HandshakeData;
use quinn::{Connection, Endpoint, EndpointConfig, Incoming, ServerConfig, TokioRuntime};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::Connect;
use super::quic::{DRAIN_SLACK, handshake};
use crate::http3::serve_http3;
use crate::interfaces::{is_tailscale, is_unique_local};
use crate::{DRAIN_BUDGET, SERVE_LIMITS};

/// Direct connections one client address may hold at once.
const DIRECT_PER_IP: usize = 8;
const NO_ERROR: u32 = 0;
/// `H3_REQUEST_REJECTED`: the connection named a host this server is not.
pub(super) const REQUEST_REJECTED: u32 = 0x10b;
const WRONG_SERVER_NAME: &[u8] = b"not this server's connect host";

/// How a client reaches a direct address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectVia {
    /// A global IPv6 address of one of this machine's interfaces.
    Ipv6,
    /// The address the relay saw the tunnel arrive from.
    Public,
}

impl DirectVia {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Ipv6 => "IPv6",
            Self::Public => "public address",
        }
    }
}

/// An address the direct endpoint may answer clients at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DirectCandidate {
    pub address: SocketAddr,
    pub via: DirectVia,
}

impl DirectCandidate {
    /// The candidate as a linked node is told it.
    pub(crate) fn offered(&self) -> OfferedCandidate {
        OfferedCandidate {
            address: self.address,
            via: match self.via {
                DirectVia::Ipv6 => OfferedVia::Ipv6,
                DirectVia::Public => OfferedVia::Public,
            },
        }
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
}

impl DirectEndpoint {
    pub(super) fn open(
        connect: &Arc<Connect>,
        config: ServerConfig,
        router: Router,
        stop: CancellationToken,
        slots: Arc<Semaphore>,
    ) -> io::Result<Self> {
        let mut endpoint_config = EndpointConfig::default();
        endpoint_config.grease_quic_bit(false);
        let endpoint = Endpoint::new(
            endpoint_config,
            Some(config),
            caudra_h3::client_socket()?,
            Arc::new(TokioRuntime),
        )?;
        let local = endpoint.local_addr()?;
        let accepting = tokio::spawn(accept(
            endpoint.clone(),
            Arc::clone(connect),
            router,
            stop,
            slots,
        ));
        tracing::info!(%local, "direct QUIC endpoint up");
        Ok(Self {
            endpoint,
            accepting,
            candidates: connect.direct.clone(),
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
        let interfaces = if_addrs::get_if_addrs()
            .inspect_err(|error| tracing::warn!(%error, "no interface addresses for direct QUIC"))
            .unwrap_or_default()
            .into_iter()
            .map(|interface| interface.ip());
        let found = candidates(local, interfaces, observed);
        tracing::info!(?found, "direct QUIC candidates");
        self.candidates.send_replace(found);
    }

    /// Takes the candidates back while no QUIC tunnel runs on the endpoint.
    pub(super) fn withdraw(&self) {
        self.candidates.send_replace(Vec::new());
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
    }
}

/// Where a client reaches an endpoint bound at `local`: each global IPv6
/// address among `interfaces` at its port, when it takes IPv6, then
/// `observed` unless it is one of those.
fn candidates(
    local: SocketAddr,
    interfaces: impl IntoIterator<Item = IpAddr>,
    observed: Option<SocketAddr>,
) -> Vec<DirectCandidate> {
    let ipv6 = interfaces
        .into_iter()
        .filter(|ip| local.is_ipv6() && is_global_ipv6(*ip))
        .map(|ip| DirectCandidate {
            address: SocketAddr::new(ip, local.port()),
            via: DirectVia::Ipv6,
        });
    let public = observed.map(|address| DirectCandidate {
        address: canonical(address),
        via: DirectVia::Public,
    });
    let mut found: Vec<DirectCandidate> = Vec::new();
    for candidate in ipv6.chain(public) {
        if found.iter().all(|kept| kept.address != candidate.address) {
            found.push(candidate);
        }
    }
    found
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
fn canonical(address: SocketAddr) -> SocketAddr {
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
    let Some(connection) = handshake(incoming, client, &stop).await else {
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
    tracing::debug!(%client, "a direct QUIC connection is up");
    serve_http3(
        connection,
        client,
        router,
        SERVE_LIMITS.lifetime,
        HANDSHAKE_DEADLINE,
        stop,
    )
    .await;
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
    use std::net::{IpAddr, SocketAddr};

    use test_case::test_case;

    use super::{DirectCandidate, DirectVia, candidates};

    const DUAL_STACK: &str = "[::]:41641";
    const IPV4_ONLY: &str = "0.0.0.0:41641";
    const OBSERVED: &str = "203.0.113.7:51234";
    const GLOBAL: &str = "2001:db8:1::22";

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test_case("::1", false ; "loopback")]
    #[test_case("::", false ; "unspecified")]
    #[test_case("fe80::1", false ; "link_local")]
    #[test_case("fd00::4", false ; "unique_local")]
    #[test_case("fd7a:115c:a1e0::2", false ; "tailscale")]
    #[test_case("ff02::1", false ; "multicast")]
    #[test_case("::ffff:198.51.100.4", false ; "ipv4_mapped")]
    #[test_case("198.51.100.4", false ; "ipv4")]
    #[test_case("100.64.0.2", false ; "tailscale_ipv4")]
    #[test_case(GLOBAL, true ; "global")]
    fn only_a_global_ipv6_interface_address_is_a_candidate(interface: &str, kept: bool) {
        let found = candidates(address(DUAL_STACK), [ip(interface)], None);

        let expected: Vec<DirectCandidate> = kept
            .then(|| DirectCandidate {
                address: SocketAddr::new(ip(interface), address(DUAL_STACK).port()),
                via: DirectVia::Ipv6,
            })
            .into_iter()
            .collect();
        assert_eq!(found, expected);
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
            [ip(GLOBAL), ip(GLOBAL), ip("::1")],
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
}
