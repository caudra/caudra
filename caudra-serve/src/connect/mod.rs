//! `caudra connect`: a tunnel from this server to a relay, which routes
//! browsers and linked nodes to it by the TLS name they ask for and sees
//! only ciphertext. TLS ends here with the device's own key, and each
//! stream reaches the same router the server's own listeners serve.

mod api;
mod certificate;
mod command;
mod limits;
#[cfg(test)]
pub(crate) mod relay_tests;
mod store;
mod tunnel;

#[cfg(debug_assertions)]
use std::env;
#[cfg(debug_assertions)]
use std::fs;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use caudra_config::ConnectConfig;
use caudra_config::connect::{ConnectWriteError, set_connect_enabled};
use caudra_connect::api::DEFAULT_DEVICE_ZONE;
use caudra_connect::{ConnectError, DeviceKey, RelayClient};
use caudra_storage::private_file::PrivateFileError;
use http::StatusCode;
use jiff::Timestamp;
use rustls::crypto::CryptoProvider;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::link::LinkHub;
use certificate::{CertificateManager, Certificates, Next};
use limits::SignInLimits;
use store::{Store, StoredDevice};

pub(crate) use api::routes;
#[cfg(test)]
pub(crate) use api::{CONNECT_DISABLE_PATH, CONNECT_PATH};
pub use command::{connect_disable, connect_enable, connect_forget, connect_status};

/// How `caudra serve pair` and the sign-in dialogs name the connect link.
pub const CONNECT_INTERFACE: &str = "caudra connect";
pub(crate) const HTTPS_SCHEME: &str = "https://";
const HTTPS_PORT: u16 = 443;
/// A PEM file of the one certificate authority a debug build trusts for the
/// relay in place of the system's, for tests against a relay of their own.
#[cfg(debug_assertions)]
pub const CA_FILE_VAR: &str = "CAUDRA_CONNECT_CA_FILE";
/// A socket address a debug build reaches the relay's host at, in place of
/// resolving it, for tests against a relay of their own.
#[cfg(debug_assertions)]
pub const RELAY_ADDRESS_VAR: &str = "CAUDRA_CONNECT_RELAY_ADDRESS";
const TUNNEL_RETRY_FIRST: Duration = Duration::from_millis(500);
const TUNNEL_RETRY_LAST: Duration = Duration::from_secs(30);
const POLL_FIRST: Duration = Duration::from_secs(2);
const POLL_LAST: Duration = Duration::from_secs(60);
/// A CA that refused stays refused for a while, so retries back off far.
const CERTIFICATE_RETRY_FIRST: Duration = Duration::from_secs(30);
const CERTIFICATE_RETRY_LAST: Duration = Duration::from_secs(60 * 60);
/// A relay that answered with a certificate for another key or name is
/// misbehaving, and each fresh order costs the CA's budget, so it is asked
/// again only after this.
const MISMATCH_RETRY: Duration = Duration::from_secs(60 * 60);
/// A monotonic clock may stand still while the machine sleeps, so a
/// renewal weeks away is looked at again within this.
const RECHECK_AT_MOST: Duration = Duration::from_secs(60 * 60);
/// How long enabling waits for the tunnel before it answers.
const ENABLE_WAIT: Duration = Duration::from_secs(15);
const MILLISECONDS_PER_SECOND: u64 = 1000;
const CONFLICT: u16 = 409;
const NOT_FOUND: u16 = 404;
const GONE: u16 = 410;
const MAX_DEVICE_LABEL: usize = 63;
const WRONG_DEVICE_HOST: &str = "the relay returned a device host outside the configured device zone or inconsistent with its name";
const UNAVAILABLE: &str = "caudra connect is experimental and off on the running server. Set `connect = true` under [experimental] in the global caudra.toml, then restart caudra serve.\n";

#[derive(Debug, Error)]
pub(crate) enum ConnectFailure {
    #[error(transparent)]
    Config(#[from] ConnectWriteError),
    #[error("no global config directory to keep the connect setting in")]
    NoConfigPath,
    #[error("{WRONG_DEVICE_HOST}")]
    DeviceHost,
    #[error(transparent)]
    Relay(#[from] ConnectError),
    #[error("connect storage failed: {0}")]
    Storage(#[from] PrivateFileError),
    #[error("connect storage failed: {0}")]
    Io(#[from] io::Error),
    #[error("{0} in the connect state does not parse; run `caudra connect forget` to start over")]
    Corrupt(&'static str),
    #[error("could not make a TLS key or CSR: {0}")]
    Key(#[from] rcgen::Error),
    #[error("{0}")]
    Certificate(&'static str),
    #[error("{0}")]
    Mismatch(&'static str),
    #[error("TLS failed: {0}")]
    Tls(#[from] rustls::Error),
    #[error("the relay could not issue a certificate: {0}")]
    Refused(String),
    #[error("could not encode connect state: {0}")]
    Json(#[from] serde_json::Error),
    #[error("could not build the relay client: {0}")]
    Http(#[from] reqwest::Error),
}

/// Why a connect route did nothing.
#[derive(Debug, Error)]
pub(crate) enum ConnectRefusal {
    #[error("{UNAVAILABLE}")]
    Unavailable,
    #[error("{0}")]
    Failed(#[from] ConnectFailure),
}

impl ConnectRefusal {
    fn status(&self) -> StatusCode {
        match self {
            Self::Unavailable => StatusCode::CONFLICT,
            Self::Failed(_) => StatusCode::BAD_GATEWAY,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectState {
    /// `[experimental] connect` was off when the server started.
    Unavailable,
    Off,
    Registering,
    Connecting,
    Online,
}

/// What `GET /api/connect` and `caudra connect status` report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConnectStatus {
    pub state: ConnectState,
    pub relay: Option<String>,
    /// Where browsers and nodes reach this server once the relay registered it.
    pub host: Option<String>,
    /// UTC milliseconds; `None` while the browser address waits for its
    /// certificate. Links work on the self-signed one meanwhile.
    pub certificate_valid_until: Option<u64>,
    pub tunnel_error: Option<String>,
    pub certificate_error: Option<String>,
}

impl ConnectStatus {
    fn tunnel_online(&mut self) {
        self.state = ConnectState::Online;
        self.tunnel_error = None;
    }

    fn certificate_progress(&mut self, valid_until: Option<u64>, error: Option<String>) -> bool {
        if self.certificate_valid_until == valid_until && self.certificate_error == error {
            return false;
        }
        self.certificate_valid_until = valid_until;
        self.certificate_error = error;
        true
    }

    fn is_active(&self) -> bool {
        matches!(
            self.state,
            ConnectState::Registering | ConnectState::Connecting | ConnectState::Online
        )
    }
}

/// The browser address of an active connect, and whether a browser trusts
/// its certificate yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConnectLink {
    pub host: String,
    pub certified: bool,
}

impl ConnectLink {
    pub(crate) fn url(&self) -> String {
        format!("{HTTPS_SCHEME}{}", self.host)
    }

    pub(crate) fn address(&self) -> String {
        format!("{}:{HTTPS_PORT}", self.host)
    }

    /// What a pairing says in place of the link while it waits.
    pub(crate) fn waiting_line(&self) -> String {
        format!(
            "{CONNECT_INTERFACE}: {} waits for its certificate. The other links work now.",
            self.url()
        )
    }
}

/// How connect reaches its relay: the system's certificate authorities and
/// DNS, unless a test points it at a relay of its own.
#[derive(Clone, Debug, Default)]
pub struct RelayNetwork {
    /// PEM of the only certificate authorities trusted for the relay.
    pub roots_pem: Option<String>,
    /// Where the relay's host is reached, in place of resolving it.
    pub relay_address: Option<SocketAddr>,
}

impl RelayNetwork {
    /// The system's, or in a debug build, what [`CA_FILE_VAR`] and
    /// [`RELAY_ADDRESS_VAR`] name. A CA file that does not read trusts no
    /// relay at all.
    pub fn from_env() -> Self {
        #[cfg(debug_assertions)]
        {
            let roots_pem = env::var_os(CA_FILE_VAR)
                .filter(|file| !file.is_empty())
                .map(|file| {
                    tracing::warn!(file = %Path::new(&file).display(), "connect trusts a test certificate authority");
                    fs::read_to_string(&file).unwrap_or_else(|error| {
                        tracing::error!(%error, "the test certificate authority does not read; no relay is trusted");
                        String::new()
                    })
                });
            let relay_address = env::var(RELAY_ADDRESS_VAR)
                .ok()
                .and_then(|address| address.parse().ok());
            Self {
                roots_pem,
                relay_address,
            }
        }
        #[cfg(not(debug_assertions))]
        Self::default()
    }
}

/// Doubles each wait from `first` up to `last`.
struct Backoff {
    first: Duration,
    last: Duration,
    next: Duration,
}

impl Backoff {
    fn new(first: Duration, last: Duration) -> Self {
        Self {
            first,
            last,
            next: first,
        }
    }

    fn next(&mut self) -> Duration {
        let wait = self.next;
        self.next = (wait * 2).min(self.last);
        wait
    }

    fn reset(&mut self) {
        self.next = self.first;
    }
}

/// How long the certificate manager waits after each advance.
struct CertificateWaits {
    poll: Backoff,
    retry: Backoff,
}

impl Default for CertificateWaits {
    fn default() -> Self {
        Self {
            poll: Backoff::new(POLL_FIRST, POLL_LAST),
            retry: Backoff::new(CERTIFICATE_RETRY_FIRST, CERTIFICATE_RETRY_LAST),
        }
    }
}

impl CertificateWaits {
    fn after(&mut self, result: &Result<Next, ConnectFailure>, now: u64) -> Duration {
        match result {
            Ok(Next::Poll) => {
                self.retry.reset();
                self.poll.next()
            }
            Ok(Next::At(at)) => {
                self.poll.reset();
                self.retry.reset();
                Duration::from_secs(at.saturating_sub(now)).min(RECHECK_AT_MOST)
            }
            Err(ConnectFailure::Mismatch(_)) => MISMATCH_RETRY,
            Err(_) => self.retry.next(),
        }
    }
}

/// What the tunnel serves with: the server's router, on its runtime, until
/// it stops.
struct Serving {
    router: Router,
    stop: CancellationToken,
    runtime: Handle,
}

/// What a running connect works with once the relay registered it.
struct Session {
    client: RelayClient,
    key: Arc<DeviceKey>,
    device: StoredDevice,
}

/// The server's connect: off, or a task that keeps the device registered,
/// its certificate current, and its tunnel open.
pub(crate) struct Connect {
    config: Option<ConnectConfig>,
    config_path: Option<PathBuf>,
    network: RelayNetwork,
    store: Store,
    certificates: Arc<Certificates>,
    status: watch::Sender<ConnectStatus>,
    links: Option<Arc<LinkHub>>,
    serving: OnceLock<Serving>,
    running: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
    /// Held by enabling, disabling, and forgetting, one at a time.
    control: AsyncMutex<()>,
    sign_ins: SignInLimits,
}

impl Connect {
    /// Connect over the state in `state`, reaching the relay over
    /// `network`. `config` is `None` when the experiment is off. A
    /// certificate kept from before is presented at once.
    pub(crate) fn new(
        config: Option<ConnectConfig>,
        network: RelayNetwork,
        state: &Path,
        links: Option<Arc<LinkHub>>,
    ) -> Self {
        let store = Store::new(state);
        let certificates = Arc::new(Certificates::default());
        #[cfg(test)]
        let config_path = Some(state.join(caudra_config::config_file::CONFIG_FILE));
        #[cfg(not(test))]
        let config_path = caudra_config::global_config_path();
        let state = if config.is_some() {
            ConnectState::Off
        } else {
            ConnectState::Unavailable
        };
        let mut status = ConnectStatus {
            state,
            relay: config.as_ref().map(|config| config.relay.to_string()),
            host: None,
            certificate_valid_until: None,
            tunnel_error: None,
            certificate_error: None,
        };
        if let Some(config) = &config {
            let kept = store
                .device()
                .and_then(|device| {
                    if let Some(device) = device {
                        validate_device(&device, &config.device_zone)?;
                        status.host = Some(device.host);
                    }
                    Ok(())
                })
                .and_then(|()| store.certificate())
                .and_then(|kept| match kept {
                    Some(kept) if now() < kept.not_after => certificates.install(&kept),
                    _ => Ok(()),
                });
            if let Err(error) = kept {
                tracing::warn!(%error, "connect starts without its kept state");
                status.certificate_error = Some(error.to_string());
            }
            status.certificate_valid_until = certificates.valid_until().map(milliseconds);
        }
        Self {
            config,
            config_path,
            network,
            store,
            certificates,
            status: watch::channel(status).0,
            links,
            serving: OnceLock::new(),
            running: Mutex::default(),
            control: AsyncMutex::new(()),
            sign_ins: SignInLimits::new(Instant::now()),
        }
    }

    /// Hands connect the router it serves streams with, and starts it when
    /// the config enables it.
    pub(crate) fn serve(
        self: &Arc<Self>,
        router: Router,
        stop: CancellationToken,
        runtime: Handle,
    ) {
        let serving = Serving {
            router,
            stop,
            runtime,
        };
        if self.serving.set(serving).is_ok()
            && self.config.as_ref().is_some_and(|config| config.enabled)
        {
            self.start();
        }
    }

    pub(crate) fn status(&self) -> ConnectStatus {
        self.status.borrow().clone()
    }

    /// Whether a Host field names the host browsers reach this server under
    /// while connect is on, with no port or the HTTPS one.
    pub(crate) fn admits_host(&self, field: &str) -> bool {
        let name = match field.rsplit_once(':') {
            Some((name, port)) if port.parse() == Ok(HTTPS_PORT) => name,
            Some(_) => return false,
            None => field,
        };
        let status = self.status.borrow();
        status.is_active()
            && status
                .host
                .as_deref()
                .is_some_and(|host| host.eq_ignore_ascii_case(name))
    }

    pub(crate) fn admits_sign_in(&self, ip: IpAddr) -> Option<Instant> {
        self.sign_ins.admit(ip, Instant::now())
    }

    pub(crate) fn successful_sign_in(&self, ip: IpAddr, window: Instant) {
        self.sign_ins.succeeded(ip, window);
    }

    /// The browser link, while connect is on.
    pub(crate) fn link(&self) -> Option<ConnectLink> {
        let status = self.status.borrow();
        let host = status.host.clone().filter(|_| status.is_active())?;
        Some(ConnectLink {
            host,
            certified: self
                .certificates
                .valid_until()
                .is_some_and(|until| now() < until),
        })
    }

    pub(crate) async fn enable(self: &Arc<Self>) -> Result<ConnectStatus, ConnectRefusal> {
        let _control = self.control.lock().await;
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        self.persist_enabled(true)?;
        self.start();
        let mut status = self.status.subscribe();
        let settled = status.wait_for(|status| {
            status.state == ConnectState::Online || status.tunnel_error.is_some()
        });
        if time::timeout(ENABLE_WAIT, settled).await.is_err() {
            tracing::debug!(wait = ?ENABLE_WAIT, "connect is not online yet");
        }
        Ok(self.status())
    }

    /// Closes the tunnel and withdraws the connect address, keeping the
    /// registration and the certificate.
    pub(crate) async fn disable(&self) -> Result<ConnectStatus, ConnectRefusal> {
        let _control = self.control.lock().await;
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        self.persist_enabled(false)?;
        self.stop().await;
        Ok(self.status())
    }

    /// Revokes the device at the relay, then removes everything kept for it.
    pub(crate) async fn forget(&self) -> Result<ConnectStatus, ConnectRefusal> {
        let _control = self.control.lock().await;
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        self.persist_enabled(false)?;
        self.stop().await;
        if let Some(device) = self.store.device()? {
            let key = Arc::new(self.store.device_key()?);
            let client = RelayClient::new(
                tunnel::http_client(&device.relay, &self.network)?,
                device.relay,
                key,
            );
            match client.forget().await {
                Err(ConnectError::Api {
                    status: NOT_FOUND | GONE,
                    ..
                })
                | Ok(()) => {}
                Err(error) => return Err(ConnectFailure::from(error).into()),
            }
        }
        self.store.wipe().map_err(ConnectFailure::from)?;
        self.certificates.clear();
        self.status.send_modify(|status| {
            status.host = None;
            status.certificate_valid_until = None;
            status.tunnel_error = None;
            status.certificate_error = None;
        });
        Ok(self.status())
    }

    fn persist_enabled(&self, enabled: bool) -> Result<(), ConnectFailure> {
        let path = self
            .config_path
            .as_deref()
            .ok_or(ConnectFailure::NoConfigPath)?;
        set_connect_enabled(path, enabled)?;
        Ok(())
    }

    fn start(self: &Arc<Self>) {
        let (Some(serving), Some(config)) = (self.serving.get(), &self.config) else {
            return;
        };
        let mut running = self.running();
        if running.is_some() {
            return;
        }
        let stop = serving.stop.child_token();
        self.status.send_modify(|status| {
            status.state = ConnectState::Registering;
            status.tunnel_error = None;
            status.certificate_error = None;
        });
        let task = serving
            .runtime
            .spawn(Arc::clone(self).run(config.relay.clone(), stop.clone()));
        *running = Some((stop, task));
    }

    async fn stop(&self) {
        let running = self.running().take();
        if let Some((stop, task)) = running {
            stop.cancel();
            if let Err(error) = task.await {
                tracing::error!(%error, "connect ended uncleanly");
            }
        }
        if let Some(links) = &self.links
            && let Err(error) = links.set_connect_address(None)
        {
            tracing::warn!(%error, "the connect address stays in the link address list");
        }
        self.status
            .send_modify(|status| status.state = ConnectState::Off);
    }

    async fn run(self: Arc<Self>, relay: Url, stop: CancellationToken) {
        let mut retry = Backoff::new(TUNNEL_RETRY_FIRST, TUNNEL_RETRY_LAST);
        let session = loop {
            match self.register(&relay).await {
                Ok(session) => break session,
                Err(error) => self.failed(&error),
            }
            if stopped(retry.next(), &stop).await {
                return;
            }
        };
        tokio::join!(
            self.maintain_certificate(&session, &stop),
            tunnel::run(&self, &session, &stop),
        );
    }

    /// The device the relay registered, registering it first when none is
    /// kept for `relay`, and its self-signed certificate presented.
    async fn register(&self, relay: &Url) -> Result<Session, ConnectFailure> {
        let key = Arc::new(self.store.device_key()?);
        let client = RelayClient::new(
            tunnel::http_client(relay, &self.network)?,
            relay.clone(),
            Arc::clone(&key),
        );
        let device = match self.store.device()?.filter(|kept| kept.relay == *relay) {
            Some(kept) => kept,
            None => {
                self.store.save_certificate(None)?;
                self.store.save_order(None)?;
                self.certificates.clear();
                let registered = match client.register().await {
                    Err(ConnectError::Api {
                        status: CONFLICT, ..
                    }) => client.device().await?,
                    registered => registered?,
                };
                let device = StoredDevice {
                    id: registered.id,
                    name: registered.name,
                    host: registered.host,
                    relay: relay.clone(),
                };
                self.validate_device(&device)?;
                self.store.save_device(&device)?;
                tracing::info!(host = %device.host, relay = %relay, "connect registered this device");
                device
            }
        };
        self.validate_device(&device)?;
        let made = certificate::self_signed(&self.store, &device.host)?;
        self.certificates.install_self_signed(&made)?;
        self.status.send_modify(|status| {
            status.host = Some(device.host.clone());
            status.state = ConnectState::Connecting;
            status.tunnel_error = None;
        });
        Ok(Session {
            client,
            key,
            device,
        })
    }

    fn validate_device(&self, device: &StoredDevice) -> Result<(), ConnectFailure> {
        let zone = self
            .config
            .as_ref()
            .map_or(DEFAULT_DEVICE_ZONE, |config| &config.device_zone);
        validate_device(device, zone)
    }

    async fn maintain_certificate(&self, session: &Session, stop: &CancellationToken) {
        let manager = CertificateManager {
            relay: &session.client,
            store: &self.store,
            certificates: &self.certificates,
            host: &session.device.host,
        };
        let mut waits = CertificateWaits::default();
        loop {
            let result = manager.advance(now()).await;
            let error = result.as_ref().err().map(ToString::to_string);
            if let Err(error) = &result {
                tracing::warn!(%error, "connect certificate failed; retrying");
            }
            let wait = waits.after(&result, now());
            let valid_until = self.certificates.valid_until().map(milliseconds);
            self.status
                .send_if_modified(|status| status.certificate_progress(valid_until, error));
            if stopped(wait, stop).await {
                return;
            }
        }
    }

    fn failed(&self, error: &ConnectFailure) {
        tracing::warn!(%error, "connect failed; retrying");
        self.status
            .send_modify(|status| status.tunnel_error = Some(error.to_string()));
    }

    fn running(&self) -> MutexGuard<'_, Option<(CancellationToken, JoinHandle<()>)>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn validate_device(device: &StoredDevice, zone: &str) -> Result<(), ConnectFailure> {
    if device.name.is_empty()
        || device.name.len() > MAX_DEVICE_LABEL
        || device.name.starts_with('-')
        || device.name.ends_with('-')
        || !device
            .name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || device.host != format!("{}.{zone}", device.name)
    {
        return Err(ConnectFailure::DeviceHost);
    }
    Ok(())
}

/// Every rustls config connect builds names its provider, because the
/// workspace builds rustls with two and the process default would panic.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn now() -> u64 {
    u64::try_from(Timestamp::now().as_second()).unwrap_or_default()
}

fn milliseconds(seconds: u64) -> u64 {
    seconds.saturating_mul(MILLISECONDS_PER_SECOND)
}

/// Waits `wait`, and says whether `stop` came first.
async fn stopped(wait: Duration, stop: &CancellationToken) -> bool {
    tokio::select! {
        () = stop.cancelled() => true,
        () = time::sleep(wait) => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use caudra_config::ConnectConfig;
    use caudra_config::config_file::{CONFIG_FILE, load_global_config};
    use caudra_connect::api::DEFAULT_DEVICE_ZONE;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::runtime::Builder;

    use super::{
        CERTIFICATE_RETRY_FIRST, CertificateWaits, Connect, ConnectFailure, ConnectLink,
        ConnectRefusal, ConnectState, GONE, MISMATCH_RETRY, NOT_FOUND, RelayNetwork,
        WRONG_DEVICE_HOST,
        store::{CONNECT_DIRECTORY, StoredDevice, private_state},
    };
    use url::Url;

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const RELAY: &str = "https://relay.caudra.net/";
    const DEVICE_NAME: &str = "quiet-otter-7f3k";
    const CERTIFICATE_ERROR: &str = "certificate order failed";
    const TUNNEL_ERROR: &str = "tunnel disconnected";
    const LOOPBACK: &str = "127.0.0.1:0";
    const VALID_UNTIL: u64 = 1;
    const NOW: u64 = 0;

    fn connect(state: ConnectState) -> (TempDir, Connect) {
        let directory = private_state();
        let config = ConnectConfig {
            enabled: true,
            relay: Url::parse(RELAY).unwrap(),
            device_zone: DEFAULT_DEVICE_ZONE.to_owned(),
        };
        let connect = Connect::new(
            Some(config),
            RelayNetwork::default(),
            directory.path(),
            None,
        );
        connect.status.send_modify(|status| {
            status.state = state;
            status.host = Some(HOST.to_owned());
        });
        (directory, connect)
    }

    #[test_case(ConnectFailure::Mismatch(CERTIFICATE_ERROR), MISMATCH_RETRY ; "a_misbehaving_relay")]
    #[test_case(ConnectFailure::Certificate(CERTIFICATE_ERROR), CERTIFICATE_RETRY_FIRST ; "any_other_failure")]
    fn a_certificate_mismatch_waits_long_from_the_first_retry(
        failure: ConnectFailure,
        expected: Duration,
    ) {
        let mut waits = CertificateWaits::default();

        assert_eq!(waits.after(&Err(failure), NOW), expected);
    }

    #[test_case(ConnectState::Online, HOST, true ; "its_host")]
    #[test_case(ConnectState::Connecting, HOST, true ; "its_host_while_redialling")]
    #[test_case(ConnectState::Online, "QUIET-otter-7f3k.d.caudra.net:443", true ; "its_host_on_the_https_port")]
    #[test_case(ConnectState::Online, "quiet-otter-7f3k.d.caudra.net:8443", false ; "another_port")]
    #[test_case(ConnectState::Online, "quiet-otter-7f3k.d.caudra.net:", false ; "an_empty_port")]
    #[test_case(ConnectState::Online, "localhost", false ; "localhost")]
    #[test_case(ConnectState::Online, "127.0.0.1", false ; "loopback")]
    #[test_case(ConnectState::Online, "other-otter.d.caudra.net", false ; "another_device")]
    #[test_case(ConnectState::Off, HOST, false ; "while_off")]
    fn the_tunnel_answers_its_own_host_alone(state: ConnectState, field: &str, admitted: bool) {
        let (_directory, connect) = connect(state);

        assert_eq!(connect.admits_host(field), admitted);
    }

    #[test_case(ConnectState::Online, Some(HOST) ; "online")]
    #[test_case(ConnectState::Off, None ; "off")]
    fn the_browser_link_waits_for_a_certificate(state: ConnectState, host: Option<&str>) {
        let (_directory, connect) = connect(state);

        let link = connect.link();

        assert_eq!(
            link,
            host.map(|host| ConnectLink {
                host: host.to_owned(),
                certified: false,
            })
        );
    }

    #[test]
    fn a_server_without_the_experiment_refuses_every_change() {
        let directory = private_state();
        let connect = Arc::new(Connect::new(
            None,
            RelayNetwork::default(),
            directory.path(),
            None,
        ));
        let runtime = Builder::new_current_thread().build().unwrap();

        runtime.block_on(async {
            assert!(matches!(
                connect.enable().await,
                Err(ConnectRefusal::Unavailable)
            ));
            assert!(matches!(
                connect.disable().await,
                Err(ConnectRefusal::Unavailable)
            ));
            assert!(matches!(
                connect.forget().await,
                Err(ConnectRefusal::Unavailable)
            ));
        });
        assert_eq!(connect.status().state, ConnectState::Unavailable);
    }

    #[test_case(false, GONE ; "externally_revoked")]
    #[test_case(false, NOT_FOUND ; "already_removed")]
    #[test_case(true, GONE ; "lost_response_then_retry")]
    #[tokio::test]
    async fn forget_finishes_after_the_relay_already_revoked(lost: bool, status: u16) {
        let (directory, connect) = connect(ConnectState::Off);
        connect.persist_enabled(true).unwrap();
        let listener = TcpListener::bind(LOOPBACK).await.unwrap();
        let relay = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let key = connect.store.device_key().unwrap();
        connect
            .store
            .save_device(&StoredDevice {
                id: key.device_id().to_owned(),
                name: DEVICE_NAME.into(),
                host: HOST.into(),
                relay,
            })
            .unwrap();
        let answer = tokio::spawn(async move {
            for drop_response in if lost { vec![true, false] } else { vec![false] } {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                if !drop_response {
                    stream.write_all(format!("HTTP/1.1 {status} Gone\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap();
                }
            }
        });
        if lost {
            assert!(connect.forget().await.is_err());
            assert!(connect.store.device().unwrap().is_some());
            assert!(
                !load_global_config(&directory.path().join(CONFIG_FILE))
                    .unwrap()
                    .settings
                    .into_config(false)
                    .unwrap()
                    .connect
                    .enabled
            );
        }
        let status = connect.forget().await.unwrap();
        assert_eq!(status.host, None);
        assert_eq!(status.state, ConnectState::Off);
        assert!(!directory.path().join(CONNECT_DIRECTORY).exists());
        answer.await.unwrap();
    }

    #[test_case(HOST, true ; "registered_host")]
    #[test_case("quiet-otter-7f3k.other.example", false ; "foreign_zone")]
    #[test_case("other.d.caudra.net", false ; "different_name")]
    fn registration_requires_the_name_in_the_configured_zone(host: &str, accepted: bool) {
        let (_directory, connect) = connect(ConnectState::Off);
        let device = StoredDevice {
            id: String::new(),
            name: DEVICE_NAME.into(),
            host: host.into(),
            relay: Url::parse(RELAY).unwrap(),
        };
        let result = connect.validate_device(&device);
        assert_eq!(result.is_ok(), accepted);
        if !accepted {
            assert_eq!(result.unwrap_err().to_string(), WRONG_DEVICE_HOST);
        }
    }

    #[test_case(true ; "certificate_recovers_first")]
    #[test_case(false ; "tunnel_recovers_first")]
    fn recovery_clears_only_its_own_error(certificate_first: bool) {
        let (_directory, connect) = connect(ConnectState::Connecting);
        let mut status = connect.status();
        status.tunnel_error = Some(TUNNEL_ERROR.into());
        status.certificate_error = Some(CERTIFICATE_ERROR.into());
        if certificate_first {
            status.certificate_progress(Some(VALID_UNTIL), None);
            assert_eq!(status.tunnel_error.as_deref(), Some(TUNNEL_ERROR));
            assert_eq!(status.certificate_error, None);
            status.tunnel_online();
        } else {
            status.tunnel_online();
            assert_eq!(status.tunnel_error, None);
            assert_eq!(status.certificate_error.as_deref(), Some(CERTIFICATE_ERROR));
            status.certificate_progress(Some(VALID_UNTIL), None);
        }
        assert_eq!(status.tunnel_error, None);
        assert_eq!(status.certificate_error, None);
        assert_eq!(status.state, ConnectState::Online);
    }

    #[test_case(Some(VALID_UNTIL), None ; "certificate_changes")]
    #[test_case(None, Some(CERTIFICATE_ERROR) ; "error_changes")]
    fn certificate_watchers_wake_only_when_progress_changes(
        until: Option<u64>,
        error: Option<&str>,
    ) {
        let (_directory, connect) = connect(ConnectState::Online);
        let mut watcher = connect.status.subscribe();
        assert!(connect.status.send_if_modified(|status| {
            status.certificate_progress(until, error.map(str::to_owned))
        }));
        assert!(watcher.has_changed().unwrap());
        watcher.borrow_and_update();
        assert!(!connect.status.send_if_modified(|status| {
            status.certificate_progress(until, error.map(str::to_owned))
        }));
        assert!(!watcher.has_changed().unwrap());
        assert!(
            connect
                .status
                .send_if_modified(|status| status.certificate_progress(None, None))
        );
        assert!(watcher.has_changed().unwrap());
    }
}
