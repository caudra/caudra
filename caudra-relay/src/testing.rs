//! An in-process relay on 127.0.0.1 with a fake DNS and a local CA, for integration tests here
//! and in the crates that dial it.

use std::{
    future, io,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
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
    sync::watch,
    task::JoinHandle,
};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::client_async_with_config;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    Limits, Registry, RelayConfig, RelayError,
    certificates::parse_leaf,
    issuer::{DnsError, DnsProvider, IssueError, Issuer, TxtRecord},
    relay::{Relay, Shared},
    tls::crypto_provider,
    unix_now,
};

pub const TEST_RELAY_HOST: &str = "relay.test";
pub const TEST_DEVICE_ZONE: &str = "d.test";
const DB_FILE: &str = "relay.db";
const ROOT_NAME: &str = "caudra-relay test root";
const CHALLENGE_PREFIX: &str = "_acme-challenge";
const CHALLENGE_VALUE: &str = "local-issuer";
const VALIDITY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const BACKDATE: Duration = Duration::from_secs(60);
const SERIAL_BYTES: usize = 16;

/// An rcgen CA that signs CSRs at once, after a DNS-01 round trip through its [`DnsProvider`],
/// unless a test holds its orders.
pub struct LocalIssuer {
    ca: rcgen::Issuer<'static, KeyPair>,
    root_pem: String,
    dns: Arc<dyn DnsProvider>,
    revoked: Mutex<Vec<String>>,
    held: AtomicBool,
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
            revoked: Mutex::new(Vec::new()),
            held: AtomicBool::new(false),
        })
    }

    /// Keeps every order from now on pending, as at a CA that takes its time.
    pub fn hold_orders(&self) {
        self.held.store(true, Ordering::Relaxed);
    }

    /// The root every certificate this issuer signs chains to.
    pub fn root_pem(&self) -> &str {
        &self.root_pem
    }

    /// ARI ids of the certificates revoked so far.
    pub fn revoked(&self) -> Vec<String> {
        self.revoked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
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
        let mut params = CertificateParams::new(vec![domain.to_owned()])?;
        params.not_before = epoch + (now - BACKDATE);
        params.not_after = epoch + now + VALIDITY;
        params.serial_number = Some(SerialNumber::from_slice(&serial));
        params.use_authority_key_identifier_extension = true;
        let leaf = CertificateSigningRequestParams {
            params,
            public_key: request.public_key,
        }
        .signed_by(&self.ca)?;
        Ok(leaf.pem())
    }

    async fn renewal_window(&self, _cert_id: &str) -> Result<Option<RenewalWindow>, IssueError> {
        Ok(None)
    }

    async fn revoke(&self, leaf_der: &[u8]) -> Result<(), IssueError> {
        let cert_id = parse_leaf(leaf_der)?.cert_id;
        self.revoked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(cert_id);
        Ok(())
    }
}

/// Remembers the TXT records that are set right now.
#[derive(Default)]
pub struct FakeDns {
    records: Mutex<Vec<TxtRecord>>,
    created: AtomicU64,
}

impl FakeDns {
    pub fn records(&self) -> Vec<TxtRecord> {
        self.records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many records were ever set.
    pub fn created(&self) -> u64 {
        self.created.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl DnsProvider for FakeDns {
    async fn set_txt(&self, name: &str, _value: &str) -> Result<TxtRecord, DnsError> {
        let record = TxtRecord {
            name: name.to_owned(),
            id: self.created.fetch_add(1, Ordering::Relaxed).to_string(),
        };
        self.records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(record.clone());
        Ok(record)
    }

    async fn remove_txt(&self, record: &TxtRecord) -> Result<(), DnsError> {
        self.records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|kept| kept != record);
        Ok(())
    }
}

/// A relay serving [`TEST_RELAY_HOST`] and devices under [`TEST_DEVICE_ZONE`] on 127.0.0.1,
/// with its registry in a temporary directory. Clients reach both names at [`TestRelay::addr`]
/// and trust [`TestRelay::root_pem`].
pub struct TestRelay {
    addr: SocketAddr,
    relay_url: Url,
    issuer: Arc<LocalIssuer>,
    dns: Arc<FakeDns>,
    client_config: Arc<ClientConfig>,
    stop: CancellationToken,
    listening: watch::Receiver<bool>,
    serving: JoinHandle<()>,
    shared: Arc<Shared>,
    db: TempDir,
}

impl TestRelay {
    pub async fn start() -> Result<Self, RelayError> {
        Self::start_with(Limits::default()).await
    }

    pub async fn start_with(limits: Limits) -> Result<Self, RelayError> {
        let db = TempDir::new()?;
        let dns = Arc::new(FakeDns::default());
        let issuer = Arc::new(LocalIssuer::new(dns.clone()).map_err(IssueError::from)?);
        let registry = Registry::open(&db.path().join(DB_FILE))?;
        let mut config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
        config.limits = limits;
        let relay = Relay::start(config, registry, issuer.clone()).await?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let relay_url = Url::parse(&format!("https://{TEST_RELAY_HOST}:{}", addr.port()))
            .map_err(io::Error::other)?;
        let mut listening = relay.listening();
        let shared = relay.shared();
        let stop = CancellationToken::new();
        let serving = tokio::spawn(relay.serve(vec![listener], stop.clone().cancelled_owned()));
        let _ = listening.wait_for(|listening| *listening).await;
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
            issuer,
            dns,
            client_config: Arc::new(client_config),
            stop,
            listening,
            serving,
            shared,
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

    /// Opens a device tunnel the way `Tunnel::open` does, over TLS that trusts the test root,
    /// and returns once the relay routes the device's host to it.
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

    pub fn issuer(&self) -> &LocalIssuer {
        &self.issuer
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
