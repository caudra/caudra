//! The relay host's HTTP API: device requests forwarded to the device authority, and the tunnel
//! endpoint.

use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{FromRequest, MatchedPath, Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode, Uri,
        header::{
            AsHeaderName, CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY,
            SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
        },
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use caudra_connect::{
    ConnectError, PendingDevice, PublicKey, RelayTunnel, RequestParts, SignedHeaders, Verifier,
    VerifyError,
    api::{
        ErrorBody, ErrorCode, PATH_DEVICES, PATH_HEALTH, PATH_REGISTER_CHALLENGE, PATH_TUNNEL,
        RegisterRequest, SuspensionReason, certificate_path, device_path, label_path,
    },
    relay_side,
    signing::{HEADER_DEVICE, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP},
    wire::{Ready, RefuseCode, SUBPROTOCOL, offers_subprotocol, websocket_config},
};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::{
    sync::OwnedSemaphorePermit,
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{handshake::derive_accept_key, protocol::Role},
};
use tracing::{error, info, warn};

use crate::{
    authority::HEADER_CLIENT,
    certificates::CsrError,
    forward::Answer,
    registration_work::WorkError,
    registry::{Binding, DeviceState, RegistryError, reason_label},
    relay::{Admission, AdmissionCell, Shared, SyncError, sync_mirror},
    throttle::{ClientKey, Slot},
    tunnels::QuicRouteClaim,
};

/// Large enough for any CSR the device sends, small enough to refuse floods early.
const MAX_BODY: usize = 16 * 1024;
/// How long a client may take to send a request body once its headers arrived.
const BODY_DEADLINE: Duration = Duration::from_secs(10);
/// How long a device tunnel may take from the upgrade to its admission, well under the
/// handshake's own deadline, so a client that never authenticates frees its handshake soon.
const TUNNEL_AUTH_DEADLINE: Duration = Duration::from_secs(5);
const ID: &str = "{id}";
const WEBSOCKET: &str = "websocket";
const WEBSOCKET_VERSION: &str = "13";
const HEALTHY: &str = "ok";
const UNKNOWN_DEVICE: &str = "no device is registered with this key";
const REVOKED: &str = "device was revoked";
const REGISTRY_FAILED: &str = "relay registry is unavailable";
const INTERNAL: &str = "internal relay error";
/// The headers of a device request the authority reads. Nothing else is forwarded.
const FORWARDED_HEADERS: [&str; 5] = [
    "content-type",
    HEADER_DEVICE,
    HEADER_TIMESTAMP,
    HEADER_NONCE,
    HEADER_SIGNATURE,
];

/// The client's address on the relay listener, for per-address quotas and logs.
#[derive(Debug, Clone, Copy)]
pub struct ClientAddr(pub SocketAddr);

#[derive(Debug, Error)]
pub enum ApiError {
    #[error(transparent)]
    Signature(#[from] VerifyError),
    #[error("{UNKNOWN_DEVICE}")]
    UnknownDevice,
    #[error("{REVOKED}")]
    Revoked,
    #[error("invalid request body: {0}")]
    Body(String),
    #[error("request body did not arrive within {} seconds", BODY_DEADLINE.as_secs())]
    BodyTimeout,
    #[error("too many requests from this address; try again later")]
    Throttled,
    #[error("relay is busy; try again later")]
    Overloaded,
    #[error("the relay cannot reach its certificate authority yet; try again later")]
    IssuerUnavailable,
    #[error("the relay cannot reach its certificate issuer; try again later")]
    IssuerUnreachable,
    #[error(transparent)]
    Csr(#[from] CsrError),
    #[error("no certificate was ordered")]
    NoCertificate,
    #[error("expected a WebSocket upgrade offering {SUBPROTOCOL}")]
    Upgrade,
    #[error(transparent)]
    Work(#[from] WorkError),
    #[error("a new device must name the hash of its label; upgrade Caudra")]
    LabelRequired,
    #[error("the device was suspended for {}; to appeal, write to {contact}", reason_label(*.reason))]
    Suspended {
        reason: SuspensionReason,
        contact: String,
    },
    #[error(transparent)]
    Registry(RegistryError),
}

/// A device bound in another location answers as one that does not exist, to the letter.
impl From<RegistryError> for ApiError {
    fn from(error: RegistryError) -> Self {
        match error {
            RegistryError::OtherLocation => Self::UnknownDevice,
            error => Self::Registry(error),
        }
    }
}

impl ApiError {
    fn status(&self) -> StatusCode {
        match self.code() {
            ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
            ErrorCode::UnknownDevice | ErrorCode::NoCertificate => StatusCode::NOT_FOUND,
            ErrorCode::Revoked | ErrorCode::Suspended => StatusCode::GONE,
            ErrorCode::Banned => StatusCode::FORBIDDEN,
            ErrorCode::InvalidRequest if matches!(self, Self::BodyTimeout) => {
                StatusCode::REQUEST_TIMEOUT
            }
            ErrorCode::InvalidRequest
            | ErrorCode::InvalidCsr
            | ErrorCode::WorkRequired
            | ErrorCode::InvalidWork
            | ErrorCode::LabelRequired => StatusCode::BAD_REQUEST,
            ErrorCode::RateLimited
            | ErrorCode::LabelChangeLimit
            | ErrorCode::RegistrationQuota
            | ErrorCode::OrderQuota
            | ErrorCode::IssuanceBudget => StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::KeyReused
            | ErrorCode::OrderPending
            | ErrorCode::NotCurrent
            | ErrorCode::TooEarly
            | ErrorCode::CertificateRevoked => StatusCode::CONFLICT,
            ErrorCode::Busy | ErrorCode::RegistrationClosed => StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Internal | ErrorCode::Other => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn code(&self) -> ErrorCode {
        match self {
            Self::Signature(VerifyError::Saturated) | Self::Throttled => ErrorCode::RateLimited,
            Self::Signature(VerifyError::Busy)
            | Self::Overloaded
            | Self::IssuerUnavailable
            | Self::IssuerUnreachable => ErrorCode::Busy,
            Self::Signature(_) => ErrorCode::Unauthorized,
            Self::UnknownDevice => ErrorCode::UnknownDevice,
            Self::Revoked | Self::Registry(RegistryError::Revoked) => ErrorCode::Revoked,
            Self::Suspended { .. } => ErrorCode::Suspended,
            Self::Work(WorkError::Required) | Self::Registry(RegistryError::WorkRequired) => {
                ErrorCode::WorkRequired
            }
            Self::Work(WorkError::Invalid) | Self::Registry(RegistryError::NonceUsed) => {
                ErrorCode::InvalidWork
            }
            Self::LabelRequired => ErrorCode::LabelRequired,
            Self::Registry(RegistryError::LabelChangeLimit) => ErrorCode::LabelChangeLimit,
            Self::Registry(RegistryError::Banned) => ErrorCode::Banned,
            Self::Registry(RegistryError::RegistrationClosed) => ErrorCode::RegistrationClosed,
            Self::Body(_) | Self::BodyTimeout | Self::Upgrade => ErrorCode::InvalidRequest,
            Self::Csr(_) => ErrorCode::InvalidCsr,
            Self::NoCertificate => ErrorCode::NoCertificate,
            Self::Registry(
                RegistryError::RegistrationQuota | RegistryError::RegistrationBudget,
            ) => ErrorCode::RegistrationQuota,
            Self::Registry(RegistryError::OrderQuota) => ErrorCode::OrderQuota,
            Self::Registry(RegistryError::IssuanceBudget) => ErrorCode::IssuanceBudget,
            Self::Registry(RegistryError::KeyReused) => ErrorCode::KeyReused,
            Self::Registry(RegistryError::OrderPending) => ErrorCode::OrderPending,
            Self::Registry(RegistryError::NotCurrent) => ErrorCode::NotCurrent,
            Self::Registry(RegistryError::TooEarly) => ErrorCode::TooEarly,
            Self::Registry(RegistryError::CertificateRevoked) => ErrorCode::CertificateRevoked,
            Self::Registry(_) => ErrorCode::Internal,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = self.code();
        let message = match code {
            ErrorCode::Internal => {
                error!(error = %self, "API request failed");
                INTERNAL.to_owned()
            }
            _ => self.to_string(),
        };
        let status = self.status();
        let (reason, contact) = match self {
            Self::Suspended { reason, contact } => (Some(reason), Some(contact)),
            _ => (None, None),
        };
        (
            status,
            Json(ErrorBody {
                code,
                message,
                reason,
                contact,
            }),
        )
            .into_response()
    }
}

pub(crate) fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route(PATH_DEVICES, post(forward))
        .route(PATH_REGISTER_CHALLENGE, post(forward))
        .route(&device_path(ID), get(forward).delete(forward))
        .route(&certificate_path(ID), post(forward).get(forward))
        .route(&label_path(ID), put(forward))
        .route(PATH_TUNNEL, get(tunnel))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&shared),
            throttle,
        ))
        .route(PATH_HEALTH, get(|| async { HEALTHY }))
        .route_layer(middleware::from_fn(log_request))
        .with_state(shared)
}

/// Refuses addresses over their request rate before the request is forwarded or touches the
/// registry. Registration attempts count against a stricter rate as well.
async fn throttle(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Response {
    let Some(ClientAddr(peer)) = request.extensions().get::<ClientAddr>().copied() else {
        return next.run(request).await;
    };
    let key = ClientKey::new(peer.ip());
    let registering = request.method() == Method::POST
        && request
            .extensions()
            .get::<MatchedPath>()
            .is_some_and(|path| path.as_str() == PATH_DEVICES);
    let allowed = shared.throttles.requests.allow(&key)
        && (!registering || shared.throttles.registrations.allow(&key));
    if !allowed {
        return ApiError::Throttled.into_response();
    }
    let response = next.run(request).await;
    if registering && response.extensions().get::<NoAttempt>().is_some() {
        shared.throttles.registrations.refund(&key);
    }
    response
}

/// Marks the answer to a registration that lacked valid work or a label, which counts as no
/// attempt: the device fetches a challenge and tries again, or only asked whether its key is
/// known.
#[derive(Debug, Clone, Copy)]
struct NoAttempt;

pub(crate) async fn log_request(request: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = request.method().clone();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned());
    let device = request
        .headers()
        .get(HEADER_DEVICE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let response = next.run(request).await;
    info!(
        %method,
        route,
        device,
        status = response.status().as_u16(),
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "request"
    );
    response
}

/// A request whose signature the authority checks once it knows the device's key.
pub(crate) struct SignedRequest {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
}

impl<S: Send + Sync> FromRequest<S> for SignedRequest {
    type Rejection = ApiError;

    async fn from_request(request: Request, _: &S) -> Result<Self, Self::Rejection> {
        let (parts, body) = request.into_parts();
        let body = timeout(BODY_DEADLINE, to_bytes(body, MAX_BODY))
            .await
            .map_err(|_| ApiError::BodyTimeout)?
            .map_err(|error| ApiError::Body(error.to_string()))?;
        Ok(Self {
            method: parts.method,
            uri: parts.uri,
            headers: parts.headers,
            body,
        })
    }
}

impl SignedRequest {
    fn path_and_query(&self) -> &str {
        self.uri
            .path_and_query()
            .map_or(self.uri.path(), |path| path.as_str())
    }

    pub fn verify(&self, verifier: &Verifier, key: &PublicKey) -> Result<(), ApiError> {
        let headers = SignedHeaders::from_headers(&self.headers)?;
        let parts = RequestParts {
            method: self.method.as_str(),
            path_and_query: self.path_and_query(),
            body: &self.body,
        };
        Ok(verifier.verify(key, &parts, &headers)?)
    }

    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ApiError> {
        serde_json::from_slice(&self.body).map_err(|error| ApiError::Body(error.to_string()))
    }

    /// The device id in a `/v1/devices/{id}` path.
    fn path_device(&self) -> Option<&str> {
        self.uri
            .path()
            .strip_prefix(PATH_DEVICES)?
            .strip_prefix('/')?
            .split('/')
            .next()
            .filter(|id| !id.is_empty())
    }

    /// The request as the authority receives it: method, path and query, and body exactly as
    /// the device signed them, its signing headers, and the client address the relay saw.
    fn forwarded(&self, client: IpAddr) -> Result<Request<Bytes>, ApiError> {
        let mut headers = HeaderMap::new();
        for name in FORWARDED_HEADERS {
            if let Some(value) = self.headers.get(name) {
                headers.insert(name, value.clone());
            }
        }
        let client = HeaderValue::try_from(client.to_string())
            .map_err(|error| ApiError::Body(error.to_string()))?;
        headers.insert(HEADER_CLIENT, client);
        let mut request = Request::new(self.body.clone());
        *request.method_mut() = self.method.clone();
        *request.uri_mut() = self
            .path_and_query()
            .parse()
            .map_err(|_| ApiError::Body(self.uri.to_string()))?;
        *request.headers_mut() = headers;
        Ok(request)
    }
}

/// Forwards a device request to the authority as it came, with the client address added, and
/// mirrors what the answer says about the device for its tunnel.
async fn forward(
    State(shared): State<Arc<Shared>>,
    Extension(ClientAddr(client)): Extension<ClientAddr>,
    request: SignedRequest,
) -> Result<Response, ApiError> {
    let answer = shared
        .link
        .send(request.forwarded(client.ip())?)
        .await
        .map_err(|error| {
            warn!(%error, "the issuer did not answer a forwarded request");
            ApiError::IssuerUnreachable
        })?;
    if let Err(error) = mirror_answer(&shared, &request, &answer).await {
        warn!(%error, "mirroring the issuer's answer failed");
    }
    let no_attempt = answer.status == StatusCode::BAD_REQUEST
        && matches!(
            answer_code(&answer),
            Some(ErrorCode::WorkRequired | ErrorCode::LabelRequired)
        );
    let mut response = answer.into_response();
    if no_attempt {
        response.extensions_mut().insert(NoAttempt);
    }
    Ok(response)
}

fn answer_code(answer: &Answer) -> Option<ErrorCode> {
    serde_json::from_slice::<ErrorBody>(&answer.body)
        .ok()
        .map(|body| body.code)
}

/// Syncs the mirror at once when the answer says the authority registered, revoked or no longer
/// knows a device the mirror holds otherwise, or took a new label, so a new device's tunnel is
/// admitted, a revoked one's closes, and the new label reaches the device at once. The sync
/// carries each change with its version, so no answer that arrives late undoes a newer change.
/// Syncs nothing while the authority answers for another device zone, which only the
/// background sync retries.
async fn mirror_answer(
    shared: &Shared,
    request: &SignedRequest,
    answer: &Answer,
) -> Result<(), SyncError> {
    if *shared.zone_mismatch.borrow() {
        return Ok(());
    }
    let registering = request.uri.path() == PATH_DEVICES;
    let id = match registering {
        true => request
            .json::<RegisterRequest>()
            .ok()
            .map(|body| body.public_key.device_id()),
        false => request.path_device().map(str::to_owned),
    };
    let Some(id) = id else {
        return Ok(());
    };
    let admitted = async {
        Ok::<_, RegistryError>(matches!(
            shared.registry.mirrored(id).await?,
            DeviceState::Bound(_)
        ))
    };
    let stale = match answer.status {
        StatusCode::NO_CONTENT => matches!(request.method, Method::DELETE | Method::PUT),
        StatusCode::OK if registering => !admitted.await?,
        StatusCode::GONE | StatusCode::NOT_FOUND
            if matches!(
                answer_code(answer),
                Some(ErrorCode::Revoked | ErrorCode::Suspended | ErrorCode::UnknownDevice)
            ) =>
        {
            admitted.await?
        }
        _ => false,
    };
    if stale {
        sync_mirror(shared, false).await?;
    }
    Ok(())
}

fn header_is(headers: &HeaderMap, name: impl AsHeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim().eq_ignore_ascii_case(token))
}

async fn tunnel(
    State(shared): State<Arc<Shared>>,
    mut request: Request,
) -> Result<Response, ApiError> {
    let headers = request.headers();
    let upgrade = header_is(headers, UPGRADE, WEBSOCKET)
        && header_is(headers, CONNECTION, UPGRADE.as_str())
        && header_is(headers, SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION)
        && offers_subprotocol(headers);
    let accept = headers
        .get(SEC_WEBSOCKET_KEY)
        .filter(|_| upgrade)
        .map(|key| derive_accept_key(key.as_bytes()))
        .ok_or(ApiError::Upgrade)?;
    let peer = request
        .extensions()
        .get::<ClientAddr>()
        .map(|client| client.0);
    let handshake = Handshake::acquire(&shared, peer).ok_or(ApiError::Overloaded)?;
    let upgraded = request
        .extensions_mut()
        .remove::<OnUpgrade>()
        .ok_or(ApiError::Upgrade)?;
    let admission = request
        .extensions()
        .get::<AdmissionCell>()
        .and_then(AdmissionCell::take);
    let relay_host = shared.config.relay_host.clone();
    tokio::spawn(serve_tunnel(
        shared,
        websocket_device(upgraded, relay_host),
        handshake,
        admission,
        peer,
        TunnelKind::WebSocket,
    ));
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(UPGRADE, WEBSOCKET)
        .header(CONNECTION, UPGRADE.as_str())
        .header(SEC_WEBSOCKET_ACCEPT, accept)
        .header(SEC_WEBSOCKET_PROTOCOL, SUBPROTOCOL)
        .body(Body::empty())
        .map_err(|_| ApiError::Upgrade)
}

/// One of the relay's concurrent tunnel handshakes and one of its client address's, held from
/// the upgrade until the device is admitted or refused.
pub(crate) struct Handshake {
    _relay: OwnedSemaphorePermit,
    _client: Option<Slot>,
}

impl Handshake {
    pub fn acquire(shared: &Shared, peer: Option<SocketAddr>) -> Option<Self> {
        let client = match peer {
            Some(peer) => Some(
                shared
                    .handshake_clients
                    .try_acquire(&ClientKey::new(peer.ip()))?,
            ),
            None => None,
        };
        Some(Self {
            _relay: Arc::clone(&shared.handshakes).try_acquire_owned().ok()?,
            _client: client,
        })
    }
}

/// What a device tunnel runs over.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TunnelKind {
    WebSocket,
    Quic,
}

impl TunnelKind {
    fn label(self) -> &'static str {
        match self {
            Self::WebSocket => "websocket",
            Self::Quic => "quic",
        }
    }
}

/// How a device tunnel ended, for its log event.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TunnelEnd {
    UpgradeFailed,
    HandshakeFailed,
    Version,
    Timeout,
    UnknownDevice,
    Revoked,
    Unauthorized,
    RegistryFailed,
    Closed,
    Kicked,
    Shutdown,
}

impl TunnelEnd {
    fn label(self) -> &'static str {
        match self {
            Self::UpgradeFailed => "upgrade_failed",
            Self::HandshakeFailed => "handshake_failed",
            Self::Version => "version",
            Self::Timeout => "timeout",
            Self::UnknownDevice => "unknown_device",
            Self::Revoked => "revoked",
            Self::Unauthorized => "unauthorized",
            Self::RegistryFailed => "registry_failed",
            Self::Closed => "closed",
            Self::Kicked => "kicked",
            Self::Shutdown => "shutdown",
        }
    }
}

/// How a device's failed challenge ends its tunnel.
pub(crate) fn handshake_end(error: ConnectError) -> TunnelEnd {
    match error {
        ConnectError::Version(_) => TunnelEnd::Version,
        _ => TunnelEnd::HandshakeFailed,
    }
}

/// Challenges a device on the WebSocket an upgrade hands over.
async fn websocket_device(
    upgraded: OnUpgrade,
    relay_host: String,
) -> Result<PendingDevice, TunnelEnd> {
    let upgraded = upgraded.await.map_err(|_| TunnelEnd::UpgradeFailed)?;
    let socket = WebSocketStream::from_raw_socket(
        TokioIo::new(upgraded),
        Role::Server,
        Some(websocket_config()),
    )
    .await;
    relay_side::accept(socket, &relay_host)
        .await
        .map_err(handshake_end)
}

/// `_admission` holds the connection's place in the relay's connection caps until the tunnel
/// closes.
pub(crate) async fn serve_tunnel(
    shared: Arc<Shared>,
    challenged: impl Future<Output = Result<PendingDevice, TunnelEnd>>,
    handshake: Handshake,
    _admission: Option<Admission>,
    peer: Option<SocketAddr>,
    kind: TunnelKind,
) {
    let started = Instant::now();
    let mut device = None;
    let observed = peer.filter(|_| matches!(kind, TunnelKind::Quic));
    let end = tunnel_session(&shared, challenged, handshake, observed, &mut device).await;
    info!(
        peer = peer.map(|peer| peer.ip().to_string()),
        device,
        kind = kind.label(),
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        outcome = end.label(),
        "tunnel closed"
    );
}

/// Holds `handshake` until the device is admitted or refused, which must happen within
/// [`TUNNEL_AUTH_DEADLINE`] of the upgrade.
async fn tunnel_session(
    shared: &Shared,
    challenged: impl Future<Output = Result<PendingDevice, TunnelEnd>>,
    handshake: Handshake,
    observed: Option<SocketAddr>,
    device_log: &mut Option<String>,
) -> TunnelEnd {
    let admitted = timeout(
        TUNNEL_AUTH_DEADLINE,
        authenticate(shared, challenged, observed, device_log),
    )
    .await;
    drop(handshake);
    let (id, binding, quic_route, mut tunnel) = match admitted {
        Ok(Ok(admitted)) => admitted,
        Ok(Err(end)) => return end,
        Err(_) => return TunnelEnd::Timeout,
    };
    shared.metrics.tunnel_admitted();
    let name = binding.name.clone();
    let packets = tunnel.take_packets();
    let registration = shared.tunnels.insert(
        name.clone(),
        id.clone(),
        binding.label_hash.clone(),
        quic_route,
        tunnel,
        &shared.config.limits,
    );
    // Every kick and relabel follows the mirror change it acts on, so one that ran before this
    // insert left a change this second look sees, a new label included, and one after it finds
    // this tunnel.
    let changed_meanwhile = !matches!(
        shared.registry.mirrored(id.clone()).await,
        Ok(DeviceState::Bound(mirrored)) if mirrored == binding
    );
    if changed_meanwhile {
        shared.tunnels.remove(&name, registration.generation);
        return TunnelEnd::Revoked;
    }
    let carried = async {
        if let Some(packets) = packets {
            shared.udp.carry(shared, &id, packets).await;
        }
        registration.tunnel.closed().await;
    };
    let end = tokio::select! {
        () = carried => TunnelEnd::Closed,
        () = registration.kicked.cancelled() => {
            shared.metrics.tunnel_kicked();
            TunnelEnd::Kicked
        }
        () = shared.closing.cancelled() => TunnelEnd::Shutdown,
    };
    shared.tunnels.remove(&name, registration.generation);
    end
}

/// Challenges the device, looks up its key and admits it, or ends how it failed.
async fn authenticate(
    shared: &Shared,
    challenged: impl Future<Output = Result<PendingDevice, TunnelEnd>>,
    observed: Option<SocketAddr>,
    device_log: &mut Option<String>,
) -> Result<(String, Binding, Option<Arc<QuicRouteClaim>>, RelayTunnel), TunnelEnd> {
    let pending = challenged.await?;
    *device_log = Some(pending.device().to_owned());
    let id = pending.device().to_owned();
    let binding = match shared.registry.mirrored(id.clone()).await {
        Ok(DeviceState::Bound(binding)) => binding,
        Ok(DeviceState::Revoked) => {
            let _ = pending.refuse(RefuseCode::Revoked, REVOKED).await;
            return Err(TunnelEnd::Revoked);
        }
        Ok(DeviceState::Unknown) => {
            let _ = pending
                .refuse(RefuseCode::UnknownDevice, UNKNOWN_DEVICE)
                .await;
            return Err(TunnelEnd::UnknownDevice);
        }
        Err(error) => {
            warn!(%error, "looking up a tunnel's device failed");
            let _ = pending.refuse(RefuseCode::Other, REGISTRY_FAILED).await;
            return Err(TunnelEnd::RegistryFailed);
        }
    };
    let quic_route = shared.udp.device_route(&id).and_then(|route| {
        let claim = shared.tunnels.claim_quic_route(route, &id);
        if claim.is_none() {
            error!(
                device = id,
                "another device holds this device's QUIC route, so it gets no client QUIC"
            );
        }
        claim
    });
    let mut ready = Ready::new(
        binding.name.clone(),
        shared.config.device_host(&binding.name),
    );
    ready.route = quic_route.as_ref().map(|claim| claim.route().clone());
    ready.observed = observed;
    match pending.admit(&binding.public_key, ready).await {
        Ok(tunnel) => Ok((id, binding, quic_route, tunnel)),
        Err(_) => Err(TunnelEnd::Unauthorized),
    }
}

#[cfg(test)]
mod tests {
    use std::{future::pending, sync::Arc};

    use tempfile::TempDir;
    use tokio::time::Instant;

    use super::{Handshake, TUNNEL_AUTH_DEADLINE, TunnelEnd, tunnel_session};
    use crate::{
        DeferredIssuer, Registry, RelayConfig,
        testing::{TEST_DEVICE_ZONE, TEST_RELAY_HOST, local_relay},
    };

    const DB_FILE: &str = "relay.db";

    #[tokio::test(start_paused = true)]
    async fn a_tunnel_that_never_authenticates_ends_at_the_auth_deadline() {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        let config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
        let relay = local_relay(config, registry, Arc::new(DeferredIssuer::default()))
            .await
            .unwrap();
        let shared = relay.shared();
        let handshake = Handshake::acquire(&shared, None).unwrap();
        let started = Instant::now();

        let end = tunnel_session(&shared, pending(), handshake, None, &mut None).await;

        assert!(matches!(end, TunnelEnd::Timeout));
        assert_eq!(started.elapsed(), TUNNEL_AUTH_DEADLINE);
    }
}
