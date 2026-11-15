//! The tunnel to the relay: dialled again with backoff whenever it ends,
//! and each stream it carries served through TLS by the server's router.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use caudra_connect::client::tunnel_request;
use caudra_connect::wire::{HANDSHAKE_DEADLINE, MAX_STREAMS, StreamOpen, websocket_config};
use caudra_connect::{ConnectError, DeviceKey, Tunnel, TunnelStream};
use hyper_util::rt::TokioIo;
use reqwest::{NoProxy, Proxy};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::client_async_with_config;
use tokio_tungstenite::tungstenite::Error as WebSocketError;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use super::certificate::Certificates;
use super::{
    Backoff, Connect, ConnectFailure, ConnectState, HTTPS_SCHEME, RelayNetwork, Session,
    TUNNEL_RETRY_FIRST, TUNNEL_RETRY_LAST, provider, stopped,
};
use crate::{Ingress, Peer, SERVE_LIMITS, Tailnet, serve_connection};

const HTTP_1_1: &[u8] = b"http/1.1";
const HTTPS: &str = "https";
const NO_HOST: &str = "has no host";
const NO_PORT: &str = "has no port";
const NO_SERVER_NAME: &str = "has no valid TLS server name";
const BYPASS_SEPARATOR: &str = ",";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const UNREADABLE_ROOTS: &str = "the certificate authorities trusted for the relay do not parse";

/// Keeps the tunnel open until `stop`: online while it lasts, dialled again
/// from half a second up to half a minute apart. The connect address stays
/// in the link address list across a drop, so nodes keep it as a fallback.
pub(super) async fn run(connect: &Connect, session: &Session, stop: &CancellationToken) {
    let Some(serving) = connect.serving.get() else {
        return;
    };
    let acceptor = match acceptor(Arc::clone(&connect.certificates)) {
        Ok(acceptor) => acceptor,
        Err(error) => return connect.failed(&error),
    };
    let tls = match client_tls(&connect.network) {
        Ok(tls) => tls,
        Err(error) => return connect.failed(&error),
    };
    let address = Url::parse(&format!("{HTTPS_SCHEME}{}", session.device.host)).ok();
    let slots = Arc::new(Semaphore::new(MAX_STREAMS));
    let mut retry = Backoff::new(TUNNEL_RETRY_FIRST, TUNNEL_RETRY_LAST);
    loop {
        let dialled = tokio::select! {
            () = stop.cancelled() => return,
            dialled = dial(
                &session.device.relay,
                connect.network.relay_address,
                &session.key,
                Arc::clone(&tls),
            ) => dialled,
        };
        match dialled {
            Ok(mut tunnel) => {
                retry.reset();
                tracing::info!(host = %tunnel.ready().host, "connect tunnel online");
                connect.status.send_modify(|status| {
                    status.state = ConnectState::Online;
                    status.last_error = None;
                });
                if let Some(links) = &connect.links
                    && let Err(error) = links.set_connect_address(address.clone())
                {
                    tracing::warn!(%error, "the link address list has no connect address");
                }
                let ended = loop {
                    let accepted = tokio::select! {
                        () = stop.cancelled() => return,
                        accepted = tunnel.accept() => accepted,
                    };
                    let (open, stream) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => break error,
                    };
                    let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                        tracing::debug!(client = %open.client_addr, "dropped a tunnel stream past the limit");
                        continue;
                    };
                    tokio::spawn(serve_stream(
                        open,
                        stream,
                        acceptor.clone(),
                        serving.router.clone(),
                        stop.clone(),
                        slot,
                    ));
                };
                connect.failed(&ended.into());
            }
            Err(error) => connect.failed(&error.into()),
        }
        connect
            .status
            .send_modify(|status| status.state = ConnectState::Connecting);
        if stopped(retry.next(), stop).await {
            return;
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
        Tailnet(false),
        Ingress::Connect,
        SERVE_LIMITS.lifetime,
        stop,
    )
    .await;
    drop(slot);
}

fn acceptor(certificates: Arc<Certificates>) -> Result<TlsAcceptor, ConnectFailure> {
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    config.alpn_protocols = vec![HTTP_1_1.to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Opens the tunnel to `relay`, at `address` in place of its host's when
/// given, and authenticates as `key`.
// TODO(connect-tunnel-proxy): dial through `caudra_config::proxy_route(relay)`
// with HTTP CONNECT, as the relay client's requests already go.
async fn dial(
    relay: &Url,
    address: Option<SocketAddr>,
    key: &DeviceKey,
    tls: Arc<ClientConfig>,
) -> Result<Tunnel, ConnectError> {
    let host = relay.host_str().ok_or(ConnectError::RelayUrl(NO_HOST))?;
    let name = match relay.host().ok_or(ConnectError::RelayUrl(NO_HOST))? {
        Host::Domain(name) => name.to_owned(),
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => ip.to_string(),
    };
    let port = relay
        .port_or_known_default()
        .ok_or(ConnectError::RelayUrl(NO_PORT))?;
    let request = tunnel_request(relay)?;
    let connected = match address {
        Some(address) => time::timeout(HANDSHAKE_DEADLINE, TcpStream::connect(address)).await,
        None => {
            time::timeout(
                HANDSHAKE_DEADLINE,
                TcpStream::connect((name.as_str(), port)),
            )
            .await
        }
    };
    let stream = connected.map_err(|_| ConnectError::Timeout)??;
    stream.set_nodelay(true)?;
    if relay.scheme() != HTTPS {
        return upgrade(stream, request, key, host).await;
    }
    let name = ServerName::try_from(name).map_err(|_| ConnectError::RelayUrl(NO_SERVER_NAME))?;
    let stream = time::timeout(
        HANDSHAKE_DEADLINE,
        TlsConnector::from(tls).connect(name, stream),
    )
    .await
    .map_err(|_| ConnectError::Timeout)??;
    upgrade(stream, request, key, host).await
}

async fn upgrade<S>(
    stream: S,
    request: Request,
    key: &DeviceKey,
    relay_host: &str,
) -> Result<Tunnel, ConnectError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let upgraded = client_async_with_config(request, stream, Some(websocket_config()));
    let (socket, _) = time::timeout(HANDSHAKE_DEADLINE, upgraded)
        .await
        .map_err(|_| ConnectError::Timeout)?
        .map_err(|error| match error {
            WebSocketError::Http(response) => ConnectError::Api {
                status: response.status().as_u16(),
                message: String::from_utf8_lossy(response.body().as_deref().unwrap_or_default())
                    .trim()
                    .to_owned(),
            },
            error => error.into(),
        })?;
    Tunnel::handshake(socket, key, relay_host).await
}

/// The client for the relay's API over `network`, through the proxy
/// Caudra's own requests to `relay` take, never one the process environment
/// names.
pub(super) fn http_client(
    relay: &Url,
    network: &RelayNetwork,
) -> Result<reqwest::Client, ConnectFailure> {
    let tls = Arc::unwrap_or_clone(client_tls(network)?);
    let mut builder = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(caudra_proxy::user_agent())
        .timeout(REQUEST_TIMEOUT)
        .no_proxy();
    if let (Some(address), Some(host)) = (network.relay_address, relay.host_str()) {
        builder = builder.resolve(host, address);
    }
    if let Some((proxy, bypass)) = caudra_config::proxy_route(relay).proxy() {
        let bypass = NoProxy::from_string(&bypass.join(BYPASS_SEPARATOR));
        builder = builder.proxy(Proxy::all(proxy.to_string())?.no_proxy(bypass));
    }
    Ok(builder.build()?)
}

/// Trusts the system's certificate authorities, or only those `network`
/// names.
fn client_tls(network: &RelayNetwork) -> Result<Arc<ClientConfig>, ConnectFailure> {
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
        ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}
