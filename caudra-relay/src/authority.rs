//! The device authority: name bindings, quotas, certificate orders, renewal windows and
//! revocation, behind the signed device API. A relay with a local issuer runs it in process. A
//! split deployment runs it in `caudra-relay issuer`, which only the pinned relay reaches and
//! which checks every device signature itself, so a relay that forwards a request cannot forge
//! or replay one.

use std::{
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    extract::{FromRequestParts, Path, State},
    http::{StatusCode, request::Parts},
    routing::{get, post, put},
};
use caudra_connect::{
    Verifier,
    api::{
        CertificateOrder, CertificateState, CertificateStatus, Device, LabelRequest, PATH_DEVICES,
        PATH_REGISTER_CHALLENGE, RegisterRequest, RegistrationChallenge, SuspensionReason,
        certificate_path, device_path, label_path,
    },
    label::{redact, wildcard},
    signing::MAX_FUTURE_SKEW_SECS,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::time::{Instant, interval, timeout};
use tokio_util::task::TaskTracker;
use tracing::{error, info, warn};

use crate::{
    abuse::{AUTO_SUSPEND_MAX_PER_HOUR, Abuse, AlertWebhook, DEFAULT_ABUSE_CONTACT},
    api::{ApiError, SignedRequest},
    certificates::{check_csr, decode_csr, issue, leaf},
    config::{Limits, RelayConfig},
    issuer::{IssueError, Issuer, Revoker},
    metrics::write_metric,
    registration_work::{self, DEFAULT_REGISTRATION_WORK_BITS},
    registry::{
        AbuseAction, Applicant, CappedDevice, Changes, DeviceRecord, FailedOrder, FlaggedDevice,
        Hit, OrderLimits, OrderRequest, Registrant, RegistrationLimits, Registry, RegistryError,
        Reported, Work, reason_label,
    },
    secret::Secret,
    throttle::ClientKey,
    unix_now,
};

/// Where the relay asks for the devices changed since its cursor, which also reports the
/// devices it saw online.
pub(crate) const PATH_SYNC: &str = "/v1/relay/sync";
/// The client address the relay saw, for per-network quotas. Only the relay sets it: it never
/// forwards a device's header by this name, and only the pinned relay reaches a remote issuer.
pub(crate) const HEADER_CLIENT: &str = "caudra-relay-client";
/// How long an order request waits for a fast CA before it answers `pending`.
const ORDER_ANSWER_WAIT: Duration = Duration::from_secs(5);
const EXPIRY_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// How often revocations the CA has not confirmed yet are sent again.
const REVOCATION_RETRY_INTERVAL: Duration = Duration::from_secs(5 * 60);
const PAUSED_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const ID: &str = "{id}";
const RESTARTED: &str = "the issuer restarted before the order finished";
const NO_CLIENT: &str = "the relay named no client address";

/// What the authority enforces, and the zone it names devices in.
#[derive(Debug, Clone)]
pub struct AuthorityConfig {
    pub device_zone: String,
    pub registrations: RegistrationLimits,
    /// Orders that do not renew, per device and across all devices in any 7 days.
    pub orders: OrderLimits,
    /// Devices unseen for this long are expired and their names retired.
    pub inactive_after: Duration,
    /// The zero bits a new device key's registration work needs.
    pub work_bits: u8,
    /// Seals registration challenges. Without one, each start makes a key of its own.
    pub work_key: Option<Secret>,
    /// Where a suspended device's owner appeals.
    pub abuse_contact: String,
    pub abuse_webhook: Option<AlertWebhook>,
}

impl From<&RelayConfig> for AuthorityConfig {
    fn from(config: &RelayConfig) -> Self {
        Self::new(
            config.device_zone.clone(),
            &config.limits,
            config.inactive_after,
        )
    }
}

impl AuthorityConfig {
    pub fn new(device_zone: String, limits: &Limits, inactive_after: Duration) -> Self {
        Self {
            device_zone,
            registrations: RegistrationLimits {
                per_ip: limits.registrations_per_ip_per_day,
                total: limits.registrations_per_day,
            },
            orders: OrderLimits {
                per_device: limits.orders_per_week,
                total: limits.new_certificates_per_week,
            },
            inactive_after,
            work_bits: DEFAULT_REGISTRATION_WORK_BITS,
            work_key: None,
            abuse_contact: DEFAULT_ABUSE_CONTACT.to_owned(),
            abuse_webhook: None,
        }
    }

    /// `<name>.<location>.<device zone>`, or `<name>.<device zone>` without a location.
    pub(crate) fn device_host(&self, name: &str, location: &str) -> String {
        format!("{name}.{}", self.location_zone(location))
    }

    /// `<location>.<device zone>`, or the device zone without a location.
    pub(crate) fn location_zone(&self, location: &str) -> String {
        match location {
            "" => self.device_zone.clone(),
            location => format!("{location}.{}", self.device_zone),
        }
    }
}

/// The location of the relay a request came through, which only the authority's listener
/// sets: from the pin of the relay's certificate on a remote issuer, and empty in process.
/// Never read from a request's body or headers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RelayLocation(pub String);

/// What the relay reports when it asks for the devices that changed.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SyncRequest {
    /// Devices with a tunnel open, which count as seen.
    pub seen: Vec<String>,
    /// The cursor of the relay's last answer, or 0 for every device.
    pub since: u64,
    /// Devices the relay refused client networks for since its last sync.
    #[serde(default)]
    pub capped: Vec<CappedDevice>,
    /// Devices that reached the relay's review threshold of client networks since its last
    /// sync.
    #[serde(default)]
    pub flagged: Vec<FlaggedDevice>,
}

/// What the authority answers a relay's sync.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SyncAnswer {
    #[serde(flatten)]
    pub changes: Changes,
    /// The zone the location's devices live under, which must be the relay's device zone.
    /// Empty from an authority that predates locations, which answers only for no location.
    #[serde(default)]
    pub device_zone: String,
    /// The devices of the request's flags that the authority recorded, which excludes devices
    /// of other locations. Empty from an authority that predates flags, so the relay keeps
    /// them pending.
    #[serde(default)]
    pub flags_recorded: Vec<String>,
}

pub struct Authority {
    config: AuthorityConfig,
    registry: Registry,
    issuer: Arc<dyn Issuer>,
    verifier: Verifier,
    work_key: Secret,
    abuse: Abuse,
    /// Certificate orders and CA revocations in flight, which a shutdown drains.
    tasks: TaskTracker,
    certificates_issued: AtomicU64,
    certificates_failed: AtomicU64,
}

impl Authority {
    /// Fails the orders a previous run left pending, so their devices can order again. Refuses
    /// requests signed before it started, which a previous run may have accepted already.
    pub async fn start(
        config: AuthorityConfig,
        registry: Registry,
        issuer: Arc<dyn Issuer>,
    ) -> Result<Arc<Self>, RegistryError> {
        registry.fail_pending_orders(RESTARTED).await?;
        let not_before = unix_now().saturating_sub(MAX_FUTURE_SKEW_SECS);
        let work_key = match config.work_key.clone() {
            Some(key) => key,
            None => Secret::random().map_err(|_| RegistryError::Random)?,
        };
        let paused = registry.auto_suspend_paused().await?;
        Ok(Arc::new(Self {
            abuse: Abuse::start(config.abuse_webhook.clone(), paused),
            work_key,
            config,
            registry,
            issuer,
            verifier: Verifier::new().refusing_before(not_before),
            tasks: TaskTracker::new(),
            certificates_issued: AtomicU64::new(0),
            certificates_failed: AtomicU64::new(0),
        }))
    }

    /// The signed device API, which answers only requests the relay forwards, and the sync.
    pub(crate) fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route(PATH_DEVICES, post(register))
            .route(PATH_REGISTER_CHALLENGE, post(challenge))
            .route(&device_path(ID), get(device).delete(forget))
            .route(&certificate_path(ID), post(order).get(certificate))
            .route(&label_path(ID), put(set_label))
            .route(PATH_SYNC, post(sync))
            .with_state(Arc::clone(self))
    }

    /// Retires devices unseen for the configured time, every hour, for good, and sends the CA
    /// the revocations it has not confirmed yet, every few minutes. Reads every minute whether
    /// an operator paused or resumed automatic suspensions.
    pub async fn maintain(self: Arc<Self>) {
        let mut expiry = interval(EXPIRY_INTERVAL);
        let mut revocations = interval(REVOCATION_RETRY_INTERVAL);
        let mut paused = interval(PAUSED_REFRESH_INTERVAL);
        loop {
            tokio::select! {
                _ = expiry.tick() => self.expire().await,
                _ = paused.tick() => {
                    if let Err(error) = self.refresh_paused().await {
                        warn!(%error, "reading whether automatic suspensions are paused failed");
                    }
                }
                _ = revocations.tick() => {
                    if let Err(error) = revoke_queued(&self.registry, self.issuer.as_ref(), None).await {
                        warn!(%error, "reading the queued CA revocations failed");
                    }
                }
            }
        }
    }

    async fn expire(&self) {
        let now = unix_now();
        let cutoff = now.saturating_sub(self.config.inactive_after.as_secs());
        match self.registry.expire(cutoff, now).await {
            Ok(names) if !names.is_empty() => {
                info!(expired = names.len(), "retired inactive devices");
            }
            Ok(_) => {}
            Err(error) => warn!(%error, "expiring inactive devices failed"),
        }
    }

    /// Sends the CA the device's queued revocations in the background, which a shutdown drains.
    fn revoke_in_background(self: &Arc<Self>, device: String) {
        let authority = Arc::clone(self);
        self.tasks.spawn(async move {
            let revoked =
                revoke_queued(&authority.registry, authority.issuer.as_ref(), Some(device)).await;
            if let Err(error) = revoked {
                warn!(%error, "reading the queued CA revocations failed");
            }
        });
    }

    /// Waits for the orders in flight to finish.
    pub async fn drain(&self) {
        self.tasks.close();
        self.tasks.wait().await;
    }

    pub fn render_metrics(&self) -> String {
        let mut text = String::new();
        write_metric(
            &mut text,
            "caudra_relay_tracked_nonces",
            "gauge",
            self.verifier.tracked() as u64,
        );
        for (name, counter) in [
            (
                "caudra_relay_certificates_issued_total",
                &self.certificates_issued,
            ),
            (
                "caudra_relay_certificates_failed_total",
                &self.certificates_failed,
            ),
        ] {
            write_metric(&mut text, name, "counter", counter.load(Ordering::Relaxed));
        }
        self.abuse.render(&mut text);
        text
    }

    pub(crate) fn config(&self) -> &AuthorityConfig {
        &self.config
    }

    pub(crate) fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Records `hit`, suspending its device unless the breaker holds automatic suspensions,
    /// and tells the operator. `None` when the registry had recorded it already.
    pub(crate) async fn report(
        self: &Arc<Self>,
        hit: Hit,
    ) -> Result<Option<Reported>, RegistryError> {
        let Some(reported) = self
            .registry
            .report(hit, AUTO_SUSPEND_MAX_PER_HOUR, unix_now())
            .await?
        else {
            return Ok(None);
        };
        let event = &reported.event;
        if reported.tripped {
            error!(
                max_per_hour = AUTO_SUSPEND_MAX_PER_HOUR,
                device = event.device_id,
                "too many automatic suspensions in an hour, pausing them until `caudra-relay issuer abuse resume`"
            );
        }
        if reported.held {
            self.abuse.set_paused(true);
        }
        if event.action == AbuseAction::Suspended {
            warn!(
                device = event.device_id,
                name = event.name,
                source = event.source.label(),
                reason = reason_label(event.reason),
                detail = %redact(&event.detail),
                "suspended a device"
            );
        }
        self.abuse.record(event);
        if reported.queued > 0 {
            self.revoke_in_background(event.device_id.clone());
        }
        Ok(Some(reported))
    }

    /// Reads whether automatic suspensions are paused, which an operator may have changed.
    pub(crate) async fn refresh_paused(&self) -> Result<bool, RegistryError> {
        let paused = self.registry.auto_suspend_paused().await?;
        self.abuse.set_paused(paused);
        Ok(paused)
    }

    fn suspended(&self, reason: SuspensionReason) -> ApiError {
        ApiError::Suspended {
            reason,
            contact: self.config.abuse_contact.clone(),
        }
    }

    /// The locations of live devices that `served` lacks, each with how many it holds.
    pub(crate) async fn stranded(
        &self,
        served: &[String],
    ) -> Result<Vec<(String, u64)>, RegistryError> {
        let mut live = self.registry.live_devices_by_location().await?;
        live.retain(|(location, _)| !served.contains(location));
        Ok(live)
    }

    #[cfg(test)]
    pub(crate) fn tracked_nonces(&self) -> usize {
        self.verifier.tracked()
    }

    #[cfg(test)]
    pub(crate) async fn alerts_delivered(&self, count: u64) {
        self.abuse.delivered(count).await;
    }

    fn device_json(&self, device: DeviceRecord) -> Json<Device> {
        let now = unix_now();
        Json(Device {
            host: self.config.device_host(&device.name, &device.location),
            label_set: device.label_hash.is_some(),
            id: device.id,
            name: device.name,
            client_networks_capped_until: device.capped_until.filter(|&until| until > now),
        })
    }

    /// The device named in the path, once `request` proves to be signed by its key. A device
    /// of another location is unknown here.
    async fn signed_device(
        &self,
        request: &SignedRequest,
        id: String,
        location: String,
    ) -> Result<DeviceRecord, ApiError> {
        let device = self
            .registry
            .device(id)
            .await?
            .filter(|device| device.location == location)
            .ok_or(ApiError::UnknownDevice)?;
        request.verify(&self.verifier, &device.public_key)?;
        if device.revoked {
            return Err(match device.suspended {
                Some(reason) => self.suspended(reason),
                None => ApiError::Revoked,
            });
        }
        self.registry
            .touch(vec![device.id.clone()], location, unix_now())
            .await?;
        Ok(device)
    }
}

/// The client address in [`HEADER_CLIENT`].
struct ForwardedClient(ClientKey);

impl<S: Send + Sync> FromRequestParts<S> for ForwardedClient {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        parts
            .headers
            .get(HEADER_CLIENT)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<IpAddr>().ok())
            .map(|ip| Self(ClientKey::new(ip)))
            .ok_or_else(|| ApiError::Body(NO_CLIENT.to_owned()))
    }
}

async fn register(
    State(authority): State<Arc<Authority>>,
    Extension(RelayLocation(location)): Extension<RelayLocation>,
    ForwardedClient(client): ForwardedClient,
    request: SignedRequest,
) -> Result<Json<Device>, ApiError> {
    let body: RegisterRequest = request.json()?;
    let limits = authority.config.registrations;
    let now = unix_now();
    let registrant = authority
        .registry
        .check_registration(
            body.public_key.device_id(),
            location.clone(),
            client.clone(),
            limits,
            now,
        )
        .await?;
    request.verify(&authority.verifier, &body.public_key)?;
    let work = match registrant {
        Registrant::Known(DeviceRecord {
            suspended: Some(reason),
            ..
        }) => return Err(authority.suspended(reason)),
        Registrant::Known(_) | Registrant::Foreign => Work::Missing,
        Registrant::New if body.label_hash.is_none() && body.work.is_some() => {
            return Err(ApiError::LabelRequired);
        }
        Registrant::New => {
            let spent = registration_work::check(
                &authority.work_key,
                &location,
                body.work.as_ref(),
                &body.public_key,
                authority.config.work_bits,
                now,
            )?;
            Work::Spent(spent)
        }
    };
    let applicant = Applicant {
        public_key: body.public_key,
        label_hash: body.label_hash,
    };
    let device = authority
        .registry
        .register(applicant, location, client, limits, work, now)
        .await?;
    Ok(authority.device_json(device))
}

/// A registration challenge sealed for the location of the relay that asked. Any client may
/// fetch one, as only the work on it proves anything.
async fn challenge(
    State(authority): State<Arc<Authority>>,
    Extension(RelayLocation(location)): Extension<RelayLocation>,
) -> Result<Json<RegistrationChallenge>, ApiError> {
    let challenge = registration_work::challenge(
        &authority.work_key,
        &location,
        authority.config.work_bits,
        unix_now(),
    )
    .map_err(|_| RegistryError::Random)?;
    Ok(Json(challenge))
}

async fn device(
    State(authority): State<Arc<Authority>>,
    Extension(RelayLocation(location)): Extension<RelayLocation>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<Json<Device>, ApiError> {
    let device = authority.signed_device(&request, id, location).await?;
    Ok(authority.device_json(device))
}

/// Sets or replaces the hash of the label a live device answers at.
async fn set_label(
    State(authority): State<Arc<Authority>>,
    Extension(RelayLocation(location)): Extension<RelayLocation>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<StatusCode, ApiError> {
    let device = authority.signed_device(&request, id, location).await?;
    let body: LabelRequest = request.json()?;
    if !authority
        .registry
        .set_label(device.id.clone(), body.label_hash, unix_now())
        .await?
    {
        return Err(ApiError::Revoked);
    }
    info!(device = device.id, name = device.name, "device label set");
    Ok(StatusCode::NO_CONTENT)
}

async fn forget(
    State(authority): State<Arc<Authority>>,
    Extension(RelayLocation(location)): Extension<RelayLocation>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<StatusCode, ApiError> {
    let device = authority.signed_device(&request, id, location).await?;
    let queued = authority
        .registry
        .revoke(device.id.clone(), unix_now())
        .await?;
    info!(
        device = device.id,
        name = device.name,
        queued,
        "device revoked"
    );
    if queued > 0 {
        authority.revoke_in_background(device.id);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn order(
    State(authority): State<Arc<Authority>>,
    Extension(RelayLocation(location)): Extension<RelayLocation>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<(StatusCode, Json<CertificateStatus>), ApiError> {
    let device = authority.signed_device(&request, id, location).await?;
    let order: CertificateOrder = request.json()?;
    let csr = decode_csr(&order.csr)?;
    let host = wildcard(&authority.config.device_host(&device.name, &device.location));
    let key_hash = check_csr(&csr, &host)?;
    if !authority.issuer.ready() {
        return Err(ApiError::IssuerUnavailable);
    }
    let request = OrderRequest {
        device: device.id.clone(),
        key_hash,
        replaces: order.replaces.clone(),
    };
    let limits = authority.config.orders;
    let row = match authority
        .registry
        .begin_order(request.clone(), limits, unix_now())
        .await
    {
        Err(RegistryError::TooEarly) => {
            let replaces = order.replaces.as_deref().unwrap_or_default();
            if !renewal_moved_earlier(&authority, &device.id, replaces).await? {
                return Err(RegistryError::TooEarly.into());
            }
            authority
                .registry
                .begin_order(request, limits, unix_now())
                .await?
        }
        begun => begun?,
    };
    let ordering = authority.tasks.spawn(run_order(
        Arc::clone(&authority),
        row,
        device.id.clone(),
        host,
        csr,
        order.replaces,
    ));
    let _ = timeout(ORDER_ANSWER_WAIT, ordering).await;
    let status = authority
        .registry
        .certificate(device.id)
        .await?
        .ok_or(ApiError::NoCertificate)?;
    let code = match status.state {
        CertificateState::Pending => StatusCode::ACCEPTED,
        CertificateState::Issued
        | CertificateState::Failed
        | CertificateState::Revoked
        | CertificateState::Unknown => StatusCode::OK,
    };
    Ok((code, Json(status)))
}

async fn run_order(
    authority: Arc<Authority>,
    row: i64,
    device: String,
    host: String,
    csr: Vec<u8>,
    replaces: Option<String>,
) {
    let started = Instant::now();
    let outcome = issue(authority.issuer.as_ref(), &host, &csr, replaces.as_deref()).await;
    let counter = match outcome.is_ok() {
        true => &authority.certificates_issued,
        false => &authority.certificates_failed,
    };
    counter.fetch_add(1, Ordering::Relaxed);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let renewal = replaces.is_some();
    match &outcome {
        Ok(issued) => info!(
            device,
            cert_id = issued.cert_id,
            renewal,
            duration_ms,
            "certificate issued"
        ),
        Err(error) => warn!(device, %error, renewal, duration_ms, "certificate order failed"),
    }
    let outcome = outcome.map_err(|error| FailedOrder {
        reached_ca: error.reached_ca(),
        error: error.to_string(),
    });
    match authority
        .registry
        .finish_order(row, outcome, unix_now())
        .await
    {
        Ok(false) => {}
        Ok(true) => {
            warn!(
                device,
                "the device was revoked while its order ran, revoking the new certificate"
            );
            if let Err(error) =
                revoke_queued(&authority.registry, authority.issuer.as_ref(), Some(device)).await
            {
                warn!(%error, "reading the queued CA revocations failed");
            }
        }
        Err(error) => error!(device, %error, "recording the certificate order failed"),
    }
}

/// Asks the CA for the current certificate's renewal window, which it may have moved earlier
/// than the one stored at issuance, and stores it. Without an answer the stored one stands.
async fn renewal_moved_earlier(
    authority: &Authority,
    device: &str,
    cert_id: &str,
) -> Result<bool, ApiError> {
    let window = match authority.issuer.renewal_window(cert_id).await {
        Ok(Some(window)) => window,
        Ok(None) => return Ok(false),
        Err(error) => {
            warn!(device, %error, "asking the CA for the renewal window failed");
            return Ok(false);
        }
    };
    let due = window.start <= unix_now();
    authority
        .registry
        .update_renewal(device.to_owned(), cert_id.to_owned(), window)
        .await?;
    Ok(due)
}

async fn certificate(
    State(authority): State<Arc<Authority>>,
    Extension(RelayLocation(location)): Extension<RelayLocation>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<Json<CertificateStatus>, ApiError> {
    let device = authority.signed_device(&request, id, location).await?;
    let status = authority
        .registry
        .certificate(device.id)
        .await?
        .ok_or(ApiError::NoCertificate)?;
    Ok(Json(status))
}

/// How the CA answered one queued revocation.
#[derive(Debug)]
pub struct CaRevocation {
    pub cert_id: String,
    pub outcome: Result<(), IssueError>,
}

/// Sends `revoker` every revocation the CA has not confirmed yet, every device's or only
/// `device`'s, and forgets each it confirms. One the CA refuses stays queued for the next pass.
pub async fn revoke_queued(
    registry: &Registry,
    revoker: &dyn Revoker,
    device: Option<String>,
) -> Result<Vec<CaRevocation>, RegistryError> {
    let mut answers = Vec::new();
    for queued in registry.queued_revocations(device, unix_now()).await? {
        let outcome = async { revoker.revoke(&leaf(&queued.chain_pem)?.der).await }.await;
        match &outcome {
            Ok(()) => {
                registry
                    .revocation_confirmed(queued.cert_id.clone())
                    .await?;
                info!(
                    device = queued.device,
                    cert_id = queued.cert_id,
                    "the CA revoked the certificate"
                );
            }
            Err(error) => {
                registry
                    .revocation_failed(queued.cert_id.clone(), error.to_string())
                    .await?;
                warn!(
                    device = queued.device,
                    cert_id = queued.cert_id,
                    %error,
                    "the CA did not revoke the certificate, retrying later"
                );
            }
        }
        answers.push(CaRevocation {
            cert_id: queued.cert_id,
            outcome,
        });
    }
    Ok(answers)
}

/// What an operator revokes with `caudra-relay issuer revoke`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    /// The current certificate. The device keeps its name and orders one for a fresh key.
    Certificate,
    /// The device. Its name is retired, and the relay drops its tunnel at its next sync.
    Device,
}

#[derive(Debug, Error)]
pub enum RevokeError {
    #[error("no device has the id or name {0}")]
    UnknownDevice(String),
    #[error("device {0} holds no unexpired issued certificate")]
    NoCertificate(String),
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// What an operator's revocation did.
#[derive(Debug)]
pub struct Revoked {
    pub device: DeviceRecord,
    /// False when the device had revocations the CA had not confirmed, which this finished
    /// instead of revoking another certificate.
    pub marked: bool,
    pub answers: Vec<CaRevocation>,
}

/// Revokes the device whose id or name is `target`, or only its current certificate, in the
/// registry and then with the CA through `revoker`. When the CA has not confirmed an earlier
/// revocation of the device's certificates yet, a certificate revocation sends that one again
/// and selects no new certificate.
pub async fn revoke(
    registry: &Registry,
    revoker: &dyn Revoker,
    target: String,
    revocation: Revocation,
) -> Result<Revoked, RevokeError> {
    let device = registry
        .find(target.clone())
        .await?
        .ok_or(RevokeError::UnknownDevice(target))?;
    let pending = !registry
        .queued_revocations(Some(device.id.clone()), unix_now())
        .await?
        .is_empty();
    let marked = match revocation {
        Revocation::Certificate if pending => false,
        Revocation::Certificate => {
            if !registry
                .revoke_certificate(device.id.clone(), unix_now())
                .await?
            {
                return Err(RevokeError::NoCertificate(device.name));
            }
            true
        }
        Revocation::Device => {
            registry.revoke(device.id.clone(), unix_now()).await?;
            true
        }
    };
    info!(
        device = device.id,
        name = device.name,
        ?revocation,
        marked,
        "revoked by an operator"
    );
    let answers = revoke_queued(registry, revoker, Some(device.id.clone())).await?;
    Ok(Revoked {
        device,
        marked,
        answers,
    })
}

/// Counts the devices of the relay's location it saw as seen, and answers the devices of its
/// location changed since its cursor.
async fn sync(
    State(authority): State<Arc<Authority>>,
    Extension(RelayLocation(location)): Extension<RelayLocation>,
    Json(request): Json<SyncRequest>,
) -> Result<Json<SyncAnswer>, ApiError> {
    if !request.seen.is_empty() {
        authority
            .registry
            .touch(request.seen, location.clone(), unix_now())
            .await?;
    }
    let (events, flags_recorded) = match request.flagged.is_empty() {
        true => (Vec::new(), Vec::new()),
        false => {
            authority
                .registry
                .record_flags(request.flagged, location.clone(), unix_now())
                .await?
        }
    };
    for event in &events {
        authority.abuse.record(event);
    }
    if !request.capped.is_empty() {
        let events = authority
            .registry
            .record_caps(request.capped, location.clone(), unix_now())
            .await?;
        for event in &events {
            authority.abuse.record(event);
        }
    }
    Ok(Json(SyncAnswer {
        device_zone: authority.config.location_zone(&location),
        changes: authority.registry.changes(request.since, location).await?,
        flags_recorded,
    }))
}
