//! How a peer reaches the hub: over which path, on which transport, and in
//! which HTTP version, as the Nodes and Devices panels show it.

use axum::extract::Request;
use http::Version;
use serde::{Deserialize, Serialize};

use crate::link::now_ms;
use crate::{ConnectPath, Ingress, Peer, Tailnet};

/// One connection's way to the hub. Clients ignore fields they do not know,
/// so later fields come as optional ones.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Route {
    pub path: RoutePath,
    /// How a [`RoutePath::Direct`] connection crossed the internet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_via: Option<DirectVia>,
    pub transport: RouteTransport,
    pub protocol: RouteProtocol,
    /// UTC milliseconds.
    pub since: u64,
}

/// The network a connection crossed, best first: loopback never leaves the
/// machine, so nothing beats it, and the relay adds a hop through
/// `caudra connect`, so everything beats it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RoutePath {
    /// Loopback, or the server's Unix control socket.
    Local,
    /// Across the internet without the relay.
    Direct,
    /// Any other address the hub listens at directly.
    Lan,
    /// Both ends on tailnet addresses.
    Tailscale,
    /// Through the `caudra connect` relay.
    Relay,
}

/// How a client reaches the hub past the relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectVia {
    /// A global IPv6 address of one of the hub's interfaces.
    Ipv6,
    /// The address the relay saw the tunnel arrive from, reached without a
    /// punch.
    Public,
    /// An address both ends punched through their NATs.
    Punched,
    /// A Tailscale address of one of the hub's interfaces, only a candidate:
    /// a connection from a tailnet takes [`RoutePath::Tailscale`].
    Tailscale,
    /// A private address of one of the hub's interfaces, only a candidate:
    /// a connection from a local network takes [`RoutePath::Lan`].
    Lan,
}

impl DirectVia {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ipv6 => "IPv6",
            Self::Public => "public address",
            Self::Punched => "hole-punched",
            Self::Tailscale => "Tailscale",
            Self::Lan => "LAN",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RouteTransport {
    Quic,
    Tcp,
    /// The server's Unix control socket.
    Unix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RouteProtocol {
    #[serde(rename = "http/1.1")]
    Http1,
    #[serde(rename = "h2")]
    Http2,
    #[serde(rename = "h3")]
    Http3,
}

impl Route {
    /// The route of `request` from now on, from what its connection put on
    /// it, or `None` for a request no connection carried.
    pub(crate) fn of(request: &Request) -> Option<Self> {
        let peer = request.extensions().get::<Peer>()?;
        Some(Self::reached(peer, request))
    }

    /// The route of `request` from `peer`, from now on.
    pub(crate) fn reached(peer: &Peer, request: &Request) -> Self {
        let extensions = request.extensions();
        classify(
            peer,
            extensions
                .get::<Tailnet>()
                .copied()
                .unwrap_or(Tailnet(false)),
            extensions
                .get::<Ingress>()
                .copied()
                .unwrap_or(Ingress::Direct),
            extensions
                .get::<ConnectPath>()
                .copied()
                .unwrap_or(ConnectPath::Relayed),
            request.version(),
            now_ms(),
        )
    }

    /// What two routes the same device holds open count as one by.
    pub(crate) fn key(&self) -> (RoutePath, Option<DirectVia>, RouteTransport) {
        (self.path, self.direct_via, self.transport)
    }
}

/// The route of a connection from `peer` that came in through `ingress`,
/// over `connect_path` when that is connect, and speaks `version`.
pub(crate) fn classify(
    peer: &Peer,
    tailnet: Tailnet,
    ingress: Ingress,
    connect_path: ConnectPath,
    version: Version,
    since: u64,
) -> Route {
    let protocol = match version {
        Version::HTTP_3 => RouteProtocol::Http3,
        Version::HTTP_2 => RouteProtocol::Http2,
        _ => RouteProtocol::Http1,
    };
    let (path, direct_via, transport) = match peer {
        #[cfg(unix)]
        Peer::ControlSocket { .. } => (RoutePath::Local, None, RouteTransport::Unix),
        Peer::Network(addr) => {
            let transport = match protocol {
                RouteProtocol::Http3 => RouteTransport::Quic,
                RouteProtocol::Http1 | RouteProtocol::Http2 => RouteTransport::Tcp,
            };
            let (path, direct_via) = match (ingress, connect_path) {
                (Ingress::Connect, ConnectPath::Relayed) => (RoutePath::Relay, None),
                (Ingress::Connect, ConnectPath::Direct(via)) => (RoutePath::Direct, Some(via)),
                (Ingress::Connect, ConnectPath::Nearby(path)) => (path, None),
                (Ingress::Direct, _) if addr.ip().is_loopback() => (RoutePath::Local, None),
                (Ingress::Direct, _) if tailnet.0 => (RoutePath::Tailscale, None),
                (Ingress::Direct, _) => (RoutePath::Lan, None),
            };
            (path, direct_via, transport)
        }
    };
    Route {
        path,
        direct_via,
        transport,
        protocol,
        since,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::SocketAddr;

    use axum::body::Body;
    use http::Request as HttpRequest;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    #[cfg(unix)]
    use crate::ControlPeer;

    const SINCE: u64 = 1_700_000_000_000;
    const LOOPBACK_V4: &str = "127.0.0.1:50000";
    const LOOPBACK_V6: &str = "[::1]:50000";
    const LAN: &str = "192.168.1.20:50000";
    const TAILNET: &str = "100.101.102.103:50000";
    const RELAY: &str = "203.0.113.9:443";
    const PUBLIC_V4: &str = "198.51.100.4:51234";
    const PUBLIC_V6: &str = "[2001:db8::7]:51234";

    /// A route a test links a node over.
    pub(crate) fn loopback() -> Route {
        network(LOOPBACK_V4, false, Ingress::Direct, Version::HTTP_11)
    }

    fn network(addr: &str, tailnet: bool, ingress: Ingress, version: Version) -> Route {
        let addr: SocketAddr = addr.parse().unwrap();
        classify(
            &Peer::from(addr),
            Tailnet(tailnet),
            ingress,
            ConnectPath::Relayed,
            version,
            SINCE,
        )
    }

    /// The route of an HTTP/3 request from `addr` through connect, with
    /// `path` on it when there is one.
    fn connect_request(addr: &str, path: Option<ConnectPath>) -> Route {
        let addr: SocketAddr = addr.parse().unwrap();
        let mut request = HttpRequest::builder()
            .version(Version::HTTP_3)
            .extension(Peer::from(addr))
            .extension(Ingress::Connect)
            .body(Body::empty())
            .unwrap();
        if let Some(path) = path {
            request.extensions_mut().insert(path);
        }
        Route::of(&request).unwrap()
    }

    #[test_case(LOOPBACK_V4, false, Ingress::Direct, Version::HTTP_11, RoutePath::Local, RouteTransport::Tcp, RouteProtocol::Http1 ; "loopback_v4")]
    #[test_case(LOOPBACK_V6, false, Ingress::Direct, Version::HTTP_11, RoutePath::Local, RouteTransport::Tcp, RouteProtocol::Http1 ; "loopback_v6")]
    #[test_case(LAN, false, Ingress::Direct, Version::HTTP_11, RoutePath::Lan, RouteTransport::Tcp, RouteProtocol::Http1 ; "lan")]
    #[test_case(TAILNET, true, Ingress::Direct, Version::HTTP_11, RoutePath::Tailscale, RouteTransport::Tcp, RouteProtocol::Http1 ; "tailscale")]
    #[test_case(TAILNET, false, Ingress::Direct, Version::HTTP_11, RoutePath::Lan, RouteTransport::Tcp, RouteProtocol::Http1 ; "tailnet_peer_at_a_lan_address")]
    #[test_case(RELAY, false, Ingress::Connect, Version::HTTP_2, RoutePath::Relay, RouteTransport::Tcp, RouteProtocol::Http2 ; "connect_tunnel_over_h2")]
    #[test_case(RELAY, false, Ingress::Connect, Version::HTTP_3, RoutePath::Relay, RouteTransport::Quic, RouteProtocol::Http3 ; "connect_over_h3")]
    #[test_case(LOOPBACK_V4, false, Ingress::Connect, Version::HTTP_2, RoutePath::Relay, RouteTransport::Tcp, RouteProtocol::Http2 ; "connect_from_a_loopback_relay")]
    fn network_peer_is_classified(
        addr: &str,
        tailnet: bool,
        ingress: Ingress,
        version: Version,
        path: RoutePath,
        transport: RouteTransport,
        protocol: RouteProtocol,
    ) {
        let route = network(addr, tailnet, ingress, version);

        assert_eq!(
            (
                route.path,
                route.transport,
                route.protocol,
                route.direct_via
            ),
            (path, transport, protocol, None)
        );
    }

    #[cfg(unix)]
    #[test]
    fn control_socket_is_local_over_unix() {
        let route = classify(
            &Peer::ControlSocket(ControlPeer::default()),
            Tailnet(false),
            Ingress::Direct,
            ConnectPath::Relayed,
            Version::HTTP_11,
            SINCE,
        );

        assert_eq!(
            (route.path, route.transport, route.protocol),
            (RoutePath::Local, RouteTransport::Unix, RouteProtocol::Http1)
        );
    }

    #[test_case(PUBLIC_V4, None, RoutePath::Relay, None ; "no_path_is_the_relay")]
    #[test_case(PUBLIC_V4, Some(ConnectPath::Relayed), RoutePath::Relay, None ; "relayed")]
    #[test_case(PUBLIC_V6, Some(ConnectPath::Direct(DirectVia::Ipv6)), RoutePath::Direct, Some(DirectVia::Ipv6) ; "direct_ipv6")]
    #[test_case(PUBLIC_V4, Some(ConnectPath::Direct(DirectVia::Public)), RoutePath::Direct, Some(DirectVia::Public) ; "direct_public")]
    #[test_case(PUBLIC_V4, Some(ConnectPath::Direct(DirectVia::Punched)), RoutePath::Direct, Some(DirectVia::Punched) ; "direct_punched")]
    #[test_case(TAILNET, Some(ConnectPath::Nearby(RoutePath::Tailscale)), RoutePath::Tailscale, None ; "nearby_tailscale")]
    #[test_case(LAN, Some(ConnectPath::Nearby(RoutePath::Lan)), RoutePath::Lan, None ; "nearby_lan")]
    fn connect_requests_take_their_path(
        addr: &str,
        connect_path: Option<ConnectPath>,
        path: RoutePath,
        direct_via: Option<DirectVia>,
    ) {
        let route = connect_request(addr, connect_path);

        assert_eq!(
            (route.path, route.direct_via, route.transport),
            (path, direct_via, RouteTransport::Quic)
        );
    }

    #[test]
    fn direct_path_means_nothing_off_connect() {
        let route = classify(
            &Peer::from(LAN.parse::<SocketAddr>().unwrap()),
            Tailnet(false),
            Ingress::Direct,
            ConnectPath::Direct(DirectVia::Public),
            Version::HTTP_11,
            SINCE,
        );

        assert_eq!((route.path, route.direct_via), (RoutePath::Lan, None));
    }

    #[test]
    fn direct_route_serializes_how_it_crossed() {
        let route = connect_request(PUBLIC_V6, Some(ConnectPath::Direct(DirectVia::Ipv6)));

        assert_eq!(
            serde_json::to_value(Route {
                since: SINCE,
                ..route
            })
            .unwrap(),
            json!({"path": "direct", "direct_via": "ipv6", "transport": "quic", "protocol": "h3", "since": SINCE})
        );
    }

    #[test]
    fn nearby_route_serializes_as_its_path_over_http3() {
        let route = connect_request(TAILNET, Some(ConnectPath::Nearby(RoutePath::Tailscale)));

        assert_eq!(
            serde_json::to_value(Route {
                since: SINCE,
                ..route
            })
            .unwrap(),
            json!({"path": "tailscale", "transport": "quic", "protocol": "h3", "since": SINCE})
        );
    }

    #[test]
    fn route_serializes_as_clients_read_it() {
        let route = network(RELAY, false, Ingress::Connect, Version::HTTP_3);

        assert_eq!(
            serde_json::to_value(&route).unwrap(),
            json!({"path": "relay", "transport": "quic", "protocol": "h3", "since": SINCE})
        );
    }

    #[test]
    fn request_without_a_connection_has_no_route() {
        assert_eq!(Route::of(&Request::new(Body::empty())), None);
    }
}
