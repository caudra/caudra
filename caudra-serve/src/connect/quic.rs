//! Client QUIC through the tunnel: one quinn endpoint on a virtual socket,
//! fed whichever tunnel is up and serving HTTP/3 with the server's router.
//! The relay routes a client's packets here by the route that starts every
//! connection ID the endpoint issues, so connections outlive a tunnel
//! reconnect, and a client's move to another address.

use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::middleware::{map_request, map_response};
use axum::response::Response;
use caudra_connect::quic::{Route, RoutedCidGenerator};
use caudra_connect::virtual_socket::{DatagramSink, VirtualFeed, virtual_socket};
use caudra_connect::wire::HANDSHAKE_DEADLINE;
use caudra_connect::{PacketReceiver, PacketSender, Tunnel};
use caudra_proxy::tls::crypto_provider;
use http::HeaderValue;
use http::header::ALT_SVC;
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{Connection, Endpoint, EndpointConfig, Incoming, ServerConfig, TokioRuntime};
use rustls::ServerConfig as TlsServerConfig;
use rustls::version::TLS13;
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::ConnectFailure;
use super::certificate::Certificates;
use crate::http3::{H3_ALPN, serve_http3, transport};
use crate::{ConnectPath, DRAIN_BUDGET, SERVE_LIMITS};

/// Where the endpoint believes it listens: the relay's public port.
const ENDPOINT_ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 443);
/// How long a stop waits for HTTP/3 connections to wind down, past the
/// drain budget each has.
pub(super) const DRAIN_SLACK: Duration = Duration::from_millis(500);
const NO_ERROR: u32 = 0;
/// HTTP/3 at the relay's public UDP port, remembered for a day. A connect
/// address is always `https://` at its host alone, so browsers reach it
/// at port 443 over TCP and UDP alike.
pub(super) const ALT_SVC_H3: &str = "h3=\":443\"; ma=86400";

/// Marks a request on a connect connection while the server takes HTTP/3
/// there, so the page it loads opens its sockets over WebTransport.
#[derive(Clone)]
pub(crate) struct OffersHttp3;

/// What carries the tunnel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TunnelTransport {
    Quic,
    #[serde(rename = "websocket")]
    WebSocket,
}

impl TunnelTransport {
    pub(super) fn of(tunnel: &Tunnel) -> Self {
        match tunnel.is_quic() {
            true => Self::Quic,
            false => Self::WebSocket,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Quic => "QUIC",
            Self::WebSocket => "WebSocket",
        }
    }
}

/// Whether browsers reach the server over HTTP/3, or why not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Http3State {
    On,
    /// `[connect] http3` is off.
    OffByConfig,
    /// The relay takes no client QUIC.
    RelayWithoutUdp,
    /// The QUIC endpoint did not start.
    EndpointDown,
}

impl Http3State {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::OffByConfig => "off: [connect] http3 is false",
            Self::RelayWithoutUdp => "off: the relay takes no QUIC",
            Self::EndpointDown => "off: the QUIC endpoint did not start",
        }
    }
}

/// Sends through the tunnel that is up. Without one, or once it ends, a
/// datagram is lost, as on a UDP path, and QUIC sends it again.
#[derive(Debug, Clone, Default)]
struct TunnelSink(Arc<Mutex<Option<PacketSender>>>);

impl TunnelSink {
    fn carry(&self, sender: Option<PacketSender>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = sender;
    }
}

impl DatagramSink for TunnelSink {
    fn try_send_to(&self, datagram: &[u8], destination: SocketAddr) -> io::Result<()> {
        if let Some(sender) = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            && let Err(error) = sender.try_send_to(datagram, destination)
        {
            tracing::trace!(%error, "lost a QUIC datagram on a tunnel that ended");
        }
        Ok(())
    }

    fn poll_writable(&self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// The QUIC endpoint behind the tunnel, while the relay grants a route.
/// Dropping it closes the endpoint and every connection on it.
struct Running {
    route: Route,
    endpoint: Endpoint,
    feed: VirtualFeed,
    accepting: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.accepting.abort();
        self.endpoint.close(NO_ERROR.into(), &[]);
    }
}

/// HTTP/3 through the tunnel for one run of connect: the endpoint moves
/// from tunnel to tunnel and starts again only for another route.
pub(super) struct QuicIngress {
    enabled: bool,
    config: Option<ServerConfig>,
    router: Router,
    stop: CancellationToken,
    slots: Arc<Semaphore>,
    sink: TunnelSink,
    running: Option<Running>,
    advertised: Arc<AtomicBool>,
}

impl QuicIngress {
    pub(super) fn new(
        enabled: bool,
        certificates: Arc<Certificates>,
        router: Router,
        stop: CancellationToken,
        slots: Arc<Semaphore>,
    ) -> Self {
        let config = server_config(certificates)
            .inspect_err(|error| tracing::warn!(%error, "the HTTP/3 endpoint has no TLS config"))
            .ok();
        let advertised = Arc::new(AtomicBool::new(false));
        Self {
            enabled,
            config,
            router: advertising(router, Arc::clone(&advertised)),
            stop,
            slots,
            sink: TunnelSink::default(),
            running: None,
            advertised,
        }
    }

    /// The router every connect connection is served with, which tells
    /// browsers of HTTP/3 while it is up.
    pub(super) fn router(&self) -> Router {
        self.router.clone()
    }

    /// Takes client QUIC through `tunnel` from now on, with an endpoint for
    /// the route its relay grants, which serves HTTP/3 unless it is off.
    pub(super) fn attach(&mut self, tunnel: &mut Tunnel) -> Http3State {
        let state = reported(self.enabled, self.attached(tunnel));
        self.advertised
            .store(state == Http3State::On, Ordering::Relaxed);
        state
    }

    fn attached(&mut self, tunnel: &mut Tunnel) -> Http3State {
        let Some(route) = tunnel.ready().route.clone() else {
            self.running = None;
            return Http3State::RelayWithoutUdp;
        };
        let Some(config) = &self.config else {
            return Http3State::EndpointDown;
        };
        let running = match self.running.take() {
            Some(running) if running.route == route => running,
            _ => match self.start(route, config.clone()) {
                Ok(running) => running,
                Err(error) => {
                    tracing::warn!(%error, "the HTTP/3 endpoint did not start");
                    return Http3State::EndpointDown;
                }
            },
        };
        self.sink.carry(Some(tunnel.packet_sender()));
        if let Some(packets) = tunnel.take_packets() {
            tokio::spawn(deliver(packets, running.feed.clone()));
        }
        self.running = Some(running);
        Http3State::On
    }

    /// Stops sending through the tunnel that ended.
    pub(super) fn detach(&self) {
        self.advertised.store(false, Ordering::Relaxed);
        self.sink.carry(None);
    }

    /// Waits for the HTTP/3 connections a stop asked to wind down, within
    /// the drain budget, then for their closes to leave while the tunnel
    /// still carries their packets.
    pub(super) async fn drain(&mut self) {
        let Some(mut running) = self.running.take() else {
            return;
        };
        self.advertised.store(false, Ordering::Relaxed);
        if time::timeout(DRAIN_BUDGET + DRAIN_SLACK, &mut running.accepting)
            .await
            .is_err()
        {
            tracing::debug!("HTTP/3 connections outlived the drain budget");
        }
        let endpoint = running.endpoint.clone();
        drop(running);
        if time::timeout(DRAIN_SLACK, endpoint.wait_idle())
            .await
            .is_err()
        {
            tracing::debug!("HTTP/3 connections closed without their peers hearing it");
        }
    }

    fn start(&self, route: Route, config: ServerConfig) -> Result<Running, io::Error> {
        let generator = RoutedCidGenerator::new(route.clone()).map_err(io::Error::other)?;
        let mut endpoint_config = EndpointConfig::default();
        endpoint_config.cid_generator(move || Box::new(generator.clone()));
        let (socket, feed) = virtual_socket(ENDPOINT_ADDRESS, self.sink.clone());
        let endpoint = Endpoint::new_with_abstract_socket(
            endpoint_config,
            Some(config),
            socket,
            Arc::new(TokioRuntime),
        )?;
        let accepting = tokio::spawn(accept(
            endpoint.clone(),
            self.enabled.then(|| self.router.clone()),
            self.stop.clone(),
            Arc::clone(&self.slots),
        ));
        tracing::info!(route = %route.encode(), http3 = self.enabled, "QUIC endpoint up");
        Ok(Running {
            route,
            endpoint,
            feed,
            accepting,
        })
    }
}

/// What the status says of HTTP/3 once the endpoint `attached`: off by
/// config whenever config turned it off, whether the endpoint started or
/// not, since it would serve no HTTP/3 either way.
fn reported(enabled: bool, attached: Http3State) -> Http3State {
    match attached {
        Http3State::On | Http3State::EndpointDown if !enabled => Http3State::OffByConfig,
        state => state,
    }
}

/// HTTP/3 over TLS 1.3 with the device's connect certificate, renewed as
/// the TCP ingress's is, and no 0-RTT, whose early data a replay could
/// repeat.
pub(super) fn server_config(
    certificates: Arc<Certificates>,
) -> Result<ServerConfig, ConnectFailure> {
    let mut tls = TlsServerConfig::builder_with_provider(crypto_provider())
        .with_protocol_versions(&[&TLS13])?
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    tls.alpn_protocols = vec![H3_ALPN.to_vec()];
    tls.max_early_data_size = 0;
    let mut config = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    config.transport_config(Arc::new(transport()));
    Ok(config)
}

/// Answers HTTP/3 on TCP connect responses with where to find it, and tells
/// the pages it serves they may open their sockets over WebTransport, while
/// `advertised` holds.
fn advertising(router: Router, advertised: Arc<AtomicBool>) -> Router {
    let offered = Arc::clone(&advertised);
    router
        .layer(map_response(move |mut response: Response| {
            let advertised = advertised.load(Ordering::Relaxed);
            async move {
                if advertised {
                    response
                        .headers_mut()
                        .insert(ALT_SVC, HeaderValue::from_static(ALT_SVC_H3));
                }
                response
            }
        }))
        .layer(map_request(move |mut request: Request| {
            if offered.load(Ordering::Relaxed) {
                request.extensions_mut().insert(OffersHttp3);
            }
            async move { request }
        }))
}

async fn deliver(mut packets: PacketReceiver, feed: VirtualFeed) {
    while let Some(packet) = packets.recv().await {
        feed.feed(packet.client, packet.payload);
    }
}

/// Accepts connections, each holding one of the tunnel's stream slots,
/// until a stop, then waits for them to wind down. Without a `router`, as
/// while HTTP/3 is off, it refuses each one at once, so a browser that
/// remembered HTTP/3 goes back to TCP without waiting for a timeout.
async fn accept(
    endpoint: Endpoint,
    router: Option<Router>,
    stop: CancellationToken,
    slots: Arc<Semaphore>,
) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            () = stop.cancelled() => break,
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else {
                    break;
                };
                let Some(router) = &router else {
                    incoming.refuse();
                    continue;
                };
                let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                    tracing::debug!(client = %incoming.remote_address(), "refused a QUIC connection past the limit");
                    incoming.refuse();
                    continue;
                };
                connections.spawn(serve(incoming, router.clone(), stop.clone(), slot));
            }
            Some(_) = connections.join_next() => {}
        }
    }
    while connections.join_next().await.is_some() {}
}

/// Serves one client as at the address its handshake came from, which a
/// later move of the client does not change.
async fn serve(
    incoming: Incoming,
    router: Router,
    stop: CancellationToken,
    slot: OwnedSemaphorePermit,
) {
    let client = incoming.remote_address();
    let Some(connection) = handshake(incoming, client, false, &stop).await else {
        return;
    };
    serve_http3(
        connection,
        client,
        ConnectPath::Relayed,
        router,
        SERVE_LIMITS.lifetime,
        HANDSHAKE_DEADLINE,
        stop,
    )
    .await;
    drop(slot);
}

/// The connection `incoming` becomes once its handshake completes within
/// [`HANDSHAKE_DEADLINE`], unless a stop comes first. `direct` when it
/// came to the direct endpoint, past the relay.
pub(super) async fn handshake(
    incoming: Incoming,
    client: SocketAddr,
    direct: bool,
    stop: &CancellationToken,
) -> Option<Connection> {
    let handshake = tokio::select! {
        handshake = time::timeout(HANDSHAKE_DEADLINE, incoming) => handshake,
        () = stop.cancelled() => return None,
    };
    match handshake {
        Ok(Ok(connection)) => Some(connection),
        Ok(Err(error)) => {
            tracing::debug!(%error, %client, direct, "a connect client failed its QUIC handshake");
            None
        }
        Err(_) => {
            tracing::debug!(%client, direct, "a connect client timed out in its QUIC handshake");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Http3State, reported};

    #[test_case(true, Http3State::On, Http3State::On ; "on")]
    #[test_case(false, Http3State::On, Http3State::OffByConfig ; "off_by_config")]
    #[test_case(true, Http3State::EndpointDown, Http3State::EndpointDown ; "endpoint_down")]
    #[test_case(false, Http3State::EndpointDown, Http3State::OffByConfig ; "endpoint_down_while_off")]
    #[test_case(false, Http3State::RelayWithoutUdp, Http3State::RelayWithoutUdp ; "relay_without_udp")]
    fn http3_off_by_config_says_so_whatever_the_endpoint_did(
        enabled: bool,
        attached: Http3State,
        expected: Http3State,
    ) {
        assert_eq!(reported(enabled, attached), expected);
    }
}
