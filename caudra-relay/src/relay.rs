//! The relay: accepts TLS connections, routes them by SNI, and drains on shutdown.

use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::{Pin, pin},
    sync::{Arc, Mutex, PoisonError, atomic::Ordering},
    task::{Context, Poll},
    time::Duration,
};

use axum::{Extension, Router, http::StatusCode, routing::get};
use caudra_connect::{ConnectError, api::PATH_HEALTH, wire::StreamOpen};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, watch},
    task::JoinSet,
    time::{Instant, interval, sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{info, warn};

use crate::{
    api::{self, ClientAddr},
    authority::{Authority, AuthorityConfig},
    certificates::{Issued, issue, key_and_csr},
    config::RelayConfig,
    forward::{DeviceAuthority, IssuerLink, Unreachable},
    issuer::{IssueError, Issuer},
    metrics::{Metrics, Outcome},
    registry::{Registry, RegistryError, RelayCertificate},
    sni::{ClientHello, read_client_hello},
    splice::{Traffic, splice},
    throttle::{ClientKey, RateLimit, Slot, Slots},
    tls::{ALPN_ACME_TLS, AlpnChallenges, CertificateSlot, certified_key, server_config},
    tunnels::{Route, Tunnels},
    unix_now,
};

const CLIENT_HELLO_DEADLINE: Duration = Duration::from_secs(10);
const TLS_HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
/// How long the relay's own API waits for a request's headers, including between requests on
/// a kept-alive connection.
const HEADER_READ_DEADLINE: Duration = Duration::from_secs(10);
const STREAM_OPEN_DEADLINE: Duration = Duration::from_secs(10);
/// Device tunnels between upgrade and admission at once.
const MAX_TUNNEL_HANDSHAKES: usize = 256;
/// Device tunnels between upgrade and admission at once per address, and four times as many
/// per IPv6 /48.
pub(crate) const MAX_TUNNEL_HANDSHAKES_PER_ADDRESS: usize = 4;
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
/// How often the relay mirrors the devices its authority changed.
const SYNC_INTERVAL: Duration = Duration::from_secs(60);
/// How often the relay reports the devices online and mirrors every device its authority binds.
const FULL_SYNC_INTERVAL: Duration = Duration::from_secs(60 * 60);
const SYNC_RETRY_FIRST: Duration = Duration::from_secs(5);
const BUCKET_SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const CERTIFICATE_RETRY_FIRST: Duration = Duration::from_secs(10);
const CERTIFICATE_RETRY_LAST: Duration = Duration::from_secs(60 * 60);
const PATH_METRICS: &str = "/metrics";
const HEALTHY: &str = "ok";
const NO_CERTIFICATE: &str = "waiting for the relay certificate";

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

/// Per-address request rates, checked before any signature.
pub(crate) struct Throttles {
    pub requests: RateLimit,
    pub registrations: RateLimit,
}

pub(crate) struct Shared {
    pub config: RelayConfig,
    /// The mirror of the devices the authority binds, and the relay's own certificate.
    pub registry: Registry,
    /// Where device requests go, and where the mirror comes from.
    pub link: IssuerLink,
    pub tunnels: Tunnels,
    pub metrics: Metrics,
    pub throttles: Throttles,
    /// Connections open on the TLS listener, taken before each accept.
    pub connections: Arc<Semaphore>,
    /// Connections open per client address.
    pub clients: Arc<Slots>,
    pub handshakes: Arc<Semaphore>,
    /// Tunnel handshakes per client address.
    pub handshake_clients: Arc<Slots>,
    /// True once the relay holds a certificate for its own host.
    pub ready: watch::Sender<bool>,
    /// How many times the mirror took the authority's changes.
    pub synced: watch::Sender<u64>,
    /// The authority's cursor as of the mirror's last sync, held while a sync runs.
    pub mirror_cursor: AsyncMutex<u64>,
    /// Client connections and certificate orders, which a shutdown drains.
    pub tasks: TaskTracker,
    /// Stops accepting connections and winds down idle API connections.
    pub draining: CancellationToken,
    /// Ends everything still open once the drain is over.
    pub closing: CancellationToken,
}

/// Who issues the relay host's own certificate. With `challenges`, the issuer validates the
/// relay host over TLS-ALPN-01, so the listener accepts the CA's `acme-tls/1` handshakes
/// before the relay holds a certificate, and nothing else.
pub struct OwnCertificate {
    pub issuer: Arc<dyn Issuer>,
    pub challenges: Option<Arc<AlpnChallenges>>,
}

pub struct Relay {
    shared: Arc<Shared>,
    acceptor: TlsAcceptor,
    api: Router,
    listening: watch::Sender<bool>,
    background: JoinSet<()>,
    /// Accepts before the relay holds its certificate, for TLS-ALPN-01 validation.
    bootstrap: bool,
}

impl Relay {
    /// A single-host relay: `issuer` orders device certificates and the relay's own, and the
    /// authority runs in process over the same registry.
    pub async fn start_local(
        config: RelayConfig,
        registry: Registry,
        issuer: Arc<dyn Issuer>,
    ) -> Result<Self, RelayError> {
        let authority = Authority::start(
            AuthorityConfig::from(&config),
            registry.clone(),
            Arc::clone(&issuer),
        )
        .await?;
        let own = OwnCertificate {
            issuer,
            challenges: None,
        };
        Self::start(config, registry, DeviceAuthority::Local(authority), own).await
    }

    /// Loads the relay host's certificate from the registry and starts obtaining or renewing
    /// it in the background, retrying while the CA is unreachable, and mirroring the devices
    /// `authority` binds. Needs nothing but the registry to return.
    pub async fn start(
        config: RelayConfig,
        registry: Registry,
        authority: DeviceAuthority,
        own: OwnCertificate,
    ) -> Result<Self, RelayError> {
        let bootstrap = own.challenges.is_some();
        let slot = Arc::new(CertificateSlot::new(own.challenges.unwrap_or_default()));
        let stored = registry
            .relay_certificate(config.relay_host.clone())
            .await?
            .filter(|stored| stored.issued.not_after > unix_now());
        let current = stored.and_then(|stored| {
            match certified_key(&stored.issued.chain_pem, &stored.key_pkcs8) {
                Ok(key) => {
                    slot.replace(key);
                    Some(stored.issued)
                }
                Err(error) => {
                    warn!(%error, "the stored relay certificate does not load, obtaining another");
                    None
                }
            }
        });
        let acceptor = TlsAcceptor::from(Arc::new(server_config(Arc::clone(&slot))?));
        let limits = &config.limits;
        let shared = Arc::new(Shared {
            throttles: Throttles {
                requests: RateLimit::new(limits.api_requests_per_ip_per_minute, MINUTE),
                registrations: RateLimit::new(limits.registration_attempts_per_ip_per_hour, HOUR),
            },
            connections: Arc::new(Semaphore::new(limits.max_connections)),
            clients: Slots::new(limits.connections_per_ip),
            handshakes: Arc::new(Semaphore::new(MAX_TUNNEL_HANDSHAKES)),
            handshake_clients: Slots::new(MAX_TUNNEL_HANDSHAKES_PER_ADDRESS),
            ready: watch::channel(current.is_some()).0,
            synced: watch::channel(0).0,
            mirror_cursor: AsyncMutex::new(0),
            config,
            registry,
            link: IssuerLink::from(authority),
            tunnels: Tunnels::default(),
            metrics: Metrics::default(),
            tasks: TaskTracker::new(),
            draining: CancellationToken::new(),
            closing: CancellationToken::new(),
        });
        let mut background = JoinSet::new();
        background.spawn(maintain_relay_certificate(
            Arc::clone(&shared),
            own.issuer,
            slot,
            current,
        ));
        background.spawn(keep_mirror(Arc::clone(&shared)));
        background.spawn(sweep_buckets(Arc::clone(&shared)));
        if let Some(authority) = shared.link.local() {
            background.spawn(Arc::clone(authority).maintain());
        }
        Ok(Self {
            api: api::router(Arc::clone(&shared)),
            shared,
            acceptor,
            listening: watch::channel(false).0,
            background,
            bootstrap,
        })
    }

    /// `/metrics`, and `/healthz`, which answers 503 until the relay holds its certificate.
    pub fn metrics_router(&self) -> Router {
        let metrics = Arc::clone(&self.shared);
        let health = Arc::clone(&self.shared);
        Router::new()
            .route(
                PATH_METRICS,
                get(move || async move {
                    let mut text = metrics
                        .metrics
                        .render(metrics.tunnels.len(), metrics.draining.is_cancelled());
                    if let Some(authority) = metrics.link.local() {
                        text.push_str(&authority.render_metrics());
                    }
                    text
                }),
            )
            .route(
                PATH_HEALTH,
                get(move || async move {
                    match *health.ready.borrow() {
                        true => (StatusCode::OK, HEALTHY),
                        false => (StatusCode::SERVICE_UNAVAILABLE, NO_CERTIFICATE),
                    }
                }),
            )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    /// True while the relay accepts connections.
    pub fn listening(&self) -> watch::Receiver<bool> {
        self.listening.subscribe()
    }

    /// Starts accepting once the relay holds its certificate, or at once to answer
    /// TLS-ALPN-01 validation, serves until `shutdown` resolves, then stops accepting and waits
    /// up to the configured drain for open streams and orders before closing what is left.
    pub async fn serve(mut self, listeners: Vec<TcpListener>, shutdown: impl Future<Output = ()>) {
        let mut shutdown = pin!(shutdown);
        let mut ready = self.shared.ready.subscribe();
        let mut accepting = JoinSet::new();
        let ready_first = self.bootstrap
            || tokio::select! {
                ready = ready.wait_for(|ready| *ready) => ready.is_ok(),
                () = shutdown.as_mut() => false,
            };
        if ready_first {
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
        }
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
        let drained = async {
            shared.tasks.wait().await;
            if let Some(authority) = shared.link.local() {
                authority.drain().await;
            }
        };
        if timeout(shared.config.drain, drained).await.is_err() {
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

async fn obtain_relay_certificate(
    issuer: &dyn Issuer,
    host: &str,
    replaces: Option<&str>,
) -> Result<RelayCertificate, IssueError> {
    let (key_pkcs8, csr) = key_and_csr(host)?;
    let issued = issue(issuer, host, &csr, replaces).await?;
    Ok(RelayCertificate { key_pkcs8, issued })
}

/// Obtains the relay certificate when there is none and renews it in its window, retrying
/// with backoff while the CA fails.
async fn maintain_relay_certificate(
    shared: Arc<Shared>,
    issuer: Arc<dyn Issuer>,
    slot: Arc<CertificateSlot>,
    mut current: Option<Issued>,
) {
    let host = shared.config.relay_host.as_str();
    let mut retry = CERTIFICATE_RETRY_FIRST;
    loop {
        if let Some(issued) = &current {
            let window = issued.renewal;
            let renew_at = window.start + window.end.saturating_sub(window.start) / 2;
            sleep(Duration::from_secs(renew_at.saturating_sub(unix_now()))).await;
        }
        let replaces = current
            .as_ref()
            .filter(|issued| issued.not_after > unix_now())
            .map(|issued| issued.cert_id.as_str());
        let obtained = async {
            let certificate = obtain_relay_certificate(issuer.as_ref(), host, replaces).await?;
            let key = certified_key(&certificate.issued.chain_pem, &certificate.key_pkcs8)?;
            shared
                .registry
                .store_relay_certificate(host.to_owned(), certificate.clone())
                .await?;
            Ok::<_, RelayError>((certificate.issued, key))
        };
        match obtained.await {
            Ok((issued, key)) => {
                slot.replace(key);
                shared.ready.send_replace(true);
                info!(
                    host,
                    cert_id = issued.cert_id,
                    replaced = replaces,
                    "obtained the relay certificate"
                );
                current = Some(issued);
                retry = CERTIFICATE_RETRY_FIRST;
            }
            Err(error) => {
                warn!(host, %error, retry_secs = retry.as_secs(), "obtaining the relay certificate failed");
                sleep(retry).await;
                retry = (retry * 2).min(CERTIFICATE_RETRY_LAST);
            }
        }
    }
}

async fn sweep_buckets(shared: Arc<Shared>) {
    let mut ticks = interval(BUCKET_SWEEP_INTERVAL);
    loop {
        ticks.tick().await;
        shared.tunnels.sweep_buckets();
    }
}

/// Mirrors every device the authority binds at start and hourly, reporting the devices online,
/// and the devices it changed every minute in between, retrying with backoff while the
/// authority does not answer.
async fn keep_mirror(shared: Arc<Shared>) {
    let mut retry = SYNC_RETRY_FIRST;
    let mut last_full: Option<Instant> = None;
    loop {
        let full = last_full.is_none_or(|at| at.elapsed() >= FULL_SYNC_INTERVAL);
        match sync_mirror(&shared, full).await {
            Ok(()) => {
                if full {
                    last_full = Some(Instant::now());
                }
                retry = SYNC_RETRY_FIRST;
                sleep(SYNC_INTERVAL).await;
            }
            Err(error) => {
                warn!(%error, full, retry_secs = retry.as_secs(), "mirroring the authority's devices failed");
                sleep(retry).await;
                retry = (retry * 2).min(SYNC_INTERVAL);
            }
        }
    }
}

/// Mirrors the devices the authority changed since the last sync, or with `full` every device
/// it binds, which also reports the devices online. Tunnels of devices the authority revoked or
/// no longer knows close. One sync runs at a time.
pub(crate) async fn sync_mirror(shared: &Shared, full: bool) -> Result<(), SyncError> {
    let mut cursor = shared.mirror_cursor.lock().await;
    let (since, seen) = match full {
        true => (0, shared.tunnels.devices()),
        false => (*cursor, Vec::new()),
    };
    let changes = shared.link.sync(seen, since).await?;
    let changed = changes.changes.len();
    let lost = shared
        .registry
        .apply_changes(changes.changes, full.then_some(changes.cursor))
        .await?;
    for name in &lost {
        shared.tunnels.kick(name);
    }
    *cursor = changes.cursor;
    if full || !lost.is_empty() {
        info!(
            full,
            changed,
            closed = lost.len(),
            "mirrored the authority's devices"
        );
    }
    shared.synced.send_modify(|count| *count += 1);
    Ok(())
}

#[derive(Debug, Error)]
pub(crate) enum SyncError {
    #[error(transparent)]
    Unreachable(#[from] Unreachable),
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// Takes one of the relay's connection permits before each accept, so a flood waits in the
/// kernel's backlog, then refuses a client address over its own cap at once.
async fn accept(shared: Arc<Shared>, listener: TcpListener, acceptor: TlsAcceptor, api: Router) {
    loop {
        let permit = tokio::select! {
            () = shared.draining.cancelled() => return,
            permit = Arc::clone(&shared.connections).acquire_owned() => permit,
        };
        let Ok(permit) = permit else {
            return;
        };
        let accepted = tokio::select! {
            () = shared.draining.cancelled() => return,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, peer)) => {
                let Some(client) = shared.clients.try_acquire(&ClientKey::new(peer.ip())) else {
                    shared.metrics.connection(Outcome::Overloaded, 0, 0);
                    continue;
                };
                shared.tasks.spawn(connection(
                    Arc::clone(&shared),
                    stream,
                    peer,
                    acceptor.clone(),
                    api.clone(),
                    Admission {
                        _connection: permit,
                        _client: client,
                    },
                ));
            }
            Err(error) => {
                warn!(%error, "accepting a connection failed");
                sleep(ACCEPT_BACKOFF).await;
            }
        }
    }
}

/// A connection's place in the relay's and its address's connection caps.
pub(crate) struct Admission {
    _connection: OwnedSemaphorePermit,
    _client: Slot,
}

/// Hands a connection's [`Admission`] to the device tunnel it upgrades to, which outlives the
/// HTTP connection, so a tunnel counts against the caps until it closes.
#[derive(Clone)]
pub(crate) struct AdmissionCell(Arc<Mutex<Option<Admission>>>);

impl AdmissionCell {
    fn new(admission: Admission) -> Self {
        Self(Arc::new(Mutex::new(Some(admission))))
    }

    pub fn take(&self) -> Option<Admission> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// Fields of the one log event each connection ends with.
#[derive(Default)]
struct ConnectionLog {
    sni: Option<String>,
    device: Option<String>,
}

/// Holds `admission` until the connection closes, unless a device tunnel took it.
async fn connection(
    shared: Arc<Shared>,
    stream: TcpStream,
    peer: SocketAddr,
    acceptor: TlsAcceptor,
    api: Router,
    admission: Admission,
) {
    let started = Instant::now();
    let traffic = Traffic::default();
    let mut log = ConnectionLog::default();
    let admission = AdmissionCell::new(admission);
    let api = api
        .layer(Extension(ClientAddr(peer)))
        .layer(Extension(admission.clone()));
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
        return serve_api(shared, Replay::new(hello, stream), acceptor, api).await;
    }
    if !*shared.ready.borrow() {
        return Outcome::Offline;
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

async fn serve_api(
    shared: &Shared,
    stream: Replay<TcpStream>,
    acceptor: &TlsAcceptor,
    api: Router,
) -> Outcome {
    let tls = match timeout(TLS_HANDSHAKE_DEADLINE, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(_)) => return Outcome::Failed,
        Err(_) => return Outcome::Timeout,
    };
    if tls.get_ref().1.alpn_protocol() == Some(ALPN_ACME_TLS) {
        return Outcome::Validation;
    }
    let service = TowerToHyperService::new(api);
    let mut connection = pin!(
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADER_READ_DEADLINE)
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
    let Some(_client_slot) = route
        .clients
        .try_acquire(&ClientKey::new(open.client_addr.ip()))
    else {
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
