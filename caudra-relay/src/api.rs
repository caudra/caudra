//! The signed HTTP API and the tunnel endpoint on the relay host.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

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
    ConnectError, PublicKey, RequestParts, SignedHeaders, VerifyError,
    api::{
        CertificateOrder, CertificateState, CertificateStatus, Device, PATH_DEVICES, PATH_HEALTH,
        PATH_TUNNEL, RegisterRequest, certificate_path, device_path,
    },
    relay_side,
    signing::HEADER_DEVICE,
    wire::{Ready, RefuseCode, SUBPROTOCOL, offers_subprotocol, websocket_config},
};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{handshake::derive_accept_key, protocol::Role},
};
use tracing::{error, info, warn};

use crate::{
    certificates::{CsrError, check_csr, decode_csr, issue, leaf},
    registry::{DeviceRecord, OrderRequest, RegistryError},
    relay::Shared,
    unix_now,
};

/// Large enough for any CSR the device sends, small enough to refuse floods early.
const MAX_BODY: usize = 16 * 1024;
/// How long an order request waits for a fast CA before it answers `pending`.
const ORDER_ANSWER_WAIT: Duration = Duration::from_secs(5);
const ID: &str = "{id}";
const WEBSOCKET: &str = "websocket";
const WEBSOCKET_VERSION: &str = "13";
const HEALTHY: &str = "ok";
const UNKNOWN_DEVICE: &str = "no device is registered with this key";
const REVOKED: &str = "device was revoked";
const REGISTRY_FAILED: &str = "relay registry is unavailable";
const INTERNAL: &str = "internal relay error";
const IPV6_QUOTA_SEGMENTS: usize = 4;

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
        match self {
            Self::Signature(_) => StatusCode::UNAUTHORIZED,
            Self::UnknownDevice | Self::NoCertificate => StatusCode::NOT_FOUND,
            Self::Revoked | Self::Registry(RegistryError::Revoked) => StatusCode::GONE,
            Self::Body(_) | Self::Csr(_) | Self::Upgrade => StatusCode::BAD_REQUEST,
            Self::Registry(RegistryError::RegistrationQuota | RegistryError::OrderQuota) => {
                StatusCode::TOO_MANY_REQUESTS
            }
            Self::Registry(
                RegistryError::KeyReused | RegistryError::OrderPending | RegistryError::NotCurrent,
            ) => StatusCode::CONFLICT,
            Self::Registry(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            error!(error = %self, "API request failed");
            return (status, INTERNAL).into_response();
        }
        (status, self.to_string()).into_response()
    }
}

pub(crate) fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route(PATH_HEALTH, get(|| async { HEALTHY }))
        .route(PATH_DEVICES, post(register))
        .route(&device_path(ID), get(device).delete(forget))
        .route(&certificate_path(ID), post(order).get(certificate))
        .route(PATH_TUNNEL, get(tunnel))
        .route_layer(middleware::from_fn(log_request))
        .with_state(shared)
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
        let body = to_bytes(body, MAX_BODY)
            .await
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

/// IPv4 addresses count alone; IPv6 clients count per /64, which one subscriber usually holds.
fn quota_key(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => {
            let prefix: Vec<String> = ip.segments()[..IPV6_QUOTA_SEGMENTS]
                .iter()
                .map(|segment| format!("{segment:x}"))
                .collect();
            format!("{}::/64", prefix.join(":"))
        }
    }
}

async fn register(
    State(shared): State<Arc<Shared>>,
    Extension(client): Extension<ClientAddr>,
    request: SignedRequest,
) -> Result<Json<Device>, ApiError> {
    let body: RegisterRequest = request.json()?;
    request.verify(&shared, &body.public_key)?;
    let limit = shared.config.limits.registrations_per_ip_per_day;
    let device = shared
        .registry
        .register(body.public_key, quota_key(client.0.ip()), limit, unix_now())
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
    let row = shared
        .registry
        .begin_order(
            OrderRequest {
                device: device.id.clone(),
                key_hash,
                replaces: order.replaces.clone(),
            },
            shared.config.limits.orders_per_week,
            unix_now(),
        )
        .await?;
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
    let finished = shared
        .registry
        .finish_order(row, outcome.map_err(|error| error.to_string()))
        .await;
    if let Err(error) = finished {
        error!(device, %error, "recording the certificate order failed");
    }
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
    let upgraded = request
        .extensions_mut()
        .remove::<OnUpgrade>()
        .ok_or(ApiError::Upgrade)?;
    tokio::spawn(serve_tunnel(shared, upgraded, peer));
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(UPGRADE, WEBSOCKET)
        .header(CONNECTION, UPGRADE.as_str())
        .header(SEC_WEBSOCKET_ACCEPT, accept)
        .header(SEC_WEBSOCKET_PROTOCOL, SUBPROTOCOL)
        .body(Body::empty())
        .map_err(|_| ApiError::Upgrade)
}

/// How a device tunnel ended, for its log event.
#[derive(Debug, Clone, Copy)]
enum TunnelEnd {
    UpgradeFailed,
    HandshakeFailed,
    Version,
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

async fn serve_tunnel(shared: Arc<Shared>, upgraded: OnUpgrade, peer: Option<SocketAddr>) {
    let started = Instant::now();
    let mut device = None;
    let end = tunnel_session(&shared, upgraded, &mut device).await;
    info!(
        peer = peer.map(|peer| peer.ip().to_string()),
        device,
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        outcome = end.label(),
        "tunnel closed"
    );
}

async fn tunnel_session(
    shared: &Shared,
    upgraded: OnUpgrade,
    device_log: &mut Option<String>,
) -> TunnelEnd {
    let Ok(upgraded) = upgraded.await else {
        return TunnelEnd::UpgradeFailed;
    };
    let socket = WebSocketStream::from_raw_socket(
        TokioIo::new(upgraded),
        Role::Server,
        Some(websocket_config()),
    )
    .await;
    let pending = match relay_side::accept(socket, &shared.config.relay_host).await {
        Ok(pending) => pending,
        Err(ConnectError::Version(_)) => return TunnelEnd::Version,
        Err(_) => return TunnelEnd::HandshakeFailed,
    };
    *device_log = Some(pending.device().to_owned());
    let record = match shared.registry.device(pending.device().to_owned()).await {
        Ok(Some(record)) if !record.revoked => record,
        Ok(Some(_)) => {
            let _ = pending.refuse(RefuseCode::Revoked, REVOKED).await;
            return TunnelEnd::Revoked;
        }
        Ok(None) => {
            let _ = pending
                .refuse(RefuseCode::UnknownDevice, UNKNOWN_DEVICE)
                .await;
            return TunnelEnd::UnknownDevice;
        }
        Err(error) => {
            warn!(%error, "looking up a tunnel's device failed");
            let _ = pending.refuse(RefuseCode::Other, REGISTRY_FAILED).await;
            return TunnelEnd::RegistryFailed;
        }
    };
    let ready = Ready::new(record.name.clone(), shared.config.device_host(&record.name));
    let Ok(tunnel) = pending.admit(&record.public_key, ready).await else {
        return TunnelEnd::Unauthorized;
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

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use test_case::test_case;

    use super::*;

    #[test_case(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)), "203.0.113.7" ; "ipv4")]
    #[test_case(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 3, 4, 5, 6)), "2001:db8:1:2::/64" ; "ipv6_prefix")]
    #[test_case(IpAddr::V6(Ipv4Addr::new(198, 51, 100, 1).to_ipv6_mapped()), "198.51.100.1" ; "ipv4_mapped")]
    fn quota_key_groups_addresses(ip: IpAddr, key: &str) {
        assert_eq!(quota_key(ip), key);
    }
}
