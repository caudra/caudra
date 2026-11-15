//! The signed HTTP API and the tunnel endpoint on the relay host.

use std::{future::Future, net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{FromRequest, MatchedPath, Path, Request, State},
    http::{
        HeaderMap, Method, StatusCode, Uri,
        header::{
            AsHeaderName, CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY,
            SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
        },
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use caudra_connect::{
    ConnectError, PublicKey, RelayTunnel, RequestParts, SignedHeaders, VerifyError,
    api::{
        CertificateOrder, CertificateState, CertificateStatus, Device, ErrorBody, ErrorCode,
        PATH_DEVICES, PATH_HEALTH, PATH_TUNNEL, RegisterRequest, certificate_path, device_path,
    },
    relay_side,
    signing::HEADER_DEVICE,
    wire::{Ready, RefuseCode, SUBPROTOCOL, offers_subprotocol, websocket_config},
};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::OwnedSemaphorePermit,
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{handshake::derive_accept_key, protocol::Role},
};
use tracing::{error, info, warn};

use crate::{
    certificates::{CsrError, check_csr, decode_csr, issue, leaf},
    registry::{DeviceRecord, FailedOrder, OrderLimits, OrderRequest, RegistryError},
    relay::{Admission, AdmissionCell, Shared},
    throttle::{ClientKey, Slot},
    unix_now,
};

/// Large enough for any CSR the device sends, small enough to refuse floods early.
const MAX_BODY: usize = 16 * 1024;
/// How long a client may take to send a request body once its headers arrived.
const BODY_DEADLINE: Duration = Duration::from_secs(10);
/// How long an order request waits for a fast CA before it answers `pending`.
const ORDER_ANSWER_WAIT: Duration = Duration::from_secs(5);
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
    #[error(transparent)]
    Csr(#[from] CsrError),
    #[error("no certificate was ordered")]
    NoCertificate,
    #[error("expected a WebSocket upgrade offering {SUBPROTOCOL}")]
    Upgrade,
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

impl ApiError {
    fn status(&self) -> StatusCode {
        match self.code() {
            ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
            ErrorCode::UnknownDevice | ErrorCode::NoCertificate => StatusCode::NOT_FOUND,
            ErrorCode::Revoked => StatusCode::GONE,
            ErrorCode::InvalidRequest if matches!(self, Self::BodyTimeout) => {
                StatusCode::REQUEST_TIMEOUT
            }
            ErrorCode::InvalidRequest | ErrorCode::InvalidCsr => StatusCode::BAD_REQUEST,
            ErrorCode::RateLimited
            | ErrorCode::RegistrationQuota
            | ErrorCode::OrderQuota
            | ErrorCode::IssuanceBudget => StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::KeyReused
            | ErrorCode::OrderPending
            | ErrorCode::NotCurrent
            | ErrorCode::TooEarly => StatusCode::CONFLICT,
            ErrorCode::Busy => StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Internal | ErrorCode::Other => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn code(&self) -> ErrorCode {
        match self {
            Self::Signature(VerifyError::Saturated) | Self::Throttled => ErrorCode::RateLimited,
            Self::Signature(VerifyError::Busy) | Self::Overloaded | Self::IssuerUnavailable => {
                ErrorCode::Busy
            }
            Self::Signature(_) => ErrorCode::Unauthorized,
            Self::UnknownDevice => ErrorCode::UnknownDevice,
            Self::Revoked | Self::Registry(RegistryError::Revoked) => ErrorCode::Revoked,
            Self::Body(_) | Self::BodyTimeout | Self::Upgrade => ErrorCode::InvalidRequest,
            Self::Csr(_) => ErrorCode::InvalidCsr,
            Self::NoCertificate => ErrorCode::NoCertificate,
            Self::Registry(RegistryError::RegistrationQuota) => ErrorCode::RegistrationQuota,
            Self::Registry(RegistryError::OrderQuota) => ErrorCode::OrderQuota,
            Self::Registry(RegistryError::IssuanceBudget) => ErrorCode::IssuanceBudget,
            Self::Registry(RegistryError::KeyReused) => ErrorCode::KeyReused,
            Self::Registry(RegistryError::OrderPending) => ErrorCode::OrderPending,
            Self::Registry(RegistryError::NotCurrent) => ErrorCode::NotCurrent,
            Self::Registry(RegistryError::TooEarly) => ErrorCode::TooEarly,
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
        (self.status(), Json(ErrorBody { code, message })).into_response()
    }
}

pub(crate) fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route(PATH_DEVICES, post(register))
        .route(&device_path(ID), get(device).delete(forget))
        .route(&certificate_path(ID), post(order).get(certificate))
        .route(PATH_TUNNEL, get(tunnel))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&shared),
            throttle,
        ))
        .route(PATH_HEALTH, get(|| async { HEALTHY }))
        .route_layer(middleware::from_fn(log_request))
        .with_state(shared)
}

/// Refuses addresses over their request rate before the handler verifies a signature or
/// touches the registry. Registration attempts count against a stricter rate as well.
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
    next.run(request).await
}

async fn log_request(request: Request, next: Next) -> Response {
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

/// A request whose signature the handler checks once it knows the device's key.
struct SignedRequest {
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
    fn verify(&self, shared: &Shared, key: &PublicKey) -> Result<(), ApiError> {
        let headers = SignedHeaders::from_headers(&self.headers)?;
        let parts = RequestParts {
            method: self.method.as_str(),
            path_and_query: self
                .uri
                .path_and_query()
                .map_or(self.uri.path(), |path| path.as_str()),
            body: &self.body,
        };
        Ok(shared.verifier.verify(key, &parts, &headers)?)
    }

    fn json<T: DeserializeOwned>(&self) -> Result<T, ApiError> {
        serde_json::from_slice(&self.body).map_err(|error| ApiError::Body(error.to_string()))
    }

    /// The device named in the path, once this request proves to be signed by its key.
    async fn device(&self, shared: &Shared, id: String) -> Result<DeviceRecord, ApiError> {
        let device = shared
            .registry
            .device(id)
            .await?
            .ok_or(ApiError::UnknownDevice)?;
        self.verify(shared, &device.public_key)?;
        if device.revoked {
            return Err(ApiError::Revoked);
        }
        shared
            .registry
            .touch(vec![device.id.clone()], unix_now())
            .await?;
        Ok(device)
    }
}

fn device_json(shared: &Shared, device: DeviceRecord) -> Json<Device> {
    Json(Device {
        host: shared.config.device_host(&device.name),
        id: device.id,
        name: device.name,
    })
}

async fn register(
    State(shared): State<Arc<Shared>>,
    Extension(client): Extension<ClientAddr>,
    request: SignedRequest,
) -> Result<Json<Device>, ApiError> {
    let body: RegisterRequest = request.json()?;
    let client = ClientKey::new(client.0.ip());
    let limit = shared.config.limits.registrations_per_ip_per_day;
    shared
        .registry
        .check_registration(
            body.public_key.device_id(),
            client.clone(),
            limit,
            unix_now(),
        )
        .await?;
    request.verify(&shared, &body.public_key)?;
    let device = shared
        .registry
        .register(body.public_key, client, limit, unix_now())
        .await?;
    Ok(device_json(&shared, device))
}

async fn device(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<Json<Device>, ApiError> {
    let device = request.device(&shared, id).await?;
    Ok(device_json(&shared, device))
}

async fn forget(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<StatusCode, ApiError> {
    let device = request.device(&shared, id).await?;
    let chain = shared
        .registry
        .revoke(device.id.clone(), unix_now())
        .await?;
    shared.tunnels.kick(&device.name);
    if let Some(chain) = chain {
        let revoked = match leaf(&chain) {
            Ok(leaf) => shared
                .issuer
                .revoke(&leaf.der)
                .await
                .map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = revoked {
            warn!(
                device = device.id,
                error, "revoking the device certificate failed"
            );
        }
    }
    info!(device = device.id, name = device.name, "device revoked");
    Ok(StatusCode::NO_CONTENT)
}

async fn order(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<(StatusCode, Json<CertificateStatus>), ApiError> {
    let device = request.device(&shared, id).await?;
    let order: CertificateOrder = request.json()?;
    let csr = decode_csr(&order.csr)?;
    let host = shared.config.device_host(&device.name);
    let key_hash = check_csr(&csr, &host)?;
    if !shared.issuer.ready() {
        return Err(ApiError::IssuerUnavailable);
    }
    let request = OrderRequest {
        device: device.id.clone(),
        key_hash,
        replaces: order.replaces.clone(),
    };
    let limits = OrderLimits {
        per_device: shared.config.limits.orders_per_week,
        total: shared.config.limits.new_certificates_per_week,
    };
    let row = match shared
        .registry
        .begin_order(request.clone(), limits, unix_now())
        .await
    {
        Err(RegistryError::TooEarly) => {
            let replaces = order.replaces.as_deref().unwrap_or_default();
            if !renewal_moved_earlier(&shared, &device.id, replaces).await? {
                return Err(RegistryError::TooEarly.into());
            }
            shared
                .registry
                .begin_order(request, limits, unix_now())
                .await?
        }
        begun => begun?,
    };
    let ordering = shared.tasks.spawn(run_order(
        Arc::clone(&shared),
        row,
        device.id.clone(),
        host,
        csr,
        order.replaces,
    ));
    let _ = timeout(ORDER_ANSWER_WAIT, ordering).await;
    let status = shared
        .registry
        .certificate(device.id)
        .await?
        .ok_or(ApiError::NoCertificate)?;
    let code = match status.state {
        CertificateState::Pending => StatusCode::ACCEPTED,
        CertificateState::Issued | CertificateState::Failed => StatusCode::OK,
    };
    Ok((code, Json(status)))
}

async fn run_order(
    shared: Arc<Shared>,
    row: i64,
    device: String,
    host: String,
    csr: Vec<u8>,
    replaces: Option<String>,
) {
    let started = Instant::now();
    let outcome = issue(shared.issuer.as_ref(), &host, &csr, replaces.as_deref()).await;
    shared.metrics.certificate(outcome.is_ok());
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
    let finished = shared.registry.finish_order(row, outcome).await;
    if let Err(error) = finished {
        error!(device, %error, "recording the certificate order failed");
    }
}

/// Asks the CA for the current certificate's renewal window, which it may have moved earlier
/// than the one stored at issuance, and stores it. Without an answer the stored one stands.
async fn renewal_moved_earlier(
    shared: &Shared,
    device: &str,
    cert_id: &str,
) -> Result<bool, ApiError> {
    let window = match shared.issuer.renewal_window(cert_id).await {
        Ok(Some(window)) => window,
        Ok(None) => return Ok(false),
        Err(error) => {
            warn!(device, %error, "asking the CA for the renewal window failed");
            return Ok(false);
        }
    };
    let due = window.start <= unix_now();
    shared
        .registry
        .update_renewal(device.to_owned(), cert_id.to_owned(), window)
        .await?;
    Ok(due)
}

async fn certificate(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    request: SignedRequest,
) -> Result<Json<CertificateStatus>, ApiError> {
    let device = request.device(&shared, id).await?;
    let status = shared
        .registry
        .certificate(device.id)
        .await?
        .ok_or(ApiError::NoCertificate)?;
    Ok(Json(status))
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
    tokio::spawn(serve_tunnel(
        shared,
        async move { upgraded.await.map(TokioIo::new) },
        handshake,
        admission,
        peer,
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
    fn acquire(shared: &Shared, peer: Option<SocketAddr>) -> Option<Self> {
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

/// How a device tunnel ended, for its log event.
#[derive(Debug, Clone, Copy)]
enum TunnelEnd {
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

/// `_admission` holds the upgraded connection's place in the relay's connection caps until
/// the tunnel closes.
async fn serve_tunnel<I, E>(
    shared: Arc<Shared>,
    upgrade: impl Future<Output = Result<I, E>>,
    handshake: Handshake,
    _admission: Option<Admission>,
    peer: Option<SocketAddr>,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let started = Instant::now();
    let mut device = None;
    let end = tunnel_session(&shared, upgrade, handshake, &mut device).await;
    info!(
        peer = peer.map(|peer| peer.ip().to_string()),
        device,
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        outcome = end.label(),
        "tunnel closed"
    );
}

/// Holds `handshake` until the device is admitted or refused, which must happen within
/// [`TUNNEL_AUTH_DEADLINE`] of the upgrade.
async fn tunnel_session<I, E>(
    shared: &Shared,
    upgrade: impl Future<Output = Result<I, E>>,
    handshake: Handshake,
    device_log: &mut Option<String>,
) -> TunnelEnd
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let admitted = timeout(
        TUNNEL_AUTH_DEADLINE,
        authenticate(shared, upgrade, device_log),
    )
    .await;
    drop(handshake);
    let (record, tunnel) = match admitted {
        Ok(Ok(admitted)) => admitted,
        Ok(Err(end)) => return end,
        Err(_) => return TunnelEnd::Timeout,
    };
    shared.metrics.tunnel_admitted();
    let registration = shared.tunnels.insert(
        record.name.clone(),
        record.id.clone(),
        tunnel,
        &shared.config.limits,
    );
    let revoked_meanwhile = !matches!(
        shared.registry.device(record.id.clone()).await,
        Ok(Some(DeviceRecord { revoked: false, .. }))
    );
    if revoked_meanwhile {
        shared.tunnels.remove(&record.name, registration.generation);
        return TunnelEnd::Revoked;
    }
    let _ = shared
        .registry
        .touch(vec![record.id.clone()], unix_now())
        .await;
    let end = tokio::select! {
        () = registration.tunnel.closed() => TunnelEnd::Closed,
        () = registration.kicked.cancelled() => TunnelEnd::Kicked,
        () = shared.closing.cancelled() => TunnelEnd::Shutdown,
    };
    shared.tunnels.remove(&record.name, registration.generation);
    let _ = shared.registry.touch(vec![record.id], unix_now()).await;
    end
}

/// Challenges the device, looks up its key and admits it, or ends how it failed.
async fn authenticate<I, E>(
    shared: &Shared,
    upgrade: impl Future<Output = Result<I, E>>,
    device_log: &mut Option<String>,
) -> Result<(DeviceRecord, RelayTunnel), TunnelEnd>
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let upgraded = upgrade.await.map_err(|_| TunnelEnd::UpgradeFailed)?;
    let socket =
        WebSocketStream::from_raw_socket(upgraded, Role::Server, Some(websocket_config())).await;
    let pending = match relay_side::accept(socket, &shared.config.relay_host).await {
        Ok(pending) => pending,
        Err(ConnectError::Version(_)) => return Err(TunnelEnd::Version),
        Err(_) => return Err(TunnelEnd::HandshakeFailed),
    };
    *device_log = Some(pending.device().to_owned());
    let record = match shared.registry.device(pending.device().to_owned()).await {
        Ok(Some(record)) if !record.revoked => record,
        Ok(Some(_)) => {
            let _ = pending.refuse(RefuseCode::Revoked, REVOKED).await;
            return Err(TunnelEnd::Revoked);
        }
        Ok(None) => {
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
    let ready = Ready::new(record.name.clone(), shared.config.device_host(&record.name));
    match pending.admit(&record.public_key, ready).await {
        Ok(tunnel) => Ok((record, tunnel)),
        Err(_) => Err(TunnelEnd::Unauthorized),
    }
}

#[cfg(test)]
mod tests {
    use std::{convert::Infallible, sync::Arc};

    use tempfile::TempDir;
    use tokio::{io::duplex, time::Instant};

    use super::{Handshake, TUNNEL_AUTH_DEADLINE, TunnelEnd, tunnel_session};
    use crate::{
        DeferredIssuer, Registry, Relay, RelayConfig,
        testing::{TEST_DEVICE_ZONE, TEST_RELAY_HOST},
    };

    const DB_FILE: &str = "relay.db";
    const PIPE_BYTES: usize = 64 * 1024;

    #[tokio::test(start_paused = true)]
    async fn a_tunnel_that_never_authenticates_ends_at_the_auth_deadline() {
        let directory = TempDir::new().unwrap();
        let registry = Registry::open(&directory.path().join(DB_FILE)).unwrap();
        let config = RelayConfig::new(TEST_RELAY_HOST, TEST_DEVICE_ZONE);
        let relay = Relay::start(config, registry, Arc::new(DeferredIssuer::default()))
            .await
            .unwrap();
        let shared = relay.shared();
        let (relay_side, _silent_device) = duplex(PIPE_BYTES);
        let handshake = Handshake::acquire(&shared, None).unwrap();
        let started = Instant::now();

        let end = tunnel_session(
            &shared,
            async { Ok::<_, Infallible>(relay_side) },
            handshake,
            &mut None,
        )
        .await;

        assert!(matches!(end, TunnelEnd::Timeout));
        assert_eq!(started.elapsed(), TUNNEL_AUTH_DEADLINE);
    }
}
