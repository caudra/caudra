//! The addresses another device may sign in at, each named by its network
//! interface, the likeliest one first.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use serde::{Deserialize, Serialize};

use crate::route::DirectVia;

const TAILSCALE_PREFIX: &str = "tailscale";
/// Tailscale's carrier-grade NAT range, `100.64.0.0/10`.
const TAILSCALE_V4: (u8, u8) = (100, 64);
const TAILSCALE_V4_MASK: u8 = 0b1100_0000;
/// Tailscale's unique local range, `fd7a:115c:a1e0::/48`.
const TAILSCALE_V6: [u16; 3] = [0xfd7a, 0x115c, 0xa1e0];
const UNIQUE_LOCAL: u16 = 0xfc00;
const UNIQUE_LOCAL_MASK: u16 = 0xfe00;
/// Bridges and links of containers and virtual machines, which no phone
/// reaches.
const VIRTUAL_PREFIXES: [&str; 11] = [
    "docker", "br-", "veth", "virbr", "cni", "podman", "lxc", "flannel", "cali", "vmnet", "vboxnet",
];
/// Documentation addresses: connecting a UDP socket to one sends nothing,
/// yet has the OS pick the source address of its default route.
const ROUTE_PROBES: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 9),
    SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
        9,
    ),
];

/// An address the server answers at, and the interface that has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PairInterface {
    pub interface: String,
    pub address: SocketAddr,
}

/// A sign-in link at one of [`PairInterface`]'s addresses, or at the
/// `caudra connect` host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairChoice {
    pub interface: String,
    /// `host:port`, with an IPv6 host in brackets.
    pub address: String,
    pub url: String,
}

impl PairChoice {
    pub fn is_loopback(&self) -> bool {
        self.ip().is_some_and(|ip| ip.is_loopback())
    }

    /// The address without its port.
    pub fn host(&self) -> String {
        match self.ip() {
            Some(ip) => ip.to_string(),
            None => self
                .address
                .rsplit_once(':')
                .map_or(self.address.as_str(), |(host, _)| host)
                .to_owned(),
        }
    }

    fn ip(&self) -> Option<IpAddr> {
        self.address
            .parse::<SocketAddr>()
            .ok()
            .map(|address| address.ip())
    }
}

/// Which of `links` `wanted` names: an interface by its name, else an
/// address.
pub fn find_interface(links: &[PairChoice], wanted: &str) -> Option<usize> {
    links
        .iter()
        .position(|link| link.interface == wanted)
        .or_else(|| {
            let ip: IpAddr = wanted.parse().ok()?;
            links.iter().position(|link| link.ip() == Some(ip))
        })
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Tailscale,
    RouteSource,
    PrivateLan,
    Other,
    Virtual,
    Loopback,
}

/// Where a server bound to `bound` answers, best first: the bound address
/// itself, or for a wildcard, each interface address of a family it takes,
/// then loopback, last.
pub(crate) fn pair_interfaces(bound: SocketAddr, dual_stack: bool) -> Vec<PairInterface> {
    let found: Vec<(String, IpAddr)> = if_addrs::get_if_addrs()
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "no interface addresses; only loopback reaches the server");
            Vec::new()
        })
        .into_iter()
        .map(|interface| {
            let ip = interface.ip();
            (interface.name, ip)
        })
        .collect();
    let candidates = if bound.ip().is_unspecified() {
        let loopback = wildcard_loopback(bound.ip(), dual_stack);
        found
            .iter()
            .filter(|(_, ip)| reaches_wildcard(*ip, bound.ip(), dual_stack))
            .cloned()
            .chain([named(&found, loopback)])
            .collect()
    } else {
        vec![named(&found, bound.ip())]
    };
    rank(candidates, &route_sources())
        .into_iter()
        .map(|(interface, ip)| PairInterface {
            interface,
            address: SocketAddr::new(ip, bound.port()),
        })
        .collect()
}

/// The loopback address a wildcard listener answers at: IPv4 for one that
/// takes it.
fn wildcard_loopback(bound: IpAddr, dual_stack: bool) -> IpAddr {
    if bound.is_ipv4() || dual_stack {
        Ipv4Addr::LOCALHOST.into()
    } else {
        Ipv6Addr::LOCALHOST.into()
    }
}

fn named(found: &[(String, IpAddr)], ip: IpAddr) -> (String, IpAddr) {
    let name = found
        .iter()
        .find(|(_, address)| *address == ip)
        .map_or_else(|| ip.to_string(), |(name, _)| name.clone());
    (name, ip)
}

/// Whether another device reaches a listener on the wildcard `bound` at
/// interface address `ip`: one of the family the listener takes, IPv4 for
/// `0.0.0.0`, IPv6 for `::`, and both for a `dual_stack` `::`. Never at a
/// loopback address, nor at an IPv6 link-local one, which a URL names only
/// with a zone that browsers refuse. An IPv4 link-local one works.
fn reaches_wildcard(ip: IpAddr, bound: IpAddr, dual_stack: bool) -> bool {
    match ip {
        IpAddr::V4(ip) => !ip.is_loopback() && (bound.is_ipv4() || dual_stack),
        IpAddr::V6(ip) => !ip.is_loopback() && !ip.is_unicast_link_local() && bound.is_ipv6(),
    }
}

/// The source addresses the OS picks for its default routes, without
/// sending a packet.
pub(crate) fn route_sources() -> Vec<IpAddr> {
    ROUTE_PROBES
        .iter()
        .filter_map(|probe| {
            let unspecified: IpAddr = match probe {
                SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
                SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
            };
            let socket = UdpSocket::bind(SocketAddr::new(unspecified, 0)).ok()?;
            socket.connect(probe).ok()?;
            Some(socket.local_addr().ok()?.ip())
        })
        .collect()
}

/// The Tailscale and private addresses among `found`, each with the way a
/// device on its network reaches it, best first as [`pair_interfaces`]
/// ranks them. Never loopback, a container or VM bridge, or a public
/// address.
pub(crate) fn nearby(
    found: &[(String, IpAddr)],
    route_sources: &[IpAddr],
) -> Vec<(DirectVia, IpAddr)> {
    rank(found.to_vec(), route_sources)
        .into_iter()
        .filter_map(|(name, ip)| match rank_of(&name, ip, &[]) {
            Rank::Tailscale => Some((DirectVia::Tailscale, ip)),
            Rank::PrivateLan => Some((DirectVia::Lan, ip)),
            Rank::RouteSource | Rank::Other | Rank::Virtual | Rank::Loopback => None,
        })
        .collect()
}

/// `found` best first, each address once: Tailscale, which reaches a phone
/// wherever it is, then the default route's source, then other private
/// addresses, then the rest, then container and VM bridges, then loopback.
/// IPv4 comes before IPv6 within a rank, since it is shorter to type.
fn rank(mut found: Vec<(String, IpAddr)>, route_sources: &[IpAddr]) -> Vec<(String, IpAddr)> {
    found.sort_by_cached_key(|(name, ip)| (rank_of(name, *ip, route_sources), ip.is_ipv6(), *ip));
    let mut seen = HashSet::new();
    found.retain(|(_, ip)| seen.insert(*ip));
    found
}

fn rank_of(name: &str, ip: IpAddr, route_sources: &[IpAddr]) -> Rank {
    if ip.is_loopback() {
        Rank::Loopback
    } else if name.starts_with(TAILSCALE_PREFIX) || is_tailscale(ip) {
        Rank::Tailscale
    } else if VIRTUAL_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        Rank::Virtual
    } else if route_sources.contains(&ip) {
        Rank::RouteSource
    } else if is_private(ip) {
        Rank::PrivateLan
    } else {
        Rank::Other
    }
}

pub(crate) fn is_tailscale(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            (first, second & TAILSCALE_V4_MASK) == TAILSCALE_V4
        }
        IpAddr::V6(ip) => ip.segments()[..TAILSCALE_V6.len()] == TAILSCALE_V6,
    }
}

pub(crate) fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => is_unique_local(ip),
    }
}

/// Whether `ip` is in `fc00::/7`, which only a private network routes.
pub(crate) fn is_unique_local(ip: Ipv6Addr) -> bool {
    ip.segments()[0] & UNIQUE_LOCAL_MASK == UNIQUE_LOCAL
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const LAN_ADDRESS: &str = "10.0.58.22";
    const IPV4_LINK_LOCAL: &str = "169.254.10.20";
    const IPV6_LINK_LOCAL: &str = "fe80::1";
    const GLOBAL_IPV6: &str = "2001:db8::22";

    fn found(interfaces: &[(&str, &str)]) -> Vec<(String, IpAddr)> {
        interfaces
            .iter()
            .map(|(name, ip)| ((*name).to_owned(), ip.parse().unwrap()))
            .collect()
    }

    /// This development host: the default route leaves through a container
    /// network a phone never reaches, so Tailscale comes first.
    #[test_case(
        &[("lo", "127.0.0.1"), ("eth2", "172.20.0.2"), ("eth1", "172.18.0.2"), ("tailscale0", "100.64.0.2"), ("tailscale0", "fd7a:115c:a1e0::2"), ("eth0", "10.0.58.22")],
        &["172.20.0.2"],
        &["tailscale0", "tailscale0", "eth2", "eth0", "eth1", "lo"],
        &["100.64.0.2", "fd7a:115c:a1e0::2", "172.20.0.2", "10.0.58.22", "172.18.0.2", "127.0.0.1"]
        ; "tailscale_before_the_route_source"
    )]
    #[test_case(
        &[("docker0", "172.17.0.1"), ("wlan0", "192.168.1.20"), ("enp3s0", "203.0.113.7"), ("lo", "127.0.0.1")],
        &["203.0.113.7"],
        &["enp3s0", "wlan0", "docker0", "lo"],
        &["203.0.113.7", "192.168.1.20", "172.17.0.1", "127.0.0.1"]
        ; "route_source_then_lan_then_bridges"
    )]
    #[test_case(
        &[("veth1", "10.1.0.1"), ("eth0", "198.51.100.4"), ("eth0", "fd00::4")],
        &[],
        &["eth0", "eth0", "veth1"],
        &["fd00::4", "198.51.100.4", "10.1.0.1"]
        ; "unique_local_counts_as_lan"
    )]
    #[test_case(
        &[("utun3", "100.101.102.103"), ("en0", "192.168.0.9"), ("en0", "192.168.0.9")],
        &["192.168.0.9"],
        &["utun3", "en0"],
        &["100.101.102.103", "192.168.0.9"]
        ; "tailscale_by_address_and_each_address_once"
    )]
    fn interfaces_rank_the_one_a_phone_reaches_first(
        interfaces: &[(&str, &str)],
        route_sources: &[&str],
        names: &[&str],
        ips: &[&str],
    ) {
        let route_sources: Vec<IpAddr> =
            route_sources.iter().map(|ip| ip.parse().unwrap()).collect();

        let ranked = rank(found(interfaces), &route_sources);

        let ranked_names: Vec<&str> = ranked.iter().map(|(name, _)| name.as_str()).collect();
        let ranked_ips: Vec<String> = ranked.iter().map(|(_, ip)| ip.to_string()).collect();
        assert_eq!(ranked_names, names);
        assert_eq!(ranked_ips, ips);
    }

    #[test_case(
        &[("lo", "127.0.0.1"), ("eth0", "10.0.58.22"), ("tailscale0", "100.64.0.2"), ("tailscale0", "fd7a:115c:a1e0::2")],
        &["10.0.58.22"],
        &[(DirectVia::Tailscale, "100.64.0.2"), (DirectVia::Tailscale, "fd7a:115c:a1e0::2"), (DirectVia::Lan, "10.0.58.22")]
        ; "tailscale_then_lan"
    )]
    #[test_case(
        &[("docker0", "172.17.0.1"), ("veth1", "10.1.0.1"), ("br-4f2a", "172.18.0.1"), ("wlan0", "192.168.1.20")],
        &[],
        &[(DirectVia::Lan, "192.168.1.20")]
        ; "no_virtual_interfaces"
    )]
    #[test_case(
        &[("eth0", "203.0.113.7"), ("eth0", "2001:db8::22"), ("eth0", "fe80::1"), ("eth0", "fd00::4")],
        &["203.0.113.7"],
        &[(DirectVia::Lan, "fd00::4")]
        ; "unique_local_without_public_or_link_local_ipv6"
    )]
    #[test_case(
        &[("utun3", "100.101.102.103"), ("en0", IPV4_LINK_LOCAL)],
        &[],
        &[(DirectVia::Tailscale, "100.101.102.103"), (DirectVia::Lan, IPV4_LINK_LOCAL)]
        ; "tailscale_by_address_and_ipv4_link_local"
    )]
    fn nearby_names_tailscale_and_private_addresses(
        interfaces: &[(&str, &str)],
        route_sources: &[&str],
        expected: &[(DirectVia, &str)],
    ) {
        let route_sources: Vec<IpAddr> =
            route_sources.iter().map(|ip| ip.parse().unwrap()).collect();

        let found = nearby(&found(interfaces), &route_sources);

        let expected: Vec<(DirectVia, IpAddr)> = expected
            .iter()
            .map(|(via, ip)| (*via, ip.parse().unwrap()))
            .collect();
        assert_eq!(found, expected);
    }

    #[test_case("eth0", Some(1) ; "name")]
    #[test_case("100.64.0.2", Some(0) ; "address")]
    #[test_case("fd7a:115c:a1e0::2", None ; "address_of_no_link")]
    #[test_case("eth", None ; "part_of_a_name")]
    fn interface_is_found_by_name_or_address(wanted: &str, found: Option<usize>) {
        let links: Vec<PairChoice> = [
            ("tailscale0", "100.64.0.2:22837"),
            ("eth0", "10.0.58.22:22837"),
        ]
        .into_iter()
        .map(|(interface, address)| PairChoice {
            interface: interface.to_owned(),
            address: address.parse().unwrap(),
            url: format!("http://{address}/"),
        })
        .collect();

        assert_eq!(find_interface(&links, wanted), found);
    }

    #[test_case(LAN_ADDRESS, "0.0.0.0", false, true ; "ipv4_for_the_ipv4_wildcard")]
    #[test_case(IPV4_LINK_LOCAL, "0.0.0.0", false, true ; "ipv4_link_local")]
    #[test_case("127.0.0.1", "0.0.0.0", false, false ; "ipv4_loopback")]
    #[test_case(GLOBAL_IPV6, "0.0.0.0", false, false ; "ipv6_for_the_ipv4_wildcard")]
    #[test_case(GLOBAL_IPV6, "::", false, true ; "ipv6_for_the_ipv6_wildcard")]
    #[test_case(IPV6_LINK_LOCAL, "::", true, false ; "ipv6_link_local")]
    #[test_case("::1", "::", true, false ; "ipv6_loopback")]
    #[test_case(LAN_ADDRESS, "::", true, true ; "ipv4_for_a_dual_stack_ipv6_wildcard")]
    #[test_case(LAN_ADDRESS, "::", false, false ; "ipv4_for_an_ipv6_only_wildcard")]
    fn wildcard_bind_is_reached_at_addresses_of_the_families_it_takes(
        ip: &str,
        bound: &str,
        dual_stack: bool,
        reached: bool,
    ) {
        assert_eq!(
            reaches_wildcard(ip.parse().unwrap(), bound.parse().unwrap(), dual_stack),
            reached
        );
    }

    #[test_case("127.0.0.1:22837" ; "loopback")]
    #[test_case("[::1]:22837" ; "ipv6_loopback")]
    #[test_case("10.0.58.22:22837" ; "one_address")]
    fn specific_bind_is_reached_at_its_address_alone(bound: &str) {
        let bound: SocketAddr = bound.parse().unwrap();

        let addresses: Vec<SocketAddr> = pair_interfaces(bound, false)
            .into_iter()
            .map(|interface| interface.address)
            .collect();

        assert_eq!(addresses, [bound]);
    }

    #[test_case("0.0.0.0:22837", false, "127.0.0.1" ; "ipv4")]
    #[test_case("[::]:22837", true, "127.0.0.1" ; "dual_stack")]
    #[test_case("[::]:22837", false, "::1" ; "ipv6_only")]
    fn wildcard_bind_ends_with_the_loopback_of_a_family_it_takes(
        bound: &str,
        dual_stack: bool,
        loopback: &str,
    ) {
        let bound: SocketAddr = bound.parse().unwrap();

        let interfaces = pair_interfaces(bound, dual_stack);

        let (last, rest) = interfaces.split_last().unwrap();
        assert_eq!(
            last.address,
            SocketAddr::new(loopback.parse().unwrap(), bound.port())
        );
        assert!(
            rest.iter()
                .all(|interface| !interface.address.ip().is_loopback()
                    && reaches_wildcard(interface.address.ip(), bound.ip(), dual_stack))
        );
    }
}
