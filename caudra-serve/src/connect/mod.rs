//! `caudra connect`: a tunnel from this server to a relay, which routes
//! browsers and linked nodes to it by the TLS name they ask for and sees
//! only ciphertext. TLS ends here with the device's own key, and each
//! stream reaches the same router the server's own listeners serve.

pub(crate) mod api;
mod certificate;
mod command;
mod direct;
#[cfg(test)]
mod http3_tests;
mod limits;
mod punch;
mod quic;
#[cfg(test)]
pub(crate) mod relay_tests;
mod store;
mod transparency;
mod tunnel;

#[cfg(debug_assertions)]
use std::env;
use std::fmt::{Display, Formatter, Result as FmtResult};
#[cfg(debug_assertions)]
use std::fs;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use caudra_config::ConnectConfig;
use caudra_config::connect::{
    ConnectWriteError, LocationChoice, OWN_LOCATION_CONFLICT, RelayChoice, set_connect_enabled,
    set_connect_location,
};
use caudra_connect::api::{DEFAULT_DEVICE_ZONE, ErrorCode, SuspensionReason};
use caudra_connect::label::{Label, LabelError, LabelHash};
use caudra_connect::location::{HOSTED_LOCATIONS, Location, NoLocation, fastest, probe};
use caudra_connect::{ConnectError, DeviceKey, RelayClient};
#[cfg(debug_assertions)]
use caudra_h3::nat::Nat;
use caudra_storage::private_file::PrivateFileError;
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use http::StatusCode;
use jiff::Timestamp;
use quinn::crypto::rustls::NoInitialCipherSuite;
use reqwest::Client as HttpClient;
use rustls::crypto::CryptoProvider;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, watch};
use tokio::task::{JoinError, spawn_blocking};
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::{ParseError as UrlError, Url};

use crate::devices::DeviceId;
use crate::link::LinkHub;
use crate::route::RoutePath;
use certificate::{CertificateManager, Certificates, Next};
pub(crate) use direct::{
    DirectCandidate, DirectMissing, PUNCH_IN, Punches, offered_candidates, punch_targets,
    told_candidates,
};
use limits::SignInLimits;
#[cfg(test)]
pub(crate) use punch::{DIRECT_GATHER_PATH, DIRECT_PUNCH_PATH, PunchOffer, TOO_MANY_PUNCHES};
use punch::{Gathered, PunchRounds};
pub(crate) use punch::{LINK_GATHER_PATH, PUNCH_ROUND_HEADER, gather_routes};
#[cfg(feature = "web-ui")]
pub(crate) use quic::OffersHttp3;
use quic::{Http3State, TunnelTransport};
use store::{PendingRegistration, RetiringDevice, Store, StoredDevice};
use transparency::{CRT_SH, TransparencyStatus};

pub(crate) use api::routes;
#[cfg(test)]
pub(crate) use api::{CONNECT_DISABLE_PATH, CONNECT_PATH, CONNECT_ROTATE_PATH};
pub use command::{
    ConnectPreview, connect_disable, connect_enable, connect_forget, connect_location_change,
    connect_rotate, connect_rotation_preview, connect_status,
};
#[cfg(all(test, unix))]
pub(crate) use store::private_state;
pub(crate) use tunnel::{client_tls, route_intercept, routed_builder};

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
/// A socket address a debug build dials the relay's QUIC tunnels at, in
/// place of its host at the relay URL's port.
#[cfg(debug_assertions)]
pub const RELAY_UDP_ADDRESS_VAR: &str = "CAUDRA_CONNECT_RELAY_UDP_ADDRESS";
const TUNNEL_RETRY_FIRST: Duration = Duration::from_millis(500);
const TUNNEL_RETRY_LAST: Duration = Duration::from_secs(30);
const REGISTRATION_RETRY_FIRST: Duration = Duration::from_secs(60);
const REGISTRATION_RETRY_LAST: Duration = Duration::from_secs(10 * 60);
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
/// How long enabling waits for the tunnel, from the request, before it
/// answers.
const ENABLE_WAIT: Duration = Duration::from_secs(15);
/// Long enough past [`ENABLE_WAIT`] for the answer to be written.
const ENABLE_ANSWER_SLACK: Duration = Duration::from_secs(5);
/// How long an enable request may take: the server holds its connection
/// open that long, past the connection's own lifetime, and the command
/// line waits as long for the answer.
const ENABLE_ANSWER_WITHIN: Duration = ENABLE_WAIT.saturating_add(ENABLE_ANSWER_SLACK);
/// How long a rotation waits for another connect change to end before it
/// says connect is busy.
const ROTATE_CONTROL_WAIT: Duration = Duration::from_secs(5);
/// How long a rotation request may take, as [`ENABLE_ANSWER_WITHIN`] says
/// for enabling: the wait for other changes, the relay's answer to the new
/// label, and the slack to write it back.
const ROTATE_ANSWER_WITHIN: Duration = ROTATE_CONTROL_WAIT
    .saturating_add(tunnel::REQUEST_TIMEOUT)
    .saturating_add(ENABLE_ANSWER_SLACK);
const MILLISECONDS_PER_SECOND: u64 = 1000;
const BAD_REQUEST: u16 = 400;
const NOT_FOUND: u16 = 404;
const GONE: u16 = 410;
const FIRST_SERVER_ERROR: u16 = 500;
const MAX_DEVICE_LABEL: usize = 63;
const RETIREMENT_RETRY_FIRST: Duration = Duration::from_secs(5);
const RETIREMENT_RETRY_LAST: Duration = Duration::from_secs(60 * 60);
const SUSPENDED_DEVICE: &str =
    "This device is suspended. Run `caudra connect forget` before enabling connect again.";
const REGISTRATION_BANNED: &str = "This client network is banned from registering devices.";
const HOSTED_ABUSE_CONTACT: &str = "abuse@caudra.ai";
const REGISTRATION_RETRY: &str = "Registration will retry later.";
const SUSPENSION_LABEL: &str = "caudra connect is suspended";
const CONTACT_LABEL: &str = "Contact";
const APPEAL: &str = "to appeal";
const CORRUPT_SUSPENSION: &str = "The saved suspension record cannot be read. Run `caudra connect forget` before enabling connect again.";
const REGISTRATION_CLOSED: &str = "This relay location is closed to new devices. Existing devices keep working. Registration will retry later.";
pub const STALE_CONNECT: &str =
    "The connect device changed since confirmation. Refresh its status and confirm the move again.";
const WRONG_DEVICE_HOST: &str = "the relay returned a device host outside the configured device zone or inconsistent with its name";
const UNAVAILABLE: &str = "caudra connect is experimental and off on the running server. Set `connect = true` under [experimental] in the global caudra.toml, then restart caudra serve.\n";
const ROTATION_OFF: &str =
    "caudra connect is off. Turn it on with caudra connect before you rotate its address.";
const ROTATION_WITHOUT_ADDRESS: &str = "This server has no connect address yet. Rotate it once the relay has registered it and accepted its address.";
const ROTATION_WAITING: &str = "The new address waits for the relay. The current address keeps working, and this server tries again later.";
const ROTATION_LIMIT: &str = "The relay takes no more address changes today. The current address keeps working, and this server tries again later.";
const CONNECT_BUSY: &str = "caudra connect is busy with another change. Try again in a moment.";
const ROTATION_REFUSED: &str = "The relay refused the new address: ";
const ROTATE_AGAIN: &str = "Rotate again.";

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
    #[error("{SUSPENDED_DEVICE}")]
    Suspended,
    #[error("could not make the connect address: {0}")]
    Label(#[from] LabelError),
    #[error("the TLS crypto provider has no QUIC cipher suite: {0}")]
    Quic(#[from] NoInitialCipherSuite),
}

impl ConnectFailure {
    fn is_suspension(&self) -> bool {
        matches!(
            self,
            Self::Suspended | Self::Relay(ConnectError::Suspended { .. })
        )
    }

    /// Whether the relay refused a label for good: a relay without labels,
    /// or one that calls the request malformed. Any other refusal may pass,
    /// and a lost or failed answer leaves open whether it took the label.
    fn refuses_label(&self) -> bool {
        matches!(
            self,
            Self::Relay(
                ConnectError::RelayTooOld
                    | ConnectError::Api {
                        status: BAD_REQUEST,
                        ..
                    }
            )
        )
    }

    /// Whether the relay surely did not act on the request: it answered
    /// with a client error, or predates it.
    fn left_untouched(&self) -> bool {
        matches!(
            self,
            Self::Relay(
                ConnectError::RelayTooOld
                    | ConnectError::Api {
                        status: BAD_REQUEST..FIRST_SERVER_ERROR,
                        ..
                    }
            )
        )
    }

    fn registration_refused(&self) -> bool {
        matches!(
            self,
            Self::Relay(
                ConnectError::Api {
                    code: ErrorCode::Banned
                        | ErrorCode::RegistrationClosed
                        | ErrorCode::LabelChangeLimit,
                    ..
                } | ConnectError::RelayTooOld
            )
        )
    }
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
    Suspended(Suspension),
    #[error("{ROTATION_OFF}")]
    Off,
    #[error("{ROTATION_WITHOUT_ADDRESS}")]
    NoAddress,
    #[error("{CONNECT_BUSY}")]
    Busy,
    #[error("{0}")]
    Failed(#[from] ConnectFailure),
}

/// Which refusal a connect route answered with, for a client to tell them
/// apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RefusalReason {
    /// The device moved since the change was confirmed.
    Stale,
    OwnLocation,
    Unavailable,
    Suspended,
    Off,
    NoAddress,
    /// Another change runs.
    Busy,
    Failed,
}

impl ConnectRefusal {
    fn reason(&self) -> RefusalReason {
        match self {
            Self::Stale => RefusalReason::Stale,
            Self::OwnLocation => RefusalReason::OwnLocation,
            Self::Unavailable => RefusalReason::Unavailable,
            Self::Suspended(_) => RefusalReason::Suspended,
            Self::Off => RefusalReason::Off,
            Self::NoAddress => RefusalReason::NoAddress,
            Self::Busy => RefusalReason::Busy,
            Self::Failed(_) => RefusalReason::Failed,
        }
    }

    fn status(&self) -> StatusCode {
        match self {
            Self::Stale | Self::Suspended(_) | Self::Off | Self::NoAddress | Self::Busy => {
                StatusCode::CONFLICT
            }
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
    /// The registered device's name in the device zone, without its label. It
    /// names the device to its owner and never answers a browser.
    #[serde(default)]
    pub device_host: Option<String>,
    /// UTC milliseconds; `None` while the browser address waits for its
    /// certificate. Links work on the self-signed one meanwhile.
    pub certificate_valid_until: Option<u64>,
    pub tunnel_error: Option<String>,
    pub certificate_error: Option<String>,
    #[serde(default)]
    pub suspended: Option<Suspension>,
    /// UTC milliseconds, matching `certificate_valid_until`.
    #[serde(default)]
    pub client_networks_capped_until: Option<u64>,
    /// The relay has not accepted this server's label yet, so `host` stays
    /// empty until a later device poll sends it again.
    #[serde(default)]
    pub label_pending: bool,
    /// Why the address a rotation asked for waits while `host` keeps
    /// working, until the relay accepts the new label.
    #[serde(default)]
    pub rotation_pending: Option<String>,
    /// Why the relay refused the address the last rotation asked for, kept
    /// until another rotation or forgetting the device.
    #[serde(default)]
    pub rotation_refused: Option<String>,
    /// What the Certificate Transparency watch found for the device's names.
    #[serde(default)]
    pub transparency: TransparencyStatus,
    /// What carries the tunnel while it is online.
    #[serde(default)]
    pub tunnel_transport: Option<TunnelTransport>,
    /// Whether browsers reach the server over HTTP/3 while the tunnel is
    /// online, or why not.
    #[serde(default)]
    pub http3: Option<Http3State>,
    /// Whether `[connect] direct` is on.
    #[serde(default)]
    pub direct: bool,
    /// Where clients reach the server past the relay while the tunnel is
    /// online over QUIC.
    #[serde(default)]
    pub direct_candidates: Vec<DirectCandidate>,
    /// Why no public address of a kind is among `direct_candidates`, while
    /// direct is on and the tunnel online.
    #[serde(default)]
    pub direct_missing: Vec<DirectMissing>,
    /// How the linked nodes and signed-in devices reach the server now, only
    /// in the answer to `GET /api/connect` while direct is on and the tunnel
    /// online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<PeerPaths>,
    /// The devices kept at the hosted locations the server moved away from.
    #[serde(default)]
    pub kept: Vec<ConnectKept>,
}

/// How many peers reach the server past the relay and through it, each
/// counted once by its best route.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PeerPaths {
    pub direct: usize,
    pub relayed: usize,
}

impl PeerPaths {
    /// Counts the best `paths` of each peer, skipping those that cross
    /// neither the relay nor the internet past it.
    pub(crate) fn counted(paths: impl IntoIterator<Item = RoutePath>) -> Self {
        paths
            .into_iter()
            .fold(Self::default(), |mut counted, path| {
                match path {
                    RoutePath::Direct => counted.direct += 1,
                    RoutePath::Relay => counted.relayed += 1,
                    RoutePath::Local | RoutePath::Lan | RoutePath::Tailscale => {}
                }
                counted
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Suspension {
    pub reason: SuspensionReason,
    pub contact: String,
    pub message: String,
    /// UTC milliseconds since the Unix epoch.
    pub time: u64,
}

impl Suspension {
    fn unknown() -> Self {
        Self {
            reason: SuspensionReason::Other,
            contact: String::new(),
            message: CORRUPT_SUSPENSION.into(),
            time: 0,
        }
    }

    fn reason_label(&self) -> &'static str {
        match self.reason {
            SuspensionReason::Phishing => "phishing",
            SuspensionReason::Malware => "malware",
            SuspensionReason::C2 => "command and control",
            SuspensionReason::Report => "abuse report",
            SuspensionReason::Cap => "client network cap",
            SuspensionReason::Other => "other",
        }
    }
}

impl Display for Suspension {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        write!(formatter, "{SUSPENSION_LABEL} ({}).", self.reason_label())?;
        if !self.message.is_empty() {
            write!(formatter, " {}", self.message)?;
        }
        if !self.contact.is_empty() {
            write!(formatter, " {CONTACT_LABEL} {} {APPEAL}.", self.contact)?;
        }
        write!(formatter, "\n{SUSPENDED_DEVICE}")
    }
}

impl Serialize for Suspension {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut fields = serializer.serialize_struct("Suspension", 6)?;
        fields.serialize_field("reason", &self.reason)?;
        fields.serialize_field("reason_label", self.reason_label())?;
        fields.serialize_field("contact", &self.contact)?;
        fields.serialize_field("message", &self.message)?;
        fields.serialize_field("time", &self.time)?;
        fields.end()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConnectLocation {
    pub id: String,
    pub name: String,
}

/// A device kept at a hosted location the server moved away from, and the
/// host it answers at again once the server moves back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConnectKept {
    pub location: String,
    pub host: String,
}

impl ConnectStatus {
    fn stopped(&mut self) {
        self.state = ConnectState::Off;
        self.label_pending = false;
    }

    fn tunnel_online(&mut self, transport: TunnelTransport, http3: Http3State) {
        self.state = ConnectState::Online;
        self.tunnel_error = None;
        self.tunnel_transport = Some(transport);
        self.http3 = Some(http3);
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
    /// Where the relay takes QUIC tunnels, in place of its host at the relay
    /// URL's port.
    pub relay_udp_address: Option<SocketAddr>,
    /// Dials only the WebSocket tunnel, as with an HTTP proxy.
    #[cfg(debug_assertions)]
    pub tcp_only: bool,
    /// The first wait before QUIC is tried again, and how long a QUIC tunnel
    /// must stay up to count as working, in place of a half minute.
    #[cfg(debug_assertions)]
    pub quic_retry_first: Option<Duration>,
    /// The NAT the direct endpoint's socket sits behind.
    #[cfg(debug_assertions)]
    pub direct_nat: Option<Nat>,
    /// The Certificate Transparency search the device watches its names in,
    /// or `None` to watch none.
    pub transparency: Option<Url>,
}

impl RelayNetwork {
    /// The system's, or in a debug build, what [`CA_FILE_VAR`] and
    /// [`RELAY_ADDRESS_VAR`] name. A CA file that does not read trusts no
    /// relay at all. A relay of a test's own issues certificates no log
    /// holds, so with a CA file the device watches no log.
    pub fn from_env() -> Self {
        let transparency = Url::parse(CRT_SH).ok();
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
            let address = |var| env::var(var).ok().and_then(|address| address.parse().ok());
            Self {
                transparency: transparency.filter(|_| roots_pem.is_none()),
                roots_pem,
                relay_address: address(RELAY_ADDRESS_VAR),
                relay_udp_address: address(RELAY_UDP_ADDRESS_VAR),
                tcp_only: false,
                quic_retry_first: None,
                direct_nat: None,
            }
        }
        #[cfg(not(debug_assertions))]
        Self {
            transparency,
            ..Self::default()
        }
    }

    /// Whether a test forces the WebSocket tunnel.
    fn forces_websocket(&self) -> bool {
        #[cfg(debug_assertions)]
        {
            self.tcp_only
        }
        #[cfg(not(debug_assertions))]
        {
            false
        }
    }

    /// The first wait before QUIC is tried again that a test sets.
    fn quic_retry_first(&self) -> Option<Duration> {
        #[cfg(debug_assertions)]
        {
            self.quic_retry_first
        }
        #[cfg(not(debug_assertions))]
        {
            None
        }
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
    labels: Mutex<Labels>,
    /// Set while a rotation failed in a way a retry soon may fix.
    rotation_retry: AtomicBool,
    /// Wakes the maintenance loop once a rotation outside it failed so.
    rotation_wake: Notify,
}

/// The labels of a session, which change together.
struct Labels {
    /// The label this server answers at once the relay holds its hash,
    /// replaced only by a rotation the relay accepted.
    label: Label,
    /// The label hash the relay holds for the device, as far as connect knows.
    accepted: Option<LabelHash>,
    /// The pending label a rotation sent the relay, from just before it sent
    /// it until a definitive answer. Its address is admitted beside the
    /// label's meanwhile, since the relay routes it as soon as it takes its
    /// hash, even when its answer is lost.
    sent: Option<Label>,
    /// A pending label the relay took, or got with no answer that rules out
    /// taking it, so a refusal later says nothing of what it holds.
    maybe_held: Option<Label>,
}

impl Session {
    /// A session for `device`, with `next` the label a rotation that an
    /// earlier run started waits on, sent or not as far as this one knows.
    fn new(
        client: RelayClient,
        key: Arc<DeviceKey>,
        device: StoredDevice,
        label: Label,
        next: Option<Label>,
    ) -> Self {
        let rotating = next.is_some();
        let labels = Labels {
            label,
            accepted: device.label_hash.clone(),
            sent: next.clone(),
            maybe_held: next,
        };
        Self {
            client,
            key,
            device,
            labels: Mutex::new(labels),
            rotation_retry: AtomicBool::new(rotating),
            rotation_wake: Notify::new(),
        }
    }

    fn labels(&self) -> MutexGuard<'_, Labels> {
        self.labels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn label(&self) -> Label {
        self.labels().label.clone()
    }

    fn accepted(&self) -> Option<LabelHash> {
        self.labels().accepted.clone()
    }

    /// Records the label hash the relay holds, and answers whether it changed.
    fn accept(&self, label_hash: Option<LabelHash>) -> bool {
        let mut labels = self.labels();
        let changed = labels.accepted != label_hash;
        labels.accepted = label_hash;
        changed
    }

    /// Admits the address of `sent` beside the label's, or stops admitting
    /// one.
    fn admit(&self, sent: Option<Label>) {
        self.labels().sent = sent;
    }

    /// Notes the pending label the relay may hold, or that it surely holds
    /// none.
    fn may_hold(&self, next: Option<&Label>) {
        self.labels().maybe_held = next.cloned();
    }

    fn maybe_holds(&self, next: &Label) -> bool {
        self.labels().maybe_held.as_ref() == Some(next)
    }

    /// Whether it is unclear if the relay holds a pending label.
    fn unsure(&self) -> bool {
        self.labels().maybe_held.is_some()
    }

    /// Answers at `label` from now on, whose hash the relay accepted.
    fn rotate(&self, label: Label) {
        let mut labels = self.labels();
        labels.accepted = Some(label.hash());
        labels.label = label;
        labels.sent = None;
        labels.maybe_held = None;
    }

    /// `<label>.<device host>`, the only address the relay passes on, once
    /// the relay holds the label's hash. Nothing publishes another address.
    fn address(&self) -> Option<String> {
        let labels = self.labels();
        (labels.accepted == Some(labels.label.hash()))
            .then(|| labels.label.address(&self.device.host))
    }

    /// The address of the label a rotation sent and has no definitive
    /// answer for, if any.
    fn sent_address(&self) -> Option<String> {
        self.labels()
            .sent
            .as_ref()
            .map(|sent| sent.address(&self.device.host))
    }

    /// [`Session::address`] as the URL linked nodes dial.
    fn link_address(&self) -> Option<Url> {
        self.address()
            .and_then(|address| Url::parse(&format!("{HTTPS_SCHEME}{address}")).ok())
    }

    /// Records whether the last rotation attempt failed in a way a retry
    /// soon may fix.
    fn retry_rotation(&self, soon: bool) {
        self.rotation_retry.store(soon, Ordering::Relaxed);
    }

    fn retries_rotation(&self) -> bool {
        self.rotation_retry.load(Ordering::Relaxed)
    }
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
    running: Mutex<Option<Arc<RunningConnect>>>,
    /// The running connect's session once the relay registered the device.
    session: Mutex<Option<Arc<Session>>>,
    /// Held by enabling, disabling, and forgetting, one at a time.
    control: Arc<AsyncMutex<()>>,
    /// Held by the one change a request runs in a task of its own.
    detached: Arc<AsyncMutex<()>>,
    writes: Arc<Mutex<()>>,
    retirement_wake: Notify,
    sign_ins: SignInLimits,
    /// Where clients reach the direct endpoint while it serves.
    direct: watch::Sender<Vec<DirectCandidate>>,
    /// Why the direct endpoint names no address of a public kind.
    direct_missing: watch::Sender<Vec<DirectMissing>>,
    /// What punches from the direct endpoint's socket, which linked nodes
    /// and signed-in devices ask for.
    punches: Arc<Punches>,
    punch_rounds: PunchRounds,
    /// Where the relay saw each device's gather requests arrive from lately.
    punch_gathers: Gathered<DeviceId>,
}

/// What a hosted location keeps of a device the server moved away from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Absent,
    /// The relay still knows the device, so the server moves back to it.
    Known,
    /// The relay no longer serves the device, so the server retires it.
    Stale,
}

struct RunningConnect {
    stop: CancellationToken,
    finished: Shared<BoxFuture<'static, ()>>,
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
            device_host: None,
            certificate_valid_until: None,
            tunnel_error: None,
            certificate_error: None,
            suspended: None,
            client_networks_capped_until: None,
            label_pending: false,
            rotation_pending: None,
            rotation_refused: None,
            transparency: TransparencyStatus::default(),
            tunnel_transport: None,
            http3: None,
            direct: config.as_ref().is_some_and(|config| config.direct),
            direct_candidates: Vec::new(),
            direct_missing: Vec::new(),
            peers: None,
            kept: Vec::new(),
        };
        if let Some(config) = &config {
            status.kept = kept_devices(&store, &locations);
            if let Err(error) = certificate::record_keys(&store, now()) {
                tracing::warn!(%error, "could not add the kept TLS keys to the key history");
            }
            status.suspended = store.suspension();
            let mut host = None;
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
                        status.rotation_pending = store
                            .settle_rotation(device.label_hash.as_ref())?
                            .map(|_| ROTATION_WAITING.to_owned());
                        status.rotation_refused = store.rotation_refusal()?;
                        let label = store.saved_label()?;
                        let accepted = label
                            .as_ref()
                            .filter(|label| device.label_hash.as_ref() == Some(&label.hash()));
                        status.label_pending = label.is_some() && accepted.is_none();
                        status.host = accepted.map(|label| label.address(&device.host));
                        status.transparency = transparency::kept_status(&store, &device.host);
                        status.device_host = Some(device.host.clone());
                        status.device_id = Some(device.id);
                        status.device_location = device.location;
                        host = Some(device.host);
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
                .and_then(|kept| match (kept, &host) {
                    (Some(kept), Some(host))
                        if status.suspended.is_none()
                            && now() < kept.not_after
                            && certificate::names_only_the_wildcard(&kept, host) =>
                    {
                        certificates.install(&kept)
                    }
                    _ => Ok(()),
                });
            if let Err(error) = kept {
                tracing::warn!(%error, "connect starts without its kept state");
                status.certificate_error = Some(error.to_string());
            }
            status.certificate_valid_until = certificates.valid_until().map(milliseconds);
        }
        let direct = links.as_ref().map_or_else(
            || watch::Sender::new(Vec::new()),
            |links| links.direct_candidates().clone(),
        );
        let punches = links
            .as_ref()
            .map_or_else(Arc::default, |links| Arc::clone(links.punches()));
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
            session: Mutex::default(),
            control: Arc::new(AsyncMutex::new(())),
            detached: Arc::new(AsyncMutex::new(())),
            writes: Arc::default(),
            retirement_wake: Notify::new(),
            sign_ins: SignInLimits::new(Instant::now()),
            direct,
            direct_missing: watch::Sender::new(Vec::new()),
            punches,
            punch_rounds: PunchRounds::default(),
            punch_gathers: Gathered::default(),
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
        let mut status = self.status.borrow().clone();
        status.client_networks_capped_until = status
            .client_networks_capped_until
            .filter(|until| *until > milliseconds(now()));
        if !status.is_active() {
            status.rotation_pending = None;
        }
        if status.state == ConnectState::Online {
            status.direct_candidates = self.direct.borrow().clone();
            status.direct_missing = if !status.direct {
                Vec::new()
            } else if status.tunnel_transport == Some(TunnelTransport::WebSocket) {
                vec![DirectMissing::TunnelNotQuic]
            } else {
                self.direct_missing.borrow().clone()
            };
        } else {
            status.tunnel_transport = None;
            status.http3 = None;
        }
        status
    }

    /// Whether a Host field names the host browsers reach this server under
    /// while connect is on, or the one a rotation waits for, with no port or
    /// the HTTPS one.
    pub(crate) fn admits_host(&self, field: &str) -> bool {
        let name = match field.rsplit_once(':') {
            Some((name, port)) if port.parse() == Ok(HTTPS_PORT) => name,
            Some(_) => return false,
            None => field,
        };
        let names = |host: &str| host.eq_ignore_ascii_case(name);
        let (active, published) = {
            let status = self.status.borrow();
            (
                status.is_active(),
                status.host.as_deref().is_some_and(names),
            )
        };
        active
            && (published
                || self
                    .session()
                    .as_ref()
                    .and_then(|session| session.sent_address())
                    .is_some_and(|next| names(&next)))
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

    #[cfg(test)]
    pub(crate) async fn enable_at(
        self: &Arc<Self>,
        location: Option<LocationChoice>,
        expected_device_id: Option<String>,
    ) -> Result<ConnectStatus, ConnectRefusal> {
        let answer_by = time::Instant::now() + ENABLE_WAIT;
        self.start_at(location, expected_device_id).await?;
        self.settled(answer_by).await
    }

    /// Saves connect as on at `location` and starts it, stopping it first
    /// when the device moves.
    pub(crate) async fn start_at(
        self: &Arc<Self>,
        location: Option<LocationChoice>,
        expected_device_id: Option<String>,
    ) -> Result<(), ConnectRefusal> {
        let control = Arc::clone(&self.control).lock_owned().await;
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        if let Some(suspension) = self.status().suspended.or_else(|| self.store.suspension()) {
            self.status
                .send_modify(|status| status.suspended = Some(suspension.clone()));
            return Err(ConnectRefusal::Suspended(suspension));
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
        if let Some(suspension) = self.status().suspended {
            return Err(ConnectRefusal::Suspended(suspension));
        }
        let control = self.persist_enabled(control, true).await?;
        if let Some(suspension) = self.status().suspended {
            self.persist_enabled(control, false).await?;
            return Err(ConnectRefusal::Suspended(suspension));
        }
        self.start();
        drop(control);
        Ok(())
    }

    /// Connect's status once its tunnel is online, failed, or `answer_by`
    /// passed.
    pub(crate) async fn settled(
        &self,
        answer_by: time::Instant,
    ) -> Result<ConnectStatus, ConnectRefusal> {
        let mut status = self.status.subscribe();
        let settled = status.wait_for(|status| {
            status.state == ConnectState::Online
                || status.tunnel_error.is_some()
                || status.suspended.is_some()
        });
        if time::timeout_at(answer_by, settled).await.is_err() {
            tracing::debug!(wait = ?ENABLE_WAIT, "connect is not online yet");
        }
        let status = self.status();
        if let Some(suspension) = status.suspended {
            return Err(ConnectRefusal::Suspended(suspension));
        }
        Ok(status)
    }

    /// Closes the tunnel and withdraws the connect address, keeping the
    /// registration and the certificate.
    pub(crate) async fn disable(&self) -> Result<ConnectStatus, ConnectRefusal> {
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        let control = self.stopped_under_control().await;
        let locations = self.locations.clone();
        let (control, kept) = self
            .store_work(control, move |store| Ok(kept_devices(&store, &locations)))
            .await?;
        self.status.send_modify(|status| status.kept = kept);
        let _control = self.persist_enabled(control, false).await?;
        Ok(self.status())
    }

    /// Retires the device durably, then clears its active slot.
    pub(crate) async fn forget(&self) -> Result<ConnectStatus, ConnectRefusal> {
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        let control = self.stopped_under_control().await;
        let control = self.persist_enabled(control, false).await?;
        let (_control, retired) = self
            .store_work(control, |store| {
                let now = now();
                Ok(store.retire_kept(now)? | store.retire(now)?)
            })
            .await?;
        self.retirement_wake.notify_one();
        self.certificates.clear();
        let choice = self.choice.lock().unwrap_or_else(PoisonError::into_inner);
        self.status.send_modify(|status| {
            status.kept.clear();
            status.host = None;
            status.device_host = None;
            status.label_pending = false;
            status.relay = None;
            status.device_id = None;
            status.device_location = None;
            status.move_required = false;
            status.location = choice_status(&choice, &self.locations);
            status.certificate_valid_until = None;
            status.tunnel_error = None;
            status.certificate_error = None;
            status.suspended = None;
            status.client_networks_capped_until = None;
            status.rotation_pending = None;
            status.rotation_refused = None;
            status.transparency = TransparencyStatus::default();
        });
        let mut status = self.status();
        status.retirement_queued = retired;
        Ok(status)
    }

    /// Gives the device a new secret label, kept pending beside the current
    /// one until the relay holds its hash, then made the label, with its
    /// address published and handed to linked nodes. The current address
    /// keeps working until then, through a relay at its daily limit of label
    /// changes as well, and a later device poll sends the pending label again.
    pub(crate) async fn rotate(&self) -> Result<ConnectStatus, ConnectRefusal> {
        if self.config.is_none() {
            return Err(ConnectRefusal::Unavailable);
        }
        let control = time::timeout(ROTATE_CONTROL_WAIT, Arc::clone(&self.control).lock_owned())
            .await
            .map_err(|_| ConnectRefusal::Busy)?;
        let session = self.rotatable()?;
        let device_id = session.device.id.clone();
        let (control, made) = self
            .store_work(control, move |store| {
                if store.device()?.is_none_or(|kept| kept.id != device_id) {
                    return Ok(None);
                }
                let retired = store.retire_kept(now())?;
                let made = store.saved_next_label()?.is_none();
                store.next_label()?;
                store.save_rotation_refusal(None)?;
                Ok(Some((made, retired)))
            })
            .await?;
        let Some((made, retired)) = made else {
            return Err(ConnectRefusal::Off);
        };
        if retired {
            self.retirement_wake.notify_one();
        }
        self.status.send_modify(|status| status.kept.clear());
        let pending = self.while_current(&session, || {
            self.status.send_modify(|status| {
                status
                    .rotation_pending
                    .get_or_insert_with(|| ROTATION_WAITING.to_owned());
                status.rotation_refused = None;
            });
        });
        if !pending {
            if made {
                self.store_work(control, |store| store.drop_next_label())
                    .await?;
            }
            return Err(ConnectRefusal::Off);
        }
        match self.advance_rotation(control, &session).await {
            Ok(()) => Ok(self.status()),
            Err(error) if error.is_suspension() => {
                let stop = self.running().as_ref().map(|running| running.stop.clone());
                if let Some(stop) = stop {
                    self.suspend(error, &stop).await;
                }
                Err(ConnectRefusal::Suspended(
                    self.status().suspended.unwrap_or_else(Suspension::unknown),
                ))
            }
            Err(error) => {
                if session.retries_rotation() {
                    session.rotation_wake.notify_one();
                }
                Err(error.into())
            }
        }
    }

    /// The running session, which has an address a rotation replaces, or
    /// why there is none.
    fn rotatable(&self) -> Result<Arc<Session>, ConnectRefusal> {
        if let Some(suspension) = self.status().suspended {
            return Err(ConnectRefusal::Suspended(suspension));
        }
        if !self
            .running()
            .as_ref()
            .is_some_and(|running| !running.stop.is_cancelled())
        {
            return Err(ConnectRefusal::Off);
        }
        self.session()
            .clone()
            .filter(|session| session.address().is_some())
            .ok_or(ConnectRefusal::NoAddress)
    }

    /// Runs `work` while `session` is the running one and nothing stopped it,
    /// and answers whether it ran. A stop that withdraws the address waits
    /// for `work` to end, so `work` never publishes after it.
    fn while_current(&self, session: &Session, work: impl FnOnce()) -> bool {
        let running = self.running();
        let current = running
            .as_ref()
            .is_some_and(|running| !running.stop.is_cancelled())
            && self
                .session()
                .as_deref()
                .is_some_and(|live| ptr::eq(live, session));
        if current {
            work();
        }
        current
    }

    /// Advances the pending rotation, keeping its failure in the status, and
    /// retrying soon while the rotation waits and the relay may hold its
    /// label. Only a rotation's first failure is a warning.
    async fn advance_rotation(
        &self,
        control: OwnedMutexGuard<()>,
        session: &Session,
    ) -> Result<(), ConnectFailure> {
        let advanced = self.send_rotation(control, session).await;
        let mut still_pending = false;
        if let Err(error) = &advanced
            && !error.is_suspension()
        {
            let mut first = false;
            self.status.send_if_modified(|status| {
                still_pending = status.rotation_pending.is_some();
                first = matches!(
                    status.rotation_pending.as_deref(),
                    None | Some(ROTATION_WAITING | ROTATION_LIMIT)
                );
                if still_pending {
                    status.rotation_pending = Some(error.to_string());
                }
                still_pending
            });
            if first {
                tracing::warn!(%error, "could not send the rotated connect label to the relay");
            } else {
                tracing::debug!(%error, "still could not send the rotated connect label to the relay");
            }
        }
        session.retry_rotation(still_pending && session.unsure());
        advanced
    }

    /// Sends the pending label's hash, and once the relay holds it, makes the
    /// pending label the label and publishes its address while the session
    /// still runs. A relay at its daily limit keeps the current label, which
    /// then keeps working, and the pending one for a later attempt. Its answer
    /// settles no earlier attempt still on its way, so a pending address that
    /// an earlier attempt may have left at the relay stays admitted. A relay
    /// that refuses the label for good ends the rotation, unless an earlier
    /// attempt may have left the relay holding it, a taken label that this
    /// server then failed to save included.
    async fn send_rotation(
        &self,
        control: OwnedMutexGuard<()>,
        session: &Session,
    ) -> Result<(), ConnectFailure> {
        let (control, (next, kept)) = self
            .store_work(control, |store| {
                Ok((store.saved_next_label()?, store.device()?))
            })
            .await?;
        let (Some(next), Some(mut kept)) = (next, kept.filter(|kept| kept.id == session.device.id))
        else {
            session.admit(None);
            self.status
                .send_modify(|status| status.rotation_pending = None);
            return Ok(());
        };
        let next_hash = next.hash();
        if kept.label_hash.as_ref() != Some(&next_hash) {
            session.admit(Some(next.clone()));
            match session.client.set_label(&next_hash).await {
                Ok(()) => {
                    session.may_hold(Some(&next));
                    kept.label_hash = Some(next_hash);
                }
                Err(ConnectError::Api {
                    code: ErrorCode::LabelChangeLimit,
                    ..
                }) => {
                    if !session.maybe_holds(&next) {
                        session.admit(None);
                    }
                    tracing::debug!(name = %kept.name, "the relay takes no connect label change today; the rotation waits");
                    self.status.send_modify(|status| {
                        status.rotation_pending = Some(ROTATION_LIMIT.to_owned());
                    });
                    return Ok(());
                }
                Err(error) => {
                    let error = ConnectFailure::from(error);
                    if !error.left_untouched() {
                        session.may_hold(Some(&next));
                    }
                    if error.refuses_label() && !session.maybe_holds(&next) {
                        session.admit(None);
                        let refused = format!("{ROTATION_REFUSED}{error}. {ROTATE_AGAIN}");
                        let saved = refused.clone();
                        self.store_work(control, move |store| {
                            store.drop_next_label()?;
                            store.save_rotation_refusal(Some(&saved))
                        })
                        .await?;
                        self.status.send_modify(|status| {
                            status.rotation_pending = None;
                            status.rotation_refused = Some(refused);
                        });
                    }
                    return Err(error);
                }
            }
        }
        let finished = next.clone();
        let (_control, ()) = self
            .store_work(control, move |store| {
                store.save_device(&kept)?;
                store.finish_rotation(&finished)
            })
            .await?;
        session.rotate(next);
        let published = self.while_current(session, || {
            self.status
                .send_modify(|status| self.show_address(session, status));
        });
        self.status
            .send_modify(|status| status.rotation_pending = None);
        tracing::info!(name = %session.device.name, published, "connect rotated this device's address");
        Ok(())
    }

    async fn store_work<T: Send + 'static>(
        &self,
        control: OwnedMutexGuard<()>,
        work: impl FnOnce(Store) -> Result<T, ConnectFailure> + Send + 'static,
    ) -> Result<(OwnedMutexGuard<()>, T), ConnectFailure> {
        let store = self.store.clone();
        let writes = Arc::clone(&self.writes);
        spawn_blocking(move || {
            let _writes = writes.lock().unwrap_or_else(PoisonError::into_inner);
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
        if self.status().suspended.is_some() {
            return;
        }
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
            status.label_pending = false;
        });
        let choice = self
            .choice
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let task = serving
            .runtime
            .spawn(Arc::clone(self).run(choice, stop.clone()));
        let finished = async move {
            if let Err(error) = task.await {
                tracing::error!(%error, "connect ended uncleanly");
            }
        }
        .boxed()
        .shared();
        *running = Some(Arc::new(RunningConnect { stop, finished }));
    }

    /// Takes control and stops connect under it, so a change asked for
    /// later waits for this one. The running connect is told to stop, and
    /// connect reads as off, before control is waited for, so the running
    /// connect lets go of control at once rather than after a relay call it
    /// makes holding it, and a rotation that holds it publishes nothing.
    async fn stopped_under_control(&self) -> OwnedMutexGuard<()> {
        if let Some(running) = self.running().as_ref() {
            running.stop.cancel();
            self.status.send_modify(ConnectStatus::stopped);
        }
        let control = Arc::clone(&self.control).lock_owned().await;
        self.stop().await;
        control
    }

    async fn stop(&self) {
        let running = self.running().clone();
        if let Some(active) = &running {
            active.stop.cancel();
            active.finished.clone().await;
        }
        let mut current = self.running();
        if current.as_ref().is_some_and(|current| {
            running
                .as_ref()
                .is_none_or(|active| !Arc::ptr_eq(active, current))
        }) {
            return;
        }
        *current = None;
        if let Some(links) = &self.links
            && let Err(error) = links.set_connect_address(None)
        {
            tracing::warn!(%error, "the connect address stays in the link address list");
        }
        self.status.send_modify(ConnectStatus::stopped);
    }

    async fn run(self: Arc<Self>, choice: RelayChoice, stop: CancellationToken) {
        let Some(session) = self
            .register_with_retry(&stop, || self.register(&choice))
            .await
        else {
            return;
        };
        let session = Arc::new(session);
        *self.session() = Some(Arc::clone(&session));
        let result = tokio::try_join!(
            self.maintain_certificate(&session, &stop),
            tunnel::run(&self, &session, &stop),
            transparency::run(&self, &session, &stop),
        );
        self.session().take();
        if let Err(error) = result {
            self.suspend(error, &stop).await;
        }
    }

    async fn register_with_retry<F: Future<Output = Result<Session, ConnectFailure>>>(
        &self,
        stop: &CancellationToken,
        mut register: impl FnMut() -> F,
    ) -> Option<Session> {
        let mut retry = Backoff::new(TUNNEL_RETRY_FIRST, TUNNEL_RETRY_LAST);
        let mut refusal_retry = Backoff::new(REGISTRATION_RETRY_FIRST, REGISTRATION_RETRY_LAST);
        loop {
            let registered = tokio::select! {
                () = stop.cancelled() => return None,
                registered = register() => registered,
            };
            let wait = match registered {
                Ok(session) => return Some(session),
                Err(error) if error.is_suspension() => {
                    self.suspend(error, stop).await;
                    return None;
                }
                Err(error) => {
                    self.failed(&error);
                    if error.registration_refused() {
                        refusal_retry.next()
                    } else {
                        retry.next()
                    }
                }
            };
            if stopped(wait, stop).await {
                return None;
            }
        }
    }

    async fn suspend(&self, error: ConnectFailure, stop: &CancellationToken) {
        let from_store = matches!(error, ConnectFailure::Suspended);
        let suspension = match error {
            ConnectFailure::Relay(ConnectError::Suspended {
                reason, contact, ..
            }) => Suspension {
                reason,
                contact,
                message: String::new(),
                time: milliseconds(now()),
            },
            ConnectFailure::Suspended => {
                self.store.suspension().unwrap_or_else(Suspension::unknown)
            }
            error => {
                self.failed(&error);
                return;
            }
        };
        stop.cancel();
        let generation = self.store.generation();
        self.status.send_modify(|status| {
            status.state = ConnectState::Off;
            status.suspended = Some(suspension.clone());
            status.certificate_valid_until = None;
            status.client_networks_capped_until = None;
            status.tunnel_error = None;
            status.certificate_error = None;
        });
        self.certificates.clear();
        if let Some(links) = &self.links
            && let Err(error) = links.set_connect_address(None)
        {
            tracing::warn!(%error, "could not withdraw the suspended connect address");
        }
        let store = self.store.clone();
        let path = self.config_path.clone();
        let writes = Arc::clone(&self.writes);
        let saved_suspension = suspension.clone();
        let saved = spawn_blocking(move || -> Result<bool, ConnectFailure> {
            let _writes = writes.lock().unwrap_or_else(PoisonError::into_inner);
            let generation = generation?;
            if !store.is_generation_active(generation.as_deref())? {
                return Ok(false);
            }
            if generation.is_none() && store.suspension().is_none() {
                return Ok(false);
            }
            let saved = if from_store {
                Ok(())
            } else {
                store.save_suspension(&saved_suspension)
            };
            let disabled = path
                .ok_or(ConnectFailure::NoConfigPath)
                .and_then(|path| set_connect_enabled(&path, false).map_err(ConnectFailure::from));
            saved.and(disabled).map(|()| true)
        })
        .await;
        match saved
            .map_err(ConnectFailure::from)
            .and_then(|result| result)
        {
            Ok(false) => self.status.send_modify(|status| {
                if status.suspended.as_ref() == Some(&suspension) {
                    status.suspended = None;
                }
            }),
            Err(error) => {
                tracing::error!(%error, "could not persist the connect suspension");
                self.status
                    .send_modify(|status| status.tunnel_error = Some(error.to_string()));
            }
            Ok(true) => {}
        }
    }

    async fn poll_device(&self, session: &Session) -> Result<(), ConnectFailure> {
        match session.client.device().await {
            Ok(device) => {
                match self.resend_label(session, device.label_set).await {
                    Err(error) if error.is_suspension() => return Err(error),
                    Err(error) => {
                        tracing::warn!(%error, "could not send the connect label to the relay");
                    }
                    Ok(()) => {}
                }
                self.status.send_modify(|status| {
                    status.client_networks_capped_until = device
                        .client_networks_capped_until
                        .filter(|until| *until > now())
                        .map(milliseconds);
                });
            }
            Err(error @ ConnectError::Suspended { .. }) => return Err(error.into()),
            Err(error) => tracing::warn!(%error, "could not read connect device status"),
        }
        if self.status.borrow().rotation_pending.is_some() {
            let control = Arc::clone(&self.control).lock_owned().await;
            if let Err(error) = self.advance_rotation(control, session).await
                && error.is_suspension()
            {
                return Err(error);
            }
        }
        Ok(())
    }

    /// Sends the session's label again when the relay holds none, or holds
    /// another, which a relay at its daily limit of label changes leaves in
    /// place. A relay that holds none no longer routes the address, so it is
    /// withdrawn and forgotten first. Once the relay takes the label, the
    /// address is published.
    async fn resend_label(
        &self,
        session: &Session,
        relay_has_label: bool,
    ) -> Result<(), ConnectFailure> {
        if relay_has_label && session.accepted() == Some(session.label().hash()) {
            return Ok(());
        }
        let control = Arc::clone(&self.control).lock_owned().await;
        let label_hash = session.label().hash();
        let (mut control, kept) = self.store_work(control, |store| store.device()).await?;
        let Some(mut kept) = kept.filter(|kept| kept.id == session.device.id) else {
            return Ok(());
        };
        if !relay_has_label {
            kept.label_hash = None;
            let saved = kept.clone();
            (control, ()) = self
                .store_work(control, move |store| store.save_device(&saved))
                .await?;
            if session.accept(None) {
                self.publish_address(session);
            }
        }
        let (_control, kept) = self
            .send_label(control, &session.client, kept, &label_hash)
            .await?;
        if session.accept(kept.label_hash) {
            self.publish_address(session);
        }
        Ok(())
    }

    /// Shows the session's address in the status and hands it to linked
    /// nodes, or withdraws it while the relay has not accepted its label,
    /// unless connect is stopping.
    fn publish_address(&self, session: &Session) {
        self.publish_running(|status| self.show_address(session, status));
    }

    fn show_address(&self, session: &Session, status: &mut ConnectStatus) {
        let address = session.address();
        status.label_pending = address.is_none();
        status.host = address;
        if let Some(links) = &self.links
            && let Err(error) = links.set_connect_address(session.link_address())
        {
            tracing::warn!(%error, "the link address list missed a connect address change");
        }
    }

    /// Shows the tunnel online over `transport` and hands the session's
    /// address to linked nodes, unless connect is stopping, and answers
    /// whether it did.
    fn came_online(
        &self,
        session: &Session,
        transport: TunnelTransport,
        http3: Http3State,
    ) -> bool {
        self.publish_running(|status| {
            status.tunnel_online(transport, http3);
            if let Some(links) = &self.links
                && let Err(error) = links.set_connect_address(session.link_address())
            {
                tracing::warn!(%error, "the link address list has no connect address");
            }
        })
    }

    /// Changes the status, and what linked nodes are told with it, unless
    /// the running connect was told to stop, and answers whether it did. A
    /// stop is told under the same lock, so nothing the stopping run
    /// publishes lands after connect reads as off.
    fn publish_running(&self, publish: impl FnOnce(&mut ConnectStatus)) -> bool {
        let running = self.running();
        if running
            .as_ref()
            .is_some_and(|running| running.stop.is_cancelled())
        {
            return false;
        }
        self.status.send_modify(publish);
        true
    }

    /// Sends `label_hash` when `device` holds another, and keeps the device
    /// with the hash the relay took. A relay at its daily limit of label
    /// changes keeps routing the label it holds, and a later device poll
    /// tries again.
    async fn send_label(
        &self,
        control: OwnedMutexGuard<()>,
        client: &RelayClient,
        mut device: StoredDevice,
        label_hash: &LabelHash,
    ) -> Result<(OwnedMutexGuard<()>, StoredDevice), ConnectFailure> {
        if device.label_hash.as_ref() == Some(label_hash) {
            return Ok((control, device));
        }
        match client.set_label(label_hash).await {
            Ok(()) => {}
            Err(ConnectError::Api {
                code: ErrorCode::LabelChangeLimit,
                ..
            }) => {
                let status = self.status.borrow();
                if status.label_pending || status.rotation_pending.is_some() {
                    tracing::debug!(name = %device.name, "the relay still takes no connect label change");
                } else {
                    tracing::warn!(name = %device.name,
                        "the relay takes no more connect label changes today; the new address waits");
                }
                return Ok((control, device));
            }
            Err(error) => return Err(error.into()),
        }
        device.label_hash = Some(label_hash.clone());
        let saved = device.clone();
        let (control, ()) = self
            .store_work(control, move |store| store.save_device(&saved))
            .await?;
        tracing::info!(name = %device.name, "connect moved this device to a secret address");
        Ok((control, device))
    }

    /// The device the relay registered, registering it first when none is
    /// kept for this choice, and its self-signed certificate presented.
    async fn register(&self, choice: &RelayChoice) -> Result<Session, ConnectFailure> {
        let control = Arc::clone(&self.control).lock_owned().await;
        let locations = self.locations.clone();
        let (mut control, (mut kept, previous)) = self
            .store_work(control, move |store| {
                if store.suspension().is_some() {
                    return Err(ConnectFailure::Suspended);
                }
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
        let moving = previous.is_some() && !fits;
        if moving && !matches!(choice, RelayChoice::Hosted(LocationChoice::Auto)) {
            let client = self.http_client(&destination.relay, true).await?;
            probe(destination.relay.as_str(), &client).await?;
        }
        let mut slot = Slot::Absent;
        if let Some(location) = &destination.location
            && !fits
        {
            (control, slot) = self
                .check_kept(control, location, &http, &destination.relay)
                .await?;
        }
        if let Some(previous) = &previous
            && moving
        {
            let parked = kept
                .as_ref()
                .filter(|_| matches!(choice, RelayChoice::Hosted(_)))
                .and_then(|device| device.location.clone())
                .filter(|location| self.locations.iter().any(|known| known.id == location));
            tracing::warn!(relay = %previous.relay, location = ?previous.location,
                destination = %destination.relay, kept = parked.is_some(),
                "moving connect leaves its previous address");
            (control, ()) = self
                .store_work(control, move |store| match parked {
                    Some(location) => store.park(&location, now()),
                    None => store.retire(now()).map(drop),
                })
                .await?;
            self.retirement_wake.notify_one();
            self.certificates.clear();
            self.status.send_modify(|status| {
                status.host = None;
                status.device_host = None;
                status.label_pending = false;
                status.relay = None;
                status.device_id = None;
                status.device_location = None;
                status.move_required = false;
                status.location = choice_status(choice, &self.locations);
                status.certificate_valid_until = None;
                status.rotation_pending = None;
                status.rotation_refused = None;
                status.transparency = TransparencyStatus::default();
            });
            kept = None;
        }
        if moving || slot != Slot::Absent {
            let location = destination.location.clone();
            let locations = self.locations.clone();
            let (next_control, (restored, kept_now)) = self
                .store_work(control, move |store| {
                    let restored = match (slot, location) {
                        (Slot::Known, Some(location)) => {
                            store.restore(&location, now())?;
                            let refusal = store.rotation_refusal()?;
                            store.device()?.map(|device| {
                                let transparency = transparency::kept_status(&store, &device.host);
                                (refusal, transparency, device)
                            })
                        }
                        (Slot::Stale, Some(location)) => {
                            store.kept(&location).discard(now())?;
                            None
                        }
                        _ => None,
                    };
                    Ok((restored, kept_devices(&store, &locations)))
                })
                .await?;
            control = next_control;
            self.retirement_wake.notify_one();
            self.status.send_modify(|status| {
                status.kept = kept_now;
                if let Some((refusal, transparency, _)) = &restored {
                    status.rotation_refused.clone_from(refusal);
                    status.transparency = transparency.clone();
                }
            });
            if let Some((_, _, device)) = restored {
                tracing::info!(host = %device.host, relay = %device.relay,
                    "connect moved back to the device it kept at this location");
                kept = Some(device);
            }
        }
        let accepted = kept.as_ref().and_then(|device| device.label_hash.clone());
        let (next_control, (key, next, label)) = self
            .store_work(control, move |store| {
                let key = store.device_key()?;
                let next = store.settle_rotation(accepted.as_ref())?;
                Ok((key, next, store.label()?))
            })
            .await?;
        control = next_control;
        let key = Arc::new(key);
        let client = RelayClient::new(http, destination.relay.clone(), Arc::clone(&key));
        let label_hash = label.hash();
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
                // A new key solves proof of work first, for seconds or
                // minutes, so control is let go meanwhile: whatever changes
                // the pending registration stops this run before it does.
                drop(control);
                let registered = client.register(&label_hash).await;
                control = Arc::clone(&self.control).lock_owned().await;
                let registered = match registered {
                    Ok(device) => device,
                    Err(error) => {
                        let refused = match &error {
                            ConnectError::Api {
                                code: ErrorCode::LabelChangeLimit,
                                ..
                            } => false,
                            ConnectError::Api {
                                status: 400..500, ..
                            }
                            | ConnectError::Api {
                                code: ErrorCode::RegistrationClosed,
                                ..
                            } => true,
                            _ => false,
                        };
                        if refused && !previously_sent {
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
                    label_hash: registered.label_set.then(|| label_hash.clone()),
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
        let (control, device) = self
            .send_label(control, &client, device, &label_hash)
            .await?;
        let host = device.host.clone();
        let (_control, made) = self
            .store_work(control, move |store| {
                store.save_registration(None)?;
                certificate::self_signed(&store, &host)
            })
            .await?;
        self.certificates.install_self_signed(&made)?;
        let rotating = next.is_some();
        let session = Session::new(client, key, device, label, next);
        let address = session.address();
        let device = &session.device;
        self.publish_running(|status| {
            status.label_pending = address.is_none();
            status.host = address;
            status.rotation_pending = rotating.then(|| {
                status
                    .rotation_pending
                    .take()
                    .unwrap_or_else(|| ROTATION_WAITING.to_owned())
            });
            status.device_host = Some(device.host.clone());
            status.device_id = Some(device.id.clone());
            status.device_location = device.location.clone();
            status.move_required = false;
            status.relay = Some(device.relay.to_string());
            status.location = location_status(device, &self.locations);
            status.state = ConnectState::Connecting;
            status.tunnel_error = None;
        });
        Ok(session)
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

    /// Whether `relay` still knows the device kept at `location`. A device
    /// it revoked, suspended, or forgot after a long time without contact is
    /// stale, so the server registers afresh rather than end up suspended.
    async fn check_kept(
        &self,
        control: OwnedMutexGuard<()>,
        location: &str,
        http: &HttpClient,
        relay: &Url,
    ) -> Result<(OwnedMutexGuard<()>, Slot), ConnectFailure> {
        let location = location.to_owned();
        let zone = self
            .config
            .as_ref()
            .map_or(DEFAULT_DEVICE_ZONE, |config| &config.device_zone)
            .to_owned();
        let (control, kept) = self
            .store_work(control, move |store| {
                let slot = store.kept(&location);
                match slot.finish_retirement() {
                    Err(ConnectFailure::Corrupt(_)) => {}
                    finished => finished?,
                }
                let Some(device) = slot.device()? else {
                    return Ok(None);
                };
                let key = match slot.saved_device_key() {
                    Err(ConnectFailure::Corrupt(_)) => None,
                    saved => saved?,
                }
                .filter(|_| validate_device(&device, &zone).is_ok());
                Ok(Some((device, key)))
            })
            .await?;
        let Some((device, key)) = kept else {
            return Ok((control, Slot::Absent));
        };
        let Some(key) = key else {
            return Ok((control, Slot::Stale));
        };
        let client = RelayClient::new(http.clone(), relay.clone(), Arc::new(key));
        let slot = match client.known_device().await {
            Ok(known) => {
                if known.id == device.id && known.name == device.name && known.host == device.host {
                    Slot::Known
                } else {
                    Slot::Stale
                }
            }
            Err(
                ConnectError::Api { status: GONE, .. }
                | ConnectError::Api {
                    code: ErrorCode::WorkRequired | ErrorCode::LabelRequired,
                    ..
                }
                | ConnectError::Suspended { .. },
            ) => Slot::Stale,
            Err(error) => return Err(error.into()),
        };
        Ok((control, slot))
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
                Ok(())
                | Err(ConnectError::Api { status: GONE, .. } | ConnectError::Suspended { .. }) => {
                    return Ok(());
                }
                Err(ConnectError::Api {
                    status: NOT_FOUND, ..
                }) if !retiring.sent => return Ok(()),
                Err(ConnectError::Api {
                    status: NOT_FOUND, ..
                }) => {}
                Err(error) => return Err(error.into()),
            }
            let registered = match client.known_device().await {
                Err(
                    ConnectError::Api { status: GONE, .. }
                    | ConnectError::Api {
                        code: ErrorCode::WorkRequired | ErrorCode::LabelRequired,
                        ..
                    }
                    | ConnectError::Suspended { .. },
                ) => {
                    return Ok(());
                }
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
            | Err(ConnectError::Suspended { .. })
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

    async fn maintain_certificate(
        &self,
        session: &Session,
        stop: &CancellationToken,
    ) -> Result<(), ConnectFailure> {
        let manager = CertificateManager {
            relay: &session.client,
            store: &self.store,
            certificates: &self.certificates,
            host: &session.device.host,
        };
        let mut waits = CertificateWaits::default();
        let mut rotation_retry = Backoff::new(POLL_FIRST, POLL_LAST);
        loop {
            let result = tokio::select! {
                () = stop.cancelled() => return Ok(()),
                result = async {
                    self.poll_device(session).await?;
                    manager.advance(now()).await
                } => result,
            };
            if result.as_ref().is_err_and(ConnectFailure::is_suspension) {
                return result.map(drop);
            }
            let error = result.as_ref().err().map(ToString::to_string);
            if let Err(error) = &result {
                tracing::warn!(%error, "connect certificate failed; retrying");
            }
            let mut wait = waits.after(&result, now());
            if session.retries_rotation() {
                wait = wait.min(rotation_retry.next());
            } else {
                rotation_retry.reset();
            }
            let valid_until = self.certificates.valid_until().map(milliseconds);
            self.status
                .send_if_modified(|status| status.certificate_progress(valid_until, error));
            if paused(session, wait, &mut rotation_retry, stop).await {
                return Ok(());
            }
        }
    }

    fn failed(&self, error: &ConnectFailure) {
        tracing::warn!(%error, "connect failed; retrying");
        let message = match error {
            ConnectFailure::Relay(ConnectError::Api {
                code: ErrorCode::Banned,
                message,
                ..
            }) => {
                let contact = if self.status().hosted {
                    format!(" {CONTACT_LABEL} {HOSTED_ABUSE_CONTACT} {APPEAL}.")
                } else {
                    String::new()
                };
                format!("{REGISTRATION_BANNED} {message}{contact} {REGISTRATION_RETRY}")
            }
            ConnectFailure::Relay(ConnectError::Api {
                code: ErrorCode::RegistrationClosed,
                ..
            }) => REGISTRATION_CLOSED.to_owned(),
            error => error.to_string(),
        };
        self.publish_running(|status| status.tunnel_error = Some(message));
    }

    fn running(&self) -> MutexGuard<'_, Option<Arc<RunningConnect>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn session(&self) -> MutexGuard<'_, Option<Arc<Session>>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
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

/// The devices kept at hosted locations, each with the host the relay holds
/// its label for.
fn kept_devices(store: &Store, locations: &[Location]) -> Vec<ConnectKept> {
    let read = || -> Result<Vec<ConnectKept>, ConnectFailure> {
        let mut kept = Vec::new();
        for location in store.kept_locations()? {
            if !locations.iter().any(|known| known.id == location) {
                continue;
            }
            let slot = store.kept(&location);
            let (Some(device), Some(label)) = (slot.device()?, slot.saved_label()?) else {
                continue;
            };
            kept.push(ConnectKept {
                host: label.address(&device.host),
                location,
            });
        }
        Ok(kept)
    };
    read().unwrap_or_else(|error| {
        tracing::warn!(%error, "could not read the devices kept at other locations");
        Vec::new()
    })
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

/// Waits `wait`, or less once a rotation outside the maintenance loop failed
/// in a way a retry soon may fix, and answers whether `stop` ended the wait.
async fn paused(
    session: &Session,
    wait: Duration,
    retry: &mut Backoff,
    stop: &CancellationToken,
) -> bool {
    let mut deadline = time::Instant::now() + wait;
    loop {
        tokio::select! {
            () = stop.cancelled() => return true,
            () = time::sleep_until(deadline) => return false,
            () = session.rotation_wake.notified() => {
                deadline = deadline.min(time::Instant::now() + retry.next());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::collections::HashSet;
    use std::fs;
    use std::net::TcpListener as StdTcpListener;
    use std::path::Path;
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::PoisonError;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::sync_channel;
    use std::time::Duration;

    use axum::Router;
    use caudra_config::ConnectConfig;
    use caudra_config::config_file::{CONFIG_FILE, load_global_config};
    use caudra_config::connect::{LocationChoice, RelayChoice};
    use caudra_connect::api::{
        DEFAULT_DEVICE_ZONE, Device, ErrorBody, ErrorCode, PATH_DEVICES, PATH_HEALTH,
        RegisterRequest, SuspensionReason,
    };
    use caudra_connect::label::{Label, LabelHash};
    use caudra_connect::location::{EU_LOCATION_ID, HOSTED_LOCATIONS, Location, US_LOCATION_ID};
    use caudra_connect::relay_side::accept as accept_device;
    use caudra_connect::wire::{RefuseCode, SUBPROTOCOL};
    use caudra_connect::{ConnectError, PublicKey, RelayClient};
    use futures_util::{FutureExt, poll};
    use http::StatusCode;
    use jiff::Timestamp;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::runtime::{Builder, Handle};
    use tokio::sync::mpsc;
    use tokio::sync::oneshot;
    use tokio::task::{JoinHandle, spawn_blocking};
    use tokio::time::Instant as TokioInstant;
    use tokio::time::{advance, pause, resume, timeout};
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::{handshake::derive_accept_key, protocol::Role};
    use tokio_util::sync::CancellationToken;

    use super::{
        APPEAL, Backoff, CERTIFICATE_RETRY_FIRST, CONNECT_BUSY, CONTACT_LABEL, CORRUPT_SUSPENSION,
        CertificateWaits, Connect, ConnectFailure, ConnectKept, ConnectLink, ConnectRefusal,
        ConnectState, ConnectStatus, ENABLE_WAIT, GONE, MISMATCH_RETRY, NOT_FOUND, POLL_FIRST,
        POLL_LAST, PendingRegistration, RECHECK_AT_MOST, REGISTRATION_BANNED, REGISTRATION_CLOSED,
        RETIREMENT_RETRY_FIRST, RETIREMENT_RETRY_LAST, ROTATE_AGAIN, ROTATE_CONTROL_WAIT,
        ROTATION_LIMIT, ROTATION_REFUSED, ROTATION_WAITING, RelayNetwork, RunningConnect, Serving,
        Session, Suspension, WRONG_DEVICE_HOST, adopt_location, device_fits,
        direct::DirectMissing,
        milliseconds, now, paused,
        quic::{Http3State, TunnelTransport},
        store::{
            CONNECT_DIRECTORY, DEVICE_FILE, LABEL_FILE, NEXT_LABEL_FILE, SAVE_FAILED, Store,
            StoredDevice, private_state,
        },
    };
    use url::Url;

    use crate::auth::{Auth, Secret};
    use crate::devices::Devices;
    use crate::instance::SERVE_DIRECTORY;
    use crate::link::LinkHub;

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    /// [`HOST`] behind a secret label.
    const ADDRESS: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa.quiet-otter-7f3k.d.caudra.net";
    const RELAY: &str = "https://relay.caudra.net/";
    const DEVICE_NAME: &str = "quiet-otter-7f3k";
    const CERTIFICATE_ERROR: &str = "certificate order failed";
    const TUNNEL_ERROR: &str = "tunnel disconnected";
    const LABEL_CHANGE_LIMIT: &str = "the device changed its label too often today";
    const LOOPBACK: &str = "127.0.0.1:0";
    const VALID_UNTIL: u64 = 1;
    const NOW: u64 = 0;
    /// How long a scenario may take before it counts as hung. Never a bound
    /// any test asserts: a host busy with the whole workspace's tests takes
    /// several seconds for what takes a fraction of one alone.
    const TEST_BUDGET: Duration = Duration::from_secs(30);
    const HEADER_END: &[u8] = b"\r\n\r\n";
    const CONTENT_LENGTH: &str = "content-length:";
    const KEY_FILE: &str = "device-key.der";
    const BROKEN_KEY: &[u8] = b"invalid key";
    const ABUSE_CONTACT: &str = "abuse@caudra.ai";
    const ABUSE_MESSAGE: &str = "This device was reported for phishing.";
    const NEW_KEY_REFUSED: &str = "the relay does not take this key";
    const CAP_DURATION: u64 = 3600;
    const SUSPENSION_FILE: &str = "suspension.json";
    const BEFORE_DEADLINE: Duration = Duration::from_millis(1);
    const REFUSAL_DELAYS: [Duration; 6] = [
        Duration::from_secs(60),
        Duration::from_secs(120),
        Duration::from_secs(240),
        Duration::from_secs(480),
        Duration::from_secs(600),
        Duration::from_secs(600),
    ];

    #[test_case(false, false; "stored_record")]
    #[test_case(true, false; "corrupt_record")]
    #[test_case(false, true; "retirement_read_fails")]
    #[tokio::test]
    async fn stored_suspensions_stop_registration_even_if_other_state_is_broken(
        corrupt_record: bool,
        corrupt_key: bool,
    ) {
        let (state, connect) = connect(ConnectState::Registering);
        connect.store.device_key().unwrap();
        let suspension = Suspension {
            reason: SuspensionReason::Report,
            contact: ABUSE_CONTACT.into(),
            message: ABUSE_MESSAGE.into(),
            time: NOW,
        };
        connect.store.save_suspension(&suspension).unwrap();
        if corrupt_record {
            fs::write(
                state.path().join(CONNECT_DIRECTORY).join(SUSPENSION_FILE),
                BROKEN_KEY,
            )
            .unwrap();
        }
        if corrupt_key {
            fs::write(
                state.path().join(CONNECT_DIRECTORY).join(KEY_FILE),
                BROKEN_KEY,
            )
            .unwrap();
        }
        let restarted = Connect::new(
            connect.config.clone(),
            RelayNetwork::default(),
            state.path(),
            None,
        );
        assert!(restarted.status().suspended.is_some());
        let control = Arc::clone(&connect.control).lock_owned().await;
        drop(connect.persist_enabled(control, true).await.unwrap());
        let stop = CancellationToken::new();
        let choice = RelayChoice::Own(RELAY.parse().unwrap());
        let registered = connect
            .register_with_retry(&stop, || connect.register(&choice))
            .await;
        assert!(registered.is_none());
        assert!(stop.is_cancelled());
        let status = connect.status();
        assert_eq!(status.state, ConnectState::Off);
        if corrupt_record {
            assert_eq!(status.suspended.unwrap().message, CORRUPT_SUSPENSION);
        } else {
            assert_eq!(status.suspended, Some(suspension));
        }
        assert!(
            !load_global_config(&state.path().join(CONFIG_FILE))
                .unwrap()
                .settings
                .into_config(false)
                .unwrap()
                .connect
                .enabled
        );
    }

    #[test_case(false; "forget")]
    #[test_case(true; "replace_generation")]
    #[tokio::test]
    async fn delayed_suspension_cannot_resurrect_a_forgotten_device(replace: bool) {
        timeout(TEST_BUDGET + ENABLE_WAIT, async {
            let (state, connect) = connect(ConnectState::Online);
            let connect = Arc::new(connect);
            let key = connect.store.device_key().unwrap();
            let control = Arc::clone(&connect.control).lock_owned().await;
            drop(connect.persist_enabled(control, true).await.unwrap());
            let (locked, lock_seen) = oneshot::channel();
            let (release, released) = sync_channel(1);
            let (changed, change_seen) = oneshot::channel();
            let writes = Arc::clone(&connect.writes);
            let store = connect.store.clone();
            let blocked = spawn_blocking(move || {
                let _guard = writes.lock().unwrap_or_else(PoisonError::into_inner);
                locked.send(()).unwrap();
                released.recv().unwrap();
                if replace {
                    store.retire(now()).unwrap();
                    store.device_key().unwrap();
                }
                changed.send(()).unwrap();
            });
            lock_seen.await.unwrap();
            let stopping = CancellationToken::new();
            let worker = Arc::clone(&connect);
            let stop = stopping.clone();
            let task = tokio::spawn(async move {
                worker
                    .suspend(ConnectError::api(GONE, &suspension_body()).into(), &stop)
                    .await;
            });
            let finished = async move {
                task.await.unwrap();
            }
            .boxed()
            .shared();
            let active = Arc::new(RunningConnect {
                stop: stopping,
                finished,
            });
            *connect.running() = Some(Arc::clone(&active));
            let mut watch = connect.status.subscribe();
            watch
                .wait_for(|status| status.suspended.is_some())
                .await
                .unwrap();
            let mut disable = pin!(connect.disable());
            let mut forget = pin!(connect.forget());
            let mut enable = pin!(connect.enable());
            assert!(poll!(disable.as_mut()).is_pending());
            assert!(poll!(forget.as_mut()).is_pending());
            assert!(poll!(enable.as_mut()).is_pending());
            assert!(Arc::ptr_eq(connect.running().as_ref().unwrap(), &active));
            assert!(connect.store.suspension().is_none());
            release.send(()).unwrap();
            change_seen.await.unwrap();
            active.finished.clone().await;
            if replace {
                assert!(connect.store.suspension().is_none());
                assert!(connect.status().suspended.is_none());
                assert!(
                    load_global_config(&state.path().join(CONFIG_FILE))
                        .unwrap()
                        .settings
                        .into_config(false)
                        .unwrap()
                        .connect
                        .enabled
                );
            }
            let (disabled, forgotten) = tokio::join!(disable, forget);
            disabled.unwrap();
            assert!(forgotten.unwrap().suspended.is_none());
            blocked.await.unwrap();
            assert!(connect.store.suspension().is_none());
            assert!(connect.running().is_none());
            pause();
            assert!(enable.await.unwrap().suspended.is_none());
            resume();
            assert_ne!(
                connect.store.device_key().unwrap().device_id(),
                key.device_id()
            );
            assert!(
                load_global_config(&state.path().join(CONFIG_FILE))
                    .unwrap()
                    .settings
                    .into_config(false)
                    .unwrap()
                    .connect
                    .enabled
            );
        })
        .await
        .unwrap();
    }

    fn suspension_body() -> Vec<u8> {
        serde_json::to_vec(&ErrorBody {
            code: ErrorCode::Suspended,
            reason: Some(SuspensionReason::Phishing),
            contact: Some(ABUSE_CONTACT.into()),
            message: ABUSE_MESSAGE.into(),
        })
        .unwrap()
    }

    #[test_case((); "state_write_failure")]
    #[tokio::test]
    async fn suspension_disables_config_even_when_its_record_cannot_be_saved(_: ()) {
        let (state, connect) = connect(ConnectState::Online);
        connect.store.device_key().unwrap();
        fs::create_dir(state.path().join(CONNECT_DIRECTORY).join(SUSPENSION_FILE)).unwrap();
        let control = Arc::clone(&connect.control).lock_owned().await;
        drop(connect.persist_enabled(control, true).await.unwrap());
        connect
            .suspend(
                ConnectError::api(GONE, &suspension_body()).into(),
                &CancellationToken::new(),
            )
            .await;
        let status = connect.status();
        assert_eq!(status.state, ConnectState::Off);
        assert!(status.suspended.is_some());
        assert!(status.tunnel_error.is_some());
        assert!(
            !load_global_config(&state.path().join(CONFIG_FILE))
                .unwrap()
                .settings
                .into_config(false)
                .unwrap()
                .connect
                .enabled
        );
    }

    enum SuspensionCall {
        Registration,
        Device,
        Certificate,
        Tunnel(RefuseCode),
    }

    #[test_case(SuspensionCall::Registration; "registration")]
    #[test_case(SuspensionCall::Device; "device_poll")]
    #[test_case(SuspensionCall::Certificate; "certificate_order")]
    #[test_case(SuspensionCall::Tunnel(RefuseCode::Revoked); "revoked_handshake")]
    #[test_case(SuspensionCall::Tunnel(RefuseCode::UnknownDevice); "unknown_device_handshake")]
    #[tokio::test]
    async fn suspension_stops_connect_and_survives_restart(call: SuspensionCall) {
        timeout(TEST_BUDGET, async {
            let registered = !matches!(call, SuspensionCall::Registration);
            let (state, connect) = connect(ConnectState::Registering);
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let relay: Url = format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            let choice = RelayChoice::Own(relay.clone());
            let key = connect.store.device_key().unwrap();
            if registered {
                connect
                    .store
                    .save_device(&StoredDevice {
                        id: key.device_id(),
                        name: DEVICE_NAME.into(),
                        host: HOST.into(),
                        relay,
                        location: None,
                        label_hash: Some(connect.store.label().unwrap().hash()),
                    })
                    .unwrap();
            }
            let (seen, mut requests) = mpsc::unbounded_channel();
            let device = Device {
                id: key.device_id(),
                name: DEVICE_NAME.into(),
                host: HOST.into(),
                client_networks_capped_until: None,
                label_set: true,
            };
            let answers = tokio::spawn(async move {
                let mut refused_tunnel = false;
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let (headers, _) = request(&mut stream).await;
                    seen.send(headers.clone()).unwrap();
                    let certificate = headers.contains("/certificate");
                    let tunnel = headers.starts_with("GET /v1/tunnel ");
                    if tunnel && let SuspensionCall::Tunnel(code) = call {
                        let key = headers.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("sec-websocket-key").then(|| value.trim())
                        }).unwrap();
                        let accept = derive_accept_key(key.as_bytes());
                        stream.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nconnection: Upgrade\r\nupgrade: websocket\r\nsec-websocket-accept: {accept}\r\nsec-websocket-protocol: {SUBPROTOCOL}\r\n\r\n").as_bytes()).await.unwrap();
                        let socket = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
                        accept_device(socket, "127.0.0.1").await.unwrap().refuse(code, ABUSE_MESSAGE).await.unwrap();
                        refused_tunnel = true;
                        continue;
                    }
                    let suspend = match call {
                        SuspensionCall::Registration => headers.starts_with("POST /v1/devices "),
                        SuspensionCall::Device => !certificate && !tunnel,
                        SuspensionCall::Certificate => certificate,
                        SuspensionCall::Tunnel(_) => refused_tunnel && !certificate,
                    };
                    if suspend {
                        respond(&mut stream, StatusCode::GONE, &suspension_body()).await;
                    } else if certificate || tunnel {
                        respond(&mut stream, StatusCode::SERVICE_UNAVAILABLE, &[]).await;
                    } else {
                        respond(
                            &mut stream,
                            StatusCode::OK,
                            &serde_json::to_vec(&device).unwrap(),
                        )
                        .await;
                    }
                }
            });
            let connect = Arc::new(connect);
            let stop = CancellationToken::new();
            assert!(
                connect
                    .serving
                    .set(Serving {
                        router: Router::new(),
                        stop: stop.clone(),
                        runtime: Handle::current()
                    })
                    .is_ok()
            );
            Arc::clone(&connect).run(choice.clone(), stop.clone()).await;
            assert!(stop.is_cancelled());
            let status = connect.status();
            assert_eq!(status.state, ConnectState::Off);
            let suspension = status.suspended.unwrap();
            assert_eq!(suspension.reason, SuspensionReason::Phishing);
            assert_eq!(suspension.contact, ABUSE_CONTACT);
            assert!(suspension.message.is_empty());
            let text = suspension.to_string();
            assert!(!text.contains(ABUSE_MESSAGE));
            assert!(text.contains(&format!("{CONTACT_LABEL} {ABUSE_CONTACT} {APPEAL}.")));
            assert!(suspension.time > NOW);
            assert_eq!(
                connect.store.suspension(),
                Some(suspension.clone())
            );
            assert_eq!(
                connect.store.device_key().unwrap().public_key(),
                key.public_key()
            );
            assert_eq!(connect.store.device().unwrap().is_some(), registered);
            assert!(connect.link().is_none());
            let config = load_global_config(&state.path().join(CONFIG_FILE))
                .unwrap()
                .settings
                .into_config(false)
                .unwrap();
            assert!(!config.connect.enabled);
            let refusal = connect.enable().await.unwrap_err();
            assert_eq!(refusal.status(), StatusCode::CONFLICT);
            assert_eq!(refusal.to_string(), suspension.to_string());
            let restarted = Arc::new(Connect::new(
                connect.config.clone(),
                RelayNetwork::default(),
                state.path(),
                None,
            ));
            assert_eq!(restarted.status().suspended, Some(suspension));
            restarted.serve(Router::new(), CancellationToken::new(), Handle::current());
            assert!(restarted.running().is_none());
            assert!(matches!(
                restarted.register(&choice).await,
                Err(ConnectFailure::Suspended)
            ));
            let mut registration_count = 0;
            while let Ok(headers) = requests.try_recv() {
                if headers.starts_with("POST /v1/devices ") {
                    registration_count += 1;
                }
            }
            assert_eq!(registration_count, usize::from(!registered));
            answers.abort();
        })
        .await
        .unwrap();
    }

    #[test_case(false, false; "registered_device")]
    #[test_case(true, false; "pending_registration_delete")]
    #[test_case(true, true; "pending_registration_recovery")]
    #[tokio::test]
    async fn forget_finishes_a_suspended_device(pending: bool, recover: bool) {
        timeout(TEST_BUDGET, async {
            let (_state, connect) = connect(ConnectState::Off);
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let relay = format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            let key = connect.store.device_key().unwrap();
            if pending {
                connect
                    .store
                    .save_registration(Some(&PendingRegistration {
                        relay,
                        location: None,
                        sent: true,
                    }))
                    .unwrap();
            } else {
                connect
                    .store
                    .save_device(&StoredDevice {
                        id: key.device_id(),
                        name: DEVICE_NAME.into(),
                        host: HOST.into(),
                        relay,
                        location: None,
                        label_hash: Some(connect.store.label().unwrap().hash()),
                    })
                    .unwrap();
            }
            let answer = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(request(&mut stream).await.0.starts_with("DELETE "));
                if recover {
                    respond(&mut stream, StatusCode::NOT_FOUND, &[]).await;
                    (stream, _) = listener.accept().await.unwrap();
                    assert!(request(&mut stream).await.0.starts_with("POST "));
                }
                respond(&mut stream, StatusCode::GONE, &suspension_body()).await;
            });
            connect
                .suspend(
                    ConnectError::api(GONE, &suspension_body()).into(),
                    &CancellationToken::new(),
                )
                .await;
            assert!(connect.forget().await.unwrap().suspended.is_none());
            assert!(!connect.retry_retirements().await.unwrap());
            assert!(!connect.store.has_retirements().unwrap());
            assert!(connect.store.suspension().is_none());
            answer.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[test_case(ErrorCode::Banned, false; "own_banned")]
    #[test_case(ErrorCode::Banned, true; "hosted_banned")]
    #[test_case(ErrorCode::RegistrationClosed, false; "registration_closed")]
    #[tokio::test(start_paused = true)]
    async fn registration_refusals_explain_and_back_off(code: ErrorCode, hosted: bool) {
        let (_state, connect) = connect(ConnectState::Registering);
        connect.status.send_modify(|status| status.hosted = hosted);
        let (sent, mut attempts) = mpsc::unbounded_channel();
        let stop = CancellationToken::new();
        let mut running = pin!(connect.register_with_retry(&stop, || async {
            sent.send(TokioInstant::now()).unwrap();
            Err(ConnectError::Api {
                code,
                status: StatusCode::FORBIDDEN.as_u16(),
                message: ABUSE_MESSAGE.into(),
            }
            .into())
        }));
        assert!(poll!(running.as_mut()).is_pending());
        let mut previous = attempts.try_recv().unwrap();
        let message = connect.status().tunnel_error.unwrap();
        if code == ErrorCode::Banned {
            assert!(message.contains(REGISTRATION_BANNED));
            assert!(message.contains(ABUSE_MESSAGE));
            assert_eq!(message.contains(ABUSE_CONTACT), hosted);
        } else {
            assert_eq!(message, REGISTRATION_CLOSED);
        }
        for delay in REFUSAL_DELAYS {
            advance(delay - BEFORE_DEADLINE).await;
            assert!(poll!(running.as_mut()).is_pending());
            assert!(attempts.try_recv().is_err());
            advance(BEFORE_DEADLINE).await;
            assert!(poll!(running.as_mut()).is_pending());
            let next = attempts.try_recv().unwrap();
            assert_eq!(next.duration_since(previous), delay);
            previous = next;
        }
        stop.cancel();
        assert!(running.await.is_none());
    }

    #[test_case(true; "capped")]
    #[test_case(false; "expired")]
    #[tokio::test]
    async fn device_poll_reports_only_a_future_network_cap(capped: bool) {
        timeout(TEST_BUDGET, async {
            let (_state, connect) = connect(ConnectState::Online);
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let relay = format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            let key = Arc::new(connect.store.device_key().unwrap());
            let until = if capped { now() + CAP_DURATION } else { NOW };
            let device = StoredDevice {
                id: key.device_id(),
                name: DEVICE_NAME.into(),
                host: HOST.into(),
                relay,
                location: None,
                label_hash: Some(connect.store.label().unwrap().hash()),
            };
            let reply = Device {
                id: device.id.clone(),
                name: device.name.clone(),
                host: device.host.clone(),
                client_networks_capped_until: Some(until),
                label_set: true,
            };
            let answer = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(request(&mut stream).await.0.starts_with("GET "));
                respond(
                    &mut stream,
                    StatusCode::OK,
                    &serde_json::to_vec(&reply).unwrap(),
                )
                .await;
            });
            let client = RelayClient::new(
                connect.http_client(&device.relay, false).await.unwrap(),
                device.relay.clone(),
                Arc::clone(&key),
            );
            let session = Session::new(client, key, device, connect.store.label().unwrap(), None);
            connect.poll_device(&session).await.unwrap();
            assert_eq!(
                connect.status().client_networks_capped_until,
                capped.then_some(milliseconds(until))
            );
            answer.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// A connect with linked nodes, keeping a device on the relay at `listener`'s address whose
    /// stored label hash is the one given, or else that of connect's own label.
    struct LabelledConnect {
        directory: TempDir,
        links: Arc<LinkHub>,
        connect: Connect,
        device: StoredDevice,
        relay: Url,
        address: String,
    }

    impl LabelledConnect {
        fn new(listener: &TcpListener, label_hash: Option<LabelHash>) -> Self {
            let directory = private_state();
            let relay: Url = format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            let store = Store::new(directory.path());
            let label = store.label().unwrap();
            let device = StoredDevice {
                id: store.device_key().unwrap().device_id(),
                name: DEVICE_NAME.into(),
                host: HOST.into(),
                relay: relay.clone(),
                location: None,
                label_hash: Some(label_hash.unwrap_or_else(|| label.hash())),
            };
            store.save_device(&device).unwrap();
            let links = Arc::new(link_hub(directory.path()));
            let connect = Self::open(directory.path(), &relay, &links);
            Self {
                directory,
                links,
                connect,
                device,
                relay,
                address: label.address(HOST),
            }
        }

        fn open(state: &Path, relay: &Url, links: &Arc<LinkHub>) -> Connect {
            Connect::new(
                Some(ConnectConfig {
                    enabled: true,
                    relay: RelayChoice::Own(relay.clone()),
                    device_zone: DEFAULT_DEVICE_ZONE.to_owned(),
                    http3: true,
                    direct: false,
                }),
                RelayNetwork::default(),
                state,
                Some(Arc::clone(links)),
            )
        }

        /// Connect as the server starts it again over the same state.
        fn restart(&mut self) {
            self.connect = Self::open(self.directory.path(), &self.relay, &self.links);
        }

        /// The device registered and its session running, with its address
        /// published.
        async fn running(&self) -> Arc<Session> {
            let session = Arc::new(
                self.connect
                    .register(&RelayChoice::Own(self.relay.clone()))
                    .await
                    .unwrap(),
            );
            self.connect.publish_address(&session);
            *self.connect.session() = Some(Arc::clone(&session));
            *self.connect.running() = Some(Arc::new(RunningConnect {
                stop: CancellationToken::new(),
                finished: async {}.boxed().shared(),
            }));
            session
        }

        /// The host in the status, what Host fields connect admits, and the
        /// connect address linked nodes are told of, for `address`.
        fn serves(&self, address: &str) -> (Option<String>, bool, bool) {
            (
                self.connect.status().host,
                self.connect.admits_host(address),
                self.links
                    .connect_address()
                    .is_some_and(|url| url.contains(address)),
            )
        }

        fn reply(&self, label_set: bool) -> Vec<u8> {
            serde_json::to_vec(&Device {
                id: self.device.id.clone(),
                name: self.device.name.clone(),
                host: self.device.host.clone(),
                client_networks_capped_until: None,
                label_set,
            })
            .unwrap()
        }

        /// The host in the status, whether the label is pending, whether the address is
        /// admitted as a Host, and whether linked nodes are told of it.
        fn published(&self) -> (Option<String>, bool, bool, bool) {
            let status = self.connect.status();
            (
                status.host,
                status.label_pending,
                self.connect.admits_host(&self.address),
                self.links
                    .connect_address()
                    .is_some_and(|url| url.contains(&self.address)),
            )
        }

        fn stored_hash(&self) -> Option<LabelHash> {
            self.connect.store.device().unwrap().unwrap().label_hash
        }
    }

    /// Answers each request on `listener` in turn, checking its method.
    fn answer(
        listener: TcpListener,
        answers: Vec<(&'static str, StatusCode, Vec<u8>)>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            for (method, status, body) in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(request(&mut stream).await.0.starts_with(method));
                respond(&mut stream, status, &body).await;
            }
        })
    }

    /// A relay at its daily limit of label changes keeps routing the label it holds, so connect
    /// publishes no address: none in its status, none admitted as a Host, none told to linked
    /// nodes. A later device poll sends the label again and publishes the address once the
    /// relay takes it.
    #[tokio::test]
    async fn a_label_change_past_the_daily_limit_waits_for_a_later_poll() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let held = Label::generate().unwrap().hash();
            let labelled = LabelledConnect::new(&listener, Some(held.clone()));
            let limit = label_change_limit();
            let answered = answer(
                listener,
                vec![
                    ("PUT ", StatusCode::TOO_MANY_REQUESTS, limit.clone()),
                    ("GET ", StatusCode::OK, labelled.reply(true)),
                    ("PUT ", StatusCode::TOO_MANY_REQUESTS, limit),
                    ("GET ", StatusCode::OK, labelled.reply(true)),
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                ],
            );
            let connect = &labelled.connect;
            assert!(connect.status().label_pending);

            let session = connect
                .register(&RelayChoice::Own(labelled.relay.clone()))
                .await
                .unwrap();
            connect.poll_device(&session).await.unwrap();

            assert_eq!(labelled.published(), (None, true, false, false));
            assert_eq!(session.address(), None);
            assert_eq!(labelled.stored_hash(), Some(held));

            connect.poll_device(&session).await.unwrap();

            assert_eq!(
                labelled.published(),
                (Some(labelled.address.clone()), false, true, true)
            );
            assert_eq!(labelled.stored_hash(), Some(session.label().hash()));
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// A relay that says it holds no label no longer routes the published address, so connect
    /// withdraws it and forgets the accepted hash before sending the label again, and a send
    /// that fails leaves nothing published.
    #[tokio::test]
    async fn a_relay_that_lost_the_label_withdraws_the_address_until_it_takes_it_again() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let answered = answer(
                listener,
                vec![
                    ("GET ", StatusCode::OK, labelled.reply(false)),
                    ("PUT ", StatusCode::INTERNAL_SERVER_ERROR, Vec::new()),
                    ("GET ", StatusCode::OK, labelled.reply(false)),
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                ],
            );
            let connect = &labelled.connect;
            assert!(!connect.status().label_pending);
            let session = connect
                .register(&RelayChoice::Own(labelled.relay.clone()))
                .await
                .unwrap();
            connect.publish_address(&session);
            assert_eq!(
                labelled.published(),
                (Some(labelled.address.clone()), false, true, true)
            );

            connect.poll_device(&session).await.unwrap();

            assert_eq!(labelled.published(), (None, true, false, false));
            assert_eq!(labelled.stored_hash(), None);

            connect.poll_device(&session).await.unwrap();

            assert_eq!(
                labelled.published(),
                (Some(labelled.address.clone()), false, true, true)
            );
            assert_eq!(labelled.stored_hash(), Some(session.label().hash()));
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    fn label_change_limit() -> Vec<u8> {
        serde_json::to_vec(&ErrorBody {
            code: ErrorCode::LabelChangeLimit,
            reason: None,
            contact: None,
            message: LABEL_CHANGE_LIMIT.into(),
        })
        .unwrap()
    }

    /// The relay takes the new label, so the new address replaces the old one in the status,
    /// in the Host fields connect admits, and in what linked nodes are told, and the pending
    /// label becomes the label.
    #[tokio::test]
    async fn a_rotation_the_relay_takes_publishes_the_new_address_everywhere() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let answered = answer(listener, vec![("PUT ", StatusCode::NO_CONTENT, Vec::new())]);
            let connect = &labelled.connect;
            let session = labelled.running().await;

            let status = connect.rotate().await.unwrap();

            let rotated = session.label();
            let address = rotated.address(HOST);
            assert_ne!(address, labelled.address);
            assert_eq!(status.rotation_pending, None);
            assert_eq!(
                labelled.serves(&address),
                (Some(address.clone()), true, true)
            );
            assert!(!connect.admits_host(&labelled.address));
            assert_eq!(labelled.stored_hash(), Some(rotated.hash()));
            assert_eq!(connect.store.saved_label().unwrap(), Some(rotated));
            assert_eq!(connect.store.saved_next_label().unwrap(), None);
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// A relay at its daily limit keeps routing the old label, so the old address stays
    /// published while the status says why the new one waits. A later device poll sends the
    /// pending label again and publishes its address once the relay takes it.
    #[tokio::test]
    async fn a_rotation_past_the_daily_limit_keeps_the_old_address_until_a_later_poll() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let answered = answer(
                listener,
                vec![
                    ("PUT ", StatusCode::TOO_MANY_REQUESTS, label_change_limit()),
                    ("GET ", StatusCode::OK, labelled.reply(true)),
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                ],
            );
            let connect = &labelled.connect;
            let session = labelled.running().await;
            let old = labelled.address.clone();

            let status = connect.rotate().await.unwrap();

            assert_eq!(status.rotation_pending.as_deref(), Some(ROTATION_LIMIT));
            assert_eq!(labelled.serves(&old), (Some(old.clone()), true, true));
            let pending = connect.store.saved_next_label().unwrap().unwrap();
            assert_eq!(
                labelled.stored_hash(),
                connect
                    .store
                    .saved_label()
                    .unwrap()
                    .map(|label| label.hash())
            );

            connect.poll_device(&session).await.unwrap();

            let address = pending.address(HOST);
            assert_eq!(
                labelled.serves(&address),
                (Some(address.clone()), true, true)
            );
            assert_eq!(connect.status().rotation_pending, None);
            assert_eq!(connect.store.saved_label().unwrap(), Some(pending));
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    enum Crash {
        BeforeThePut,
        AfterThePut,
        AfterTheDeviceRecord,
    }

    /// A rotation interrupted by a crash leaves the pending label beside the label. At the next
    /// start, a device record that holds the pending hash finishes the rotation at once.
    /// Otherwise the old address stays published, the new one is admitted beside it since the
    /// relay may route it already, the status says the rotation waits once connect runs, and
    /// the first device poll sends the pending label again: a relay that took it before the
    /// crash takes it again, and one at its daily limit leaves the old label in place, with
    /// the new address still admitted, since a request sent before the crash may yet reach it.
    #[test_case(Crash::BeforeThePut, Some(StatusCode::TOO_MANY_REQUESTS), false ; "before_the_put")]
    #[test_case(Crash::AfterThePut, Some(StatusCode::NO_CONTENT), true ; "after_the_put")]
    #[test_case(Crash::AfterTheDeviceRecord, None, true ; "after_the_device_record")]
    #[tokio::test]
    async fn a_rotation_interrupted_by_a_crash_moves_only_to_a_label_the_relay_took(
        crash: Crash,
        put: Option<StatusCode>,
        rotated: bool,
    ) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let mut labelled = LabelledConnect::new(&listener, None);
            let pending = labelled.connect.store.next_label().unwrap();
            if let Crash::AfterTheDeviceRecord = crash {
                let mut device = labelled.device.clone();
                device.label_hash = Some(pending.hash());
                labelled.connect.store.save_device(&device).unwrap();
            }
            let mut answers = vec![("GET ", StatusCode::OK, labelled.reply(true))];
            answers.extend(put.map(|status| {
                let body = if status == StatusCode::TOO_MANY_REQUESTS {
                    label_change_limit()
                } else {
                    Vec::new()
                };
                ("PUT ", status, body)
            }));
            let answered = answer(listener, answers);
            let old = labelled.address.clone();
            let new = pending.address(HOST);

            labelled.restart();

            let settled = matches!(crash, Crash::AfterTheDeviceRecord);
            assert_eq!(labelled.connect.status().rotation_pending, None);
            let session = labelled.running().await;
            let started = labelled.connect.status();
            assert_eq!(
                started.host,
                Some(if settled { &new } else { &old }).cloned()
            );
            assert_eq!(
                started.rotation_pending.as_deref(),
                (!settled).then_some(ROTATION_WAITING)
            );
            assert_eq!(
                (
                    labelled.connect.admits_host(&old),
                    labelled.connect.admits_host(&new)
                ),
                (!settled, true)
            );
            assert_eq!(session.unsure(), !settled);
            labelled.connect.poll_device(&session).await.unwrap();

            assert_eq!(session.unsure(), !rotated);
            assert_eq!(
                (
                    labelled.connect.admits_host(&old),
                    labelled.connect.admits_host(&new)
                ),
                (!rotated, true)
            );
            let (address, label, waiting) = if rotated {
                (new, pending, None)
            } else {
                (
                    old,
                    labelled.connect.store.saved_label().unwrap().unwrap(),
                    Some(pending),
                )
            };
            assert_eq!(
                labelled.serves(&address),
                (Some(address.clone()), true, true)
            );
            assert_eq!(labelled.connect.store.saved_label().unwrap(), Some(label));
            assert_eq!(labelled.connect.store.saved_next_label().unwrap(), waiting);
            assert_eq!(
                labelled.connect.status().rotation_pending.is_some(),
                !rotated
            );
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    enum RotationState {
        Unavailable,
        Off,
        Registering,
        Suspended,
    }

    /// Rotation needs connect on, a device the relay registered with an address, and no
    /// suspension, and refuses before it makes a pending label.
    #[test_case(RotationState::Unavailable ; "experiment_off")]
    #[test_case(RotationState::Off ; "connect_off")]
    #[test_case(RotationState::Registering ; "unregistered")]
    #[test_case(RotationState::Suspended ; "suspended")]
    #[tokio::test]
    async fn rotation_refuses_without_an_address_to_replace(state: RotationState) {
        let (directory, connect) = connect(ConnectState::Off);
        let connect = match state {
            RotationState::Unavailable => {
                Connect::new(None, RelayNetwork::default(), directory.path(), None)
            }
            _ => connect,
        };
        match state {
            RotationState::Registering => {
                *connect.running() = Some(Arc::new(RunningConnect {
                    stop: CancellationToken::new(),
                    finished: async {}.boxed().shared(),
                }));
            }
            RotationState::Suspended => connect.status.send_modify(|status| {
                status.suspended = Some(Suspension {
                    reason: SuspensionReason::Report,
                    contact: ABUSE_CONTACT.into(),
                    message: ABUSE_MESSAGE.into(),
                    time: NOW,
                });
            }),
            RotationState::Unavailable | RotationState::Off => {}
        }

        let refusal = connect.rotate().await.unwrap_err();

        assert!(
            matches!(
                (&state, &refusal),
                (RotationState::Unavailable, ConnectRefusal::Unavailable)
                    | (RotationState::Off, ConnectRefusal::Off)
                    | (RotationState::Registering, ConnectRefusal::NoAddress)
                    | (RotationState::Suspended, ConnectRefusal::Suspended(_))
            ),
            "{refusal}"
        );
        assert_eq!(refusal.status(), StatusCode::CONFLICT);
        assert_eq!(connect.store.saved_next_label().unwrap(), None);
    }

    enum Change {
        Disable,
        Forget,
    }

    impl Change {
        async fn run(&self, connect: &Connect) -> Result<ConnectStatus, ConnectRefusal> {
            match self {
                Self::Disable => connect.disable().await,
                Self::Forget => connect.forget().await,
            }
        }
    }

    /// A tunnel that comes online or fails while a stop waits for its run to
    /// end shows nothing: connect stays off with no error, and linked nodes
    /// get no address.
    #[test_case(Change::Disable ; "disable")]
    #[test_case(Change::Forget ; "forget")]
    #[tokio::test]
    async fn a_tunnel_online_during_a_stop_publishes_nothing(change: Change) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let connect = &labelled.connect;
            let session = labelled.running().await;
            labelled.links.set_connect_address(None).unwrap();
            let (release, released) = oneshot::channel::<()>();
            *connect.running() = Some(Arc::new(RunningConnect {
                stop: CancellationToken::new(),
                finished: async move {
                    let _ = released.await;
                }
                .boxed()
                .shared(),
            }));
            let mut changing = pin!(change.run(connect));
            assert!(poll!(changing.as_mut()).is_pending());

            let online = connect.came_online(&session, TunnelTransport::Quic, Http3State::On);
            connect.failed(&ConnectError::RelayTooOld.into());

            assert!(!online);
            assert_eq!(connect.status().state, ConnectState::Off);
            assert_eq!(connect.status().tunnel_error, None);
            assert_eq!(labelled.links.connect_address(), None);
            release.send(()).unwrap();
            assert_eq!(changing.await.unwrap().state, ConnectState::Off);
            assert_eq!(labelled.links.connect_address(), None);
        })
        .await
        .unwrap();
    }

    /// An enable asked for while a disable still stops connect waits for it,
    /// so what it saves and starts is what stays.
    #[tokio::test(start_paused = true)]
    async fn an_enable_during_a_disable_runs_after_it() {
        let relay = StdTcpListener::bind(LOOPBACK).unwrap();
        let state = private_state();
        let connect = Arc::new(Connect::new(
            Some(ConnectConfig {
                enabled: true,
                relay: RelayChoice::Own(
                    format!("http://{}", relay.local_addr().unwrap())
                        .parse()
                        .unwrap(),
                ),
                device_zone: DEFAULT_DEVICE_ZONE.into(),
                http3: true,
                direct: false,
            }),
            RelayNetwork::default(),
            state.path(),
            None,
        ));
        let control = Arc::clone(&connect.control).lock_owned().await;
        drop(connect.persist_enabled(control, true).await.unwrap());
        connect.serve(Router::new(), CancellationToken::new(), Handle::current());
        let first = Arc::clone(connect.running().as_ref().unwrap());
        let mut disable = pin!(connect.disable());
        let mut enable = pin!(connect.enable());
        assert!(poll!(disable.as_mut()).is_pending());
        assert!(poll!(enable.as_mut()).is_pending());

        let (disabled, enabled) = tokio::join!(disable, enable);

        disabled.unwrap();
        assert_eq!(enabled.unwrap().state, ConnectState::Registering);
        assert!(
            load_global_config(&state.path().join(CONFIG_FILE))
                .unwrap()
                .settings
                .into_config(false)
                .unwrap()
                .connect
                .enabled
        );
        assert!(
            connect
                .running()
                .as_ref()
                .is_some_and(|running| !Arc::ptr_eq(running, &first))
        );
    }

    /// A rotation that waits its turn behind a change that stops connect refuses as connect
    /// being off once it gets the turn, leaves no pending label, and publishes nothing.
    #[test_case(Change::Disable ; "disable")]
    #[test_case(Change::Forget ; "forget")]
    #[tokio::test]
    async fn a_rotation_queued_behind_a_stop_refuses_and_leaves_no_pending_label(change: Change) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let connect = &labelled.connect;
            labelled.running().await;
            let control = Arc::clone(&connect.control).lock_owned().await;
            let mut rotating = pin!(connect.rotate());
            assert!(poll!(rotating.as_mut()).is_pending());
            let mut changing = pin!(change.run(connect));
            assert!(poll!(changing.as_mut()).is_pending());
            connect.session().take();

            drop(control);

            let refusal = rotating.await.unwrap_err();
            assert!(matches!(refusal, ConnectRefusal::Off), "{refusal}");
            changing.await.unwrap();
            assert_eq!(connect.store.saved_next_label().unwrap(), None);
            assert!(!connect.admits_host(&labelled.address));
            assert_eq!(labelled.links.connect_address(), None);
        })
        .await
        .unwrap();
    }

    /// A stop while the relay works on the new label withdraws the address for good: the
    /// rotation that ends afterwards keeps what the relay took, publishes nothing, and answers
    /// with connect off. Forgetting, which waits for the rotation, then removes the device.
    #[test_case(Change::Disable ; "disable")]
    #[test_case(Change::Forget ; "forget")]
    #[tokio::test]
    async fn a_rotation_that_ends_after_a_stop_never_publishes_again(change: Change) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let (received, put_received) = oneshot::channel();
            let (reply, replying) = oneshot::channel::<()>();
            let relay = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(request(&mut stream).await.0.starts_with("PUT "));
                received.send(()).unwrap();
                replying.await.unwrap();
                respond(&mut stream, StatusCode::NO_CONTENT, &[]).await;
            });
            let connect = &labelled.connect;
            labelled.running().await;
            let mut rotating = pin!(connect.rotate());
            tokio::select! {
                rotated = rotating.as_mut() => panic!("rotated before the relay answered: {rotated:?}"),
                received = put_received => received.unwrap(),
            }
            let next = connect.store.saved_next_label().unwrap().unwrap();
            let new = next.address(HOST);
            let mut changing = pin!(change.run(connect));
            assert!(poll!(changing.as_mut()).is_pending());
            connect.session().take();

            reply.send(()).unwrap();

            let status = rotating.await.unwrap();
            assert_eq!(status.state, ConnectState::Off);
            assert_ne!(status.host, Some(new.clone()));
            changing.await.unwrap();
            relay.await.unwrap();
            assert_eq!(connect.store.saved_next_label().unwrap(), None);
            assert_eq!(labelled.links.connect_address(), None);
            assert!(!connect.admits_host(&labelled.address));
            assert!(!connect.admits_host(&new));
            if let Change::Disable = change {
                assert_eq!(connect.store.saved_label().unwrap(), Some(next));
            }
        })
        .await
        .unwrap();
    }

    /// The relay suspending the device in answer to the new label stops connect and answers
    /// with the suspension.
    #[tokio::test]
    async fn a_rotation_the_relay_answers_with_a_suspension_stops_connect() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let answered = answer(
                listener,
                vec![("PUT ", StatusCode::GONE, suspension_body())],
            );
            let connect = &labelled.connect;
            labelled.running().await;

            let refusal = connect.rotate().await.unwrap_err();

            let ConnectRefusal::Suspended(suspension) = &refusal else {
                panic!("{refusal}");
            };
            assert_eq!(suspension.contact, ABUSE_CONTACT);
            assert_eq!(refusal.status(), StatusCode::CONFLICT);
            assert_eq!(connect.status().suspended.as_ref(), Some(suspension));
            assert!(connect.running().as_ref().unwrap().stop.is_cancelled());
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// The relay took the new label, but writing it here failed, at the label or at the
    /// pending label it replaces. The new address is admitted at once, since the relay routes
    /// only it, the rotation stays pending with the failure, and the next device poll finishes
    /// it without asking the relay again.
    #[test_case(LABEL_FILE ; "writing_the_label")]
    #[test_case(NEXT_LABEL_FILE ; "dropping_the_pending_label")]
    #[tokio::test]
    async fn a_rotation_the_relay_took_but_this_server_could_not_save_retries(file: &'static str) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let answered = answer(
                listener,
                vec![
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                    ("GET ", StatusCode::OK, labelled.reply(true)),
                ],
            );
            let connect = &labelled.connect;
            let session = labelled.running().await;
            let next = connect.store.next_label().unwrap();
            let new = next.address(HOST);
            connect.store.fail_saving(file, true);

            let refusal = connect.rotate().await.unwrap_err();

            assert!(refusal.to_string().contains(SAVE_FAILED), "{refusal}");
            assert_eq!(
                connect.store.saved_next_label().unwrap(),
                Some(next.clone())
            );
            assert!(connect.admits_host(&new));
            assert!(
                connect
                    .status()
                    .rotation_pending
                    .is_some_and(|pending| pending.contains(SAVE_FAILED))
            );
            assert!(session.retries_rotation());

            connect.store.fail_saving(file, false);
            connect.poll_device(&session).await.unwrap();

            assert_eq!(labelled.serves(&new), (Some(new.clone()), true, true));
            assert!(!connect.admits_host(&labelled.address));
            assert_eq!(connect.status().rotation_pending, None);
            assert_eq!(connect.store.saved_label().unwrap(), Some(next));
            assert_eq!(connect.store.saved_next_label().unwrap(), None);
            assert!(!session.retries_rotation());
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// The relay took the new label, but saving that here failed, so the retry sends it
    /// again. A refusal of that retry says nothing of what the relay holds and ends nothing:
    /// the pending label stays admitted, and the next answer that takes it completes the swap.
    #[tokio::test]
    async fn a_refusal_after_a_taken_label_this_server_could_not_save_keeps_the_rotation() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let answered = answer(
                listener,
                vec![
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                    ("GET ", StatusCode::OK, labelled.reply(true)),
                    ("PUT ", StatusCode::BAD_REQUEST, Vec::new()),
                    ("GET ", StatusCode::OK, labelled.reply(true)),
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                ],
            );
            let connect = &labelled.connect;
            let session = labelled.running().await;
            let next = connect.store.next_label().unwrap();
            let new = next.address(HOST);
            connect.store.fail_saving(DEVICE_FILE, true);
            assert!(connect.rotate().await.is_err());
            connect.store.fail_saving(DEVICE_FILE, false);

            connect.poll_device(&session).await.unwrap();

            assert_eq!(
                connect.store.saved_next_label().unwrap().as_ref(),
                Some(&next)
            );
            assert!(connect.admits_host(&new));
            assert_eq!(connect.status().rotation_refused, None);
            assert!(session.retries_rotation());

            connect.poll_device(&session).await.unwrap();

            assert_eq!(labelled.serves(&new), (Some(new.clone()), true, true));
            assert_eq!(connect.store.saved_label().unwrap(), Some(next));
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// The relay took the new label, but its answer never arrived. The new address is
    /// admitted at once beside the old one, and the next device poll sends the label again and
    /// finishes the rotation.
    #[tokio::test]
    async fn a_rotation_whose_answer_was_lost_serves_the_new_address_at_once() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let device = labelled.reply(true);
            let relay = tokio::spawn(async move {
                let (mut lost, _) = listener.accept().await.unwrap();
                assert!(request(&mut lost).await.0.starts_with("PUT "));
                drop(lost);
                for (method, status, body) in [
                    ("GET ", StatusCode::OK, device),
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                ] {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    assert!(request(&mut stream).await.0.starts_with(method));
                    respond(&mut stream, status, &body).await;
                }
            });
            let connect = &labelled.connect;
            let session = labelled.running().await;

            assert!(connect.rotate().await.is_err());

            let next = connect.store.saved_next_label().unwrap().unwrap();
            let new = next.address(HOST);
            assert!(connect.admits_host(&new));
            assert!(connect.admits_host(&labelled.address));
            assert!(session.retries_rotation());

            connect.poll_device(&session).await.unwrap();

            assert_eq!(labelled.serves(&new), (Some(new.clone()), true, true));
            assert!(!connect.admits_host(&labelled.address));
            assert_eq!(connect.store.saved_label().unwrap(), Some(next));
            relay.await.unwrap();
        })
        .await
        .unwrap();
    }

    enum LabelAnswer {
        DailyLimit,
        Malformed,
        Unauthorized,
        Failed,
    }

    impl LabelAnswer {
        fn reply(&self) -> (StatusCode, Vec<u8>) {
            match self {
                Self::DailyLimit => (StatusCode::TOO_MANY_REQUESTS, label_change_limit()),
                Self::Malformed => (StatusCode::BAD_REQUEST, Vec::new()),
                Self::Unauthorized => (StatusCode::UNAUTHORIZED, Vec::new()),
                Self::Failed => (StatusCode::BAD_GATEWAY, Vec::new()),
            }
        }
    }

    /// The new address is admitted only while the relay may hold its label: from just before
    /// each attempt until a definitive answer. A relay at its daily limit keeps the pending
    /// label for the next attempt, which admits the address again before it asks; a relay
    /// that calls the request malformed ends the rotation and the status says so; and any
    /// other refusal or failed answer keeps admitting it and retries soon until one settles it.
    #[test_case(LabelAnswer::DailyLimit, false, true ; "daily_limit")]
    #[test_case(LabelAnswer::Malformed, false, false ; "malformed")]
    #[test_case(LabelAnswer::Unauthorized, true, true ; "unauthorized")]
    #[test_case(LabelAnswer::Failed, true, true ; "failed")]
    #[tokio::test]
    async fn a_rotation_admits_the_new_address_only_while_the_relay_may_hold_it(
        answer: LabelAnswer,
        admitted: bool,
        kept: bool,
    ) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let device = labelled.reply(true);
            let (received, retry_received) = oneshot::channel();
            let (release, released) = oneshot::channel::<()>();
            let (status, body) = answer.reply();
            let relay = tokio::spawn(async move {
                for (method, status, body) in [("PUT ", status, body), ("GET ", StatusCode::OK, device)]
                {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    assert!(request(&mut stream).await.0.starts_with(method));
                    respond(&mut stream, status, &body).await;
                }
                if kept {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    assert!(request(&mut stream).await.0.starts_with("PUT "));
                    received.send(()).unwrap();
                    released.await.unwrap();
                    respond(&mut stream, StatusCode::NO_CONTENT, &[]).await;
                }
            });
            let connect = &labelled.connect;
            let session = labelled.running().await;
            let next = connect.store.next_label().unwrap();
            let new = next.address(HOST);

            let rotated = connect.rotate().await;

            assert_eq!(rotated.is_ok(), matches!(answer, LabelAnswer::DailyLimit));
            assert_eq!(connect.admits_host(&new), admitted);
            assert!(connect.admits_host(&labelled.address));
            assert_eq!(
                connect.store.saved_next_label().unwrap(),
                kept.then(|| next.clone())
            );
            assert_eq!(connect.status().rotation_pending.is_some(), kept);
            assert_eq!(connect.status().rotation_refused.is_some(), !kept);
            assert_eq!(
                connect.store.rotation_refusal().unwrap(),
                connect.status().rotation_refused
            );
            assert_eq!(
                session.retries_rotation(),
                matches!(answer, LabelAnswer::Failed)
            );

            let mut polling = pin!(connect.poll_device(&session));
            if kept {
                tokio::select! {
                    polled = polling.as_mut() => panic!("polled before the relay answered: {polled:?}"),
                    received = retry_received => received.unwrap(),
                }
                assert!(connect.admits_host(&new));
                release.send(()).unwrap();
            }
            polling.await.unwrap();

            assert_eq!(connect.admits_host(&new), kept);
            assert_eq!(connect.admits_host(&labelled.address), !kept);
            assert_eq!(connect.status().rotation_pending, None);
            assert_eq!(connect.store.saved_next_label().unwrap(), None);
            relay.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// A rotation the relay refused for good says so in the status across a restart, until
    /// the next rotation clears it.
    #[tokio::test]
    async fn a_refused_rotation_stays_in_the_status_until_the_next_rotation() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let mut labelled = LabelledConnect::new(&listener, None);
            let answered = answer(
                listener,
                vec![
                    ("PUT ", StatusCode::BAD_REQUEST, Vec::new()),
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                ],
            );
            labelled.running().await;
            assert!(labelled.connect.rotate().await.is_err());
            let refused = labelled.connect.status().rotation_refused.unwrap();
            assert!(refused.starts_with(ROTATION_REFUSED), "{refused}");
            assert!(refused.ends_with(ROTATE_AGAIN), "{refused}");

            labelled.restart();

            assert_eq!(labelled.connect.status().rotation_refused, Some(refused));
            labelled.running().await;
            labelled.connect.rotate().await.unwrap();
            assert_eq!(labelled.connect.status().rotation_refused, None);
            assert_eq!(labelled.connect.store.rotation_refusal().unwrap(), None);
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// A failed answer leaves open whether the relay took the new label, so no refusal after
    /// it ends the rotation, not even one that would end it otherwise: the pending label stays,
    /// its address stays admitted, the retry stays short, and a later answer that takes the
    /// label completes the swap.
    #[test_case(StatusCode::UNAUTHORIZED ; "unauthorized")]
    #[test_case(StatusCode::BAD_REQUEST ; "malformed")]
    #[tokio::test]
    async fn a_refusal_after_a_failed_answer_keeps_the_rotation(refusal: StatusCode) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let labelled = LabelledConnect::new(&listener, None);
            let answered = answer(
                listener,
                vec![
                    ("PUT ", StatusCode::BAD_GATEWAY, Vec::new()),
                    ("GET ", StatusCode::OK, labelled.reply(true)),
                    ("PUT ", refusal, Vec::new()),
                    ("GET ", StatusCode::OK, labelled.reply(true)),
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                ],
            );
            let connect = &labelled.connect;
            let session = labelled.running().await;
            assert!(connect.rotate().await.is_err());
            let next = connect.store.saved_next_label().unwrap().unwrap();
            let new = next.address(HOST);

            connect.poll_device(&session).await.unwrap();

            assert_eq!(
                connect.store.saved_next_label().unwrap().as_ref(),
                Some(&next)
            );
            assert!(connect.admits_host(&new));
            assert!(session.retries_rotation());
            assert_eq!(connect.status().rotation_refused, None);

            connect.poll_device(&session).await.unwrap();

            assert_eq!(labelled.serves(&new), (Some(new.clone()), true, true));
            assert!(!connect.admits_host(&labelled.address));
            assert_eq!(connect.store.saved_label().unwrap(), Some(next));
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// A restart after the relay took the new label, but before this server saved it, admits
    /// the new address from the start and retries soon, so a device poll whose read fails
    /// still sends the label, and a failed send waits only the short retry.
    #[tokio::test]
    async fn a_restart_mid_rotation_admits_the_new_address_and_retries_soon() {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let mut labelled = LabelledConnect::new(&listener, None);
            let next = labelled.connect.store.next_label().unwrap();
            let new = next.address(HOST);
            let answered = answer(
                listener,
                vec![
                    ("GET ", StatusCode::SERVICE_UNAVAILABLE, Vec::new()),
                    ("PUT ", StatusCode::BAD_GATEWAY, Vec::new()),
                    ("GET ", StatusCode::SERVICE_UNAVAILABLE, Vec::new()),
                    ("PUT ", StatusCode::NO_CONTENT, Vec::new()),
                ],
            );
            labelled.restart();
            let session = labelled.running().await;
            let connect = &labelled.connect;

            assert!(connect.admits_host(&new));
            assert!(connect.admits_host(&labelled.address));
            assert!(session.retries_rotation());

            connect.poll_device(&session).await.unwrap();

            assert!(connect.admits_host(&new));
            assert!(session.retries_rotation());

            connect.poll_device(&session).await.unwrap();

            assert_eq!(labelled.serves(&new), (Some(new.clone()), true, true));
            assert!(!connect.admits_host(&labelled.address));
            assert_eq!(connect.store.saved_label().unwrap(), Some(next));
            assert!(!session.retries_rotation());
            answered.await.unwrap();
        })
        .await
        .unwrap();
    }

    /// A rotation that failed outside the maintenance loop cuts its long wait short, to a
    /// retry that grows with each such failure, and without one the loop waits in full.
    #[tokio::test(start_paused = true)]
    async fn a_failed_rotation_brings_the_next_device_poll_forward() {
        let (_state, connect) = connect(ConnectState::Online);
        let relay = Url::parse(RELAY).unwrap();
        let key = Arc::new(connect.store.device_key().unwrap());
        let client = RelayClient::new(
            connect.http_client(&relay, false).await.unwrap(),
            relay.clone(),
            Arc::clone(&key),
        );
        let device = StoredDevice {
            id: key.device_id(),
            name: DEVICE_NAME.into(),
            host: HOST.into(),
            relay,
            location: None,
            label_hash: None,
        };
        let session = Session::new(client, key, device, connect.store.label().unwrap(), None);
        let stop = CancellationToken::new();
        let mut retry = Backoff::new(POLL_FIRST, POLL_LAST);

        for expected in [POLL_FIRST, POLL_FIRST * 2] {
            let started = TokioInstant::now();
            session.rotation_wake.notify_one();
            assert!(!paused(&session, RECHECK_AT_MOST, &mut retry, &stop).await);
            assert_eq!(started.elapsed(), expected);
        }
        let started = TokioInstant::now();
        assert!(!paused(&session, POLL_LAST, &mut retry, &stop).await);
        assert_eq!(started.elapsed(), POLL_LAST);
    }

    /// A rotation behind another connect change that outlasts its wait says connect is busy
    /// rather than starting late, and makes no pending label.
    #[tokio::test(start_paused = true)]
    async fn a_rotation_behind_a_long_change_says_connect_is_busy() {
        let (_state, connect) = connect(ConnectState::Online);
        let _control = Arc::clone(&connect.control).lock_owned().await;
        let started = TokioInstant::now();

        let refusal = connect.rotate().await.unwrap_err();

        assert!(matches!(refusal, ConnectRefusal::Busy), "{refusal}");
        assert_eq!(refusal.to_string(), CONNECT_BUSY);
        assert_eq!(refusal.status(), StatusCode::CONFLICT);
        assert_eq!(started.elapsed(), ROTATE_CONTROL_WAIT);
        assert_eq!(connect.store.saved_next_label().unwrap(), None);
    }

    fn link_hub(state: &Path) -> LinkHub {
        let devices = Devices::load(
            &state.join(SERVE_DIRECTORY),
            CancellationToken::new(),
            Timestamp::now(),
        )
        .unwrap();
        let auth = Arc::new(Auth::new(Secret::generate().unwrap(), devices));
        LinkHub::open(state, auth, CancellationToken::new()).unwrap()
    }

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
            connect.store.device_key().unwrap();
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
                        label_set: true,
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

    #[test_case(ErrorCode::WorkRequired, StatusCode::BAD_REQUEST, false ; "work_required")]
    #[test_case(ErrorCode::Banned, StatusCode::FORBIDDEN, true ; "banned")]
    #[test_case(ErrorCode::RegistrationClosed, StatusCode::SERVICE_UNAVAILABLE, true ; "registration_closed")]
    #[test_case(ErrorCode::RegistrationQuota, StatusCode::TOO_MANY_REQUESTS, true ; "registration_quota")]
    #[tokio::test]
    async fn only_a_request_for_work_proves_the_relay_never_saw_the_key(
        code: ErrorCode,
        status: StatusCode,
        kept: bool,
    ) {
        timeout(TEST_BUDGET, async {
            let (_state, connect) = connect(ConnectState::Off);
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let relay = format!("http://{}", listener.local_addr().unwrap())
                .parse()
                .unwrap();
            connect.store.device_key().unwrap();
            connect
                .store
                .save_registration(Some(&PendingRegistration {
                    relay,
                    location: None,
                    sent: true,
                }))
                .unwrap();
            connect.store.retire(NOW).unwrap();
            let requests = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(request(&mut stream).await.0.starts_with("DELETE "));
                respond(&mut stream, StatusCode::NOT_FOUND, &[]).await;
                let (mut stream, _) = listener.accept().await.unwrap();
                let (headers, body) = request(&mut stream).await;
                assert!(headers.starts_with(&format!("POST {PATH_DEVICES} ")));
                let registration: RegisterRequest = serde_json::from_slice(&body).unwrap();
                assert!(registration.work.is_none());
                let refusal = serde_json::to_vec(&ErrorBody {
                    code,
                    reason: None,
                    contact: None,
                    message: NEW_KEY_REFUSED.into(),
                })
                .unwrap();
                respond(&mut stream, status, &refusal).await;
            });
            assert_eq!(connect.retry_retirements().await.unwrap(), kept);
            assert_eq!(connect.store.has_retirements().unwrap(), kept);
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
        /// How the relay answers a known key that sends neither work nor a
        /// label, in place of its device.
        refuse_checks: Arc<Mutex<Option<StatusCode>>>,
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
            let refuse_checks = Arc::new(Mutex::new(None));
            let refusing = Arc::clone(&refuse_checks);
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
                        let refusal = *refusing.lock().unwrap();
                        if let Some(status) = refusal
                            && registration.work.is_none()
                            && registration.label_hash.is_none()
                        {
                            let body = if status == StatusCode::BAD_REQUEST {
                                serde_json::to_vec(&ErrorBody {
                                    code: ErrorCode::WorkRequired,
                                    reason: None,
                                    contact: None,
                                    message: NEW_KEY_REFUSED.into(),
                                })
                                .unwrap()
                            } else {
                                Vec::new()
                            };
                            respond(&mut stream, status, &body).await;
                            continue;
                        }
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
                            label_set: true,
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
                refuse_checks,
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
                        http3: true,
                        direct: false,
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
                        http3: true,
                        direct: false,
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
            assert!(!connect.retry_retirements().await.unwrap());
            first.client.device().await.unwrap();
            connect.store.retire_kept(NOW).unwrap();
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

    /// Hosted connect over `state`, at the locations `eu` and `us` serve.
    fn hosted(state: &Path, eu: &RegistrationRelay, us: &RegistrationRelay) -> Connect {
        Connect::with_locations(
            Some(ConnectConfig {
                enabled: false,
                relay: RelayChoice::Hosted(LocationChoice::Auto),
                device_zone: DEFAULT_DEVICE_ZONE.into(),
                http3: true,
                direct: false,
            }),
            RelayNetwork::default(),
            state,
            None,
            vec![eu.location.clone(), us.location.clone()],
        )
    }

    fn kept_locations(connect: &Connect) -> Vec<String> {
        connect
            .status()
            .kept
            .into_iter()
            .map(|kept| kept.location)
            .collect()
    }

    #[test_case(false; "while_running")]
    #[test_case(true; "after_a_restart_between_the_two_moves")]
    #[tokio::test]
    async fn moving_back_restores_the_kept_device(restart: bool) {
        timeout(TEST_BUDGET, async {
            let mut eu = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let us = RegistrationRelay::start(&HOSTED_LOCATIONS[1], true, false).await;
            let state = private_state();
            let connect = hosted(state.path(), &eu, &us);
            let first = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            let label = connect.store.label().unwrap();
            let moved = connect
                .register(&RelayChoice::Hosted(LocationChoice::Us))
                .await
                .unwrap();
            assert_ne!(moved.device.id, first.device.id);
            assert_eq!(
                connect.status().kept,
                [ConnectKept {
                    location: EU_LOCATION_ID.into(),
                    host: label.address(&first.device.host),
                }]
            );
            assert!(!connect.retry_retirements().await.unwrap());
            let connect = if restart {
                hosted(state.path(), &eu, &us)
            } else {
                connect
            };
            assert_eq!(kept_locations(&connect), [EU_LOCATION_ID]);
            while eu.registrations.try_recv().is_ok() {}

            let back = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();

            assert_eq!(back.device, first.device);
            assert_eq!(back.key.public_key(), first.key.public_key());
            assert_eq!(connect.store.label().unwrap(), label);
            assert_eq!(eu.registrations.try_recv().unwrap(), first.key.public_key());
            assert!(eu.registrations.try_recv().is_err());
            assert_eq!(kept_locations(&connect), [US_LOCATION_ID]);
            assert!(!connect.retry_retirements().await.unwrap());
        })
        .await
        .unwrap();
    }

    #[test_case(StatusCode::GONE; "revoked")]
    #[test_case(StatusCode::BAD_REQUEST; "forgotten")]
    #[tokio::test]
    async fn a_kept_device_the_relay_lost_is_retired_and_replaced(answer: StatusCode) {
        timeout(TEST_BUDGET, async {
            let eu = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let us = RegistrationRelay::start(&HOSTED_LOCATIONS[1], true, false).await;
            let state = private_state();
            let connect = hosted(state.path(), &eu, &us);
            let first = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            connect
                .register(&RelayChoice::Hosted(LocationChoice::Us))
                .await
                .unwrap();
            *eu.refuse_checks.lock().unwrap() = Some(answer);

            let back = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();

            assert_ne!(back.device.id, first.device.id);
            assert!(connect.status().suspended.is_none());
            assert!(connect.store.suspension().is_none());
            let retiring = connect.store.retirements().unwrap();
            assert_eq!(retiring.len(), 1);
            assert_eq!(retiring[0].id, first.device.id);
            assert_eq!(kept_locations(&connect), [US_LOCATION_ID]);
        })
        .await
        .unwrap();
    }

    #[test_case((); "relay_unavailable")]
    #[tokio::test]
    async fn a_failed_check_of_the_kept_device_changes_nothing(_: ()) {
        timeout(TEST_BUDGET, async {
            let eu = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let us = RegistrationRelay::start(&HOSTED_LOCATIONS[1], true, false).await;
            let state = private_state();
            let connect = hosted(state.path(), &eu, &us);
            let first = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            let moved = connect
                .register(&RelayChoice::Hosted(LocationChoice::Us))
                .await
                .unwrap();
            *eu.refuse_checks.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);

            assert!(
                connect
                    .register(&RelayChoice::Hosted(LocationChoice::Eu))
                    .await
                    .is_err()
            );

            assert_eq!(connect.store.device().unwrap().unwrap(), moved.device);
            assert_eq!(connect.store.kept_locations().unwrap(), [EU_LOCATION_ID]);
            assert!(connect.store.retirements().unwrap().is_empty());
            *eu.refuse_checks.lock().unwrap() = None;
            let back = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            assert_eq!(back.device, first.device);
        })
        .await
        .unwrap();
    }

    #[test_case((); "hosted_device")]
    #[tokio::test]
    async fn forgetting_retires_the_kept_devices_too(_: ()) {
        timeout(TEST_BUDGET, async {
            let eu = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let us = RegistrationRelay::start(&HOSTED_LOCATIONS[1], true, false).await;
            let state = private_state();
            let connect = hosted(state.path(), &eu, &us);
            let first = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            let moved = connect
                .register(&RelayChoice::Hosted(LocationChoice::Us))
                .await
                .unwrap();

            let forgotten = connect.forget().await.unwrap();

            assert!(forgotten.retirement_queued);
            assert!(forgotten.kept.is_empty());
            let mut retiring: Vec<_> = connect
                .store
                .retirements()
                .unwrap()
                .into_iter()
                .map(|device| device.id)
                .collect();
            retiring.sort();
            let mut expected = vec![first.device.id, moved.device.id];
            expected.sort();
            assert_eq!(retiring, expected);
            assert!(connect.store.kept_locations().unwrap().is_empty());
            assert!(!connect.retry_retirements().await.unwrap());
        })
        .await
        .unwrap();
    }

    #[test_case((); "hosted_to_own")]
    #[tokio::test]
    async fn moving_to_an_own_relay_retires_the_hosted_device(_: ()) {
        timeout(TEST_BUDGET, async {
            let eu = RegistrationRelay::start(&HOSTED_LOCATIONS[0], true, false).await;
            let us = RegistrationRelay::start(&HOSTED_LOCATIONS[1], true, false).await;
            let state = private_state();
            let connect = hosted(state.path(), &eu, &us);
            let first = connect
                .register(&RelayChoice::Hosted(LocationChoice::Eu))
                .await
                .unwrap();
            let own = connect
                .register(&RelayChoice::Own(us.location.relay.parse().unwrap()))
                .await;

            // The fake relay names a hosted host, which an own relay's zone refuses.
            assert!(own.is_err_and(|error| matches!(error, ConnectFailure::DeviceHost)));

            assert!(connect.store.kept_locations().unwrap().is_empty());
            let retiring = connect.store.retirements().unwrap();
            assert_eq!(retiring.len(), 1);
            assert_eq!(retiring[0].id, first.device.id);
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
                        http3: true,
                        direct: false,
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
                label_hash: Some(connect.store.label().unwrap().hash()),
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
                label_set: true,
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
                let sent: RegisterRequest = serde_json::from_slice(&original_body).unwrap();
                let recovery: RegisterRequest = serde_json::from_slice(&body).unwrap();
                assert_eq!(recovery.public_key, sent.public_key);
                assert_eq!(recovery.label_hash, None);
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
            let label_hash = Label::generate().unwrap().hash();
            let sent_hash = label_hash.clone();
            let original = tokio::spawn(async move { sending.register(&sent_hash).await });
            seen.await.unwrap();
            connect.store.retire(NOW).unwrap();
            assert!(!connect.retry_retirements().await.unwrap());
            assert!(connect.store.retirements().unwrap().is_empty());
            original.await.unwrap().unwrap();
            assert!(matches!(
                client.register(&label_hash).await,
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
            http3: true,
            direct: false,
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

    /// A registration still waiting for the relay, as it does while the
    /// device solves its proof of work, holds nothing that enabling again
    /// waits on, so that answers within its own wait.
    #[test_case((); "enable_during_registration")]
    #[tokio::test(start_paused = true)]
    async fn enabling_while_a_registration_waits_answers_within_its_wait(_: ()) {
        let relay = StdTcpListener::bind(LOOPBACK).unwrap();
        let state = private_state();
        let config = ConnectConfig {
            enabled: true,
            relay: RelayChoice::Own(
                format!("http://{}", relay.local_addr().unwrap())
                    .parse()
                    .unwrap(),
            ),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
            http3: true,
            direct: false,
        };
        let connect = Arc::new(Connect::new(
            Some(config),
            RelayNetwork::default(),
            state.path(),
            None,
        ));
        let stop = CancellationToken::new();
        connect.serve(Router::new(), stop.clone(), Handle::current());
        connect
            .status
            .subscribe()
            .wait_for(|status| status.device_id.is_some())
            .await
            .unwrap();

        let status = timeout(ENABLE_WAIT + BEFORE_DEADLINE, connect.enable())
            .await
            .unwrap()
            .unwrap();

        assert_eq!(status.state, ConnectState::Registering);
        assert_eq!(status.tunnel_error, None);
        stop.cancel();
    }

    #[test_case((); "legacy_adoption")]
    #[tokio::test]
    async fn forgetting_a_legacy_hosted_device_preserves_its_adopted_location(_: ()) {
        let state = private_state();
        let config = ConnectConfig {
            enabled: false,
            relay: RelayChoice::Hosted(LocationChoice::Auto),
            device_zone: DEFAULT_DEVICE_ZONE.into(),
            http3: true,
            direct: false,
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
                label_hash: Some(seed.store.label().unwrap().hash()),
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
            label_hash: Some(connect.store.label().unwrap().hash()),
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
                label_hash: Some(connect.store.label().unwrap().hash()),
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
            label_hash: None,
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
            http3: true,
            direct: false,
        };
        let connect = Connect::new(
            Some(config),
            RelayNetwork::default(),
            directory.path(),
            None,
        );
        connect.status.send_modify(|status| {
            status.state = state;
            status.host = Some(ADDRESS.to_owned());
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
            label_hash: None,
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

    #[test_case(ConnectState::Online, ADDRESS, true ; "its_address")]
    #[test_case(ConnectState::Connecting, ADDRESS, true ; "its_address_while_redialling")]
    #[test_case(ConnectState::Online, "AAAAAAAAAAAAAAAAAAAAAAAAAA.QUIET-otter-7f3k.d.caudra.net:443", true ; "its_address_on_the_https_port")]
    #[test_case(ConnectState::Online, "aaaaaaaaaaaaaaaaaaaaaaaaaa.quiet-otter-7f3k.d.caudra.net:8443", false ; "another_port")]
    #[test_case(ConnectState::Online, "aaaaaaaaaaaaaaaaaaaaaaaaaa.quiet-otter-7f3k.d.caudra.net:", false ; "an_empty_port")]
    #[test_case(ConnectState::Online, HOST, false ; "the_bare_device_host")]
    #[test_case(ConnectState::Online, "QUIET-otter-7f3k.d.caudra.net:443", false ; "the_bare_device_host_on_the_https_port")]
    #[test_case(ConnectState::Online, "bbbbbbbbbbbbbbbbbbbbbbbbbb.quiet-otter-7f3k.d.caudra.net", false ; "another_label")]
    #[test_case(ConnectState::Online, "localhost", false ; "localhost")]
    #[test_case(ConnectState::Online, "127.0.0.1", false ; "loopback")]
    #[test_case(ConnectState::Online, "other-otter.d.caudra.net", false ; "another_device")]
    #[test_case(ConnectState::Off, ADDRESS, false ; "while_off")]
    fn the_tunnel_answers_its_own_host_alone(state: ConnectState, field: &str, admitted: bool) {
        let (_directory, connect) = connect(state);

        assert_eq!(connect.admits_host(field), admitted);
    }

    #[test_case(ConnectState::Online, Some(ADDRESS) ; "online")]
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

    #[tokio::test]
    async fn a_relay_that_predates_labels_stops_setup_and_says_so() {
        let (_directory, connect) = connect(ConnectState::Off);
        let listener = TcpListener::bind(LOOPBACK).await.unwrap();
        let relay = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let key = connect.store.device_key().unwrap();
        connect
            .store
            .save_device(&StoredDevice {
                id: key.device_id(),
                name: DEVICE_NAME.into(),
                host: HOST.into(),
                relay: relay.clone(),
                location: None,
                label_hash: None,
            })
            .unwrap();
        let answer = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert!(request(&mut stream).await.0.starts_with("PUT "));
            respond(&mut stream, StatusCode::NOT_FOUND, &[]).await;
        });

        let refused = connect.register(&RelayChoice::Own(relay)).await;

        answer.await.unwrap();
        let Err(error) = refused else {
            panic!("a relay without labels gave this server an address");
        };
        assert!(error.registration_refused(), "{error}");
        connect.failed(&error);
        assert_eq!(
            connect.status().tunnel_error,
            Some(ConnectError::RelayTooOld.to_string())
        );
        assert_eq!(connect.store.device().unwrap().unwrap().label_hash, None);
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
                label_hash: Some(connect.store.label().unwrap().hash()),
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
            label_hash: None,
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
            status.tunnel_online(TunnelTransport::Quic, Http3State::On);
        } else {
            status.tunnel_online(TunnelTransport::Quic, Http3State::On);
            assert_eq!(status.tunnel_error, None);
            assert_eq!(status.certificate_error.as_deref(), Some(CERTIFICATE_ERROR));
            status.certificate_progress(Some(VALID_UNTIL), None);
        }
        assert_eq!(status.tunnel_error, None);
        assert_eq!(status.certificate_error, None);
        assert_eq!(status.state, ConnectState::Online);
    }

    #[test_case(false, TunnelTransport::WebSocket, &[] ; "direct_off")]
    #[test_case(true, TunnelTransport::WebSocket, &[DirectMissing::TunnelNotQuic] ; "websocket_tunnel")]
    #[test_case(true, TunnelTransport::Quic, &[DirectMissing::RelayUnreported, DirectMissing::NoIpv6] ; "quic_tunnel")]
    fn status_says_why_direct_lacks_a_public_address(
        direct: bool,
        transport: TunnelTransport,
        said: &[DirectMissing],
    ) {
        let (_directory, connect) = connect(ConnectState::Online);
        connect.status.send_modify(|status| {
            status.direct = direct;
            status.tunnel_online(transport, Http3State::On);
        });
        connect
            .direct_missing
            .send_replace(vec![DirectMissing::RelayUnreported, DirectMissing::NoIpv6]);

        assert_eq!(connect.status().direct_missing, said);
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
