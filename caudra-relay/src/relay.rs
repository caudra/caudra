//! The relay: accepts TLS connections, routes them by SNI, and drains on shutdown.

use std::{
    collections::HashSet,
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    pin::{Pin, pin},
    sync::{Arc, Mutex, PoisonError, atomic::Ordering},
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Extension, Router,
    http::{
        HeaderValue, StatusCode,
        header::{CONTENT_TYPE, LOCATION, STRICT_TRANSPORT_SECURITY},
    },
    routing::get,
};
use caudra_connect::{
    ConnectError,
    api::{PATH_HEALTH, RenewalWindow},
    client_hello::ClientHello,
    label::Label,
    wire::StreamOpen,
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use quinn::ServerConfig as QuinnServerConfig;
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, watch},
    task::JoinSet,
    time::{Instant, interval, sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, error, info, warn};

use crate::{
    api::{self, ClientAddr},
    authority::SyncAnswer,
    certificates::{Issued, issue},
    config::{LimitsError, RelayConfig},
    forward::{DeviceAuthority, IssuerLink, Unreachable},
    issuer::{IssueError, Issuer},
    metrics::{Metrics, Outcome, Transport, write_metric},
    network_cap::{ACCESS_DENIED_ALERT, NetworkCap},
    registry::{MirrorChanges, Pruned, Registry, RegistryError, RelayCertificate},
    rfc3339_seconds,
    secret::{Secret, SecretError},
    sni::read_client_hello,
    splice::{Traffic, splice},
    throttle::{ClientKey, RateLimit, Slot, Slots},
    tls::{
        ALPN_ACME_TLS, AlpnChallenges, CertificateSlot, certificate_names_match, certified_key,
        key_and_csr, quic_server_config, server_config,
    },
    tunnels::{Route, Tunnels},
    udp::{self, Udp},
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
pub(crate) const APEX_HSTS: &str = "max-age=63072000; includeSubDomains; preload";
const CERTIFICATE_NAMES_MISMATCH: &str = "the issued certificate does not name exactly its host";
const NETWORK_PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const REVIEWS_METRIC: &str = "caudra_relay_client_network_reviews_total";
const REFUSALS_METRIC: &str = "caudra_relay_client_network_refusals_total";
const NETWORK_ERRORS_METRIC: &str = "caudra_relay_client_network_errors_total";
pub(crate) const PATH_SECURITY_TXT: &str = "/.well-known/security.txt";
pub(crate) const TEXT_PLAIN: &str = "text/plain; charset=utf-8";
const ABUSE_POLICY: &str = "https://caudra.ai/connect-abuse/";
/// How long the apex's `security.txt` stays valid after each request, as RFC 9116 asks.
pub(crate) const SECURITY_TXT_VALIDITY: Duration = Duration::from_secs(365 * 24 * 60 * 60);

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
    #[error(transparent)]
    Secret(#[from] SecretError),
    #[error(transparent)]
    Limits(#[from] LimitsError),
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
    /// Client QUIC on the relay's UDP ports.
    pub udp: Udp,
    pub metrics: Metrics,
    pub network_cap: NetworkCap,
    /// The location the authority last answered for, for connection logs.
    pub location: watch::Sender<String>,
    /// Whom the apex host's [`PATH_SECURITY_TXT`] names, which it serves only with one.
    pub security_contact: Option<String>,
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
    /// True while the authority's last answer was for a device zone other than the relay's.
    pub zone_mismatch: watch::Sender<bool>,
    /// Client connections and certificate orders, which a shutdown drains.
    pub tasks: TaskTracker,
    /// Stops accepting connections and winds down idle API connections.
    pub draining: CancellationToken,
    /// Ends everything still open once the drain is over.
    pub closing: CancellationToken,
}

/// Who issues the certificates of the relay host and the apex host, each of its own, which a
/// CA validates over TLS-ALPN-01: the listener presents `challenges` to its `acme-tls/1`
/// handshakes.
pub struct OwnCertificate {
    pub issuer: Arc<dyn Issuer>,
    pub challenges: Arc<AlpnChallenges>,
}

pub struct Relay {
    shared: Arc<Shared>,
    acceptor: TlsAcceptor,
    quic: QuinnServerConfig,
    api: Router,
    listening: watch::Sender<bool>,
    background: JoinSet<()>,
}

impl Relay {
    /// Loads the relay host's certificate, and the apex host's when one is configured, from the
    /// registry and starts obtaining or renewing each in the background, retrying while the CA
    /// is unreachable, and mirroring the devices `authority` binds. Needs nothing but the
    /// registry to return.
    pub async fn start(
        config: RelayConfig,
        registry: Registry,
        authority: DeviceAuthority,
        own: OwnCertificate,
    ) -> Result<Self, RelayError> {
        config.limits.check()?;
        let slot = Arc::new(CertificateSlot::new(own.challenges));
        let relay_host = config.relay_host.clone();
        let current = load_certificate(&registry, &slot, &relay_host).await?;
        let apex = match config.apex() {
            Some((host, _)) => {
                let host = host.to_owned();
                let current = load_certificate(&registry, &slot, &host).await?;
                Some((host, current))
            }
            None => None,
        };
        let acceptor = TlsAcceptor::from(Arc::new(server_config(Arc::clone(&slot))?));
        let quic = quic_server_config(Arc::clone(&slot))?;
        if registry.claim_mirror(config.device_zone.clone()).await? {
            info!(
                device_zone = config.device_zone,
                "forgot the mirrored devices of another device zone"
            );
        }
        let network_key = match config.client_network_key.clone() {
            Some(key) => key,
            None => Secret::random()?,
        };
        let limits = &config.limits;
        let udp = Udp::new(&network_key, &config.relay_host, limits);
        let shared = Arc::new(Shared {
            udp,
            network_cap: NetworkCap::new(
                network_key,
                config.device_zone.clone(),
                limits.client_networks_review_at,
                limits.client_networks_per_device_per_day,
            ),
            location: watch::channel(String::new()).0,
            security_contact: config.security_contact().map(str::to_owned),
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
            zone_mismatch: watch::channel(false).0,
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
        background.spawn(maintain_certificate(
            Arc::clone(&shared),
            Arc::clone(&own.issuer),
            Arc::clone(&slot),
            relay_host,
            current,
        ));
        if let Some((host, current)) = apex {
            background.spawn(maintain_certificate(
                Arc::clone(&shared),
                own.issuer,
                slot,
                host,
                current,
            ));
        }
        background.spawn(keep_mirror(Arc::clone(&shared)));
        background.spawn(sweep_buckets(Arc::clone(&shared)));
        background.spawn(prune_client_networks(Arc::clone(&shared)));
        if let Some(authority) = shared.link.local() {
            background.spawn(Arc::clone(authority).maintain());
        }
        Ok(Self {
            api: api::router(Arc::clone(&shared)),
            shared,
            acceptor,
            quic,
            listening: watch::channel(false).0,
            background,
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
                    let cap = &metrics.network_cap;
                    for (name, count) in [
                        (REVIEWS_METRIC, cap.reviews()),
                        (REFUSALS_METRIC, cap.refusals()),
                        (NETWORK_ERRORS_METRIC, cap.errors()),
                    ] {
                        write_metric(&mut text, name, "counter", count);
                    }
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

    /// Accepts at once, so a CA can validate the relay's hosts over TLS-ALPN-01 before it holds
    /// their certificates, serves until `shutdown` resolves, then stops accepting and waits up
    /// to the configured drain for open streams, flows and orders before closing what is left.
    /// Client QUIC and QUIC device tunnels arrive on `sockets`, unless the config turns UDP off.
    pub async fn serve(
        mut self,
        listeners: Vec<TcpListener>,
        sockets: Vec<UdpSocket>,
        shutdown: impl Future<Output = ()>,
    ) {
        let shared = &self.shared;
        let sockets = match shared.config.udp {
            true => sockets,
            false => Vec::new(),
        };
        if !sockets.is_empty() {
            self.background.spawn(udp::sweep(Arc::clone(shared)));
        }
        for socket in sockets {
            match udp::port(shared, socket, self.quic.clone()) {
                Ok((port, endpoint)) => {
                    self.background
                        .spawn(udp::receive(Arc::clone(shared), port));
                    self.background
                        .spawn(udp::accept_tunnels(Arc::clone(shared), endpoint));
                }
                Err(error) => error!(%error, "serving QUIC on a UDP socket failed"),
            }
        }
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
        shared.udp.close(shared);
        self.background.shutdown().await;
        info!("stopped");
    }
}

/// The stored certificate for `host` while it is valid, put in `slot`. One that names other
/// hosts too, as a relay that once ordered one certificate for several hosts stored, is served
/// until its replacement is issued, which is due at once.
async fn load_certificate(
    registry: &Registry,
    slot: &CertificateSlot,
    host: &str,
) -> Result<Option<Issued>, RelayError> {
    let Some(stored) = registry.relay_certificate(host.to_owned()).await? else {
        return Ok(None);
    };
    if stored.issued.not_after <= unix_now() {
        return Ok(None);
    }
    match certified_key(&stored.issued.chain_pem, &stored.key_pkcs8) {
        Ok(key) => slot.replace(host, key),
        Err(error) => {
            warn!(host, %error, "the stored certificate does not load, obtaining another");
            return Ok(None);
        }
    }
    let mut issued = stored.issued;
    if !certificate_names_match(&issued.chain_pem, &[host.to_owned()]) {
        info!(
            host,
            "the stored certificate names other hosts too, replacing it"
        );
        let now = unix_now();
        issued.renewal = RenewalWindow {
            start: now,
            end: now,
        };
    }
    Ok(Some(issued))
}

async fn obtain_certificate(
    issuer: &dyn Issuer,
    host: &str,
    replaces: Option<&str>,
) -> Result<RelayCertificate, IssueError> {
    let names = vec![host.to_owned()];
    let (key_pkcs8, csr) = key_and_csr(names.clone())?;
    let issued = issue(issuer, host, &csr, replaces).await?;
    if !certificate_names_match(&issued.chain_pem, &names) {
        return Err(IssueError::Refused(CERTIFICATE_NAMES_MISMATCH.into()));
    }
    Ok(RelayCertificate { key_pkcs8, issued })
}

/// Obtains `host`'s certificate when there is none and renews it in its window, retrying with
/// backoff while the CA fails. The certificate in `slot` stays until its replacement is
/// issued. Only the relay host's certificate makes the relay ready.
async fn maintain_certificate(
    shared: Arc<Shared>,
    issuer: Arc<dyn Issuer>,
    slot: Arc<CertificateSlot>,
    host: String,
    mut current: Option<Issued>,
) {
    let host = host.as_str();
    let relay = host == shared.config.relay_host;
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
            let certificate = obtain_certificate(issuer.as_ref(), host, replaces).await?;
            let key = certified_key(&certificate.issued.chain_pem, &certificate.key_pkcs8)?;
            shared
                .registry
                .store_relay_certificate(host.to_owned(), certificate.clone())
                .await?;
            Ok::<_, RelayError>((certificate.issued, key))
        };
        match obtained.await {
            Ok((issued, key)) => {
                slot.replace(host, key);
                if relay {
                    shared.ready.send_replace(true);
                }
                info!(
                    host,
                    cert_id = issued.cert_id,
                    replaced = replaces,
                    "obtained the certificate"
                );
                current = Some(issued);
                retry = CERTIFICATE_RETRY_FIRST;
            }
            Err(error) => {
                warn!(host, %error, retry_secs = retry.as_secs(), "obtaining the certificate failed");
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

/// The apex host's RFC 9116 `security.txt`, valid for a year from `now`.
pub(crate) fn security_txt(contact: &str, now: SystemTime) -> String {
    let expires = (now + SECURITY_TXT_VALIDITY)
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let expires = rfc3339_seconds(expires);
    format!(
        "Contact: mailto:{contact}\nPolicy: {ABUSE_POLICY}\nPreferred-Languages: en\nExpires: {expires}\n"
    )
}

/// Forgets the client networks that left their devices' windows, every hour.
async fn prune_client_networks(shared: Arc<Shared>) {
    let mut ticks = interval(NETWORK_PRUNE_INTERVAL);
    loop {
        ticks.tick().await;
        match shared.network_cap.prune(&shared.registry, unix_now()).await {
            Ok(Pruned {
                networks,
                unreported_flags,
            }) => {
                debug!(networks, "pruned the client networks idle for a day");
                if unreported_flags > 0 {
                    warn!(
                        unreported_flags,
                        "dropped client network flags the authority never recorded, so their reviews never happened"
                    );
                }
            }
            Err(error) => warn!(%error, "pruning the client networks failed"),
        }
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
                let retry_secs = retry.as_secs();
                match error {
                    SyncError::Location { .. } => {
                        error!(%error, retry_secs, "refused to mirror another location's devices");
                    }
                    _ => {
                        warn!(%error, full, retry_secs, "mirroring the authority's devices failed");
                    }
                }
                sleep(retry).await;
                retry = (retry * 2).min(SYNC_INTERVAL);
            }
        }
    }
}

/// Mirrors the devices the authority changed since the last sync, or with `full` every device
/// it binds, which also reports the devices online. Tunnels of devices the authority revoked or
/// no longer knows close. When the authority answers for a device zone other than the relay's,
/// it forgets every mirrored device and closes every tunnel, so no device the relay mirrored for
/// another location stays reachable. One sync runs at a time.
pub(crate) async fn sync_mirror(shared: &Shared, full: bool) -> Result<(), SyncError> {
    let mut cursor = shared.mirror_cursor.lock().await;
    let (since, seen) = match full {
        true => (0, shared.tunnels.devices()),
        false => (*cursor, Vec::new()),
    };
    let device_zone = &shared.config.device_zone;
    let flagged = shared
        .registry
        .pending_client_network_flags(device_zone.clone())
        .await
        .unwrap_or_else(|error| {
            shared.network_cap.flag_report_failed();
            warn!(%error, "reading the client network flags to report failed");
            Vec::new()
        });
    let capped = shared.network_cap.take_unreported();
    let answer = shared
        .link
        .sync(seen, since, capped.clone(), flagged.clone())
        .await;
    let SyncAnswer {
        changes,
        device_zone: answered_zone,
        flags_recorded,
    } = answer.inspect_err(|_| shared.network_cap.unreported_again(capped))?;
    if !shared.config.serves(&answered_zone, &changes.location) {
        shared.metrics.mirror_zone_mismatch();
        shared.zone_mismatch.send_replace(true);
        shared.registry.clear_mirror().await?;
        *cursor = 0;
        shared.tunnels.kick_all();
        return Err(SyncError::Location {
            device_zone: shared.config.device_zone.clone(),
            answered_zone,
            location: changes.location,
        });
    }
    let flags_recorded: HashSet<String> = flags_recorded.into_iter().collect();
    let recorded: Vec<_> = flagged
        .into_iter()
        .filter(|flag| flags_recorded.contains(&flag.id))
        .collect();
    if !recorded.is_empty() {
        let devices = recorded.len();
        if let Err(error) = shared
            .registry
            .client_network_flags_reported(device_zone.clone(), recorded)
            .await
        {
            shared.network_cap.flag_report_failed();
            warn!(
                devices,
                %error,
                "marking the client network flags the authority recorded failed, keeping them pending"
            );
        }
    }
    shared.location.send_replace(changes.location.clone());
    let changed = changes.changes.len();
    let MirrorChanges { lost, relabelled } = shared
        .registry
        .apply_changes(changes.changes, full.then_some(changes.cursor))
        .await?;
    for name in &lost {
        shared.tunnels.kick(name);
    }
    let relabelled_count = relabelled.len();
    for (name, label_hash) in relabelled {
        shared.tunnels.relabel(&name, label_hash);
    }
    *cursor = changes.cursor;
    if full || !lost.is_empty() || relabelled_count > 0 {
        info!(
            full,
            changed,
            closed = lost.len(),
            relabelled = relabelled_count,
            "mirrored the authority's devices"
        );
    }
    shared.zone_mismatch.send_replace(false);
    shared.synced.send_modify(|count| *count += 1);
    Ok(())
}

#[derive(Debug, Error)]
pub(crate) enum SyncError {
    #[error(
        "the authority answers for location {location:?}, whose devices live under {answered_zone:?}, but this relay's device zone is {device_zone}. Set the device zone to that location's, or pin this relay for its own location at the issuer"
    )]
    Location {
        device_zone: String,
        answered_zone: String,
        location: String,
    },
    #[error(transparent)]
    Unreachable(#[from] Unreachable),
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// Accepts only while one of the relay's connection permits is free, so a flood waits in the
/// kernel's backlog, then takes a permit for the connection and refuses a client address over
/// its own cap at once. A listener holds no permit while it waits, so idle listeners never keep
/// one from a QUIC tunnel.
async fn accept(shared: Arc<Shared>, listener: TcpListener, acceptor: TlsAcceptor, api: Router) {
    loop {
        let free = tokio::select! {
            () = shared.draining.cancelled() => return,
            free = shared.connections.acquire() => free,
        };
        if free.is_err() {
            return;
        }
        drop(free);
        let accepted = tokio::select! {
            () = shared.draining.cancelled() => return,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => {
                warn!(%error, "accepting a connection failed");
                sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        let permit = tokio::select! {
            () = shared.draining.cancelled() => return,
            permit = Arc::clone(&shared.connections).acquire_owned() => permit,
        };
        let Ok(permit) = permit else {
            return;
        };
        let Some(client) = shared.clients.try_acquire(&ClientKey::new(peer.ip())) else {
            shared
                .metrics
                .connection(Transport::Tcp, Outcome::Overloaded, 0, 0);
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
}

/// A connection's place in the relay's and its address's connection caps.
pub(crate) struct Admission {
    _connection: OwnedSemaphorePermit,
    _client: Slot,
}

impl Admission {
    /// A place in the caps without waiting, for a connection the kernel already accepted.
    pub fn try_new(shared: &Shared, client: IpAddr) -> Option<Self> {
        let connection = Arc::clone(&shared.connections).try_acquire_owned().ok()?;
        let client = shared.clients.try_acquire(&ClientKey::new(client))?;
        Some(Self {
            _connection: connection,
            _client: client,
        })
    }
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

/// Fields of the one log event each connection ends with. Never the SNI, whose label would
/// open the device to whoever reads the log.
#[derive(Default)]
pub(crate) struct ConnectionLog {
    pub name: Option<String>,
    pub device: Option<String>,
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
    let started_at = unix_now();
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
    shared
        .metrics
        .connection(Transport::Tcp, outcome, bytes_in, bytes_out);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let end = outcome.label();
    match log.device {
        Some(device) => info!(
            device,
            name = log.name,
            client = %peer.ip(),
            transport = Transport::Tcp.label(),
            location = %*shared.location.borrow(),
            started_at,
            duration_ms,
            bytes_in,
            bytes_out,
            end,
            "client connection"
        ),
        None => debug!(
            client = %peer.ip(),
            name = log.name,
            transport = Transport::Tcp.label(),
            started_at,
            duration_ms,
            bytes_in,
            bytes_out,
            end,
            "connection closed"
        ),
    }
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
    let route = match destination(shared, &sni, log) {
        Ok(Destination::Relay) => {
            return serve_api(shared, Replay::new(hello, stream), acceptor, api).await;
        }
        Ok(Destination::Apex(redirect)) => {
            return serve_apex(shared, Replay::new(hello, stream), acceptor, redirect).await;
        }
        Ok(Destination::Device(route)) => route,
        Err(outcome) => return outcome,
    };
    if !shared
        .network_cap
        .admit(&shared.registry, &route.device, peer.ip(), unix_now())
        .await
    {
        let _ = stream.write_all(&ACCESS_DENIED_ALERT).await;
        let _ = stream.shutdown().await;
        return Outcome::Capped;
    }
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

/// Where a client's server name leads.
pub(crate) enum Destination {
    Relay,
    /// The apex host, which redirects here.
    Apex(HeaderValue),
    Device(Route),
}

/// Decides where `sni` leads as every transport does, up to the client network cap, noting
/// the device in `log` once the name leads to one.
pub(crate) fn destination(
    shared: &Shared,
    sni: &str,
    log: &mut ConnectionLog,
) -> Result<Destination, Outcome> {
    if sni == shared.config.relay_host {
        return Ok(Destination::Relay);
    }
    if let Some((host, redirect)) = shared.config.apex()
        && sni == host
    {
        return Ok(Destination::Apex(redirect.clone()));
    }
    if !*shared.ready.borrow() {
        return Err(Outcome::Offline);
    }
    let Some((label, name)) = shared.config.device_address(sni) else {
        return Err(Outcome::UnknownHost);
    };
    log.name = Some(name.to_owned());
    let Some(Ok(label)) = label.map(Label::parse) else {
        return Err(Outcome::WrongLabel);
    };
    let route = shared.tunnels.route(name).ok_or(Outcome::Offline)?;
    if !route
        .label_hash
        .as_ref()
        .is_some_and(|hash| hash.matches(label.as_str()))
    {
        return Err(Outcome::WrongLabel);
    }
    log.device = Some(route.device.clone());
    Ok(Destination::Device(route))
}

async fn serve_apex(
    shared: &Shared,
    stream: Replay<TcpStream>,
    acceptor: &TlsAcceptor,
    redirect: HeaderValue,
) -> Outcome {
    let moved = move || {
        let redirect = redirect.clone();
        async move {
            (
                StatusCode::MOVED_PERMANENTLY,
                [
                    (LOCATION, redirect),
                    (
                        STRICT_TRANSPORT_SECURITY,
                        HeaderValue::from_static(APEX_HSTS),
                    ),
                ],
            )
        }
    };
    let mut apex = Router::new().fallback(moved.clone());
    if let Some(contact) = shared.security_contact.clone() {
        let serve_security_txt = move || {
            let text = security_txt(&contact, SystemTime::now());
            async move {
                (
                    [
                        (CONTENT_TYPE, HeaderValue::from_static(TEXT_PLAIN)),
                        (
                            STRICT_TRANSPORT_SECURITY,
                            HeaderValue::from_static(APEX_HSTS),
                        ),
                    ],
                    text,
                )
            }
        };
        apex = apex.route(PATH_SECURITY_TXT, get(serve_security_txt).fallback(moved));
    }
    match serve_api(shared, stream, acceptor, apex).await {
        Outcome::Api => Outcome::Apex,
        outcome => outcome,
    }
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

#[cfg(test)]
mod tests {
    use std::{net::Ipv4Addr, sync::Arc};

    use async_trait::async_trait;
    use caudra_connect::api::RenewalWindow;
    use rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    };
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::{
        net::{TcpListener, TcpStream},
        sync::watch,
    };
    use tokio_rustls::TlsConnector;
    use tokio_util::sync::CancellationToken;

    use super::obtain_certificate;
    use crate::{
        Registry, RelayConfig,
        certificates::issue,
        issuer::{IssueError, Issuer, Revoker},
        registry::RelayCertificate,
        testing::{FakeDns, LocalIssuer, TEST_DEVICE_ZONE, TEST_RELAY_HOST, local_relay},
        tls::{certificate_names_match, crypto_provider, key_and_csr},
        unix_now,
    };

    const APEX_HOST: &str = "caudra.test";
    const APEX_REDIRECT: &str = "https://caudra.ai/";
    const DB_FILE: &str = "relay.db";
    const APEX_REFUSED: &str = "the CA cannot validate the apex host";

    fn config(apex: bool) -> RelayConfig {
        let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
        if apex {
            config
                .set_apex(Some(APEX_HOST), Some(APEX_REDIRECT))
                .unwrap();
        }
        config
    }

    /// Signs through a [`LocalIssuer`], except that it refuses every order for the apex host,
    /// as a CA whose TLS-ALPN-01 validation of the apex fails does. Counts the orders.
    struct ApexFails {
        inner: Arc<LocalIssuer>,
        orders: watch::Sender<u64>,
    }

    #[async_trait]
    impl Issuer for ApexFails {
        async fn order(
            &self,
            domain: &str,
            csr_der: &[u8],
            replaces: Option<&str>,
        ) -> Result<String, IssueError> {
            self.orders.send_modify(|orders| *orders += 1);
            match domain {
                APEX_HOST => Err(IssueError::Refused(APEX_REFUSED.into())),
                _ => self.inner.order(domain, csr_der, replaces).await,
            }
        }

        async fn renewal_window(&self, cert_id: &str) -> Result<Option<RenewalWindow>, IssueError> {
            self.inner.renewal_window(cert_id).await
        }
    }

    #[async_trait]
    impl Revoker for ApexFails {
        async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError> {
            self.inner.revoke(leaf_der).await
        }
    }

    /// Stores a certificate for `names` under the first, due for renewal with `renew`.
    async fn store(
        registry: &Registry,
        issuer: &dyn Issuer,
        names: &[&str],
        renew: bool,
    ) -> String {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let (key_pkcs8, csr) = key_and_csr(names.clone()).unwrap();
        let mut issued = issue(issuer, &names[0], &csr, None).await.unwrap();
        if renew {
            let now = unix_now();
            issued.renewal = RenewalWindow {
                start: now,
                end: now,
            };
        }
        let cert_id = issued.cert_id.clone();
        registry
            .store_relay_certificate(names[0].clone(), RelayCertificate { key_pkcs8, issued })
            .await
            .unwrap();
        cert_id
    }

    /// Whether a client that trusts `root_pem` completes a handshake with `host` at `port`.
    async fn handshake(port: u16, root_pem: &str, host: &str) -> bool {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(root_pem.as_bytes()).unwrap())
            .unwrap();
        let client = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        TlsConnector::from(Arc::new(client))
            .connect(ServerName::try_from(host.to_owned()).unwrap(), tcp)
            .await
            .is_ok()
    }

    #[test_case(true ; "apex_added_while_its_validation_fails")]
    #[test_case(false ; "apex_removed")]
    #[tokio::test]
    async fn the_apex_never_touches_the_relay_certificate(apex: bool) {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        let local = Arc::new(LocalIssuer::new(Arc::new(FakeDns::default())).unwrap());
        let relay_cert = store(&registry, local.as_ref(), &[TEST_RELAY_HOST], false).await;
        if !apex {
            store(&registry, local.as_ref(), &[APEX_HOST], false).await;
        }
        let issuer = Arc::new(ApexFails {
            inner: Arc::clone(&local),
            orders: watch::channel(0).0,
        });
        let mut orders = issuer.orders.subscribe();
        let relay = local_relay(config(apex), registry.clone(), issuer.clone())
            .await
            .unwrap();
        let ready = relay.shared().ready.subscribe();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut listening = relay.listening();
        let stop = CancellationToken::new();
        let serving =
            tokio::spawn(relay.serve(vec![listener], Vec::new(), stop.clone().cancelled_owned()));
        listening.wait_for(|listening| *listening).await.unwrap();
        if apex {
            orders.wait_for(|orders| *orders > 0).await.unwrap();
        }

        assert!(*ready.borrow());
        assert!(handshake(port, local.root_pem(), TEST_RELAY_HOST).await);
        assert!(!handshake(port, local.root_pem(), APEX_HOST).await);
        let stored = registry
            .relay_certificate(TEST_RELAY_HOST.to_owned())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.issued.cert_id, relay_cert);
        assert_eq!(*orders.borrow(), u64::from(apex));
        stop.cancel();
        serving.await.unwrap();
    }

    #[test_case(&[TEST_RELAY_HOST], true ; "renewal_due")]
    #[test_case(&[TEST_RELAY_HOST, APEX_HOST], false ; "names_another_host")]
    #[tokio::test]
    async fn a_stored_certificate_is_served_until_its_replacement_is_issued(
        names: &[&str],
        renew: bool,
    ) {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        let issuer = Arc::new(LocalIssuer::new(Arc::new(FakeDns::default())).unwrap());
        let old_id = store(&registry, issuer.as_ref(), names, renew).await;
        issuer.orders().hold();
        let relay = local_relay(config(false), registry.clone(), issuer.clone())
            .await
            .unwrap();
        let mut ready = relay.shared().ready.subscribe();

        issuer.orders().arrived().await;
        assert!(*ready.borrow_and_update());
        issuer.orders().release();
        ready.changed().await.unwrap();

        let replaced = registry
            .relay_certificate(TEST_RELAY_HOST.to_owned())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(replaced.issued.cert_id, old_id);
        assert!(certificate_names_match(
            &replaced.issued.chain_pem,
            &[TEST_RELAY_HOST.to_owned()]
        ));
    }

    #[tokio::test]
    async fn an_issued_certificate_names_exactly_its_host() {
        let issuer = LocalIssuer::new(Arc::new(FakeDns::default())).unwrap();
        let certificate = obtain_certificate(&issuer, APEX_HOST, None).await.unwrap();
        assert!(certificate.issued.not_after > unix_now());
        assert!(certificate_names_match(
            &certificate.issued.chain_pem,
            &[APEX_HOST.to_owned()]
        ));
    }
}
