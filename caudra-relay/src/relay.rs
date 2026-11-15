//! The relay: accepts TLS connections, routes them by SNI, and drains on shutdown.

use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::{Pin, pin},
    sync::{Arc, atomic::Ordering},
    task::{Context, Poll},
    time::Duration,
};

use axum::{Extension, Router, routing::get};
use caudra_connect::{
    ConnectError, Verifier,
    api::PATH_HEALTH,
    wire::{MAX_CLIENT_HELLO, StreamOpen},
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinSet,
    time::{Instant, interval, sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{info, warn};

use crate::{
    api::{self, ClientAddr},
    certificates::{Issued, issue, key_and_csr},
    config::RelayConfig,
    issuer::{IssueError, Issuer},
    metrics::{Metrics, Outcome},
    registry::{Registry, RegistryError, RelayCertificate},
    sni::{ClientHello, server_name},
    splice::{Traffic, splice},
    tls::{CertificateSlot, certified_key, server_config},
    tunnels::{Route, Tunnels},
    unix_now,
};

const CLIENT_HELLO_DEADLINE: Duration = Duration::from_secs(10);
const TLS_HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
const STREAM_OPEN_DEADLINE: Duration = Duration::from_secs(10);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
const EXPIRY_INTERVAL: Duration = Duration::from_secs(60 * 60);
const RENEWAL_RETRY: Duration = Duration::from_secs(60 * 60);
const RESTARTED: &str = "the relay restarted before the order finished";
const PATH_METRICS: &str = "/metrics";
const HEALTHY: &str = "ok";

#[derive(Debug, Error)]
pub enum RelayError {
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error("relay certificate failed: {0}")]
    Issue(#[from] IssueError),
    #[error("relay TLS failed: {0}")]
    Tls(#[from] rustls::Error),
    #[error("relay I/O failed: {0}")]
    Io(#[from] io::Error),
}

pub(crate) struct Shared {
    pub config: RelayConfig,
    pub registry: Registry,
    pub issuer: Arc<dyn Issuer>,
    pub verifier: Verifier,
    pub tunnels: Tunnels,
    pub metrics: Metrics,
    /// Client connections and certificate orders, which a shutdown drains.
    pub tasks: TaskTracker,
    /// Stops accepting connections and winds down idle API connections.
    pub draining: CancellationToken,
    /// Ends everything still open once the drain is over.
    pub closing: CancellationToken,
}

pub struct Relay {
    shared: Arc<Shared>,
    acceptor: TlsAcceptor,
    api: Router,
    listening: watch::Sender<bool>,
    background: JoinSet<()>,
}

impl Relay {
    /// Loads or obtains the relay host's certificate through `issuer`, then starts renewing it
    /// and expiring inactive devices in the background.
    pub async fn start(
        config: RelayConfig,
        registry: Registry,
        issuer: Arc<dyn Issuer>,
    ) -> Result<Self, RelayError> {
        registry.fail_pending_orders(RESTARTED).await?;
        let certificate = relay_certificate(&registry, issuer.as_ref(), &config.relay_host).await?;
        let slot = Arc::new(CertificateSlot::new(certified_key(
            &certificate.issued.chain_pem,
            &certificate.key_pkcs8,
        )?));
        let acceptor = TlsAcceptor::from(Arc::new(server_config(Arc::clone(&slot))?));
        let shared = Arc::new(Shared {
            config,
            registry,
            issuer,
            verifier: Verifier::new(),
            tunnels: Tunnels::default(),
            metrics: Metrics::default(),
            tasks: TaskTracker::new(),
            draining: CancellationToken::new(),
            closing: CancellationToken::new(),
        });
        let mut background = JoinSet::new();
        background.spawn(renew_relay_certificate(
            Arc::clone(&shared),
            slot,
            certificate.issued,
        ));
        background.spawn(expire_devices(Arc::clone(&shared)));
        Ok(Self {
            api: api::router(Arc::clone(&shared)),
            shared,
            acceptor,
            listening: watch::channel(false).0,
            background,
        })
    }

    /// `/metrics` and `/healthz`, for the metrics listener only.
    pub fn metrics_router(&self) -> Router {
        let shared = Arc::clone(&self.shared);
        Router::new()
            .route(
                PATH_METRICS,
                get(move || async move {
                    shared
                        .metrics
                        .render(shared.tunnels.len(), shared.draining.is_cancelled())
                }),
            )
            .route(PATH_HEALTH, get(|| async { HEALTHY }))
    }

    #[cfg(debug_assertions)]
    pub(crate) fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    /// True while the relay accepts connections.
    pub fn listening(&self) -> watch::Receiver<bool> {
        self.listening.subscribe()
    }

    /// Serves until `shutdown` resolves, then stops accepting and waits up to the configured
    /// drain for open streams and orders before closing what is left.
    pub async fn serve(mut self, listeners: Vec<TcpListener>, shutdown: impl Future<Output = ()>) {
        let mut accepting = JoinSet::new();
        for listener in listeners {
            accepting.spawn(accept(
                Arc::clone(&self.shared),
                listener,
                self.acceptor.clone(),
                self.api.clone(),
            ));
        }
        self.listening.send_replace(true);
        shutdown.await;
        let shared = &self.shared;
        info!(
            open = shared.tasks.len(),
            drain_secs = shared.config.drain.as_secs(),
            "draining"
        );
        shared.draining.cancel();
        while accepting.join_next().await.is_some() {}
        self.listening.send_replace(false);
        shared.tasks.close();
        if timeout(shared.config.drain, shared.tasks.wait())
            .await
            .is_err()
        {
            warn!(
                open = shared.tasks.len(),
                "drain deadline passed, closing what is still open"
            );
        }
        shared.closing.cancel();
        self.background.shutdown().await;
        info!("stopped");
    }
}

async fn relay_certificate(
    registry: &Registry,
    issuer: &dyn Issuer,
    host: &str,
) -> Result<RelayCertificate, RelayError> {
    if let Some(stored) = registry.relay_certificate(host.to_owned()).await?
        && stored.issued.not_after > unix_now()
    {
        return Ok(stored);
    }
    let certificate = obtain_relay_certificate(issuer, host, None).await?;
    registry
        .store_relay_certificate(host.to_owned(), certificate.clone())
        .await?;
    info!(
        host,
        cert_id = certificate.issued.cert_id,
        "obtained the relay certificate"
    );
    Ok(certificate)
}

async fn obtain_relay_certificate(
    issuer: &dyn Issuer,
    host: &str,
    replaces: Option<&str>,
) -> Result<RelayCertificate, IssueError> {
    let (key_pkcs8, csr) = key_and_csr(host)?;
    let issued = issue(issuer, host, &csr, replaces).await?;
    Ok(RelayCertificate { key_pkcs8, issued })
}

async fn renew_relay_certificate(
    shared: Arc<Shared>,
    slot: Arc<CertificateSlot>,
    mut current: Issued,
) {
    let host = shared.config.relay_host.as_str();
    loop {
        let window = current.renewal;
        let renew_at = window.start + window.end.saturating_sub(window.start) / 2;
        sleep(Duration::from_secs(renew_at.saturating_sub(unix_now()))).await;
        let renewed = async {
            let certificate =
                obtain_relay_certificate(shared.issuer.as_ref(), host, Some(&current.cert_id))
                    .await?;
            let key = certified_key(&certificate.issued.chain_pem, &certificate.key_pkcs8)?;
            shared
                .registry
                .store_relay_certificate(host.to_owned(), certificate.clone())
                .await?;
            Ok::<_, RelayError>((certificate.issued, key))
        };
        match renewed.await {
            Ok((issued, key)) => {
                slot.replace(key);
                info!(
                    host,
                    cert_id = issued.cert_id,
                    replaced = current.cert_id,
                    "renewed the relay certificate"
                );
                current = issued;
            }
            Err(error) => {
                warn!(host, %error, "relay certificate renewal failed");
                sleep(RENEWAL_RETRY).await;
            }
        }
    }
}

async fn expire_devices(shared: Arc<Shared>) {
    let mut ticks = interval(EXPIRY_INTERVAL);
    loop {
        ticks.tick().await;
        let now = unix_now();
        let cutoff = now.saturating_sub(shared.config.inactive_after.as_secs());
        let expired = async {
            shared.registry.touch(shared.tunnels.devices(), now).await?;
            shared.registry.expire(cutoff, now).await
        };
        match expired.await {
            Ok(names) => {
                for name in &names {
                    shared.tunnels.kick(name);
                }
                if !names.is_empty() {
                    info!(expired = names.len(), "retired inactive devices");
                }
            }
            Err(error) => warn!(%error, "expiring inactive devices failed"),
        }
    }
}

async fn accept(shared: Arc<Shared>, listener: TcpListener, acceptor: TlsAcceptor, api: Router) {
    loop {
        let accepted = tokio::select! {
            () = shared.draining.cancelled() => return,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, peer)) => {
                shared.tasks.spawn(connection(
                    Arc::clone(&shared),
                    stream,
                    peer,
                    acceptor.clone(),
                    api.clone(),
                ));
            }
            Err(error) => {
                warn!(%error, "accepting a connection failed");
                sleep(ACCEPT_BACKOFF).await;
            }
        }
    }
}

/// Fields of the one log event each connection ends with.
#[derive(Default)]
struct ConnectionLog {
    sni: Option<String>,
    device: Option<String>,
}

async fn connection(
    shared: Arc<Shared>,
    stream: TcpStream,
    peer: SocketAddr,
    acceptor: TlsAcceptor,
    api: Router,
) {
    let started = Instant::now();
    let traffic = Traffic::default();
    let mut log = ConnectionLog::default();
    let outcome = tokio::select! {
        outcome = route(&shared, stream, peer, &acceptor, api, &traffic, &mut log) => outcome,
        () = shared.closing.cancelled() => Outcome::Failed,
    };
    let bytes_in = traffic.from_client.load(Ordering::Relaxed);
    let bytes_out = traffic.to_client.load(Ordering::Relaxed);
    shared.metrics.connection(outcome, bytes_in, bytes_out);
    info!(
        peer = %peer.ip(),
        sni = log.sni,
        device = log.device,
        bytes_in,
        bytes_out,
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        outcome = outcome.label(),
        "connection closed"
    );
}

async fn route(
    shared: &Arc<Shared>,
    mut stream: TcpStream,
    peer: SocketAddr,
    acceptor: &TlsAcceptor,
    api: Router,
    traffic: &Traffic,
    log: &mut ConnectionLog,
) -> Outcome {
    let _ = stream.set_nodelay(true);
    let (hello, parsed) = match timeout(CLIENT_HELLO_DEADLINE, read_client_hello(&mut stream)).await
    {
        Ok(Ok(read)) => read,
        Ok(Err(_)) => return Outcome::Failed,
        Err(_) => return Outcome::Timeout,
    };
    let sni = match parsed {
        ClientHello::ServerName(sni) => sni,
        ClientHello::NoServerName => return Outcome::NoServerName,
        ClientHello::Incomplete | ClientHello::Invalid => return Outcome::Invalid,
    };
    log.sni = Some(sni.clone());
    if sni == shared.config.relay_host {
        return serve_api(shared, Replay::new(hello, stream), peer, acceptor, api).await;
    }
    let Some(name) = shared.config.device_name(&sni) else {
        return Outcome::UnknownHost;
    };
    let Some(route) = shared.tunnels.route(name) else {
        return Outcome::Offline;
    };
    log.device = Some(route.device.clone());
    splice_to_device(
        shared,
        stream,
        StreamOpen::new(peer, sni),
        hello,
        route,
        traffic,
    )
    .await
}

/// Reads until the ClientHello parses, or [`MAX_CLIENT_HELLO`] bytes did not hold one.
async fn read_client_hello(stream: &mut TcpStream) -> io::Result<(Vec<u8>, ClientHello)> {
    let mut hello = vec![0; MAX_CLIENT_HELLO];
    let mut filled = 0;
    loop {
        let parsed = server_name(&hello[..filled]);
        if parsed != ClientHello::Incomplete || filled == hello.len() {
            hello.truncate(filled);
            return Ok((hello, parsed));
        }
        match stream.read(&mut hello[filled..]).await? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            read => filled += read,
        }
    }
}

async fn serve_api(
    shared: &Shared,
    stream: Replay<TcpStream>,
    peer: SocketAddr,
    acceptor: &TlsAcceptor,
    api: Router,
) -> Outcome {
    let tls = match timeout(TLS_HANDSHAKE_DEADLINE, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(_)) => return Outcome::Failed,
        Err(_) => return Outcome::Timeout,
    };
    let service = TowerToHyperService::new(api.layer(Extension(ClientAddr(peer))));
    let mut connection = pin!(
        http1::Builder::new()
            .timer(TokioTimer::new())
            .serve_connection(TokioIo::new(tls), service)
            .with_upgrades()
    );
    let served = tokio::select! {
        served = connection.as_mut() => served,
        () = shared.draining.cancelled() => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    match served {
        Ok(()) => Outcome::Api,
        Err(_) => Outcome::Failed,
    }
}

async fn splice_to_device(
    shared: &Shared,
    client: TcpStream,
    open: StreamOpen,
    hello: Vec<u8>,
    route: Route,
    traffic: &Traffic,
) -> Outcome {
    let Ok(_slot) = route.streams.try_acquire_owned() else {
        return Outcome::Overloaded;
    };
    let mut device = match timeout(STREAM_OPEN_DEADLINE, route.tunnel.open(&open)).await {
        Ok(Ok(device)) => device,
        Ok(Err(ConnectError::Overloaded)) => return Outcome::Overloaded,
        Ok(Err(_)) => return Outcome::Offline,
        Err(_) => return Outcome::Timeout,
    };
    drop(route.tunnel);
    let _open = shared.metrics.stream_opened();
    route.bucket.take(hello.len()).await;
    if device.write_all(&hello).await.is_err() {
        return Outcome::Failed;
    }
    traffic
        .from_client
        .fetch_add(hello.len() as u64, Ordering::Relaxed);
    let idle = shared.config.limits.idle_timeout;
    match splice(client, device, &route.bucket, idle, traffic).await {
        Ok(()) => Outcome::Spliced,
        Err(error) if error.kind() == io::ErrorKind::TimedOut => Outcome::Timeout,
        Err(_) => Outcome::Failed,
    }
}

/// A stream that first replays the bytes the router already read.
struct Replay<S> {
    prefix: Vec<u8>,
    replayed: usize,
    inner: S,
}

impl<S> Replay<S> {
    fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            replayed: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Replay<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let pending = &this.prefix[this.replayed..];
        if pending.is_empty() {
            return Pin::new(&mut this.inner).poll_read(cx, buf);
        }
        let count = pending.len().min(buf.remaining());
        buf.put_slice(&pending[..count]);
        this.replayed += count;
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Replay<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
