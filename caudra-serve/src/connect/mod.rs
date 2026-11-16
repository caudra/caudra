//! `caudra connect`: a tunnel from this server to a relay, which routes
//! browsers and linked nodes to it by the TLS name they ask for and sees
//! only ciphertext. TLS ends here with the device's own key, and each
//! stream reaches the same router the server's own listeners serve.

pub(crate) mod api;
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
use caudra_config::connect::{
    ConnectWriteError, LocationChoice, OWN_LOCATION_CONFLICT, RelayChoice, set_connect_enabled,
    set_connect_location,
};
use caudra_connect::api::DEFAULT_DEVICE_ZONE;
use caudra_connect::location::{HOSTED_LOCATIONS, Location, NoLocation, fastest, probe};
use caudra_connect::{ConnectError, DeviceKey, RelayClient};
use caudra_storage::private_file::PrivateFileError;
use http::StatusCode;
use jiff::Timestamp;
use reqwest::Client as HttpClient;
use rustls::crypto::CryptoProvider;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, watch};
use tokio::task::{JoinError, JoinHandle, spawn_blocking};
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::{ParseError as UrlError, Url};

use crate::link::LinkHub;
use certificate::{CertificateManager, Certificates, Next};
use limits::SignInLimits;
use store::{PendingRegistration, RetiringDevice, Store, StoredDevice};

pub(crate) use api::routes;
#[cfg(test)]
pub(crate) use api::{CONNECT_DISABLE_PATH, CONNECT_PATH};
pub use command::{
    ConnectPreview, connect_disable, connect_enable, connect_forget, connect_location_change,
    connect_status,
};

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
const NOT_FOUND: u16 = 404;
const GONE: u16 = 410;
const MAX_DEVICE_LABEL: usize = 63;
const RETIREMENT_RETRY_FIRST: Duration = Duration::from_secs(5);
const RETIREMENT_RETRY_LAST: Duration = Duration::from_secs(60 * 60);
pub const STALE_CONNECT: &str =
    "The connect device changed since confirmation. Refresh its status and confirm the move again.";
const WRONG_DEVICE_HOST: &str = "the relay returned a device host outside the configured device zone or inconsistent with its name";
const UNAVAILABLE: &str = "caudra connect is experimental and off on the running server. Set `connect = true` under [experimental] in the global caudra.toml, then restart caudra serve.\n";

#[derive(Debug, Error)]
pub(crate) enum ConnectFailure {
    #[error("connect background work failed: {0}")]
    Background(#[from] JoinError),
    #[error(transparent)]
    NoLocation(#[from] NoLocation),
    #[error("invalid relay URL: {0}")]
    RelayUrl(#[from] UrlError),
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
    #[error("{STALE_CONNECT}")]
    Stale,
    #[error("{OWN_LOCATION_CONFLICT}")]
    OwnLocation,
    #[error("{UNAVAILABLE}")]
    Unavailable,
    #[error("{0}")]
    Failed(#[from] ConnectFailure),
}

impl ConnectRefusal {
    fn status(&self) -> StatusCode {
        match self {
            Self::Stale => StatusCode::CONFLICT,
            Self::OwnLocation => StatusCode::BAD_REQUEST,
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
    #[serde(default)]
    pub retirement_queued: bool,
    #[serde(default)]
    pub hosted: bool,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub device_location: Option<String>,
    #[serde(default)]
    pub move_required: bool,
    pub relay: Option<String>,
    pub location: Option<ConnectLocation>,
    #[serde(default)]
    pub location_auto: bool,
    /// Where browsers and nodes reach this server once the relay registered it.
    pub host: Option<String>,
    /// UTC milliseconds; `None` while the browser address waits for its
    /// certificate. Links work on the self-signed one meanwhile.
    pub certificate_valid_until: Option<u64>,
    pub tunnel_error: Option<String>,
    pub certificate_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConnectLocation {
    pub id: String,
    pub name: String,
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
    choice: Mutex<RelayChoice>,
    locations: Vec<Location>,
    config_path: Option<PathBuf>,
    network: RelayNetwork,
    store: Store,
    certificates: Arc<Certificates>,
    status: watch::Sender<ConnectStatus>,
    links: Option<Arc<LinkHub>>,
    serving: OnceLock<Serving>,
    running: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
    /// Held by enabling, disabling, and forgetting, one at a time.
    control: Arc<AsyncMutex<()>>,
    retirement_wake: Notify,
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
        Self::with_locations(config, network, state, links, HOSTED_LOCATIONS.to_vec())
    }

    pub(crate) fn with_locations(
        config: Option<ConnectConfig>,
        network: RelayNetwork,
        state: &Path,
        links: Option<Arc<LinkHub>>,
        locations: Vec<Location>,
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
            retirement_queued: false,
            hosted: config
                .as_ref()
                .is_some_and(|config| matches!(config.relay, RelayChoice::Hosted(_))),
            device_id: None,
            device_location: None,
            move_required: false,
            relay: config.as_ref().and_then(|config| match &config.relay {
                RelayChoice::Own(url) => Some(url.to_string()),
                RelayChoice::Hosted(_) => None,
            }),
            location: config
                .as_ref()
                .and_then(|config| choice_status(&config.relay, &locations)),
            location_auto: config
                .as_ref()
                .is_some_and(|config| config.relay == RelayChoice::Hosted(LocationChoice::Auto)),
            host: None,
            certificate_valid_until: None,
            tunnel_error: None,
            certificate_error: None,
        };
        if let Some(config) = &config {
            let kept = store
                .finish_retirement()
                .and_then(|()| store.device())
                .and_then(|device| {
                    if let Some(mut device) = device {
                        if adopt_location(&mut device, &locations) {
                            store.save_device(&device)?;
                        }
                        validate_device(&device, &config.device_zone)?;
                        status.relay = Some(device.relay.to_string());
                        status.move_required = !device_fits(&device, &config.relay, &locations);
                        if !status.move_required {
                            status.location = location_status(&device, &locations);
                        }
                        status.device_id = Some(device.id);
                        status.device_location = device.location;
                        status.host = Some(device.host);
                    } else if let Some(pending) = store.registration()? {
                        status.device_id = Some(store.device_key()?.device_id());
                        status.device_location = pending.location.clone();
                        status.relay = Some(pending.relay.to_string());
                        status.move_required = !registration_fits(
                            &pending.relay,
                            pending.location.as_deref(),
                            &config.relay,
                            &locations,
                        );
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
            choice: Mutex::new(
                config
                    .as_ref()
                    .map_or(RelayChoice::Hosted(LocationChoice::Auto), |config| {
                        config.relay.clone()
                    }),
            ),
            locations,
            config,
            config_path,
            network,
            store,
            certificates,
            status: watch::channel(status).0,
            links,
            serving: OnceLock::new(),
            running: Mutex::default(),
            control: Arc::new(AsyncMutex::new(())),
            retirement_wake: Notify::new(),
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
            && let Some(serving) = self.serving.get()
        {
            serving
                .runtime
                .spawn(Arc::clone(self).maintain_retirements(serving.stop.clone()));
            if self.config.as_ref().is_some_and(|config| config.enabled) {
                self.start();
            }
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

    #[cfg(test)]
    pub(crate) async fn enable(self: &Arc<Self>) -> Result<ConnectStatus, ConnectRefusal> {
        self.enable_at(None, self.status().device_id).await
    }

    pub(crate) async fn enable_at(
        self: &Arc<Self>,
        location: Option<LocationChoice>,
        expected_device_id: Option<String>,
    ) -> Result<ConnectStatus, ConnectRefusal> {
        let control = Arc::clone(&self.control).lock_owned().await;
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        let choice = self
            .choice
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let requested = match (&choice, &location) {
            (RelayChoice::Hosted(_), Some(location)) => RelayChoice::Hosted(location.clone()),
            _ => choice,
        };
        let (mut control, (device, pending, pending_id)) = self
            .store_work(control, |store| {
                let pending = store.registration()?;
                let id = pending
                    .as_ref()
                    .map(|_| store.device_key().map(|key| key.device_id()))
                    .transpose()?;
                Ok((store.device()?, pending, id))
            })
            .await?;
        let moves = device
            .as_ref()
            .is_some_and(|device| !device_fits(device, &requested, &self.locations))
            || pending.as_ref().is_some_and(|pending| {
                !registration_fits(
                    &pending.relay,
                    pending.location.as_deref(),
                    &requested,
                    &self.locations,
                )
            });
        if moves {
            let id = match &device {
                Some(device) => Some(device.id.clone()),
                None => pending_id,
            };
            if expected_device_id.is_none() || id != expected_device_id {
                return Err(ConnectRefusal::Stale);
            }
        }
        if let Some(location) = location {
            let old = self
                .choice
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if matches!(old, RelayChoice::Own(_)) && location != LocationChoice::Auto {
                return Err(ConnectRefusal::OwnLocation);
            }
            let path = self
                .config_path
                .clone()
                .ok_or(ConnectFailure::NoConfigPath)?;
            let saved_location = location.clone();
            (control, ()) = self
                .store_work(control, move |_| {
                    set_connect_location(&path, saved_location)?;
                    Ok(())
                })
                .await?;
            if matches!(old, RelayChoice::Hosted(_)) {
                let choice = RelayChoice::Hosted(location.clone());
                if old != choice {
                    let fits = device.as_ref().is_some_and(|device| {
                        device_fits(device, &old, &self.locations)
                            && device_fits(device, &choice, &self.locations)
                    });
                    if !fits {
                        self.stop().await;
                    }
                    let move_required = device
                        .as_ref()
                        .is_some_and(|device| !device_fits(device, &choice, &self.locations));
                    self.status.send_modify(|status| {
                        status.move_required = move_required;
                        status.location = if move_required {
                            choice_status(&choice, &self.locations)
                        } else {
                            device
                                .as_ref()
                                .and_then(|device| location_status(device, &self.locations))
                                .or_else(|| choice_status(&choice, &self.locations))
                        };
                    });
                    *self.choice.lock().unwrap_or_else(PoisonError::into_inner) = choice;
                }
                self.status
                    .send_modify(|status| status.location_auto = location == LocationChoice::Auto);
            }
        }
        let control = self.persist_enabled(control, true).await?;
        self.start();
        drop(control);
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
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        self.stop().await;
        let control = Arc::clone(&self.control).lock_owned().await;
        let _control = self.persist_enabled(control, false).await?;
        self.stop().await;
        Ok(self.status())
    }

    /// Retires the device durably, then clears its active slot.
    pub(crate) async fn forget(&self) -> Result<ConnectStatus, ConnectRefusal> {
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        self.stop().await;
        let control = Arc::clone(&self.control).lock_owned().await;
        let control = self.persist_enabled(control, false).await?;
        self.stop().await;
        let (_control, retired) = self
            .store_work(control, |store| store.retire(now()))
            .await?;
        self.retirement_wake.notify_one();
        self.certificates.clear();
        let choice = self.choice.lock().unwrap_or_else(PoisonError::into_inner);
        self.status.send_modify(|status| {
            status.host = None;
            status.relay = None;
            status.device_id = None;
            status.device_location = None;
            status.move_required = false;
            status.location = choice_status(&choice, &self.locations);
            status.certificate_valid_until = None;
            status.tunnel_error = None;
            status.certificate_error = None;
        });
        let mut status = self.status();
        status.retirement_queued = retired;
        Ok(status)
    }

    async fn store_work<T: Send + 'static>(
        &self,
        control: OwnedMutexGuard<()>,
        work: impl FnOnce(Store) -> Result<T, ConnectFailure> + Send + 'static,
    ) -> Result<(OwnedMutexGuard<()>, T), ConnectFailure> {
        let store = self.store.clone();
        spawn_blocking(move || {
            let result = work(store)?;
            Ok((control, result))
        })
        .await?
    }

    async fn persist_enabled(
        &self,
        control: OwnedMutexGuard<()>,
        enabled: bool,
    ) -> Result<OwnedMutexGuard<()>, ConnectFailure> {
        let path = self
            .config_path
            .clone()
            .ok_or(ConnectFailure::NoConfigPath)?;
        let (control, ()) = self
            .store_work(control, move |_| {
                set_connect_enabled(&path, enabled)?;
                Ok(())
            })
            .await?;
        Ok(control)
    }

    fn start(self: &Arc<Self>) {
        let (Some(serving), Some(_)) = (self.serving.get(), &self.config) else {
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
        let choice = self
            .choice
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let task = serving
            .runtime
            .spawn(Arc::clone(self).run(choice, stop.clone()));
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

    async fn run(self: Arc<Self>, choice: RelayChoice, stop: CancellationToken) {
        let mut retry = Backoff::new(TUNNEL_RETRY_FIRST, TUNNEL_RETRY_LAST);
        let session = loop {
            let registered = tokio::select! {
                () = stop.cancelled() => return,
                registered = self.register(&choice) => registered,
            };
            match registered {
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
    /// kept for this choice, and its self-signed certificate presented.
    async fn register(&self, choice: &RelayChoice) -> Result<Session, ConnectFailure> {
        let control = Arc::clone(&self.control).lock_owned().await;
        let locations = self.locations.clone();
        let (mut control, (mut kept, previous)) = self
            .store_work(control, move |store| {
                store.finish_retirement()?;
                let mut kept = store.device()?;
                if let Some(device) = &mut kept
                    && adopt_location(device, &locations)
                {
                    store.save_device(device)?;
                }
                let previous = kept
                    .as_ref()
                    .map(|device| PendingRegistration {
                        relay: device.relay.clone(),
                        location: device.location.clone(),
                        sent: true,
                    })
                    .or(store.registration()?);
                Ok((kept, previous))
            })
            .await?;
        let fits = previous.as_ref().is_some_and(|previous| {
            registration_fits(
                &previous.relay,
                previous.location.as_deref(),
                choice,
                &self.locations,
            )
        });
        let mut destination = match &previous {
            Some(previous) if fits => previous.clone(),
            _ => self.destination(choice).await?,
        };
        let http = self.http_client(&destination.relay, false).await?;
        if let Some(previous) = &previous
            && !fits
        {
            tracing::warn!(relay = %previous.relay, location = ?previous.location,
                destination = %destination.relay, "moving connect retires its previous address");
            if !matches!(choice, RelayChoice::Hosted(LocationChoice::Auto)) {
                let client = self.http_client(&destination.relay, true).await?;
                probe(destination.relay.as_str(), &client).await?;
            }
            (control, _) = self
                .store_work(control, |store| store.retire(now()))
                .await?;
            self.retirement_wake.notify_one();
            self.certificates.clear();
            self.status.send_modify(|status| {
                status.host = None;
                status.relay = None;
                status.device_id = None;
                status.device_location = None;
                status.move_required = false;
                status.location = choice_status(choice, &self.locations);
                status.certificate_valid_until = None;
            });
            kept = None;
        }
        let (next_control, key) = self.store_work(control, |store| store.device_key()).await?;
        control = next_control;
        let key = Arc::new(key);
        let client = RelayClient::new(http, destination.relay.clone(), Arc::clone(&key));
        let device = match kept {
            Some(kept) => kept,
            None => {
                let previously_sent = destination.sent;
                destination.sent = true;
                let saved = destination.clone();
                (control, ()) = self
                    .store_work(control, move |store| {
                        store.save_registration(Some(&saved))?;
                        store.save_certificate(None)?;
                        store.save_order(None)
                    })
                    .await?;
                self.status.send_modify(|status| {
                    status.device_id = Some(key.device_id());
                    status.device_location = destination.location.clone();
                });
                self.certificates.clear();
                let registered = match client.register().await {
                    Ok(device) => device,
                    Err(error) => {
                        if matches!(
                            &error,
                            ConnectError::Api {
                                status: 400..500,
                                ..
                            }
                        ) && !previously_sent
                        {
                            destination.sent = false;
                            let saved = destination.clone();
                            self.store_work(control, move |store| {
                                store.save_registration(Some(&saved))
                            })
                            .await?;
                        }
                        return Err(error.into());
                    }
                };
                let device = StoredDevice {
                    id: registered.id,
                    name: registered.name,
                    host: registered.host,
                    relay: destination.relay.clone(),
                    location: destination.location.clone(),
                };
                self.validate_device(&device)?;
                let saved = device.clone();
                (control, ()) = self
                    .store_work(control, move |store| store.save_device(&saved))
                    .await?;
                tracing::info!(host = %device.host, relay = %device.relay, "connect registered this device");
                device
            }
        };
        self.validate_device(&device)?;
        let host = device.host.clone();
        let (_control, made) = self
            .store_work(control, move |store| {
                store.save_registration(None)?;
                certificate::self_signed(&store, &host)
            })
            .await?;
        self.certificates.install_self_signed(&made)?;
        self.status.send_modify(|status| {
            status.host = Some(device.host.clone());
            status.device_id = Some(device.id.clone());
            status.device_location = device.location.clone();
            status.move_required = false;
            status.relay = Some(device.relay.to_string());
            status.location = location_status(&device, &self.locations);
            status.state = ConnectState::Connecting;
            status.tunnel_error = None;
        });
        Ok(Session {
            client,
            key,
            device,
        })
    }

    async fn destination(
        &self,
        choice: &RelayChoice,
    ) -> Result<PendingRegistration, ConnectFailure> {
        let location = match choice {
            RelayChoice::Own(relay) => {
                return Ok(PendingRegistration {
                    relay: relay.clone(),
                    location: None,
                    sent: false,
                });
            }
            RelayChoice::Hosted(LocationChoice::Auto) => {
                let locations = self.locations.clone();
                let network = self.network.clone();
                let clients = spawn_blocking(move || {
                    locations
                        .iter()
                        .map(|location| {
                            let relay = Url::parse(&location.relay)?;
                            Ok((location.id, tunnel::probe_client(&relay, &network)?))
                        })
                        .collect::<Result<Vec<_>, ConnectFailure>>()
                })
                .await??;
                fastest(&self.locations, |location| {
                    let client = clients.iter().find(|(id, _)| *id == location.id);
                    let location = location.clone();
                    async move {
                        let (_, client) = client.ok_or(NoLocation)?;
                        Ok::<_, ConnectFailure>(probe(&location.relay, client).await?)
                    }
                })
                .await?
            }
            RelayChoice::Hosted(choice) => self
                .locations
                .iter()
                .find(|location| location.id == choice.as_str())
                .ok_or(NoLocation)?,
        };
        Ok(PendingRegistration {
            relay: Url::parse(&location.relay)?,
            location: Some(location.id.to_owned()),
            sent: false,
        })
    }

    async fn http_client(&self, relay: &Url, probing: bool) -> Result<HttpClient, ConnectFailure> {
        let relay = relay.clone();
        let network = self.network.clone();
        spawn_blocking(move || {
            if probing {
                tunnel::probe_client(&relay, &network)
            } else {
                tunnel::http_client(&relay, &network)
            }
        })
        .await?
    }

    async fn revoke(&self, retiring: &mut RetiringDevice) -> Result<(), ConnectFailure> {
        let client = RelayClient::new(
            self.http_client(&retiring.relay, false).await?,
            retiring.relay.clone(),
            Arc::new(DeviceKey::from_pkcs8(&retiring.key)?),
        );
        if retiring.name.is_none() {
            match client.forget().await {
                Ok(()) | Err(ConnectError::Api { status: GONE, .. }) => return Ok(()),
                Err(ConnectError::Api {
                    status: NOT_FOUND, ..
                }) if !retiring.sent => return Ok(()),
                Err(ConnectError::Api {
                    status: NOT_FOUND, ..
                }) => {}
                Err(error) => return Err(error.into()),
            }
            let registered = match client.register().await {
                Err(ConnectError::Api { status: GONE, .. }) => return Ok(()),
                result => result?,
            };
            retiring.name = Some(registered.name);
            let saved = retiring.clone();
            let control = Arc::clone(&self.control).lock_owned().await;
            self.store_work(control, move |store| store.save_retirement(&saved))
                .await?;
        }
        match client.forget().await {
            Err(ConnectError::Api {
                status: NOT_FOUND | GONE,
                ..
            })
            | Ok(()) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn retry_retirements(&self) -> Result<bool, ConnectFailure> {
        let control = Arc::clone(&self.control).lock_owned().await;
        let (control, retiring) = self
            .store_work(control, |store| {
                if let Err(error) = store.finish_retirement() {
                    store.warn_retirement(Path::new("active"), &error);
                }
                store.retirements()
            })
            .await?;
        drop(control);
        let mut pending = false;
        for mut device in retiring {
            let result = self.retry_retirement(&mut device).await;
            if let Err(error) = result {
                self.store.warn_retirement(&device.path, &error);
                pending = true;
                continue;
            }
            tracing::info!(device = %device.id, relay = %device.relay, "connect retirement finished");
        }
        let control = Arc::clone(&self.control).lock_owned().await;
        let (_control, remaining) = self
            .store_work(control, |store| Ok(store.has_retirements()?))
            .await?;
        Ok(pending || remaining)
    }

    async fn retry_retirement(&self, device: &mut RetiringDevice) -> Result<(), ConnectFailure> {
        self.revoke(device).await?;
        let control = Arc::clone(&self.control).lock_owned().await;
        let saved = device.clone();
        self.store_work(control, move |store| store.finish_revoke(&saved))
            .await
            .map(drop)
    }

    async fn maintain_retirements(self: Arc<Self>, stop: CancellationToken) {
        self.retirement_loop(stop, || async {
            match self.retry_retirements().await {
                Ok(pending) => pending,
                Err(error) => {
                    self.store.warn_retirement(Path::new("directory"), &error);
                    true
                }
            }
        })
        .await;
    }

    async fn retirement_loop<F: Future<Output = bool>>(
        &self,
        stop: CancellationToken,
        mut retry: impl FnMut() -> F,
    ) {
        let mut backoff = Backoff::new(RETIREMENT_RETRY_FIRST, RETIREMENT_RETRY_LAST);
        loop {
            let pending = tokio::select! {
                () = stop.cancelled() => return,
                pending = retry() => pending,
            };
            tokio::select! {
                () = stop.cancelled() => return,
                () = self.retirement_wake.notified() => backoff.reset(),
                () = time::sleep(backoff.next()), if pending => {},
            }
        }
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
    let zone = device
        .location
        .as_ref()
        .map_or_else(|| zone.to_owned(), |location| format!("{location}.{zone}"));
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

fn device_fits(device: &StoredDevice, choice: &RelayChoice, locations: &[Location]) -> bool {
    registration_fits(&device.relay, device.location.as_deref(), choice, locations)
}

fn registration_fits(
    relay: &Url,
    id: Option<&str>,
    choice: &RelayChoice,
    locations: &[Location],
) -> bool {
    match choice {
        RelayChoice::Own(chosen) => relay == chosen,
        RelayChoice::Hosted(choice) => locations.iter().any(|location| {
            (*choice == LocationChoice::Auto || choice.as_str() == location.id)
                && match id {
                    Some(id) => id == location.id,
                    None => Url::parse(&location.relay).is_ok_and(|url| url == *relay),
                }
        }),
    }
}

fn adopt_location(device: &mut StoredDevice, locations: &[Location]) -> bool {
    if device.location.is_none()
        && let Some(location) = locations
            .iter()
            .find(|location| Url::parse(&location.relay).is_ok_and(|relay| relay == device.relay))
    {
        device.location = Some(location.id.to_owned());
        return true;
    }
    false
}

fn location_status(device: &StoredDevice, locations: &[Location]) -> Option<ConnectLocation> {
    let location = locations
        .iter()
        .find(|location| device.location.as_deref() == Some(location.id))?;
    Some(ConnectLocation {
        id: location.id.to_owned(),
        name: location.name.to_owned(),
    })
}

fn choice_status(choice: &RelayChoice, locations: &[Location]) -> Option<ConnectLocation> {
    let RelayChoice::Hosted(choice) = choice else {
        return None;
    };
    let location = locations
        .iter()
        .find(|location| choice.as_str() == location.id)?;
    Some(ConnectLocation {
        id: location.id.to_owned(),
        name: location.name.to_owned(),
    })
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
    use std::borrow::Cow;
    use std::collections::HashSet;
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::sync_channel;
    use std::time::Duration;

    use axum::Router;
    use caudra_config::ConnectConfig;
    use caudra_config::config_file::{CONFIG_FILE, load_global_config};
    use caudra_config::connect::{LocationChoice, RelayChoice};
    use caudra_connect::api::{DEFAULT_DEVICE_ZONE, Device, PATH_HEALTH, RegisterRequest};
    use caudra_connect::location::{EU_LOCATION_ID, HOSTED_LOCATIONS, Location, US_LOCATION_ID};
    use caudra_connect::{ConnectError, PublicKey, RelayClient};
    use http::StatusCode;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::runtime::{Builder, Handle};
    use tokio::sync::mpsc;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;
    use tokio::time::Instant as TokioInstant;
    use tokio::time::timeout;
    use tokio_util::sync::CancellationToken;

    use super::{
        CERTIFICATE_RETRY_FIRST, CertificateWaits, Connect, ConnectFailure, ConnectLink,
        ConnectRefusal, ConnectState, ConnectStatus, GONE, MISMATCH_RETRY, NOT_FOUND,
        PendingRegistration, RETIREMENT_RETRY_FIRST, RETIREMENT_RETRY_LAST, RelayNetwork,
        WRONG_DEVICE_HOST, adopt_location, device_fits,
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
    const TEST_BUDGET: Duration = Duration::from_secs(5);
    const HEADER_END: &[u8] = b"\r\n\r\n";
    const CONTENT_LENGTH: &str = "content-length:";
    const KEY_FILE: &str = "device-key.der";
    const BROKEN_KEY: &[u8] = b"invalid key";

    #[test_case((); "cancelled_store_work")]
    #[tokio::test]
    async fn cancelled_store_work_keeps_control_until_the_write_finishes(_: ()) {
        let (_state, connect) = connect(ConnectState::Off);
        let connect = Arc::new(connect);
        let (started, seen) = oneshot::channel();
        let (release, released) = sync_channel(1);
        let worker = Arc::clone(&connect);
        let task = tokio::spawn(async move {
            let control = Arc::clone(&worker.control).lock_owned().await;
            worker
                .store_work(control, move |store| {
                    started.send(()).unwrap();
                    released.recv_timeout(TEST_BUDGET).unwrap();
                    store.device_key()?;
                    Ok(())
                })
                .await
        });
        timeout(TEST_BUDGET, seen).await.unwrap().unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(connect.control.try_lock().is_err());
        release.send(()).unwrap();
        let _control = timeout(TEST_BUDGET, connect.control.lock()).await.unwrap();
        assert!(
            _state
                .path()
                .join(CONNECT_DIRECTORY)
                .join(KEY_FILE)
                .exists()
        );
    }

    #[test_case(None; "never_sent")]
    #[test_case(Some(StatusCode::TOO_MANY_REQUESTS); "registration_rate_limited")]
    #[test_case(Some(StatusCode::FORBIDDEN); "registration_refused")]
    #[tokio::test]
    async fn an_unsent_or_refused_registration_retires_without_posting(
        refusal: Option<StatusCode>,
    ) {
        timeout(TEST_BUDGET, async {
            let (_state, connect) = connect(ConnectState::Off);
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let relay: Url = format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            connect
                .store
                .save_registration(Some(&PendingRegistration {
                    relay: relay.clone(),
                    location: None,
                    sent: false,
                }))
                .unwrap();
            let saved = connect.store.clone();
            let requests = tokio::spawn(async move {
                if let Some(status) = refusal {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    assert!(request(&mut stream).await.0.starts_with("POST "));
                    assert!(saved.registration().unwrap().unwrap().sent);
                    respond(&mut stream, status, &[]).await;
                }
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(request(&mut stream).await.0.starts_with("DELETE "));
                respond(&mut stream, StatusCode::NOT_FOUND, &[]).await;
            });
            if refusal.is_some() {
                assert!(connect.register(&RelayChoice::Own(relay)).await.is_err());
            }
            assert!(!connect.store.registration().unwrap().unwrap().sent);
            connect.store.retire(NOW).unwrap();
            assert!(!connect.store.retirements().unwrap()[0].sent);
            assert!(!connect.retry_retirements().await.unwrap());
            assert!(!connect.store.has_retirements().unwrap());
            requests.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[test_case(StatusCode::TOO_MANY_REQUESTS; "recovery_rate_limited")]
    #[test_case(StatusCode::FORBIDDEN; "recovery_refused")]
    #[tokio::test]
    async fn refused_recovery_keeps_the_retirement_until_a_later_retry(refusal: StatusCode) {
        timeout(TEST_BUDGET, async {
            let (_state, connect) = connect(ConnectState::Off);
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let relay = format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            let key = connect.store.device_key().unwrap();
            connect
                .store
                .save_registration(Some(&PendingRegistration {
                    relay,
                    location: None,
                    sent: true,
                }))
                .unwrap();
            connect.store.retire(NOW).unwrap();
            let saved = connect.store.clone();
            let requests = tokio::spawn(async move {
                for recovering in [false, true] {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    assert!(request(&mut stream).await.0.starts_with("DELETE "));
                    respond(&mut stream, StatusCode::NOT_FOUND, &[]).await;
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let (headers, body) = request(&mut stream).await;
                    assert!(headers.starts_with("POST "));
                    let registration: RegisterRequest = serde_json::from_slice(&body).unwrap();
                    assert_eq!(registration.public_key, key.public_key());
                    if !recovering {
                        respond(&mut stream, refusal, &[]).await;
                        continue;
                    }
                    let device = Device {
                        id: key.device_id(),
                        name: DEVICE_NAME.into(),
                        host: HOST.into(),
                        client_networks_capped_until: None,
                    };
                    respond(
                        &mut stream,
                        StatusCode::OK,
                        &serde_json::to_vec(&device).unwrap(),
                    )
                    .await;
                }
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(request(&mut stream).await.0.starts_with("DELETE "));
                assert_eq!(
                    saved.retirements().unwrap()[0].name.as_deref(),
                    Some(DEVICE_NAME)
                );
                respond(&mut stream, StatusCode::NO_CONTENT, &[]).await;
            });
            assert!(connect.retry_retirements().await.unwrap());
            assert_eq!(connect.store.retirements().unwrap().len(), 1);
            assert!(!connect.retry_retirements().await.unwrap());
            assert!(!connect.store.has_retirements().unwrap());
            requests.await.unwrap();
        })
        .await
        .unwrap();
    }

    async fn request(stream: &mut TcpStream) -> (String, Vec<u8>) {
        let mut headers = Vec::new();
        while !headers.ends_with(HEADER_END) {
            headers.push(stream.read_u8().await.unwrap());
        }
        let headers = String::from_utf8(headers).unwrap();
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix(CONTENT_LENGTH)
                    .map(|length| length.trim().parse::<usize>().unwrap())
            })
            .unwrap_or_default();
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        (headers, body)
    }

    async fn respond(stream: &mut TcpStream, status: StatusCode, body: &[u8]) {
        stream
            .write_all(
                format!(
                    "HTTP/1.1 {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    status.as_str(),
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        stream.write_all(body).await.unwrap();
    }

    struct RegistrationRelay {
        location: Location,
        healthy: Arc<AtomicBool>,
        lose_revoke_response: Arc<AtomicBool>,
        registrations: mpsc::UnboundedReceiver<PublicKey>,
        task: JoinHandle<()>,
    }

    impl RegistrationRelay {
        async fn start(location: &Location, healthy: bool, lose_response: bool) -> Self {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let location = Location {
                relay: Cow::Owned(format!("http://{}", listener.local_addr().unwrap())),
                ..location.clone()
            };
            let healthy = Arc::new(AtomicBool::new(healthy));
            let lose_revoke_response = Arc::new(AtomicBool::new(false));
            let lose_revoke = Arc::clone(&lose_revoke_response);
            let (registered, registrations) = mpsc::unbounded_channel();
            let health = Arc::clone(&healthy);
            let id = location.id;
            let task = tokio::spawn(async move {
                let mut device: Option<Device> = None;
                let mut revoked = HashSet::new();
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let (headers, body) = request(&mut stream).await;
                    if headers.starts_with(&format!("GET {PATH_HEALTH} ")) {
                        respond(
                            &mut stream,
                            if health.load(Ordering::SeqCst) {
                                StatusCode::OK
                            } else {
                                StatusCode::SERVICE_UNAVAILABLE
                            },
                            &[],
                        )
                        .await;
                    } else if headers.starts_with("POST ") {
                        let registration: RegisterRequest = serde_json::from_slice(&body).unwrap();
                        registered.send(registration.public_key.clone()).unwrap();
                        if revoked.contains(&registration.public_key.device_id()) {
                            respond(&mut stream, StatusCode::GONE, &[]).await;
                            continue;
                        }
                        if device
                            .as_ref()
                            .is_some_and(|device| device.id == registration.public_key.device_id())
                        {
                            respond(
                                &mut stream,
                                StatusCode::OK,
                                &serde_json::to_vec(&device).unwrap(),
                            )
                            .await;
                            continue;
                        }
                        device = Some(Device {
                            id: registration.public_key.device_id(),
                            name: DEVICE_NAME.into(),
                            host: format!("{DEVICE_NAME}.{id}.{DEFAULT_DEVICE_ZONE}"),
                            client_networks_capped_until: None,
                        });
                        if lose_response {
                            continue;
                        }
                        respond(
                            &mut stream,
                            StatusCode::OK,
                            &serde_json::to_vec(&device).unwrap(),
                        )
                        .await;
                    } else if headers.starts_with("DELETE ") {
                        revoked.insert(
                            headers
                                .split_whitespace()
                                .nth(1)
                                .unwrap()
                                .rsplit('/')
                                .next()
                                .unwrap()
                                .to_owned(),
                        );
                        if lose_revoke.swap(false, Ordering::SeqCst) {
                            continue;
                        }
                        respond(&mut stream, StatusCode::GONE, &[]).await;
                    } else {
                        if device
                            .as_ref()
                            .is_some_and(|device| revoked.contains(&device.id))
                        {
                            respond(&mut stream, StatusCode::GONE, &[]).await;
                            continue;
                        }
                        respond(
                            &mut stream,
                            StatusCode::OK,
                            &serde_json::to_vec(&device).unwrap(),
                        )
                        .await;
                    }
                }
            });
            Self {
                location,
                healthy,
                lose_revoke_response,
                registrations,
                task,
            }
        }
    }

    impl Drop for RegistrationRelay {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    #[test_case(false; "retry")]
    #[test_case(true; "restart")]
    #[tokio::test]
    async fn lost_registration_response_keeps_the_key_and_location(restart: bool) {
        timeout(TEST_BUDGET, async {
            let mut eu = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, true).await;
            let mut us = RegistrationRelay::start(&HOSTED_LOCATIONS[1], false, false).await;
            let state = private_state();
            let choice = RelayChoice::Hosted(LocationChoice::Auto);
            let make = || {
                Connect::with_locations(
                    Some(ConnectConfig {
                        enabled: false,
                        relay: choice.clone(),
                        device_zone: DEFAULT_DEVICE_ZONE.into(),
                    }),
                    RelayNetwork::default(),
                    state.path(),
                    None,
                    vec![eu.location.clone(), us.location.clone()],
                )
            };
            let connect = make();
            assert!(connect.register(&choice).await.is_err());
            let pending = connect.store.registration().unwrap().unwrap();
            assert_eq!(pending.location.as_deref(), Some(eu.location.id));
            let key = connect.store.device_key().unwrap().public_key();
            eu.healthy.store(false, Ordering::SeqCst);
            us.healthy.store(true, Ordering::SeqCst);
            let connect = if restart { make() } else { connect };
            let session = connect.register(&choice).await.unwrap();
            assert_eq!(session.device.location.as_deref(), Some(eu.location.id));
            assert_eq!(session.key.public_key(), key);
            assert_eq!(eu.registrations.try_recv().unwrap(), key);
            assert_eq!(eu.registrations.try_recv().unwrap(), key);
            assert!(us.registrations.try_recv().is_err());
            assert!(connect.store.registration().unwrap().is_none());
        })
        .await
        .unwrap();
    }

    #[test_case(LocationChoice::Eu; "original_location")]
    #[test_case(LocationChoice::Auto; "automatic")]
    #[tokio::test]
    async fn a_lost_revoke_response_never_reuses_the_retiring_device(choice: LocationChoice) {
        timeout(TEST_BUDGET, async {
            let eu = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let us = RegistrationRelay::start(&HOSTED_LOCATIONS[1], true, false).await;
            let state = private_state();
            let make = || {
                Connect::with_locations(
                    Some(ConnectConfig {
                        enabled: false,
                        relay: RelayChoice::Hosted(choice.clone()),
                        device_zone: DEFAULT_DEVICE_ZONE.into(),
                    }),
                    RelayNetwork::default(),
                    state.path(),
                    None,
                    vec![eu.location.clone(), us.location.clone()],
                )
            };
            let connect = make();
            let first = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            eu.lose_revoke_response.store(true, Ordering::SeqCst);
            let moved = connect
                .register(&RelayChoice::Hosted(LocationChoice::Us))
                .await
                .unwrap();
            assert_ne!(first.device.id, moved.device.id);
            assert!(connect.retry_retirements().await.unwrap());
            assert!(first.client.device().await.is_err());
            let selected = connect
                .register(&RelayChoice::Hosted(choice.clone()))
                .await
                .unwrap();
            assert_ne!(selected.device.id, first.device.id);
            drop(connect);
            let restarted = make();
            let active = restarted
                .register(&RelayChoice::Hosted(choice))
                .await
                .unwrap();
            assert_eq!(active.device.id, selected.device.id);
            assert_ne!(active.device.id, first.device.id);
            assert!(!restarted.retry_retirements().await.unwrap());
            assert!(restarted.store.retirements().unwrap().is_empty());
        })
        .await
        .unwrap();
    }

    #[test_case((); "pending_move")]
    #[tokio::test]
    async fn a_move_shows_the_selected_location_without_the_old_relay(_: ()) {
        timeout(TEST_BUDGET, async {
            let eu = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let us = RegistrationRelay::start(&HOSTED_LOCATIONS[1], true, true).await;
            let state = private_state();
            let choice = RelayChoice::Hosted(LocationChoice::Us);
            let make = || {
                Connect::with_locations(
                    Some(ConnectConfig {
                        enabled: false,
                        relay: choice.clone(),
                        device_zone: DEFAULT_DEVICE_ZONE.into(),
                    }),
                    RelayNetwork::default(),
                    state.path(),
                    None,
                    vec![eu.location.clone(), us.location.clone()],
                )
            };
            make()
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            let connect = make();
            assert_eq!(connect.status().location.unwrap().id, US_LOCATION_ID);
            assert!(connect.status().move_required);
            assert!(connect.register(&choice).await.is_err());
            let status = connect.status();
            assert_eq!(status.location.unwrap().id, US_LOCATION_ID);
            assert!(status.relay.is_none());
            assert!(status.host.is_none());
            assert!(status.device_id.is_some());
        })
        .await
        .unwrap();
    }

    #[test_case((); "disabled_server_retries")]
    #[tokio::test]
    async fn retirements_run_while_connect_is_off(_: ()) {
        let (_state, mut connect) = connect(ConnectState::Off);
        connect.config.as_mut().unwrap().enabled = false;
        let connect = Arc::new(connect);
        let listener = TcpListener::bind(LOOPBACK).await.unwrap();
        let key = connect.store.device_key().unwrap();
        connect
            .store
            .save_device(&StoredDevice {
                id: key.device_id(),
                name: DEVICE_NAME.into(),
                host: HOST.into(),
                relay: format!("http://{}", listener.local_addr().unwrap())
                    .parse()
                    .unwrap(),
                location: None,
            })
            .unwrap();
        connect.store.retire(NOW).unwrap();
        let (sent, mut seen) = mpsc::unbounded_channel();
        let requests = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            request(&mut stream).await;
            respond(&mut stream, StatusCode::GONE, &[]).await;
            sent.send(()).unwrap();
        });
        let stop = CancellationToken::new();
        connect.serve(Router::new(), stop.clone(), Handle::current());
        timeout(TEST_BUDGET, seen.recv()).await.unwrap().unwrap();
        assert_eq!(connect.status().state, ConnectState::Off);
        requests.await.unwrap();
        stop.cancel();
    }

    #[test_case((); "in_process_retry")]
    #[tokio::test(start_paused = true)]
    async fn retirement_loop_uses_capped_backoff_without_network(_: ()) {
        let (_state, connect) = connect(ConnectState::Off);
        let stop = CancellationToken::new();
        let (sent, mut seen) = mpsc::unbounded_channel();
        let cancel = stop.clone();
        let worker = tokio::spawn(async move {
            connect
                .retirement_loop(cancel, || {
                    sent.send(TokioInstant::now()).unwrap();
                    async { true }
                })
                .await;
        });
        let mut previous = seen.recv().await.unwrap();
        let mut expected = RETIREMENT_RETRY_FIRST;
        while expected < RETIREMENT_RETRY_LAST {
            let next = seen.recv().await.unwrap();
            assert_eq!(next.duration_since(previous), expected);
            previous = next;
            expected = (expected * 2).min(RETIREMENT_RETRY_LAST);
        }
        for _ in 0..2 {
            let next = seen.recv().await.unwrap();
            assert_eq!(next.duration_since(previous), RETIREMENT_RETRY_LAST);
            previous = next;
        }
        stop.cancel();
        worker.await.unwrap();
    }

    #[test_case((); "late_registration")]
    #[tokio::test]
    async fn pending_retirement_waits_for_registration_after_a_missing_delete(_: ()) {
        timeout(TEST_BUDGET, async {
            let (_state, connect) = connect(ConnectState::Off);
            let connect = Arc::new(connect);
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let relay: Url = format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            let key = Arc::new(connect.store.device_key().unwrap());
            let client = Arc::new(RelayClient::new(
                connect.http_client(&relay, false).await.unwrap(),
                relay.clone(),
                Arc::clone(&key),
            ));
            connect
                .store
                .save_registration(Some(&PendingRegistration {
                    sent: true,
                    relay,
                    location: None,
                }))
                .unwrap();
            let (started, seen) = oneshot::channel();
            let saved = connect.store.clone();
            let device = Device {
                id: key.device_id(),
                name: DEVICE_NAME.into(),
                host: HOST.into(),
                client_networks_capped_until: None,
            };
            let requests = tokio::spawn(async move {
                let (mut original, _) = listener.accept().await.unwrap();
                let (_, original_body) = request(&mut original).await;
                started.send(()).unwrap();
                let (mut deleting, _) = listener.accept().await.unwrap();
                assert!(request(&mut deleting).await.0.starts_with("DELETE "));
                respond(&mut deleting, StatusCode::NOT_FOUND, &[]).await;
                assert!(saved.has_retirements().unwrap());
                let (mut recovering, _) = listener.accept().await.unwrap();
                let (headers, body) = request(&mut recovering).await;
                assert!(headers.starts_with("POST "));
                assert_eq!(body, original_body);
                let body = serde_json::to_vec(&device).unwrap();
                respond(&mut original, StatusCode::OK, &body).await;
                respond(&mut recovering, StatusCode::OK, &body).await;
                let (mut deleting, _) = listener.accept().await.unwrap();
                assert!(request(&mut deleting).await.0.starts_with("DELETE "));
                assert_eq!(
                    saved.retirements().unwrap()[0].name.as_deref(),
                    Some(DEVICE_NAME)
                );
                respond(&mut deleting, StatusCode::NO_CONTENT, &[]).await;
                let (mut later, _) = listener.accept().await.unwrap();
                assert!(request(&mut later).await.0.starts_with("POST "));
                respond(&mut later, StatusCode::GONE, &[]).await;
            });
            let sending = Arc::clone(&client);
            let original = tokio::spawn(async move { sending.register().await });
            seen.await.unwrap();
            connect.store.retire(NOW).unwrap();
            assert!(!connect.retry_retirements().await.unwrap());
            assert!(connect.store.retirements().unwrap().is_empty());
            original.await.unwrap().unwrap();
            assert!(matches!(
                client.register().await,
                Err(ConnectError::Api { status: GONE, .. })
            ));
            requests.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[test_case((); "broken_active_key")]
    #[tokio::test]
    async fn retirement_recovery_error_does_not_block_other_retirements(_: ()) {
        timeout(TEST_BUDGET, async {
            let relay = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let (state, mut connect) = connect(ConnectState::Off);
            connect.locations = vec![relay.location.clone()];
            connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            connect.store.retire(NOW).unwrap();
            connect.store.device_key().unwrap();
            fs::write(
                state.path().join(CONNECT_DIRECTORY).join(KEY_FILE),
                BROKEN_KEY,
            )
            .unwrap();
            assert!(connect.store.finish_retirement().is_err());
            assert!(!connect.retry_retirements().await.unwrap());
            assert!(connect.store.retirements().unwrap().is_empty());
        })
        .await
        .unwrap();
    }

    #[test_case(false, false; "fitting_pending_registration")]
    #[test_case(true, false; "pending_registration_move")]
    #[test_case(true, true; "confirmed_pending_registration_move")]
    #[tokio::test(start_paused = true)]
    async fn pending_registration_checks_staleness_only_when_moving(moves: bool, confirmed: bool) {
        let state = private_state();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Hosted(LocationChoice::Eu),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
        };
        let connect = Arc::new(Connect::new(
            Some(config),
            RelayNetwork::default(),
            state.path(),
            None,
        ));
        connect.store.device_key().unwrap();
        connect
            .store
            .save_registration(Some(&PendingRegistration {
                sent: true,
                relay: HOSTED_LOCATIONS[0].relay.parse().unwrap(),
                location: Some(EU_LOCATION_ID.into()),
            }))
            .unwrap();
        connect
            .status
            .send_modify(|status| status.state = ConnectState::Registering);
        let result = connect
            .enable_at(
                moves.then_some(LocationChoice::Us),
                confirmed.then(|| connect.store.device_key().unwrap().device_id()),
            )
            .await;
        assert_eq!(
            matches!(result, Err(ConnectRefusal::Stale)),
            moves && !confirmed
        );
        if !moves || confirmed {
            result.unwrap();
        }
    }

    #[test_case((); "legacy_adoption")]
    #[tokio::test]
    async fn forgetting_a_legacy_hosted_device_preserves_its_adopted_location(_: ()) {
        let state = private_state();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Hosted(LocationChoice::Auto),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
        };
        let seed = Connect::new(
            Some(config.clone()),
            RelayNetwork::default(),
            state.path(),
            None,
        );
        let key = seed.store.device_key().unwrap();
        seed.store
            .save_device(&StoredDevice {
                id: key.device_id(),
                name: DEVICE_NAME.into(),
                host: format!("{DEVICE_NAME}.{EU_LOCATION_ID}.{DEFAULT_DEVICE_ZONE}"),
                relay: HOSTED_LOCATIONS[0].relay.parse().unwrap(),
                location: None,
            })
            .unwrap();
        let connect = Connect::new(Some(config), RelayNetwork::default(), state.path(), None);
        assert!(connect.forget().await.unwrap().retirement_queued);
        assert_eq!(
            connect.store.retirements().unwrap()[0].location.as_deref(),
            Some(EU_LOCATION_ID)
        );
        assert!(!connect.forget().await.unwrap().retirement_queued);
    }

    #[test_case(Some(LocationChoice::Auto); "automatic_unavailable")]
    #[test_case(Some(LocationChoice::Eu); "fixed_unavailable")]
    #[test_case(None; "own_unavailable")]
    #[tokio::test]
    async fn failed_probes_preserve_the_previous_registration(location: Option<LocationChoice>) {
        let relay = RegistrationRelay::start(&HOSTED_LOCATIONS[0], false, false).await;
        let (_state, mut connect) = connect(ConnectState::Off);
        connect.locations = vec![relay.location.clone()];
        let key = connect.store.device_key().unwrap().public_key();
        let kept = StoredDevice {
            id: key.device_id(),
            name: DEVICE_NAME.into(),
            host: HOST.into(),
            relay: RELAY.parse().unwrap(),
            location: None,
        };
        connect.store.save_device(&kept).unwrap();
        let choice = location.map_or_else(
            || RelayChoice::Own(relay.location.relay.parse().unwrap()),
            RelayChoice::Hosted,
        );
        assert!(connect.register(&choice).await.is_err());
        assert!(connect.store.retirements().unwrap().is_empty());
        assert_eq!(connect.store.device().unwrap(), Some(kept));
        assert_eq!(connect.store.device_key().unwrap().public_key(), key);
    }

    #[test_case(NOT_FOUND; "missing_device")]
    #[test_case(GONE; "revoked_device")]
    #[tokio::test]
    async fn a_failed_move_revocation_does_not_block_registration(status: u16) {
        timeout(TEST_BUDGET, async {
            let relay = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let (_state, mut connect) = connect(ConnectState::Off);
            connect.locations = vec![relay.location.clone()];
            let old = TcpListener::bind(LOOPBACK).await.unwrap();
            let key = connect.store.device_key().unwrap().public_key();
            let device = StoredDevice {
                id: key.device_id(),
                name: DEVICE_NAME.into(),
                host: HOST.into(),
                relay: format!("http://{}", old.local_addr().unwrap())
                    .parse()
                    .unwrap(),
                location: None,
            };
            connect.store.save_device(&device).unwrap();
            let requests = tokio::spawn(async move {
                for status in [
                    StatusCode::SERVICE_UNAVAILABLE,
                    StatusCode::from_u16(status).unwrap(),
                ] {
                    let (mut stream, _) = old.accept().await.unwrap();
                    let (headers, _) = request(&mut stream).await;
                    assert!(headers.starts_with("DELETE "));
                    respond(&mut stream, status, &[]).await;
                }
            });
            let choice = RelayChoice::Hosted(LocationChoice::Eu);
            let moved = connect.register(&choice).await.unwrap();
            assert_eq!(moved.device.location.as_deref(), Some(relay.location.id));
            assert_ne!(moved.key.public_key(), key);
            assert!(connect.retry_retirements().await.unwrap());
            assert_eq!(connect.store.retirements().unwrap().len(), 1);
            assert!(!connect.retry_retirements().await.unwrap());
            assert!(connect.store.retirements().unwrap().is_empty());
            requests.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[test_case((); "old_status")]
    fn status_before_locations_still_deserializes(_: ()) {
        let (_state, connect) = connect(ConnectState::Off);
        let mut value = serde_json::to_value(connect.status()).unwrap();
        value.as_object_mut().unwrap().remove("location_auto");
        value.as_object_mut().unwrap().remove("location");
        let status: ConnectStatus = serde_json::from_value(value).unwrap();
        assert!(!status.location_auto);
        assert!(status.location.is_none());
    }

    #[test_case((); "legacy_regional_url")]
    fn a_legacy_regional_url_is_adopted_and_ids_survive_url_changes(_: ()) {
        let location = &HOSTED_LOCATIONS[0];
        let mut device = StoredDevice {
            id: DEVICE_NAME.into(),
            name: DEVICE_NAME.into(),
            host: format!("{DEVICE_NAME}.{}.{DEFAULT_DEVICE_ZONE}", location.id),
            relay: location.relay.parse().unwrap(),
            location: None,
        };
        assert!(device_fits(
            &device,
            &RelayChoice::Hosted(LocationChoice::Auto),
            HOSTED_LOCATIONS
        ));
        assert!(adopt_location(&mut device, HOSTED_LOCATIONS));
        assert_eq!(device.location.as_deref(), Some(location.id));
        device.relay = RELAY.parse().unwrap();
        assert!(device_fits(
            &device,
            &RelayChoice::Hosted(LocationChoice::Eu),
            HOSTED_LOCATIONS
        ));
        assert!(!device_fits(
            &device,
            &RelayChoice::Hosted(LocationChoice::Us),
            HOSTED_LOCATIONS
        ));
        device.location = None;
        assert!(!device_fits(
            &device,
            &RelayChoice::Hosted(LocationChoice::Auto),
            HOSTED_LOCATIONS
        ));
    }

    fn connect(state: ConnectState) -> (TempDir, Connect) {
        let directory = private_state();
        let config = ConnectConfig {
            enabled: true,
            relay: RelayChoice::Own(Url::parse(RELAY).unwrap()),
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

    #[test_case(LocationChoice::Auto, EU_LOCATION_ID, true; "auto_keeps_europe")]
    #[test_case(LocationChoice::Auto, US_LOCATION_ID, true; "auto_keeps_united_states")]
    #[test_case(LocationChoice::Eu, EU_LOCATION_ID, true; "fixed_keeps_matching")]
    #[test_case(LocationChoice::Eu, US_LOCATION_ID, false; "fixed_moves_other")]
    #[test_case(LocationChoice::Us, EU_LOCATION_ID, false; "fixed_moves_europe")]
    #[test_case(LocationChoice::Us, US_LOCATION_ID, true; "fixed_keeps_united_states")]
    fn stored_device_matches_hosted_choice(choice: LocationChoice, id: &str, expected: bool) {
        let location = HOSTED_LOCATIONS
            .iter()
            .find(|location| location.id == id)
            .unwrap();
        let device = StoredDevice {
            id: String::new(),
            name: DEVICE_NAME.into(),
            host: HOST.into(),
            relay: location.relay.parse().unwrap(),
            location: Some(id.into()),
        };
        assert_eq!(
            device_fits(&device, &RelayChoice::Hosted(choice), HOSTED_LOCATIONS),
            expected
        );
        assert!(device_fits(
            &device,
            &RelayChoice::Own(device.relay.clone()),
            HOSTED_LOCATIONS
        ));
        assert!(!device_fits(
            &device,
            &RelayChoice::Own(RELAY.parse().unwrap()),
            HOSTED_LOCATIONS
        ));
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
        let control = Arc::clone(&connect.control).lock_owned().await;
        drop(connect.persist_enabled(control, true).await.unwrap());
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
                location: None,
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
        let status = connect.forget().await.unwrap();
        if lost {
            assert!(connect.retry_retirements().await.unwrap());
            assert!(connect.store.device().unwrap().is_none());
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
        assert!(!connect.retry_retirements().await.unwrap());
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
            location: None,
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
