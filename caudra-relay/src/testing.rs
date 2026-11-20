//! An in-process relay on 127.0.0.1 with a fake DNS and a local CA, its device authority in
//! process or in an issuer of its own, for integration tests here and in the crates that dial it.

use std::{
    future, io,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{StatusCode, header::CONTENT_LENGTH},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use caudra_connect::{
    ConnectError, DeviceKey, Tunnel,
    api::RenewalWindow,
    client::tunnel_request,
    quic_tunnel::{TunnelSide, transport_config},
    wire::{QUIC_ALPN, websocket_config},
};
use color_eyre::eyre::Result as EyreResult;
use quinn::{ClientConfig as QuinnClientConfig, Endpoint, crypto::rustls::QuicClientConfig};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType, IsCa, KeyPair,
    KeyUsagePurpose, SerialNumber, date_time_ymd,
};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, CertificateSigningRequestDer, ServerName, pem::PemObject},
    version::TLS13,
};
use serde_json::Value;
use tempfile::TempDir;
use tokio::{
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{Notify, watch},
    task::JoinHandle,
};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::client_async_with_config;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    Limits, Registry, RelayConfig, RelayError,
    authority::{Authority, AuthorityConfig, PATH_SYNC, SyncRequest},
    certificates::{issue, key_and_csr, parse_leaf},
    forward::{DeviceAuthority, RemoteIssuer},
    identity::{CertPin, Identity},
    issuer::{DeferredIssuer, DnsError, DnsProvider, IssueError, Issuer, Revoker, TxtRecord},
    issuer_server::{IssuerServer, RelayPins},
    registry::RelayCertificate,
    relay::{OwnCertificate, Relay, Shared},
    throttle::ClientKey,
    tls::crypto_provider,
    unix_now,
};
#[cfg(test)]
use std::fmt;

#[cfg(test)]
use caudra_connect::quic::Route as QuicRoute;
#[cfg(test)]
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[cfg(test)]
use crate::{
    metrics::{DatagramDrop, Outcome, Transport},
    relay::{SyncError, sync_mirror},
};

pub const TEST_RELAY_HOST: &str = "relay.test";
pub const TEST_DEVICE_ZONE: &str = "d.test";
/// The registration work test authorities ask of a new device key.
pub const TEST_WORK_BITS: u8 = 4;
const DB_FILE: &str = "relay.db";
const ISSUER_DB_FILE: &str = "issuer.db";
const ISSUER_NAME: &str = "caudra-issuer";
const RELAY_NAME: &str = "caudra-relay";
const ROOT_NAME: &str = "caudra-relay test root";
const CHALLENGE_PREFIX: &str = "_acme-challenge";
/// A wildcard order's DNS-01 challenge sits at the name below it.
const WILDCARD_PREFIX: &str = "*.";
const CHALLENGE_VALUE: &str = "local-issuer";
const VALIDITY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const BACKDATE: Duration = Duration::from_secs(60);
const SERIAL_BYTES: usize = 16;
const REFUSED_BEFORE_ORDERING: &str = "the test CA refused the order before creating it";
const NO_LOCATION: &str = "";
const FLAGS_RECORDED_FIELD: &str = "flags_recorded";
const NOT_REMOTE: &str = "only the relay of a remote issuer dials it as a location's relay";
/// How many ports a relay on one port tries before it gives up, as another
/// socket may hold the UDP port of its TCP one.
const ONE_PORT_ATTEMPTS: usize = 16;
/// How long a test waits for the relay to count the connections it closed.
#[cfg(test)]
const CONNECTIONS_ENDED_WAIT: Duration = Duration::from_secs(10);

/// Resolves once `done`, or fails the test with `never`.
#[cfg(test)]
async fn until(done: impl Fn() -> bool, never: fmt::Arguments<'_>) {
    let reached = async {
        while !done() {
            tokio::task::yield_now().await;
        }
    };
    if tokio::time::timeout(CONNECTIONS_ENDED_WAIT, reached)
        .await
        .is_err()
    {
        panic!("{never}");
    }
}

/// An rcgen CA that signs CSRs at once, after a DNS-01 round trip through its [`DnsProvider`],
/// unless a test holds its orders.
pub struct LocalIssuer {
    ca: rcgen::Issuer<'static, KeyPair>,
    root_pem: String,
    dns: Arc<dyn DnsProvider>,
    revoked: watch::Sender<Vec<String>>,
    held: AtomicBool,
    renew_at_once: AtomicBool,
    fail_before_ordering: AtomicBool,
    renewal_info_down: AtomicBool,
    revocations_down: AtomicBool,
    orders: Gate,
    revocations: Gate,
}

/// Holds the calls that reach it while a test holds it, until the test releases it.
pub struct Gate {
    held: watch::Sender<bool>,
    arrived: Notify,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            held: watch::channel(false).0,
            arrived: Notify::new(),
        }
    }
}

impl Gate {
    pub fn hold(&self) {
        self.held.send_replace(true);
    }

    pub fn release(&self) {
        self.held.send_replace(false);
    }

    /// Resolves once a call has reached the gate while held.
    pub async fn arrived(&self) {
        self.arrived.notified().await;
    }

    async fn pass(&self) {
        if *self.held.borrow() {
            self.arrived.notify_one();
            let _ = self.held.subscribe().wait_for(|held| !held).await;
        }
    }
}

impl LocalIssuer {
    pub fn new(dns: Arc<dyn DnsProvider>) -> Result<Self, rcgen::Error> {
        let key = KeyPair::generate()?;
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, ROOT_NAME);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let root_pem = params.self_signed(&key)?.pem();
        Ok(Self {
            ca: rcgen::Issuer::new(params, key),
            root_pem,
            dns,
            revoked: watch::channel(Vec::new()).0,
            held: AtomicBool::new(false),
            renew_at_once: AtomicBool::new(false),
            fail_before_ordering: AtomicBool::new(false),
            renewal_info_down: AtomicBool::new(false),
            revocations_down: AtomicBool::new(false),
            orders: Gate::default(),
            revocations: Gate::default(),
        })
    }

    /// Where orders wait, after signing, while a test holds it.
    pub fn orders(&self) -> &Gate {
        &self.orders
    }

    /// Where revocations wait, before they count, while a test holds it.
    pub fn revocations(&self) -> &Gate {
        &self.revocations
    }

    /// Fails every revocation while `down`, as a CA that does not answer.
    pub fn take_revocations_down(&self, down: bool) {
        self.revocations_down.store(down, Ordering::Relaxed);
    }

    /// Resolves once the issuer revoked `cert_id`.
    pub async fn revoked_soon(&self, cert_id: &str) {
        let _ = self
            .revoked
            .subscribe()
            .wait_for(|revoked| revoked.iter().any(|revoked| revoked == cert_id))
            .await;
    }

    /// Keeps every order from now on pending, as at a CA that takes its time.
    pub fn hold_orders(&self) {
        self.held.store(true, Ordering::Relaxed);
    }

    /// Gives every certificate issued from now on a renewal window that starts at once,
    /// rather than the middle third of its validity.
    pub fn renew_at_once(&self) {
        self.renew_at_once.store(true, Ordering::Relaxed);
    }

    /// Fails the next order before the CA creates it, as a CA that refuses `newOrder` does.
    pub fn fail_next_before_ordering(&self) {
        self.fail_before_ordering.store(true, Ordering::Relaxed);
    }

    /// Fails every renewal window request from now on, as a CA whose ARI is unreachable.
    pub fn take_renewal_info_down(&self) {
        self.renewal_info_down.store(true, Ordering::Relaxed);
    }

    /// The root every certificate this issuer signs chains to.
    pub fn root_pem(&self) -> &str {
        &self.root_pem
    }

    /// ARI ids of the certificates revoked so far.
    pub fn revoked(&self) -> Vec<String> {
        self.revoked.borrow().clone()
    }
}

#[async_trait]
impl Issuer for LocalIssuer {
    async fn order(
        &self,
        domain: &str,
        csr_der: &[u8],
        _replaces: Option<&str>,
    ) -> Result<String, IssueError> {
        if self.held.load(Ordering::Relaxed) {
            future::pending::<()>().await;
        }
        if self.fail_before_ordering.swap(false, Ordering::Relaxed) {
            return Err(IssueError::NotOrdered(Box::new(IssueError::Refused(
                REFUSED_BEFORE_ORDERING.to_owned(),
            ))));
        }
        let authorized = domain.strip_prefix(WILDCARD_PREFIX).unwrap_or(domain);
        let record = self
            .dns
            .set_txt(&format!("{CHALLENGE_PREFIX}.{authorized}"), CHALLENGE_VALUE)
            .await?;
        self.dns.remove_txt(&record).await?;
        let request = CertificateSigningRequestParams::from_der(
            &CertificateSigningRequestDer::from(csr_der),
        )?;
        let mut serial = [0; SERIAL_BYTES];
        SystemRandom::new()
            .fill(&mut serial)
            .map_err(|_| IssueError::Refused("no randomness for a serial".into()))?;
        serial[0] &= 0x7f;
        let epoch = date_time_ymd(1970, 1, 1);
        let now = Duration::from_secs(unix_now());
        let mut params = request.params;
        params.not_before = epoch + (now - BACKDATE);
        params.not_after = epoch + now + VALIDITY;
        params.serial_number = Some(SerialNumber::from_slice(&serial));
        params.use_authority_key_identifier_extension = true;
        let leaf = CertificateSigningRequestParams {
            params,
            public_key: request.public_key,
        }
        .signed_by(&self.ca)?;
        self.orders.pass().await;
        Ok(leaf.pem())
    }

    async fn renewal_window(&self, _cert_id: &str) -> Result<Option<RenewalWindow>, IssueError> {
        if self.renewal_info_down.load(Ordering::Relaxed) {
            return Err(IssueError::Unavailable);
        }
        let now = unix_now();
        Ok(self
            .renew_at_once
            .load(Ordering::Relaxed)
            .then(|| RenewalWindow {
                start: now,
                end: now + VALIDITY.as_secs(),
            }))
    }
}

#[async_trait]
impl Revoker for LocalIssuer {
    async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError> {
        let cert_id = parse_leaf(leaf_der)?.cert_id;
        self.revocations.pass().await;
        if self.revocations_down.load(Ordering::Relaxed) {
            return Err(IssueError::Unavailable);
        }
        self.revoked.send_modify(|revoked| {
            if !revoked.contains(&cert_id) {
                revoked.push(cert_id);
            }
        });
        Ok(())
    }
}

/// The authority `config` asks for, with work cheap enough that tests solve it at once.
fn test_roots(root_pem: &str) -> Result<RootCertStore, rustls::Error> {
    let mut roots = RootCertStore::empty();
    roots.add(
        CertificateDer::from_pem_slice(root_pem.as_bytes())
            .map_err(|_| rustls::Error::General("test root is not PEM".into()))?,
    )?;
    Ok(roots)
}

fn test_authority(config: &RelayConfig) -> AuthorityConfig {
    AuthorityConfig {
        work_bits: TEST_WORK_BITS,
        ..AuthorityConfig::from(config)
    }
}

/// A relay over `registry` whose device authority runs in process, both ordering through
/// `issuer`, as a relay with a local issuer starts. Not yet serving.
#[cfg(test)]
pub(crate) async fn local_relay(
    config: RelayConfig,
    registry: Registry,
    issuer: Arc<dyn Issuer>,
) -> Result<Relay, RelayError> {
    let authority = Authority::start(
        test_authority(&config),
        registry.clone(),
        Arc::clone(&issuer),
    )
    .await?;
    let own = OwnCertificate {
        issuer,
        challenges: Arc::default(),
    };
    Relay::start(config, registry, DeviceAuthority::Local(authority), own).await
}

/// Remembers the TXT records that are set right now, with their values.
#[derive(Default)]
pub struct FakeDns {
    records: Mutex<Vec<(TxtRecord, String)>>,
    created: AtomicU64,
}

impl FakeDns {
    fn set(&self) -> MutexGuard<'_, Vec<(TxtRecord, String)>> {
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn records(&self) -> Vec<TxtRecord> {
        self.set()
            .iter()
            .map(|(record, _)| record.clone())
            .collect()
    }

    /// How many records were ever set.
    pub fn created(&self) -> u64 {
        self.created.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl DnsProvider for FakeDns {
    async fn set_txt(&self, name: &str, value: &str) -> Result<TxtRecord, DnsError> {
        let record = TxtRecord {
            name: name.to_owned(),
            id: self.created.fetch_add(1, Ordering::Relaxed).to_string(),
        };
        self.set().push((record.clone(), value.to_owned()));
        Ok(record)
    }

    async fn remove_txt(&self, record: &TxtRecord) -> Result<(), DnsError> {
        self.set().retain(|(kept, _)| kept != record);
        Ok(())
    }

    async fn find_txt(&self, name: &str, value: &str) -> Result<Vec<TxtRecord>, DnsError> {
        Ok(self
            .set()
            .iter()
            .filter(|(record, kept)| record.name == name && kept == value)
            .map(|(record, _)| record.clone())
            .collect())
    }

    async fn wait_visible(&self, _name: &str, _value: &str) -> Result<(), DnsError> {
        Ok(())
    }
}

/// Where a test relay's device authority runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topology {
    /// In the relay's process, over its registry.
    Local,
    /// In an issuer of its own on 127.0.0.1, over mutual TLS with both identities pinned.
    Split,
}

/// The issuer of a [`Topology::Split`] relay, with its own registry and CA account, or of
/// [`RegionalIssuer`]'s relays.
pub struct SplitIssuer {
    addr: SocketAddr,
    url: Url,
    authority: Arc<Authority>,
    pub(crate) issuer_identity: Identity,
    /// Each relay's location and identity, the first the relay a split relay dials as.
    relays: Vec<(String, Identity)>,
    /// The issuer certificate the relay trusts, its pin unless a test swaps it.
    relay_trusts: CertPin,
    serving: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
    /// Whether the issuer answers syncs as an authority from before client network flags.
    before_flags: Arc<AtomicBool>,
    _db: TempDir,
}

impl SplitIssuer {
    /// An issuer that admits a relay for each of `locations`, the empty one for a relay
    /// without a location.
    async fn start(
        config: AuthorityConfig,
        issuer: Arc<LocalIssuer>,
        relay_trusts: Option<CertPin>,
        locations: &[&str],
    ) -> Result<Self, RelayError> {
        let db = TempDir::new()?;
        let registry = Registry::open(&db.path().join(ISSUER_DB_FILE))?;
        let authority = Authority::start(config, registry, issuer).await?;
        let (issuer_identity, _) = Identity::generate(ISSUER_NAME).map_err(io::Error::other)?;
        let relays = locations
            .iter()
            .map(|&location| {
                let (identity, _) = Identity::generate(RELAY_NAME).map_err(io::Error::other)?;
                Ok((location.to_owned(), identity))
            })
            .collect::<Result<_, io::Error>>()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let split = Self {
            url: Url::parse(&format!("https://{addr}")).map_err(io::Error::other)?,
            addr,
            authority,
            relay_trusts: relay_trusts.unwrap_or_else(|| issuer_identity.pin()),
            issuer_identity,
            relays,
            serving: Mutex::default(),
            before_flags: Arc::default(),
            _db: db,
        };
        split.serve(listener).await?;
        Ok(split)
    }

    async fn serve(&self, listener: TcpListener) -> Result<(), RelayError> {
        let pins = self
            .relays
            .iter()
            .map(|(location, identity)| (location.clone(), identity.pin()))
            .collect();
        let relays = RelayPins::new(pins).map_err(io::Error::other)?;
        let before_flags = Arc::clone(&self.before_flags);
        let server = IssuerServer::new(
            Arc::clone(&self.authority),
            &self.issuer_identity,
            relays,
            Duration::ZERO,
        )
        .await
        .map_err(io::Error::other)?
        .map_router(|router| {
            router.layer(middleware::from_fn_with_state(
                before_flags,
                sync_before_flags,
            ))
        });
        let stop = CancellationToken::new();
        let serving = tokio::spawn(server.serve(listener, stop.clone().cancelled_owned()));
        *self.serving.lock().unwrap_or_else(PoisonError::into_inner) = Some((stop, serving));
        Ok(())
    }

    /// `https://127.0.0.1:<port>`, as the relay dials it.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The identity the first relay dials as.
    #[cfg(test)]
    pub(crate) fn relay_identity(&self) -> &Identity {
        &self.relays[0].1
    }

    /// The identity the relay of `location` dials as.
    pub(crate) fn identity_of(&self, location: &str) -> Option<&Identity> {
        self.relays
            .iter()
            .find(|(relay, _)| relay == location)
            .map(|(_, identity)| identity)
    }

    /// How the relay of `location` reaches this issuer.
    fn remote(&self, location: &str) -> Result<RemoteIssuer, RelayError> {
        let identity = self
            .identity_of(location)
            .ok_or_else(|| io::Error::other(format!("no relay for location {location:?}")))?;
        RemoteIssuer::new(self.url.clone(), identity, self.relay_trusts)
            .map_err(|error| io::Error::other(error).into())
    }

    /// Whether the issuer answers syncs as an authority from before client network flags: it
    /// drops the flags a relay reports and leaves `flags_recorded` out of its answer.
    #[cfg(test)]
    pub(crate) fn answer_as_before_flags(&self, before: bool) {
        self.before_flags.store(before, Ordering::Relaxed);
    }

    /// Stops the issuer and returns once it accepts no more connections.
    pub async fn stop(&self) {
        let serving = self
            .serving
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((stop, serving)) = serving {
            stop.cancel();
            let _ = serving.await;
        }
    }

    /// Starts the stopped issuer again at the same address.
    pub async fn restart(&self) -> Result<(), RelayError> {
        let listener = TcpListener::bind(self.addr).await?;
        self.serve(listener).await
    }
}

async fn sync_before_flags(
    State(before_flags): State<Arc<AtomicBool>>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() != PATH_SYNC || !before_flags.load(Ordering::Relaxed) {
        return next.run(request).await;
    }
    sync_without_flags(request, next)
        .await
        .unwrap_or_else(|error| {
            (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        })
}

async fn sync_without_flags(request: Request, next: Next) -> EyreResult<Response> {
    let (mut parts, body) = request.into_parts();
    let mut sync: SyncRequest = serde_json::from_slice(&to_bytes(body, usize::MAX).await?)?;
    sync.flagged.clear();
    parts.headers.remove(CONTENT_LENGTH);
    let request = Request::from_parts(parts, Body::from(serde_json::to_vec(&sync)?));
    let (mut parts, body) = next.run(request).await.into_parts();
    let mut answer: Value = serde_json::from_slice(&to_bytes(body, usize::MAX).await?)?;
    if let Some(fields) = answer.as_object_mut() {
        fields.remove(FLAGS_RECORDED_FIELD);
    }
    parts.headers.remove(CONTENT_LENGTH);
    Ok(Response::from_parts(
        parts,
        Body::from(serde_json::to_vec(&answer)?),
    ))
}

/// One issuer for a relay per location, each relay at `<location>.relay.test` for the devices
/// under `<location>.d.test`, as the hosted regions run.
pub struct RegionalIssuer {
    split: Arc<SplitIssuer>,
    issuer: Arc<LocalIssuer>,
    dns: Arc<FakeDns>,
}

impl RegionalIssuer {
    pub async fn start(locations: &[&str]) -> Result<Self, RelayError> {
        Self::start_with(locations, Limits::default()).await
    }

    /// An issuer that enforces `limits`.
    pub async fn start_with(locations: &[&str], limits: Limits) -> Result<Self, RelayError> {
        let dns = Arc::new(FakeDns::default());
        let issuer = Arc::new(LocalIssuer::new(dns.clone()).map_err(IssueError::from)?);
        let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
        config.limits = limits;
        let config = test_authority(&config);
        let split = SplitIssuer::start(config, Arc::clone(&issuer), None, locations).await?;
        Ok(Self {
            split: Arc::new(split),
            issuer,
            dns,
        })
    }

    /// Starts the relay of `location`, which dials this issuer as that location's relay.
    pub async fn relay(&self, location: &str) -> Result<TestRelay, RelayError> {
        self.relay_for(location, location).await
    }

    /// Starts a relay for the devices of `zone_location` that dials this issuer as the relay of
    /// `location`, as a relay configured for the wrong location would.
    pub async fn relay_for(
        &self,
        location: &str,
        zone_location: &str,
    ) -> Result<TestRelay, RelayError> {
        let upstream = Upstream::Remote {
            split: Arc::clone(&self.split),
            location: location.to_owned(),
        };
        TestRelay::launch_relay(
            regional_config(location, zone_location),
            Arc::clone(&self.issuer),
            Arc::clone(&self.dns),
            upstream,
            false,
            TempDir::new()?,
        )
        .await
    }

    /// The issuer's listener and the relays' identities, for tests that dial it themselves.
    pub fn split(&self) -> &SplitIssuer {
        &self.split
    }
}

/// The relay at `<location>.relay.test` for the devices under `<zone_location>.d.test`.
fn regional_config(location: &str, zone_location: &str) -> RelayConfig {
    RelayConfig::new(
        format!("{location}.{TEST_RELAY_HOST}"),
        format!("{zone_location}.{TEST_DEVICE_ZONE}"),
    )
}

/// Where a test relay sends its device requests.
enum Upstream {
    /// An authority in the relay's process.
    Local,
    /// An issuer of the relay's own, or one relays of other locations share, dialed as the
    /// relay of `location`.
    Remote {
        split: Arc<SplitIssuer>,
        location: String,
    },
}

/// A TCP listener and a UDP socket on one port of 127.0.0.1.
async fn bind_one_port() -> io::Result<(TcpListener, UdpSocket)> {
    for _ in 0..ONE_PORT_ATTEMPTS {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        match UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(socket) => return Ok((listener, socket)),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AddrInUse.into())
}

/// A relay serving [`TEST_RELAY_HOST`] and devices under [`TEST_DEVICE_ZONE`] on 127.0.0.1,
/// or a [`RegionalIssuer`]'s relay for a location, with its registry in a temporary directory.
/// Clients reach both names at [`TestRelay::addr`] and trust [`TestRelay::root_pem`].
pub struct TestRelay {
    addr: SocketAddr,
    udp_addr: SocketAddr,
    relay_url: Url,
    config: RelayConfig,
    issuer: Arc<LocalIssuer>,
    /// The issuer a relay started with an unreachable CA orders through.
    deferred: Option<Arc<DeferredIssuer>>,
    upstream: Upstream,
    dns: Arc<FakeDns>,
    client_config: Arc<ClientConfig>,
    stop: CancellationToken,
    listening: watch::Receiver<bool>,
    serving: JoinHandle<()>,
    shared: Arc<Shared>,
    authority: Arc<Authority>,
    db: TempDir,
}

impl TestRelay {
    pub async fn start_with_config(config: RelayConfig) -> Result<Self, RelayError> {
        let dns = Arc::new(FakeDns::default());
        let issuer = Arc::new(LocalIssuer::new(dns.clone()).map_err(IssueError::from)?);
        Self::launch_relay(config, issuer, dns, Upstream::Local, false, TempDir::new()?).await
    }

    #[cfg(test)]
    pub(crate) fn set_ready(&self, ready: bool) {
        self.shared.ready.send_replace(ready);
    }

    pub async fn start() -> Result<Self, RelayError> {
        Self::start_with(Limits::default()).await
    }

    /// [`TestRelay::start`], taking client QUIC and QUIC tunnels on the port of its TLS
    /// listener, as a browser reaches a host at one port over TCP and QUIC alike.
    pub async fn start_on_one_port() -> Result<Self, RelayError> {
        let dns = Arc::new(FakeDns::default());
        let issuer = Arc::new(LocalIssuer::new(dns.clone()).map_err(IssueError::from)?);
        let config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
        let (listener, socket) = bind_one_port().await?;
        Self::launch_relay_on(
            config,
            issuer,
            dns,
            Upstream::Local,
            false,
            TempDir::new()?,
            (listener, socket),
        )
        .await
    }

    pub async fn start_with(limits: Limits) -> Result<Self, RelayError> {
        Self::start_in(Topology::Local, limits).await
    }

    pub async fn start_in(topology: Topology, limits: Limits) -> Result<Self, RelayError> {
        Self::launch(limits, false, topology, None).await
    }

    /// A split relay that trusts `pin` for its issuer instead of the issuer's own.
    pub async fn start_split_trusting(pin: CertPin) -> Result<Self, RelayError> {
        Self::launch(Limits::default(), false, Topology::Split, Some(pin)).await
    }

    /// A relay whose CA does not answer until [`TestRelay::reach_ca`], started over a
    /// registry that already holds the relay certificate the local CA issued.
    pub async fn start_with_unreachable_ca(limits: Limits) -> Result<Self, RelayError> {
        Self::launch(limits, true, Topology::Local, None).await
    }

    async fn launch(
        limits: Limits,
        unreachable_ca: bool,
        topology: Topology,
        relay_trusts: Option<CertPin>,
    ) -> Result<Self, RelayError> {
        let dns = Arc::new(FakeDns::default());
        let issuer = Arc::new(LocalIssuer::new(dns.clone()).map_err(IssueError::from)?);
        let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
        config.limits = limits;
        let upstream = match topology {
            Topology::Local => Upstream::Local,
            Topology::Split => Upstream::Remote {
                split: Arc::new(
                    SplitIssuer::start(
                        test_authority(&config),
                        Arc::clone(&issuer),
                        relay_trusts,
                        &[NO_LOCATION],
                    )
                    .await?,
                ),
                location: NO_LOCATION.to_owned(),
            },
        };
        Self::launch_relay(
            config,
            issuer,
            dns,
            upstream,
            unreachable_ca,
            TempDir::new()?,
        )
        .await
    }

    /// Starts the relay over the registry in `db`. A configured apex host's certificate is in
    /// it already, so apex tests need not wait for the order.
    async fn launch_relay(
        config: RelayConfig,
        issuer: Arc<LocalIssuer>,
        dns: Arc<FakeDns>,
        upstream: Upstream,
        unreachable_ca: bool,
        db: TempDir,
    ) -> Result<Self, RelayError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        Self::launch_relay_on(
            config,
            issuer,
            dns,
            upstream,
            unreachable_ca,
            db,
            (listener, socket),
        )
        .await
    }

    /// [`TestRelay::launch_relay`], listening on `listener` and `socket`.
    async fn launch_relay_on(
        config: RelayConfig,
        issuer: Arc<LocalIssuer>,
        dns: Arc<FakeDns>,
        upstream: Upstream,
        unreachable_ca: bool,
        db: TempDir,
        (listener, socket): (TcpListener, UdpSocket),
    ) -> Result<Self, RelayError> {
        let registry = Registry::open(&db.path().join(DB_FILE))?;
        let deferred = match unreachable_ca {
            true => {
                let (key_pkcs8, csr) = key_and_csr(TEST_RELAY_HOST).map_err(IssueError::from)?;
                let issued = issue(issuer.as_ref(), TEST_RELAY_HOST, &csr, None).await?;
                registry
                    .store_relay_certificate(
                        TEST_RELAY_HOST.to_owned(),
                        RelayCertificate { key_pkcs8, issued },
                    )
                    .await?;
                Some(Arc::new(DeferredIssuer::default()))
            }
            false => None,
        };
        if let Some((host, _)) = config.apex() {
            let (key_pkcs8, csr) = key_and_csr(host).map_err(IssueError::from)?;
            let issued = issue(issuer.as_ref(), host, &csr, None).await?;
            registry
                .store_relay_certificate(host.to_owned(), RelayCertificate { key_pkcs8, issued })
                .await?;
        }
        let relay_issuer: Arc<dyn Issuer> = match &deferred {
            Some(deferred) => deferred.clone(),
            None => issuer.clone(),
        };
        let own = OwnCertificate {
            issuer: Arc::clone(&relay_issuer),
            challenges: Arc::default(),
        };
        let (relay, authority) = match &upstream {
            Upstream::Local => {
                let authority =
                    Authority::start(test_authority(&config), registry.clone(), relay_issuer)
                        .await?;
                let local = DeviceAuthority::Local(Arc::clone(&authority));
                let relay = Relay::start(config.clone(), registry, local, own).await?;
                (relay, authority)
            }
            Upstream::Remote { split, location } => {
                let remote = DeviceAuthority::Remote(split.remote(location)?);
                let relay = Relay::start(config.clone(), registry, remote, own).await?;
                (relay, Arc::clone(&split.authority))
            }
        };
        let addr = listener.local_addr()?;
        let udp_addr = socket.local_addr()?;
        let relay_url = Url::parse(&format!("https://{}:{}", config.relay_host, addr.port()))
            .map_err(io::Error::other)?;
        let mut listening = relay.listening();
        let shared = relay.shared();
        let stop = CancellationToken::new();
        let serving =
            tokio::spawn(relay.serve(vec![listener], vec![socket], stop.clone().cancelled_owned()));
        let _ = listening.wait_for(|listening| *listening).await;
        let _ = shared.ready.subscribe().wait_for(|ready| *ready).await;
        let client_config = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(test_roots(issuer.root_pem())?)
            .with_no_client_auth();
        Ok(Self {
            addr,
            udp_addr,
            relay_url,
            config,
            issuer,
            deferred,
            upstream,
            dns,
            client_config: Arc::new(client_config),
            stop,
            listening,
            serving,
            shared,
            authority,
            db,
        })
    }

    /// Where the relay listens for every name it serves.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Where the relay takes client QUIC and QUIC device tunnels for every name it serves.
    pub fn udp_addr(&self) -> SocketAddr {
        self.udp_addr
    }

    /// `https://<relay host>:<port>`, which [`TestRelay::http_client`] resolves to the relay.
    pub fn relay_url(&self) -> &Url {
        &self.relay_url
    }

    pub fn root_pem(&self) -> &str {
        self.issuer.root_pem()
    }

    /// Trusts the test root, and nothing else.
    pub fn client_config(&self) -> Arc<ClientConfig> {
        Arc::clone(&self.client_config)
    }

    /// An HTTP client for [`caudra_connect::RelayClient`] that reaches [`TestRelay::relay_url`].
    pub fn http_client(&self) -> reqwest::Result<reqwest::Client> {
        reqwest::Client::builder()
            .tls_backend_preconfigured(ClientConfig::clone(&self.client_config))
            .resolve(&self.config.relay_host, self.addr)
            .build()
    }

    /// Opens a device tunnel over TLS that trusts the test root, and returns once the relay
    /// routes the device's host to it.
    pub async fn tunnel(&self, key: &DeviceKey) -> caudra_connect::Result<Tunnel> {
        let tcp = TcpStream::connect(self.addr).await?;
        let server_name = ServerName::try_from(self.config.relay_host.clone())
            .map_err(|_| ConnectError::RelayUrl("host is not a DNS name"))?;
        let tls = TlsConnector::from(self.client_config())
            .connect(server_name, tcp)
            .await?;
        let request = tunnel_request(&self.relay_url)?;
        let (socket, _) = client_async_with_config(request, tls, Some(websocket_config())).await?;
        let tunnel = Tunnel::handshake(socket, key, &self.config.relay_host).await?;
        self.shared.tunnels.online_soon(&tunnel.ready().name).await;
        Ok(tunnel)
    }

    /// Opens a device tunnel over QUIC that trusts the test root, and returns once the relay
    /// routes the device's host to it.
    pub async fn quic_tunnel(&self, key: &DeviceKey) -> caudra_connect::Result<Tunnel> {
        let roots = test_roots(self.root_pem()).map_err(io::Error::other)?;
        let mut tls = ClientConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&TLS13])
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![QUIC_ALPN.to_vec()];
        let crypto = QuicClientConfig::try_from(tls).map_err(io::Error::other)?;
        let mut config = QuinnClientConfig::new(Arc::new(crypto));
        config.transport_config(Arc::new(transport_config(TunnelSide::Device)));
        let endpoint = Endpoint::client((Ipv4Addr::LOCALHOST, 0).into())?;
        let connection = endpoint
            .connect_with(config, self.udp_addr, &self.config.relay_host)
            .map_err(io::Error::other)?
            .await
            .map_err(io::Error::other)?;
        let tunnel = Tunnel::handshake_quic(connection, key, &self.config.relay_host).await?;
        self.shared.tunnels.online_soon(&tunnel.ready().name).await;
        Ok(tunnel)
    }

    /// Closes the tunnel of the device called `name`, as a relay does to one it replaces.
    pub fn kick(&self, name: &str) {
        self.shared.tunnels.kick(name);
    }

    /// Resolves once the device called `name` has a tunnel up.
    pub async fn online(&self, name: &str) {
        self.shared.tunnels.online_soon(name).await;
    }

    /// Lets a relay started with an unreachable CA reach its local one.
    pub fn reach_ca(&self) {
        if let Some(deferred) = &self.deferred {
            deferred.set(self.issuer.clone());
        }
    }

    /// Resolves once no connection from 127.0.0.1 is open on the relay.
    pub async fn connections_closed(&self) {
        self.shared
            .clients
            .released(&ClientKey::new(Ipv4Addr::LOCALHOST.into()))
            .await;
    }

    /// How many client streams the relay splices to devices now.
    pub fn streams_open(&self) -> u64 {
        self.shared.metrics.streams_open()
    }

    /// The device authority, in process or in the split issuer.
    pub fn authority(&self) -> &Arc<Authority> {
        &self.authority
    }

    /// Mirrors the devices the authority changed since the relay's last sync, as the relay does
    /// every minute.
    #[cfg(test)]
    pub(crate) async fn sync_mirror(&self) -> Result<(), SyncError> {
        sync_mirror(&self.shared, false).await
    }

    /// The relay's mirror of the devices its authority binds.
    #[cfg(test)]
    pub(crate) fn mirror(&self) -> &Registry {
        &self.shared.registry
    }

    /// How many tunnels the relay closed because their device lost admission or reconnected.
    #[cfg(test)]
    pub(crate) fn tunnels_kicked(&self) -> u64 {
        self.shared.metrics.tunnels_kicked()
    }

    /// How many times a device reached the relay's review threshold of client networks.
    #[cfg(test)]
    pub(crate) fn client_network_reviews(&self) -> u64 {
        self.shared.network_cap.reviews()
    }

    /// How many clients the relay refused for a device past its daily cap of client networks.
    #[cfg(test)]
    pub(crate) fn client_network_refusals(&self) -> u64 {
        self.shared.network_cap.refusals()
    }

    /// Whether the relay's cap takes a client of `device` from `ip` now, as a connection from
    /// that address would be decided.
    #[cfg(test)]
    pub(crate) async fn admits_client(&self, device: &str, ip: Ipv4Addr) -> bool {
        self.shared
            .network_cap
            .admit(&self.shared.registry, device, ip.into(), unix_now())
            .await
    }

    /// Resolves once `count` client connections over TCP ended with `outcome`. The relay
    /// counts a connection after closing it, so a client sees the close first.
    #[cfg(test)]
    pub(crate) async fn connections_ended(&self, outcome: Outcome, count: u64) {
        self.counted(Transport::Tcp, outcome, count).await;
    }

    /// Resolves once `count` client QUIC handshakes or flows ended with `outcome`.
    #[cfg(test)]
    pub(crate) async fn flows_ended(&self, outcome: Outcome, count: u64) {
        self.counted(Transport::Quic, outcome, count).await;
    }

    #[cfg(test)]
    async fn counted(&self, transport: Transport, outcome: Outcome, count: u64) {
        until(
            || self.shared.metrics.connections(transport, outcome) >= count,
            format_args!("the relay never counted {count} {outcome:?} {transport:?} connections"),
        )
        .await;
    }

    /// Resolves once the relay dropped `count` client or device datagrams for `reason`.
    #[cfg(test)]
    pub(crate) async fn datagrams_dropped(&self, reason: DatagramDrop, count: u64) {
        until(
            || self.shared.metrics.datagrams_dropped(reason) >= count,
            format_args!("the relay never dropped {count} datagrams as {reason:?}"),
        )
        .await;
    }

    /// Resolves once `count` client QUIC handshakes read or wait for admission, and migrations
    /// wait for theirs.
    #[cfg(test)]
    pub(crate) async fn handshakes_waiting(&self, count: usize) {
        until(
            || self.shared.udp.waiting() == count,
            format_args!("never {count} QUIC handshakes waiting"),
        )
        .await;
    }

    /// Resolves once `count` client QUIC admissions ask the client network cap.
    #[cfg(test)]
    pub(crate) async fn admissions_running(&self, count: usize) {
        until(
            || self.shared.udp.admitting() == count,
            format_args!("never {count} QUIC admissions running"),
        )
        .await;
    }

    /// Holds every later client QUIC admission until [`TestRelay::admit_one`] lets it through.
    #[cfg(test)]
    pub(crate) fn hold_admissions(&self) {
        self.shared
            .udp
            .admission_turns
            .forget_permits(Semaphore::MAX_PERMITS);
    }

    /// Resolves once `device` recorded the client network around `ip`.
    #[cfg(test)]
    pub(crate) async fn client_network_recorded(&self, device: &str, ip: Ipv4Addr) {
        until(
            || {
                self.shared
                    .network_cap
                    .remembers(device, ip.into(), unix_now())
            },
            format_args!("{device} never recorded the network of {ip}"),
        )
        .await;
    }

    /// Keeps every client QUIC admission permit taken until the guard drops.
    #[cfg(test)]
    pub(crate) fn occupy_admissions(&self) -> Option<OwnedSemaphorePermit> {
        self.shared.udp.occupy_admissions()
    }

    /// Lets the longest held client QUIC admission through.
    #[cfg(test)]
    pub(crate) fn admit_one(&self) {
        self.shared.udp.admission_turns.add_permits(1);
    }

    /// Forgets the client QUIC handshakes and migrations that would have expired `after` the
    /// oldest handshake started.
    #[cfg(test)]
    pub(crate) fn sweep_handshakes(&self, after: Duration) {
        self.shared.udp.sweep_after_start(&self.shared, after);
    }

    /// The route of the relay's own QUIC endpoint.
    #[cfg(test)]
    pub(crate) fn relay_quic_route(&self) -> QuicRoute {
        self.shared.udp.relay_route().clone()
    }

    /// Ends every client QUIC flow as though it idled out.
    #[cfg(test)]
    pub(crate) fn expire_flows(&self) {
        self.shared.udp.expire(&self.shared);
    }

    /// How many syncs the authority answered for another device zone.
    #[cfg(test)]
    pub(crate) fn mirror_zone_mismatches(&self) -> u64 {
        self.shared.metrics.mirror_zone_mismatches()
    }

    /// Resolves once a sync found the authority answering for another device zone.
    #[cfg(test)]
    pub(crate) async fn zone_mismatched(&self) {
        let _ = self
            .shared
            .zone_mismatch
            .subscribe()
            .wait_for(|mismatched| *mismatched)
            .await;
    }

    pub fn issuer(&self) -> &LocalIssuer {
        &self.issuer
    }

    /// The issuer of a [`Topology::Split`] relay or of a [`RegionalIssuer`]'s.
    pub fn split(&self) -> Option<&SplitIssuer> {
        match &self.upstream {
            Upstream::Remote { split, .. } => Some(split),
            Upstream::Local => None,
        }
    }

    /// Resolves once the relay has mirrored every device its authority binds `times` times.
    pub async fn mirrored(&self, times: u64) {
        let _ = self
            .shared
            .synced
            .subscribe()
            .wait_for(|synced| *synced >= times)
            .await;
    }

    /// Stops the relay and starts another over an empty registry with the same CA and
    /// authority, as a relay host replaced after losing its disk.
    pub async fn replace(mut self) -> Result<Self, RelayError> {
        self.halt().await;
        let Self {
            config,
            issuer,
            dns,
            upstream,
            ..
        } = self;
        Self::launch_relay(config, issuer, dns, upstream, false, TempDir::new()?).await
    }

    /// Stops the relay and starts it again over its registry, as a relay host restarted.
    #[cfg(test)]
    pub(crate) async fn restart(mut self) -> Result<Self, RelayError> {
        self.halt().await;
        let Self {
            config,
            issuer,
            dns,
            upstream,
            db,
            ..
        } = self;
        Self::launch_relay(config, issuer, dns, upstream, false, db).await
    }

    /// Stops a relay of a remote issuer and starts it again over its registry, dialing the
    /// issuer as the relay of `location` for the devices of `zone_location`, as a relay host
    /// whose configuration changed.
    pub async fn reconfigure(
        mut self,
        location: &str,
        zone_location: &str,
    ) -> Result<Self, RelayError> {
        self.halt().await;
        let Self {
            issuer,
            dns,
            upstream,
            db,
            ..
        } = self;
        let Upstream::Remote { split, .. } = upstream else {
            return Err(io::Error::other(NOT_REMOTE).into());
        };
        let upstream = Upstream::Remote {
            split,
            location: location.to_owned(),
        };
        let config = regional_config(location, zone_location);
        Self::launch_relay(config, issuer, dns, upstream, false, db).await
    }

    /// Stops the relay and its background work.
    async fn halt(&mut self) {
        self.shutdown().await;
        self.shared.closing.cancel();
        let _ = (&mut self.serving).await;
    }

    pub fn dns(&self) -> &FakeDns {
        &self.dns
    }

    /// Starts the shutdown and returns once the relay accepts no more connections. Open streams
    /// keep running until [`TestRelay::finished`] sees the drain end.
    pub async fn shutdown(&mut self) {
        self.stop.cancel();
        let _ = self.listening.wait_for(|listening| !*listening).await;
    }

    /// Waits for the drain after [`TestRelay::shutdown`] to finish.
    pub async fn finished(self) {
        let _ = self.serving.await;
    }

    /// The directory holding the relay's registry, for tests that check what it stored.
    pub fn db_dir(&self) -> &Path {
        self.db.path()
    }
}
