//! Which push endpoints the server sends to. A subscriber names the URL, so
//! the server reaches only public hosts, unless the user allows their own
//! network, and connects only to the addresses it vetted.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use caudra_proxy::ProxyRoute;
use http::Uri;
use reqwest::Client;
use reqwest::redirect::Policy;
use rustls::ClientConfig;
use tokio::net::lookup_host;
use url::{Host, Url};

use super::PushError;
use crate::connect::{route_intercept, routed_builder};

/// reqwest dials the URL's port, or the scheme's default, whatever port a
/// pinned address carries.
const ANY_PORT: u16 = 0;
/// Networks no push is sent to: this host, link-local, multicast, reserved,
/// benchmarking, and documentation ranges.
const FORBIDDEN_V4: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 88, 99, 0), 24),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];
/// The LAN ranges and carrier-grade NAT, which tailnets use.
const PRIVATE_V4: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
];
/// Unique local addresses, which tailnets and LANs use.
const PRIVATE_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7);
/// The well-known NAT64 prefix, which reaches the IPv4 address in its last
/// 32 bits.
const NAT64_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96);
const GLOBAL_UNICAST_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3);
/// Global unicast space that is not one public host: IETF protocol
/// assignments with Teredo, both documentation ranges, and 6to4, which
/// tunnel to IPv4 addresses of any kind.
const FORBIDDEN_GLOBAL_V6: &[(Ipv6Addr, u32)] = &[
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16),
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20),
];

#[derive(Debug, PartialEq, Eq)]
enum Reach {
    Public,
    Private,
    Forbidden,
}

/// An endpoint the policy admitted, with the addresses its name resolved to.
///
/// Behind a proxy the pin has no effect: the proxy resolves the name, and
/// one with split-horizon DNS can reach another address than those vetted
/// here. Certificate verification and refused redirects leave such a host
/// no more than a TLS ClientHello for the endpoint's name.
#[derive(Debug)]
pub(super) struct Endpoint {
    url: Url,
    route: ProxyRoute,
    pinned: Option<Vec<SocketAddr>>,
}

impl Endpoint {
    /// Admits `url` when every address its host resolves to here is public,
    /// or private with `allow_private`. Loopback and link-local stay refused
    /// either way.
    pub(super) async fn vet(url: &Url, allow_private: bool) -> Result<Self, PushError> {
        let route = caudra_config::proxy_route(url);
        let pinned = match url.host().ok_or(PushError::NoHost)? {
            Host::Ipv4(address) => {
                admit(IpAddr::V4(address), allow_private)?;
                None
            }
            Host::Ipv6(address) => {
                admit(IpAddr::V6(address), allow_private)?;
                None
            }
            Host::Domain(name) => {
                let resolved = lookup_host((name, ANY_PORT)).await.map(Iterator::collect);
                pin(name, resolved, allow_private, proxied(url, &route))?
            }
        };
        Ok(Self {
            url: url.clone(),
            route,
            pinned,
        })
    }

    /// `url` unvetted, for a push service a test runs on loopback.
    #[cfg(test)]
    pub(super) fn local(url: &Url) -> Self {
        Self {
            url: url.clone(),
            route: caudra_config::proxy_route(url),
            pinned: None,
        }
    }

    /// A client over `tls` that never follows a redirect and connects only
    /// to the vetted addresses.
    pub(super) fn client(&self, tls: ClientConfig) -> Result<Client, PushError> {
        let mut builder = routed_builder(tls, &self.route)?.redirect(Policy::none());
        if let (Some(domain), Some(addresses)) = (self.url.domain(), &self.pinned) {
            builder = builder.resolve_to_addrs(domain, addresses);
        }
        Ok(builder.build()?)
    }
}

/// The addresses `name` is pinned to once looked up. Only private-endpoint
/// opt-in permits a proxy to resolve a name the local resolver cannot.
fn pin(
    name: &str,
    resolved: io::Result<Vec<SocketAddr>>,
    allow_private: bool,
    proxied: bool,
) -> Result<Option<Vec<SocketAddr>>, PushError> {
    let addresses = match resolved {
        Ok(addresses) if !addresses.is_empty() => addresses,
        _ if proxied && allow_private => return Ok(None),
        Ok(_) => {
            return Err(PushError::Unresolved {
                host: name.to_owned(),
            });
        }
        Err(source) => {
            return Err(PushError::Resolve {
                host: name.to_owned(),
                source,
            });
        }
    };
    for address in &addresses {
        admit(address.ip(), allow_private)?;
    }
    Ok(Some(addresses))
}

fn proxied(url: &Url, route: &ProxyRoute) -> bool {
    url.as_str()
        .parse::<Uri>()
        .is_ok_and(|destination| route_intercept(&destination, route).is_some())
}

fn admit(address: IpAddr, allow_private: bool) -> Result<(), PushError> {
    match (reach(address), allow_private) {
        (Reach::Public, _) | (Reach::Private, true) => Ok(()),
        _ => Err(PushError::Forbidden { address }),
    }
}

fn reach(address: IpAddr) -> Reach {
    match address.to_canonical() {
        IpAddr::V4(address) => {
            let address = u32::from(address);
            if FORBIDDEN_V4.iter().any(|&net| in_v4(address, net)) {
                Reach::Forbidden
            } else if PRIVATE_V4.iter().any(|&net| in_v4(address, net)) {
                Reach::Private
            } else {
                Reach::Public
            }
        }
        IpAddr::V6(address) => {
            let [.., a, b, c, d] = address.octets();
            let address = u128::from(address);
            if in_v6(address, NAT64_V6) {
                reach(IpAddr::V4(Ipv4Addr::new(a, b, c, d)))
            } else if in_v6(address, PRIVATE_V6) {
                Reach::Private
            } else if in_v6(address, GLOBAL_UNICAST_V6)
                && !FORBIDDEN_GLOBAL_V6.iter().any(|&net| in_v6(address, net))
            {
                Reach::Public
            } else {
                Reach::Forbidden
            }
        }
    }
}

fn in_v4(address: u32, (network, prefix): (Ipv4Addr, u32)) -> bool {
    let host_bits = u32::BITS - prefix;
    address >> host_bits == u32::from(network) >> host_bits
}

fn in_v6(address: u128, (network, prefix): (Ipv6Addr, u32)) -> bool {
    let host_bits = u128::BITS - prefix;
    address >> host_bits == u128::from(network) >> host_bits
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};
    use std::net::{IpAddr, SocketAddr};

    use caudra_proxy::ProxyEnv;
    use test_case::test_case;
    use url::Url;

    use super::{Endpoint, Reach, pin, proxied, reach};
    use crate::push::PushError;

    const NAME: &str = "push.example.test";
    const PUBLIC_V4: &str = "8.8.8.8:0";
    const PUBLIC_V6: &str = "[2606:4700:4700::1111]:0";
    const PRIVATE: &str = "10.1.2.3:0";
    const LOOPBACK: &str = "127.0.0.1:0";
    const ENDPOINT: &str = "https://push.example.test/send/abc";
    const PROXY: &str = "http://127.0.0.1:8080";
    const HTTPS_PROXY_VAR: &str = "HTTPS_PROXY";
    const NO_PROXY_VAR: &str = "NO_PROXY";

    fn addresses(addresses: &[&str]) -> Vec<SocketAddr> {
        addresses
            .iter()
            .map(|address| address.parse().unwrap())
            .collect()
    }

    #[test_case("8.8.8.8", Reach::Public ; "public_v4")]
    #[test_case("2606:4700:4700::1111", Reach::Public ; "public_v6")]
    #[test_case("10.1.2.3", Reach::Private ; "private_10")]
    #[test_case("172.16.0.1", Reach::Private ; "private_172")]
    #[test_case("192.168.1.10", Reach::Private ; "private_192")]
    #[test_case("100.100.1.1", Reach::Private ; "cgnat_tailnet")]
    #[test_case("fd7a:115c:a1e0::1", Reach::Private ; "ula_tailnet")]
    #[test_case("0.0.0.0", Reach::Forbidden ; "unspecified_v4")]
    #[test_case("::", Reach::Forbidden ; "unspecified_v6")]
    #[test_case("127.0.0.1", Reach::Forbidden ; "loopback_v4")]
    #[test_case("::1", Reach::Forbidden ; "loopback_v6")]
    #[test_case("::ffff:127.0.0.1", Reach::Forbidden ; "mapped_loopback")]
    #[test_case("::ffff:10.0.0.1", Reach::Private ; "mapped_private")]
    #[test_case("169.254.169.254", Reach::Forbidden ; "link_local_v4")]
    #[test_case("fe80::1", Reach::Forbidden ; "link_local_v6")]
    #[test_case("224.0.0.251", Reach::Forbidden ; "multicast_v4")]
    #[test_case("ff02::1", Reach::Forbidden ; "multicast_v6")]
    #[test_case("255.255.255.255", Reach::Forbidden ; "broadcast")]
    #[test_case("192.0.2.1", Reach::Forbidden ; "documentation_v4_first")]
    #[test_case("198.51.100.7", Reach::Forbidden ; "documentation_v4_second")]
    #[test_case("203.0.113.9", Reach::Forbidden ; "documentation_v4_third")]
    #[test_case("2001:db8::1", Reach::Forbidden ; "documentation_v6")]
    #[test_case("3ffe:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Reach::Public ; "below_documentation_v6_3fff")]
    #[test_case("3fff::", Reach::Forbidden ; "documentation_v6_3fff_first")]
    #[test_case("3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff", Reach::Forbidden ; "documentation_v6_3fff_last")]
    #[test_case("3fff:1000::", Reach::Public ; "above_documentation_v6_3fff")]
    #[test_case("2001::1", Reach::Forbidden ; "teredo")]
    #[test_case("2002:7f00:1::1", Reach::Forbidden ; "six_to_four")]
    #[test_case("64:ff9b::808:808", Reach::Public ; "nat64_public")]
    #[test_case("64:ff9b::a01:203", Reach::Private ; "nat64_private")]
    #[test_case("64:ff9b::7f00:1", Reach::Forbidden ; "nat64_loopback")]
    #[test_case("198.18.0.1", Reach::Forbidden ; "benchmarking")]
    #[test_case("192.88.99.1", Reach::Forbidden ; "deprecated_six_to_four_relay")]
    fn push_address_reach(address: &str, expected: Reach) {
        assert_eq!(reach(address.parse::<IpAddr>().unwrap()), expected);
    }

    #[test_case(Ok(addresses(&[PUBLIC_V4, PUBLIC_V6])), false, false, Some(addresses(&[PUBLIC_V4, PUBLIC_V6])) ; "all_public")]
    #[test_case(Ok(addresses(&[PUBLIC_V4, PRIVATE])), true, false, Some(addresses(&[PUBLIC_V4, PRIVATE])) ; "private_when_allowed")]
    #[test_case(Ok(addresses(&[PUBLIC_V4])), false, true, Some(addresses(&[PUBLIC_V4])) ; "public_behind_a_proxy")]
    #[test_case(Ok(Vec::new()), true, true, None ; "unresolved_behind_a_private_proxy")]
    #[test_case(Err(io::Error::from(ErrorKind::NotFound)), true, true, None ; "lookup_failed_behind_a_private_proxy")]
    fn push_lookup_pins(
        resolved: io::Result<Vec<SocketAddr>>,
        allow_private: bool,
        proxied: bool,
        expected: Option<Vec<SocketAddr>>,
    ) {
        assert_eq!(
            pin(NAME, resolved, allow_private, proxied).unwrap(),
            expected
        );
    }

    #[test_case(Ok(addresses(&[PUBLIC_V4, PRIVATE])), false, false, PushError::Forbidden { address: PRIVATE.parse::<SocketAddr>().unwrap().ip() } ; "private")]
    #[test_case(Ok(addresses(&[PUBLIC_V4, PRIVATE])), false, true, PushError::Forbidden { address: PRIVATE.parse::<SocketAddr>().unwrap().ip() } ; "private_behind_a_proxy")]
    #[test_case(Ok(addresses(&[LOOPBACK])), true, true, PushError::Forbidden { address: LOOPBACK.parse::<SocketAddr>().unwrap().ip() } ; "loopback_even_when_allowed")]
    #[test_case(Ok(Vec::new()), false, false, PushError::Unresolved { host: NAME.to_owned() } ; "unresolved")]
    #[test_case(Err(io::Error::from(ErrorKind::NotFound)), false, false, PushError::Resolve { host: NAME.to_owned(), source: io::Error::from(ErrorKind::NotFound) } ; "lookup_failed")]
    #[test_case(Ok(Vec::new()), false, true, PushError::Unresolved { host: NAME.to_owned() } ; "unresolved_behind_a_proxy")]
    #[test_case(Err(io::Error::from(ErrorKind::NotFound)), false, true, PushError::Resolve { host: NAME.to_owned(), source: io::Error::from(ErrorKind::NotFound) } ; "lookup_failed_behind_a_proxy")]
    fn push_lookup_refused(
        resolved: io::Result<Vec<SocketAddr>>,
        allow_private: bool,
        proxied: bool,
        expected: PushError,
    ) {
        let refused = pin(NAME, resolved, allow_private, proxied);

        assert_eq!(refused.unwrap_err().to_string(), expected.to_string());
    }

    #[test_case(Some(""), true ; "proxied")]
    #[test_case(Some(".example.test"), false ; "bypassed")]
    #[test_case(None, false ; "direct")]
    fn push_endpoint_follows_the_proxy_route(bypass: Option<&str>, expected: bool) {
        let url = Url::parse(ENDPOINT).unwrap();
        let route = ProxyEnv::from_lookup(|key| match key {
            HTTPS_PROXY_VAR => bypass.map(|_| PROXY.to_owned()),
            NO_PROXY_VAR => bypass.map(str::to_owned),
            _ => None,
        })
        .route(&url);

        assert_eq!(proxied(&url, &route), expected);
    }

    #[test_case("https://8.8.8.8/push", false ; "public_v4")]
    #[test_case("https://[2606:4700:4700::1111]/push", false ; "public_v6")]
    #[test_case("https://10.0.0.5:8443/up", true ; "lan_when_allowed")]
    #[test_case("https://100.101.102.103/up", true ; "tailnet_when_allowed")]
    #[test_case("https://[fd7a:115c:a1e0::5]/up", true ; "tailnet_v6_when_allowed")]
    #[tokio::test]
    async fn push_endpoint_admitted(endpoint: &str, allow_private: bool) {
        let url = Url::parse(endpoint).unwrap();

        let vetted = Endpoint::vet(&url, allow_private).await.unwrap();

        assert_eq!(vetted.url, url);
        assert_eq!(vetted.pinned, None);
    }

    #[test_case("https://10.0.0.5/up", false ; "lan")]
    #[test_case("https://100.101.102.103/up", false ; "tailnet")]
    #[test_case("https://127.0.0.1/up", true ; "loopback_even_when_allowed")]
    #[test_case("https://[::1]/up", true ; "loopback_v6_even_when_allowed")]
    #[test_case("https://169.254.169.254/latest", true ; "metadata_even_when_allowed")]
    #[test_case("https://localhost/up", true ; "name_resolving_to_loopback")]
    #[tokio::test]
    async fn push_endpoint_forbidden(endpoint: &str, allow_private: bool) {
        let refused = Endpoint::vet(&Url::parse(endpoint).unwrap(), allow_private).await;

        assert!(matches!(refused, Err(PushError::Forbidden { .. })));
    }
}
