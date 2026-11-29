//! The tunnel to the relay: dialled again with backoff whenever it ends,
//! and each stream it carries served through TLS by the server's router.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use caudra_connect::client::tunnel_request;
use caudra_connect::quic_tunnel::{TunnelSide, transport_config};
use caudra_connect::wire::{
    HANDSHAKE_DEADLINE, MAX_STREAMS, QUIC_ALPN, RefuseCode, StreamOpen, websocket_config,
};
use caudra_connect::{ConnectError, DeviceKey, Tunnel, TunnelStream};
use caudra_proxy::ProxyRoute;
use caudra_proxy::tls::crypto_provider;
use futures_util::FutureExt;
use futures_util::future::{Fuse, FusedFuture};
use http::Uri;
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use hyper_util::rt::TokioIo;
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{ClientConfig as QuinnClientConfig, Endpoint};
use reqwest::{Client, ClientBuilder, NoProxy, Proxy};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, lookup_host};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{self, Instant};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::client_async_with_config;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use super::certificate::Certificates;
use super::direct::DirectEndpoint;
use super::quic::{QuicIngress, TunnelTransport, server_config};
use super::{
    Backoff, Connect, ConnectFailure, ConnectState, RelayNetwork, Session, TUNNEL_RETRY_FIRST,
    TUNNEL_RETRY_LAST, stopped,
};
use crate::{Ingress, Peer, SERVE_LIMITS, serve_connection};

/// What the acceptor offers a browser, HTTP/2 first. A node that dials in
/// offers no protocol, so its WebSocket speaks HTTP/1.1.
const H2: &[u8] = b"h2";
const HTTP_1_1: &[u8] = b"http/1.1";
const HTTPS: &str = "https";
const NO_HOST: &str = "has no host";
const NO_PORT: &str = "has no port";
const NO_SERVER_NAME: &str = "has no valid TLS server name";
const BYPASS_SEPARATOR: &str = ",";
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const UNREADABLE_ROOTS: &str = "the certificate authorities trusted for the relay do not parse";
const HTTP: &str = "http";
const HTTP_PORT: u16 = 80;
const INVALID_PROXY: &str = "the tunnel proxy URL is invalid";
const UNSUPPORTED_PROXY: &str =
    "the connect tunnel requires an http:// proxy; other proxy schemes are not supported";
const PROXY_REFUSED: &str = "the HTTP proxy refused the connect tunnel";
const PROXY_HEADER_LIMIT: usize = 8192;
const WRONG_READY_HOST: &str = "the tunnel host differs from the registered device host";
const NO_QUIC_CIPHER_SUITE: &str = "the relay TLS config has no QUIC cipher suite";
/// How long a QUIC tunnel may take to reach the relay before the WebSocket
/// one is dialled instead, as when UDP is blocked.
const QUIC_FALLBACK: Duration = Duration::from_secs(3);
const QUIC_RETRY_FIRST: Duration = Duration::from_secs(30);
const QUIC_RETRY_LAST: Duration = Duration::from_secs(10 * 60);

/// Keeps the tunnel open until `stop`: online while it lasts, dialled again
/// from half a second up to half a minute apart. The connect address stays
/// in the link address list across a drop, so nodes keep it as a fallback.
/// With `[connect] direct`, QUIC tunnels dial from one endpoint that also
/// takes direct clients, which a stop lets wind down.
pub(super) async fn run(
    connect: &Arc<Connect>,
    session: &Session,
    stop: &CancellationToken,
) -> Result<(), ConnectFailure> {
    let mut direct = None;
    let carried = carry(connect, session, stop, &mut direct).await;
    if carried.is_ok()
        && let Some(direct) = direct
    {
        direct.drain().await;
    }
    carried
}

async fn carry(
    connect: &Arc<Connect>,
    session: &Session,
    stop: &CancellationToken,
    direct: &mut Option<DirectEndpoint>,
) -> Result<(), ConnectFailure> {
    let Some(serving) = connect.serving.get() else {
        return Ok(());
    };
    let acceptor = match acceptor(Arc::clone(&connect.certificates)) {
        Ok(acceptor) => acceptor,
        Err(error) => {
            connect.failed(&error);
            return Ok(());
        }
    };
    let tls = match client_tls(&connect.network) {
        Ok(tls) => tls,
        Err(error) => {
            connect.failed(&error);
            return Ok(());
        }
    };
    let slots = Arc::new(Semaphore::new(MAX_STREAMS));
    let http3 = connect.config.as_ref().is_some_and(|config| config.http3);
    let mut ingress = QuicIngress::new(
        http3,
        Arc::clone(&connect.certificates),
        serving.router.clone(),
        stop.clone(),
        Arc::clone(&slots),
    );
    let router = ingress.router();
    let dialer = Dialer {
        relay: &session.device.relay,
        network: &connect.network,
        key: &session.key,
        tls,
        expected_host: &session.device.host,
    };
    let mut quic = quic_allowed(
        dialer.relay,
        dialer.network,
        &caudra_config::proxy_route(dialer.relay),
    )
    .then(|| {
        QuicRetry::new(
            connect
                .network
                .quic_retry_first()
                .unwrap_or(QUIC_RETRY_FIRST),
        )
    });
    let direct_config = (quic.is_some()
        && connect.config.as_ref().is_some_and(|config| config.direct))
    .then(|| server_config(Arc::clone(&connect.certificates)))
    .and_then(|config| {
        config
            .inspect_err(|error| tracing::warn!(%error, "direct QUIC has no TLS config"))
            .ok()
    });
    let mut retry = Backoff::new(TUNNEL_RETRY_FIRST, TUNNEL_RETRY_LAST);
    let mut upgraded = None;
    loop {
        if let Some(config) = &direct_config
            && direct.is_none()
        {
            *direct = DirectEndpoint::open(
                connect,
                config.clone(),
                router.clone(),
                stop.clone(),
                Arc::clone(&slots),
            )
            .inspect_err(|error| tracing::warn!(%error, "the direct QUIC endpoint did not start"))
            .ok();
        }
        let shared = direct.as_ref().map(DirectEndpoint::endpoint);
        let dialled = match upgraded.take() {
            Some(tunnel) => Ok(tunnel),
            None => tokio::select! {
                () = stop.cancelled() => return Ok(()),
                dialled = dialer.dial(quic.as_mut(), shared) => dialled,
            },
        };
        let failure = match dialled {
            Ok(mut tunnel) => {
                retry.reset();
                let online_since = Instant::now();
                let transport = TunnelTransport::of(&tunnel);
                let http3 = ingress.attach(&mut tunnel);
                tracing::info!(host = %tunnel.ready().host, ?transport, ?http3, "connect tunnel online");
                if let Some(direct) = direct.as_ref() {
                    match transport {
                        TunnelTransport::Quic => direct.publish(tunnel.ready().observed),
                        TunnelTransport::WebSocket => direct.withdraw(),
                    }
                }
                connect.came_online(session, transport, http3);
                let mut upgrade = pin!(Fuse::terminated());
                if transport == TunnelTransport::WebSocket
                    && let Some(quic) = &quic
                {
                    upgrade.set(dialer.upgrade(quic.due_at(), shared).fuse());
                }
                let ended = loop {
                    let accepted = tokio::select! {
                        () = stop.cancelled() => {
                            ingress.drain().await;
                            return Ok(());
                        }
                        accepted = tunnel.accept() => accepted,
                        dialled = &mut upgrade => match upgraded_or_retry(dialled, quic.as_mut()) {
                            Some(ended) => break ended,
                            None => {
                                if let Some(quic) = &quic {
                                    upgrade.set(dialer.upgrade(quic.due_at(), shared).fuse());
                                }
                                continue;
                            }
                        },
                    };
                    let (open, stream) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            let dialling = !upgrade.is_terminated()
                                && quic.as_ref().is_some_and(QuicRetry::due);
                            if !dialling {
                                break Ended::Failed(error);
                            }
                            tracing::debug!(%error, "the WebSocket tunnel ended while QUIC dials");
                            let dialled = tokio::select! {
                                () = stop.cancelled() => {
                                    ingress.drain().await;
                                    return Ok(());
                                }
                                dialled = &mut upgrade => dialled,
                            };
                            break upgraded_or_retry(dialled, quic.as_mut())
                                .unwrap_or(Ended::Failed(error));
                        }
                    };
                    let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                        tracing::debug!(client = %open.client_addr, "dropped a tunnel stream past the limit");
                        continue;
                    };
                    tokio::spawn(serve_stream(
                        open,
                        stream,
                        acceptor.clone(),
                        router.clone(),
                        stop.clone(),
                        slot,
                    ));
                };
                ingress.detach();
                match ended {
                    Ended::Upgraded(tunnel) => {
                        tracing::info!("connect tunnel moves to QUIC");
                        upgraded = Some(tunnel);
                        continue;
                    }
                    Ended::Failed(error) => {
                        if transport == TunnelTransport::Quic
                            && let Some(quic) = &mut quic
                        {
                            quic.ended(online_since.elapsed());
                        }
                        error
                    }
                }
            }
            Err(error) => error,
        };
        match failure {
            error @ ConnectError::Suspended { .. } => return Err(error.into()),
            error @ ConnectError::Refused {
                code: RefuseCode::Revoked | RefuseCode::UnknownDevice,
                ..
            } => {
                *direct = None;
                tokio::select! {
                    () = stop.cancelled() => return Ok(()),
                    result = connect.poll_device(session) => result?,
                }
                connect.failed(&error.into());
            }
            error => connect.failed(&error.into()),
        }
        connect.publish_running(|status| status.state = ConnectState::Connecting);
        if stopped(retry.next(), stop).await {
            return Ok(());
        }
    }
}

/// Ends TLS for one client with the certificate presented now, then serves
/// it as the listeners serve theirs, as a client at the address the relay
/// saw.
async fn serve_stream(
    open: StreamOpen,
    stream: TunnelStream,
    acceptor: TlsAcceptor,
    router: Router,
    stop: CancellationToken,
    slot: OwnedSemaphorePermit,
) {
    let tls = match time::timeout(HANDSHAKE_DEADLINE, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(error)) => {
            tracing::debug!(%error, client = %open.client_addr, "a connect client failed TLS");
            return;
        }
        Err(_) => {
            tracing::debug!(client = %open.client_addr, "a connect client timed out in TLS");
            return;
        }
    };
    serve_connection(
        TokioIo::new(tls),
        router,
        Peer::from(open.client_addr),
        None,
        Ingress::Connect,
        SERVE_LIMITS.lifetime,
        stop,
    )
    .await;
    drop(slot);
}

fn acceptor(certificates: Arc<Certificates>) -> Result<TlsAcceptor, ConnectFailure> {
    let mut config = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    config.alpn_protocols = vec![H2.to_vec(), HTTP_1_1.to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Dials one session's tunnel: over QUIC when it may, else over a WebSocket.
struct Dialer<'a> {
    relay: &'a Url,
    network: &'a RelayNetwork,
    key: &'a DeviceKey,
    tls: Arc<ClientConfig>,
    expected_host: &'a str,
}

/// How a tunnel stopped carrying the server.
enum Ended {
    /// A QUIC tunnel replaced the WebSocket one.
    Upgraded(Tunnel),
    Failed(ConnectError),
}

/// What a WebSocket tunnel ends in once its upgrade dialled: the QUIC
/// tunnel, or the relay's refusal of the device, which a WebSocket meets
/// too. Any other failure leaves the WebSocket carrying the server, and
/// `None`, with QUIC tried again later.
fn upgraded_or_retry(
    dialled: Result<Tunnel, ConnectError>,
    quic: Option<&mut QuicRetry>,
) -> Option<Ended> {
    match dialled {
        Ok(tunnel) => Some(Ended::Upgraded(tunnel)),
        Err(error @ (ConnectError::Suspended { .. } | ConnectError::Refused { .. })) => {
            Some(Ended::Failed(error))
        }
        Err(error) => {
            tracing::debug!(%error, "the connect tunnel stays on its WebSocket");
            if let Some(quic) = quic {
                quic.failed();
            }
            None
        }
    }
}

/// Whether the tunnel may run over QUIC: not when `route` sends the relay
/// through an HTTP proxy, which carries only TCP, nor when a test forces
/// the WebSocket.
fn quic_allowed(relay: &Url, network: &RelayNetwork, route: &ProxyRoute) -> bool {
    !network.forces_websocket() && matches!(tunnel_proxy(relay, route), Ok(None))
}

impl Dialer<'_> {
    /// The QUIC tunnel when `quic` says it is due and it comes up within
    /// [`QUIC_FALLBACK`], else the WebSocket one. A relay that refuses the
    /// device over QUIC would refuse it over a WebSocket too.
    async fn dial(
        &self,
        quic: Option<&mut QuicRetry>,
        shared: Option<&Endpoint>,
    ) -> Result<Tunnel, ConnectError> {
        if let Some(quic) = quic
            && quic.due()
        {
            match self.dial_quic(shared).await {
                Ok(tunnel) => return Ok(tunnel),
                Err(error @ (ConnectError::Suspended { .. } | ConnectError::Refused { .. })) => {
                    return Err(error);
                }
                Err(error) => {
                    tracing::debug!(%error, "the QUIC tunnel did not come up, dialling a WebSocket");
                    quic.failed();
                }
            }
        }
        dial(
            self.relay,
            self.network.relay_address,
            self.key,
            Arc::clone(&self.tls),
            self.expected_host,
        )
        .await
    }

    /// The QUIC tunnel that replaces a WebSocket one, dialled at `at`.
    async fn upgrade(
        &self,
        at: Instant,
        shared: Option<&Endpoint>,
    ) -> Result<Tunnel, ConnectError> {
        time::sleep_until(at).await;
        self.dial_quic(shared).await
    }

    /// Opens the tunnel over QUIC to the relay's UDP port, the relay URL's,
    /// or where the network sends it in place of its host, trying each
    /// address the host resolves to with an equal share of what is left of
    /// [`QUIC_FALLBACK`], handshake included. It dials from `shared` when
    /// given, else from an endpoint of its own.
    async fn dial_quic(&self, shared: Option<&Endpoint>) -> Result<Tunnel, ConnectError> {
        let deadline = Instant::now() + QUIC_FALLBACK;
        let name = server_name(self.relay)?;
        let port = self
            .relay
            .port_or_known_default()
            .ok_or(ConnectError::RelayUrl(NO_PORT))?;
        let mut crypto = ClientConfig::clone(&self.tls);
        crypto.alpn_protocols = vec![QUIC_ALPN.to_vec()];
        let crypto = QuicClientConfig::try_from(crypto)
            .map_err(|_| ConnectError::Protocol(NO_QUIC_CIPHER_SUITE))?;
        let mut config = QuinnClientConfig::new(Arc::new(crypto));
        config.transport_config(Arc::new(transport_config(TunnelSide::Device)));
        let addresses: Vec<SocketAddr> = match self
            .network
            .relay_udp_address
            .or(self.network.relay_address)
        {
            Some(address) => vec![address],
            None => time::timeout_at(deadline, lookup_host((name.as_str(), port)))
                .await
                .map_err(|_| ConnectError::Timeout)??
                .collect(),
        };
        let mut failure = ConnectError::RelayUrl(NO_HOST);
        for (tried, &address) in addresses.iter().enumerate() {
            let left = u32::try_from(addresses.len() - tried).unwrap_or(u32::MAX);
            let share = deadline.saturating_duration_since(Instant::now()) / left;
            let dialled = time::timeout(
                share,
                self.dial_quic_at(config.clone(), address, &name, shared),
            )
            .await
            .unwrap_or(Err(ConnectError::Timeout));
            match dialled {
                Ok(tunnel) => return Ok(tunnel),
                Err(error @ (ConnectError::Suspended { .. } | ConnectError::Refused { .. })) => {
                    return Err(error);
                }
                Err(error) => {
                    tracing::debug!(%error, %address, "the relay did not take QUIC at this address");
                    failure = error;
                }
            }
        }
        Err(failure)
    }

    async fn dial_quic_at(
        &self,
        config: QuinnClientConfig,
        address: SocketAddr,
        name: &str,
        shared: Option<&Endpoint>,
    ) -> Result<Tunnel, ConnectError> {
        let host = self
            .relay
            .host_str()
            .ok_or(ConnectError::RelayUrl(NO_HOST))?;
        let connecting = match shared {
            Some(endpoint) => endpoint.connect_with(config, address, name),
            None => {
                let local = match address {
                    SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
                    SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
                };
                Endpoint::client(local)?.connect_with(config, address, name)
            }
        };
        let connection = connecting.map_err(io::Error::other)?.await?;
        let tunnel = Tunnel::handshake_quic(connection, self.key, host).await?;
        if tunnel.ready().host != self.expected_host {
            return Err(ConnectError::RelayUrl(WRONG_READY_HOST));
        }
        Ok(tunnel)
    }
}

/// When to try QUIC again: from `first` up to ten minutes apart, while the
/// WebSocket tunnel carries the server, after QUIC failed to come up or
/// went down within `first`.
struct QuicRetry {
    backoff: Backoff,
    healthy_after: Duration,
    due: Instant,
}

impl QuicRetry {
    fn new(first: Duration) -> Self {
        Self {
            backoff: Backoff::new(first, QUIC_RETRY_LAST),
            healthy_after: first,
            due: Instant::now(),
        }
    }

    fn due(&self) -> bool {
        Instant::now() >= self.due
    }

    fn due_at(&self) -> Instant {
        self.due
    }

    fn failed(&mut self) {
        self.due = Instant::now() + self.backoff.next();
    }

    /// A QUIC tunnel that ended after `lasted`: one that stayed up a while
    /// worked, and QUIC is due again at once, else it failed.
    fn ended(&mut self, lasted: Duration) {
        if lasted < self.healthy_after {
            self.failed();
            return;
        }
        self.backoff.reset();
        self.due = Instant::now();
    }
}

fn server_name(relay: &Url) -> Result<String, ConnectError> {
    Ok(match relay.host().ok_or(ConnectError::RelayUrl(NO_HOST))? {
        Host::Domain(name) => name.to_owned(),
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
    })
}

/// Opens the tunnel to `relay`, at `address` in place of its host's when
/// given, and authenticates as `key`.
async fn dial(
    relay: &Url,
    address: Option<SocketAddr>,
    key: &DeviceKey,
    tls: Arc<ClientConfig>,
    expected_host: &str,
) -> Result<Tunnel, ConnectError> {
    dial_with_route(
        relay,
        address,
        key,
        tls,
        expected_host,
        &caudra_config::proxy_route(relay),
    )
    .await
}

async fn dial_with_route(
    relay: &Url,
    address: Option<SocketAddr>,
    key: &DeviceKey,
    tls: Arc<ClientConfig>,
    expected_host: &str,
    route: &ProxyRoute,
) -> Result<Tunnel, ConnectError> {
    let host = relay.host_str().ok_or(ConnectError::RelayUrl(NO_HOST))?;
    let name = server_name(relay)?;
    let port = relay
        .port_or_known_default()
        .ok_or(ConnectError::RelayUrl(NO_PORT))?;
    let request = tunnel_request(relay)?;
    let proxy = tunnel_proxy(relay, route)?;
    let stream = time::timeout(HANDSHAKE_DEADLINE, async {
        if let Some(proxy) = proxy {
            return proxy_connect(&proxy, host, port).await;
        }
        Ok(match address {
            Some(address) => TcpStream::connect(address).await?,
            None => TcpStream::connect((name.as_str(), port)).await?,
        })
    })
    .await
    .map_err(|_| ConnectError::Timeout)??;
    stream.set_nodelay(true)?;
    if relay.scheme() != HTTPS {
        return upgrade(stream, request, key, host, expected_host).await;
    }
    let name = ServerName::try_from(name).map_err(|_| ConnectError::RelayUrl(NO_SERVER_NAME))?;
    let stream = time::timeout(
        HANDSHAKE_DEADLINE,
        TlsConnector::from(tls).connect(name, stream),
    )
    .await
    .map_err(|_| ConnectError::Timeout)??;
    upgrade(stream, request, key, host, expected_host).await
}

fn tunnel_proxy(relay: &Url, route: &ProxyRoute) -> Result<Option<Intercept>, ConnectError> {
    let Some((proxy, _)) = route.proxy() else {
        return Ok(None);
    };
    let destination = relay
        .as_str()
        .parse()
        .map_err(|_| ConnectError::RelayUrl(NO_HOST))?;
    let matcher = Matcher::builder().all(proxy.to_string()).build();
    if matcher.intercept(&destination).is_none() {
        return Err(ConnectError::RelayUrl(INVALID_PROXY));
    }
    let proxy = route_intercept(&destination, route);
    if proxy
        .as_ref()
        .is_some_and(|proxy| proxy.uri().scheme_str() != Some(HTTP))
    {
        return Err(ConnectError::RelayUrl(UNSUPPORTED_PROXY));
    }
    Ok(proxy)
}

/// The proxy `route` takes a request to `destination` through, or `None`
/// when its bypass list sends it direct, matched as reqwest matches it.
pub(crate) fn route_intercept(destination: &Uri, route: &ProxyRoute) -> Option<Intercept> {
    let (proxy, bypass) = route.proxy()?;
    Matcher::builder()
        .all(proxy.to_string())
        .no(bypass.join(BYPASS_SEPARATOR))
        .build()
        .intercept(destination)
}

async fn proxy_connect(
    proxy: &Intercept,
    host: &str,
    port: u16,
) -> Result<TcpStream, ConnectError> {
    let address = proxy.uri();
    let proxy_host = address
        .host()
        .ok_or(ConnectError::RelayUrl(INVALID_PROXY))?
        .trim_matches(['[', ']']);
    let mut stream =
        TcpStream::connect((proxy_host, address.port_u16().unwrap_or(HTTP_PORT))).await?;
    let authority = format!("{host}:{port}");
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n").into_bytes();
    if let Some(auth) = proxy.basic_auth() {
        request.extend_from_slice(b"Proxy-Authorization: ");
        request.extend_from_slice(auth.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    stream.write_all(&request).await?;
    let mut response = Vec::new();
    while response.len() < PROXY_HEADER_LIMIT {
        response.push(stream.read_u8().await?);
        if response.ends_with(b"\r\n\r\n") {
            let status = String::from_utf8_lossy(&response);
            let mut fields = status.lines().next().unwrap_or_default().split_whitespace();
            if matches!(fields.next(), Some("HTTP/1.0" | "HTTP/1.1"))
                && fields
                    .next()
                    .and_then(|field| field.parse::<u16>().ok())
                    .is_some_and(|status| (200..300).contains(&status))
            {
                return Ok(stream);
            }
            break;
        }
    }
    Err(ConnectError::RelayUrl(PROXY_REFUSED))
}

async fn upgrade<S>(
    stream: S,
    request: Request,
    key: &DeviceKey,
    relay_host: &str,
    expected_host: &str,
) -> Result<Tunnel, ConnectError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let upgraded = client_async_with_config(request, stream, Some(websocket_config()));
    let (socket, _) = time::timeout(HANDSHAKE_DEADLINE, upgraded)
        .await
        .map_err(|_| ConnectError::Timeout)?
        .map_err(ConnectError::from)?;
    let tunnel = Tunnel::handshake(socket, key, relay_host).await?;
    if tunnel.ready().host != expected_host {
        return Err(ConnectError::RelayUrl(WRONG_READY_HOST));
    }
    Ok(tunnel)
}

/// The client for the relay's API over `network`, through the proxy
/// Caudra's own requests to `relay` take, never one the process environment
/// names.
pub(super) fn http_client(relay: &Url, network: &RelayNetwork) -> Result<Client, ConnectFailure> {
    Ok(http_builder(relay, network)?.build()?)
}

pub(super) fn probe_client(relay: &Url, network: &RelayNetwork) -> Result<Client, ConnectFailure> {
    Ok(http_builder(relay, network)?
        .pool_max_idle_per_host(0)
        .http1_only()
        .build()?)
}

pub(super) fn http_builder(
    relay: &Url,
    network: &RelayNetwork,
) -> Result<ClientBuilder, ConnectFailure> {
    let tls = Arc::unwrap_or_clone(client_tls(network)?);
    let mut builder = routed_builder(tls, &caudra_config::proxy_route(relay))?;
    if let (Some(address), Some(host)) = (network.relay_address, relay.host_str()) {
        builder = builder.resolve(host, address);
    }
    Ok(builder)
}

/// A client for Caudra's own requests over `tls`, through the proxy `route`
/// names and never one the process environment names.
pub(crate) fn routed_builder(
    tls: ClientConfig,
    route: &ProxyRoute,
) -> Result<ClientBuilder, ConnectFailure> {
    let mut builder = Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(caudra_proxy::user_agent())
        .timeout(REQUEST_TIMEOUT)
        .no_proxy();
    if let Some((proxy, bypass)) = route.proxy() {
        let bypass = NoProxy::from_string(&bypass.join(BYPASS_SEPARATOR));
        builder = builder.proxy(Proxy::all(proxy.to_string())?.no_proxy(bypass));
    }
    Ok(builder)
}

/// Trusts the system's certificate authorities, or only those `network`
/// names. Loads the system's, so call it off the async runtime.
pub(crate) fn client_tls(network: &RelayNetwork) -> Result<Arc<ClientConfig>, ConnectFailure> {
    let mut roots = RootCertStore::empty();
    if let Some(pem) = &network.roots_pem {
        for certificate in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            roots.add(certificate.map_err(|_| ConnectFailure::Certificate(UNREADABLE_ROOTS))?)?;
        }
        return client_config(roots);
    }
    let native = rustls_native_certs::load_native_certs();
    for error in &native.errors {
        tracing::debug!(%error, "a system certificate authority did not load");
    }
    roots.add_parsable_certificates(native.certs);
    client_config(roots)
}

fn client_config(roots: RootCertStore) -> Result<Arc<ClientConfig>, ConnectFailure> {
    Ok(Arc::new(
        ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_connect::label::Label;
    use caudra_connect::wire::RefuseCode;
    use caudra_connect::{ConnectError, DeviceKey, RelayClient};
    use caudra_proxy::ProxyEnv;
    use caudra_relay::testing::TestRelay;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
    use tokio::net::{TcpListener, TcpStream};
    use url::Url;

    use super::{
        Ended, PROXY_REFUSED, QUIC_RETRY_FIRST, QuicRetry, UNSUPPORTED_PROXY, WRONG_READY_HOST,
        client_tls, dial_with_route, http_client, quic_allowed, tunnel_proxy, upgraded_or_retry,
    };
    use crate::connect::RelayNetwork;

    const TARGET: &str = "https://relay.example.test";
    const AUTHORITY: &str = "http://user:p%40ss@127.0.0.1:8080";
    const BASIC_AUTH: &str = "Proxy-Authorization: Basic dXNlcjpwQHNz\r\n";
    const LOOPBACK: &str = "127.0.0.1:0";
    const WRONG_HOST: &str = "wrong.d.example.test";

    #[test_case("", false ; "proxied")]
    #[test_case(".example.test", true ; "domain_bypass")]
    #[test_case("*", true ; "all_bypass")]
    fn tunnel_uses_the_shared_proxy_route(bypass: &str, direct: bool) {
        let relay = Url::parse(TARGET).unwrap();
        let route = ProxyEnv::from_lookup(|key| match key {
            "HTTPS_PROXY" => Some(AUTHORITY.into()),
            "NO_PROXY" => Some(bypass.into()),
            _ => None,
        })
        .route(&relay);
        assert_eq!(tunnel_proxy(&relay, &route).unwrap().is_none(), direct);
    }

    #[test_case(None, false, true ; "direct")]
    #[test_case(Some(""), false, false ; "proxied")]
    #[test_case(Some(".example.test"), false, true ; "bypassed")]
    #[test_case(None, true, false ; "forced_websocket")]
    fn quic_runs_only_where_the_relay_is_reached_direct(
        bypass: Option<&str>,
        tcp_only: bool,
        allowed: bool,
    ) {
        let relay = Url::parse(TARGET).unwrap();
        let route = ProxyEnv::from_lookup(|key| match (key, bypass) {
            ("HTTPS_PROXY", Some(_)) => Some(AUTHORITY.into()),
            ("NO_PROXY", Some(bypass)) => Some(bypass.into()),
            _ => None,
        })
        .route(&relay);
        let network = RelayNetwork {
            tcp_only,
            ..RelayNetwork::default()
        };
        assert_eq!(quic_allowed(&relay, &network, &route), allowed);
    }

    #[test_case(ConnectError::Refused { code: RefuseCode::Revoked, reason: String::new() }, true ; "refused")]
    #[test_case(ConnectError::Timeout, false ; "timed_out")]
    fn only_a_refusal_of_the_device_ends_the_websocket_its_upgrade_failed_on(
        error: ConnectError,
        ends: bool,
    ) {
        let mut quic = QuicRetry::new(QUIC_RETRY_FIRST);

        let ended = upgraded_or_retry(Err(error), Some(&mut quic));

        assert_eq!(matches!(ended, Some(Ended::Failed(_))), ends);
        assert_eq!(quic.due(), ends);
    }

    #[test_case("socks5://127.0.0.1:1080" ; "socks")]
    #[test_case("https://127.0.0.1:8080" ; "https_proxy")]
    fn unsupported_proxy_never_falls_back_to_direct(proxy: &str) {
        let relay = Url::parse(TARGET).unwrap();
        let route = ProxyEnv::from_lookup(|key| (key == "HTTPS_PROXY").then(|| proxy.to_owned()))
            .route(&relay);
        assert!(matches!(
            tunnel_proxy(&relay, &route),
            Err(ConnectError::RelayUrl(UNSUPPORTED_PROXY))
        ));
    }

    #[test_case(false, false, false ; "connect_then_tls_and_websocket")]
    #[test_case(true, false, false ; "proxy_basic_auth")]
    #[test_case(false, true, false ; "proxy_refusal")]
    #[test_case(false, false, true ; "ready_host_must_match_registration")]
    #[tokio::test]
    async fn tunnel_dials_through_an_http_connect_proxy(
        auth: bool,
        refuse: bool,
        wrong_host: bool,
    ) {
        let relay = TestRelay::start().await.unwrap();
        let network = RelayNetwork {
            roots_pem: Some(relay.root_pem().into()),
            relay_address: Some(relay.addr()),
            ..RelayNetwork::default()
        };
        let key = Arc::new(DeviceKey::generate().unwrap());
        let client = RelayClient::new(
            http_client(relay.relay_url(), &network).unwrap(),
            relay.relay_url().clone(),
            Arc::clone(&key),
        );
        let device = client
            .register(&Label::generate().unwrap().hash())
            .await
            .unwrap();
        let listener = TcpListener::bind(LOOPBACK).await.unwrap();
        let proxy_url = format!(
            "http://{}{}",
            if auth { "user:p%40ss@" } else { "" },
            listener.local_addr().unwrap()
        );
        let route =
            ProxyEnv::from_lookup(|name| (name == "HTTPS_PROXY").then(|| proxy_url.clone()))
                .route(relay.relay_url());
        let upstream = relay.addr();
        let authority = format!(
            "{}:{}",
            relay.relay_url().host_str().unwrap(),
            relay.relay_url().port_or_known_default().unwrap()
        );
        let proxy = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with(&format!("CONNECT {authority} HTTP/1.1\r\n")));
            assert_eq!(request.contains(BASIC_AUTH), auth);
            if refuse {
                stream
                    .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                    .await
                    .unwrap();
            } else {
                let mut target = TcpStream::connect(upstream).await.unwrap();
                stream
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .unwrap();
                let _ = copy_bidirectional(&mut stream, &mut target).await;
            }
        });
        let expected_host = if wrong_host { WRONG_HOST } else { &device.host };
        let result = dial_with_route(
            relay.relay_url(),
            None,
            &key,
            client_tls(&network).unwrap(),
            expected_host,
            &route,
        )
        .await;
        if refuse {
            assert!(matches!(result, Err(ConnectError::RelayUrl(PROXY_REFUSED))));
        } else if wrong_host {
            assert!(matches!(
                result,
                Err(ConnectError::RelayUrl(WRONG_READY_HOST))
            ));
        } else {
            let tunnel = result.unwrap();
            assert_eq!(tunnel.ready().host, device.host);
            drop(tunnel);
        }
        proxy.abort();
        let _ = proxy.await;
    }
}
