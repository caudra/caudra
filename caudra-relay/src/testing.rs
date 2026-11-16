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
use caudra_connect::{
    ConnectError, DeviceKey, Tunnel, api::RenewalWindow, client::tunnel_request,
    wire::websocket_config,
};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType, IsCa, KeyPair,
    KeyUsagePurpose, SerialNumber, date_time_ymd,
};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, CertificateSigningRequestDer, ServerName, pem::PemObject},
};
use tempfile::TempDir;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Notify, watch},
    task::JoinHandle,
};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::client_async_with_config;
use tokio_util::sync::CancellationToken;
use url::Url;

#[cfg(test)]
use crate::relay::{SyncError, sync_mirror};
use crate::{
    Limits, Registry, RelayConfig, RelayError,
    authority::{Authority, AuthorityConfig},
    certificates::{issue, key_and_csr, parse_leaf},
    forward::{DeviceAuthority, RemoteIssuer},
    identity::{CertPin, Identity},
    issuer::{DeferredIssuer, DnsError, DnsProvider, IssueError, Issuer, Revoker, TxtRecord},
    issuer_server::IssuerServer,
    registry::RelayCertificate,
    relay::{OwnCertificate, Relay, Shared},
    throttle::ClientKey,
    tls::crypto_provider,
    unix_now,
};

pub const TEST_RELAY_HOST: &str = "relay.test";
pub const TEST_DEVICE_ZONE: &str = "d.test";
const DB_FILE: &str = "relay.db";
const ISSUER_DB_FILE: &str = "issuer.db";
const ISSUER_NAME: &str = "caudra-issuer";
const RELAY_NAME: &str = "caudra-relay";
const ROOT_NAME: &str = "caudra-relay test root";
const CHALLENGE_PREFIX: &str = "_acme-challenge";
const CHALLENGE_VALUE: &str = "local-issuer";
const VALIDITY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const BACKDATE: Duration = Duration::from_secs(60);
const SERIAL_BYTES: usize = 16;
const REFUSED_BEFORE_ORDERING: &str = "the test CA refused the order before creating it";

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
        let record = self
            .dns
            .set_txt(&format!("{CHALLENGE_PREFIX}.{domain}"), CHALLENGE_VALUE)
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

/// A relay over `registry` whose device authority runs in process, both ordering through
/// `issuer`, as a relay with a local issuer starts. Not yet serving.
#[cfg(test)]
pub(crate) async fn local_relay(
    config: RelayConfig,
    registry: Registry,
    issuer: Arc<dyn Issuer>,
) -> Result<Relay, RelayError> {
    let authority = Authority::start(
        AuthorityConfig::from(&config),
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

/// The issuer of a [`Topology::Split`] relay, with its own registry and CA account.
pub struct SplitIssuer {
    addr: SocketAddr,
    url: Url,
    authority: Arc<Authority>,
    pub(crate) issuer_identity: Identity,
    pub(crate) relay_identity: Identity,
    /// The issuer certificate the relay trusts, its pin unless a test swaps it.
    relay_trusts: CertPin,
    serving: Option<(CancellationToken, JoinHandle<()>)>,
    _db: TempDir,
}

impl SplitIssuer {
    async fn start(
        config: &RelayConfig,
        issuer: Arc<LocalIssuer>,
        relay_trusts: Option<CertPin>,
    ) -> Result<Self, RelayError> {
        let db = TempDir::new()?;
        let registry = Registry::open(&db.path().join(ISSUER_DB_FILE))?;
        let authority = Authority::start(AuthorityConfig::from(config), registry, issuer).await?;
        let (issuer_identity, _) = Identity::generate(ISSUER_NAME).map_err(io::Error::other)?;
        let (relay_identity, _) = Identity::generate(RELAY_NAME).map_err(io::Error::other)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let mut split = Self {
            url: Url::parse(&format!("https://{addr}")).map_err(io::Error::other)?,
            addr,
            authority,
            relay_trusts: relay_trusts.unwrap_or_else(|| issuer_identity.pin()),
            issuer_identity,
            relay_identity,
            serving: None,
            _db: db,
        };
        split.serve(listener)?;
        Ok(split)
    }

    fn serve(&mut self, listener: TcpListener) -> Result<(), RelayError> {
        let server = IssuerServer::new(
            Arc::clone(&self.authority),
            &self.issuer_identity,
            self.relay_identity.pin(),
            Duration::ZERO,
        )
        .map_err(io::Error::other)?;
        let stop = CancellationToken::new();
        let serving = tokio::spawn(server.serve(listener, stop.clone().cancelled_owned()));
        self.serving = Some((stop, serving));
        Ok(())
    }

    /// `https://127.0.0.1:<port>`, as the relay dials it.
    pub fn url(&self) -> &Url {
        &self.url
    }

    fn remote(&self) -> Result<RemoteIssuer, RelayError> {
        RemoteIssuer::new(self.url.clone(), &self.relay_identity, self.relay_trusts)
            .map_err(|error| io::Error::other(error).into())
    }

    /// Stops the issuer and returns once it accepts no more connections.
    pub async fn stop(&mut self) {
        if let Some((stop, serving)) = self.serving.take() {
            stop.cancel();
            let _ = serving.await;
        }
    }

    /// Starts the stopped issuer again at the same address.
    pub async fn restart(&mut self) -> Result<(), RelayError> {
        let listener = TcpListener::bind(self.addr).await?;
        self.serve(listener)
    }
}

/// A relay serving [`TEST_RELAY_HOST`] and devices under [`TEST_DEVICE_ZONE`] on 127.0.0.1,
/// with its registry in a temporary directory. Clients reach both names at [`TestRelay::addr`]
/// and trust [`TestRelay::root_pem`].
pub struct TestRelay {
    addr: SocketAddr,
    relay_url: Url,
    config: RelayConfig,
    issuer: Arc<LocalIssuer>,
    /// The issuer a relay started with an unreachable CA orders through.
    deferred: Option<Arc<DeferredIssuer>>,
    split: Option<SplitIssuer>,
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
        Self::launch_relay(config, issuer, dns, None, false).await
    }

    #[cfg(test)]
    pub(crate) fn set_ready(&self, ready: bool) {
        self.shared.ready.send_replace(ready);
    }

    pub async fn start() -> Result<Self, RelayError> {
        Self::start_with(Limits::default()).await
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
        let split = match topology {
            Topology::Local => None,
            Topology::Split => {
                Some(SplitIssuer::start(&config, Arc::clone(&issuer), relay_trusts).await?)
            }
        };
        Self::launch_relay(config, issuer, dns, split, unreachable_ca).await
    }

    /// Starts the relay over a fresh registry, as a host that lost its disk does. A configured
    /// apex host's certificate is in it already, so apex tests need not wait for the order.
    async fn launch_relay(
        config: RelayConfig,
        issuer: Arc<LocalIssuer>,
        dns: Arc<FakeDns>,
        split: Option<SplitIssuer>,
        unreachable_ca: bool,
    ) -> Result<Self, RelayError> {
        let db = TempDir::new()?;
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
        let (relay, authority) = match &split {
            None => {
                let authority = Authority::start(
                    AuthorityConfig::from(&config),
                    registry.clone(),
                    relay_issuer,
                )
                .await?;
                let local = DeviceAuthority::Local(Arc::clone(&authority));
                let relay = Relay::start(config.clone(), registry, local, own).await?;
                (relay, authority)
            }
            Some(split) => {
                let remote = DeviceAuthority::Remote(split.remote()?);
                let relay = Relay::start(config.clone(), registry, remote, own).await?;
                (relay, Arc::clone(&split.authority))
            }
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let relay_url = Url::parse(&format!("https://{TEST_RELAY_HOST}:{}", addr.port()))
            .map_err(io::Error::other)?;
        let mut listening = relay.listening();
        let shared = relay.shared();
        let stop = CancellationToken::new();
        let serving = tokio::spawn(relay.serve(vec![listener], stop.clone().cancelled_owned()));
        let _ = listening.wait_for(|listening| *listening).await;
        let _ = shared.ready.subscribe().wait_for(|ready| *ready).await;
        let mut roots = RootCertStore::empty();
        roots.add(
            CertificateDer::from_pem_slice(issuer.root_pem().as_bytes())
                .map_err(|_| rustls::Error::General("test root is not PEM".into()))?,
        )?;
        let client_config = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            addr,
            relay_url,
            config,
            issuer,
            deferred,
            split,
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

    /// `https://relay.test:<port>`, which [`TestRelay::http_client`] resolves to the relay.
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
            .resolve(TEST_RELAY_HOST, self.addr)
            .build()
    }

    /// Opens a device tunnel over TLS that trusts the test root, and returns once the relay
    /// routes the device's host to it.
    pub async fn tunnel(&self, key: &DeviceKey) -> caudra_connect::Result<Tunnel> {
        let tcp = TcpStream::connect(self.addr).await?;
        let server_name = ServerName::try_from(TEST_RELAY_HOST)
            .map_err(|_| ConnectError::RelayUrl("host is not a DNS name"))?;
        let tls = TlsConnector::from(self.client_config())
            .connect(server_name, tcp)
            .await?;
        let request = tunnel_request(&self.relay_url)?;
        let (socket, _) = client_async_with_config(request, tls, Some(websocket_config())).await?;
        let tunnel = Tunnel::handshake(socket, key, TEST_RELAY_HOST).await?;
        self.shared.tunnels.online_soon(&tunnel.ready().name).await;
        Ok(tunnel)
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

    /// How many tunnels the relay closed because their device lost admission or reconnected.
    #[cfg(test)]
    pub(crate) fn tunnels_kicked(&self) -> u64 {
        self.shared.metrics.tunnels_kicked()
    }

    pub fn issuer(&self) -> &LocalIssuer {
        &self.issuer
    }

    /// The issuer of a [`Topology::Split`] relay.
    pub fn split(&mut self) -> Option<&mut SplitIssuer> {
        self.split.as_mut()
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
        self.shutdown().await;
        self.shared.closing.cancel();
        let Self {
            config,
            issuer,
            dns,
            split,
            serving,
            ..
        } = self;
        let _ = serving.await;
        Self::launch_relay(config, issuer, dns, split, false).await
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
