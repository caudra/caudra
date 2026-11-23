//! `GET /api/addresses`: where a signed-in device reaches this server from
//! elsewhere, so an app paired on one network finds it on another. It
//! answers, most likely first:
//!
//! ```json
//! {"addresses": [
//!   {"kind": "direct", "url": "http://192.168.1.20:22837"},
//!   {"kind": "tailscale", "url": "http://100.101.102.103:22837"},
//!   {"kind": "connect", "url": "https://quiet-otter.d.caudra.net"}
//! ],
//!  "direct": [
//!   {"address": "[2001:db8::22]:41641", "via": "ipv6"},
//!   {"address": "203.0.113.7:51234", "via": "public"},
//!   {"address": "100.101.102.103:41641", "via": "tailscale"},
//!   {"address": "192.168.1.20:41641", "via": "lan"}
//! ],
//!  "direct_host": "quiet-otter.d.caudra.net"}
//! ```
//!
//! The kind `direct` is an address on a local network, `tailscale` one on a
//! tailnet, and `connect` the `caudra connect` address while it is on.
//! Loopback is never listed. A client ignores a kind it does not know.
//!
//! While connect is online with `[connect] direct` on, the `direct` list
//! names the UDP addresses where a client opens QUIC to this server past the
//! relay, and `direct_host` the name its TLS handshake and requests must
//! carry there. Both are absent otherwise. A `tailscale` or `lan` one is the
//! endpoint on this server's tailnet or local network, which no punch aims
//! at.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::connect::DirectCandidate;
use crate::instance::HTTP_SCHEME;
use crate::interfaces::{PairInterface, is_tailscale};
use crate::routes::AppState;

pub(crate) const ADDRESSES_PATH: &str = "/api/addresses";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[serde(rename_all = "snake_case")]
pub(crate) enum AddressKind {
    Direct,
    Tailscale,
    Connect,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub(crate) struct Address {
    pub kind: AddressKind,
    pub url: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub(crate) struct Addresses {
    pub addresses: Vec<Address>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct: Vec<DirectCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_host: Option<String>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(ADDRESSES_PATH, get(addresses))
}

async fn addresses(State(state): State<Arc<AppState>>) -> Json<Addresses> {
    let connect = state.connect.link().map(|link| Address {
        kind: AddressKind::Connect,
        url: link.url(),
    });
    let status = state.connect.status();
    let (direct, direct_host) = match status.host {
        Some(host) if status.direct && !status.direct_candidates.is_empty() => {
            (status.direct_candidates, Some(host))
        }
        _ => (Vec::new(), None),
    };
    Json(Addresses {
        addresses: listed(&state.pair_interfaces).chain(connect).collect(),
        direct,
        direct_host,
    })
}

/// The addresses of `interfaces` beyond loopback, in their order.
fn listed(interfaces: &[PairInterface]) -> impl Iterator<Item = Address> {
    interfaces
        .iter()
        .map(|interface| interface.address)
        .filter(|address| !address.ip().is_loopback())
        .map(|address| Address {
            kind: if is_tailscale(address.ip()) {
                AddressKind::Tailscale
            } else {
                AddressKind::Direct
            },
            url: format!("{HTTP_SCHEME}{address}"),
        })
}

#[cfg(test)]
mod tests {
    use http::{Method, StatusCode};
    use test_case::test_case;

    use serde_json::json;

    use super::{ADDRESSES_PATH, Address, AddressKind, Addresses, listed};
    use crate::connect::DirectCandidate;
    use crate::interfaces::PairInterface;
    use crate::route::DirectVia;
    use crate::test_server::TestServer;

    const LAN: &str = "192.168.1.20:22837";
    const TAILNET: &str = "100.101.102.103:22837";
    const TAILNET_V6: &str = "[fd7a:115c:a1e0::5]:22837";
    const LOOPBACK: &str = "127.0.0.1:22837";
    const LAN_URL: &str = "http://192.168.1.20:22837";
    const TAILNET_URL: &str = "http://100.101.102.103:22837";
    const TAILNET_V6_URL: &str = "http://[fd7a:115c:a1e0::5]:22837";
    const INTERFACE: &str = "en0";
    const DIRECT_HOST: &str = "quiet-otter.d.caudra.net";
    const PUBLIC_CANDIDATE: &str = "203.0.113.7:51234";
    const TAILSCALE_CANDIDATE: &str = "100.101.102.103:41641";
    const LAN_CANDIDATE: &str = "192.168.1.20:41641";

    fn interface(address: &str) -> PairInterface {
        PairInterface {
            interface: INTERFACE.to_owned(),
            address: address.parse().unwrap(),
        }
    }

    #[test_case(LAN, Some((AddressKind::Direct, LAN_URL)) ; "lan")]
    #[test_case(TAILNET, Some((AddressKind::Tailscale, TAILNET_URL)) ; "tailnet")]
    #[test_case(TAILNET_V6, Some((AddressKind::Tailscale, TAILNET_V6_URL)) ; "tailnet_v6")]
    #[test_case(LOOPBACK, None ; "loopback")]
    fn addresses_name_each_kind(address: &str, expected: Option<(AddressKind, &str)>) {
        let found: Vec<Address> = listed(&[interface(address)]).collect();

        let expected: Vec<Address> = expected
            .into_iter()
            .map(|(kind, url)| Address {
                kind,
                url: url.to_owned(),
            })
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn nearby_candidates_are_listed_as_direct_ones_by_their_network() {
        let listed = Addresses {
            addresses: Vec::new(),
            direct: [
                (PUBLIC_CANDIDATE, DirectVia::Public),
                (TAILSCALE_CANDIDATE, DirectVia::Tailscale),
                (LAN_CANDIDATE, DirectVia::Lan),
            ]
            .into_iter()
            .map(|(address, via)| DirectCandidate {
                address: address.parse().unwrap(),
                via,
            })
            .collect(),
            direct_host: Some(DIRECT_HOST.to_owned()),
        };

        assert_eq!(
            serde_json::to_value(&listed).unwrap(),
            json!({
                "addresses": [],
                "direct": [
                    {"address": PUBLIC_CANDIDATE, "via": "public"},
                    {"address": TAILSCALE_CANDIDATE, "via": "tailscale"},
                    {"address": LAN_CANDIDATE, "via": "lan"},
                ],
                "direct_host": DIRECT_HOST,
            })
        );
    }

    #[test]
    fn addresses_need_a_sign_in() {
        let server = TestServer::start();

        let refused = server.send(Method::GET, ADDRESSES_PATH, |request| request);

        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn addresses_of_a_loopback_server_are_none() {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::GET, ADDRESSES_PATH, |request| {
            request.bearer_auth(&token)
        });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let listed: Addresses = serde_json::from_str(&reply.body).unwrap();
        assert!(listed.addresses.is_empty());
        assert!(listed.direct.is_empty());
        assert_eq!(listed.direct_host, None);
    }
}
