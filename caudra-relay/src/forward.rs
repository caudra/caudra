//! How the relay reaches its device authority: in process, or a remote issuer over mutual TLS
//! with both certificates pinned.

use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Router,
    body::{Body, Bytes, to_bytes},
    http::{
        HeaderValue, Method, Request, StatusCode,
        header::{CONTENT_TYPE, InvalidHeaderValue},
    },
    response::{IntoResponse, Response},
};
use hyper::service::Service;
use hyper_util::service::TowerToHyperService;
use thiserror::Error;
use url::Url;

use crate::{
    authority::{Authority, PATH_SYNC, RelayLocation, SyncAnswer, SyncRequest},
    identity::{CertPin, Identity, IdentityError},
    registry::{CappedDevice, FlaggedDevice},
};

/// A forwarded request waits this long for the issuer, which answers an order within seconds.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HTTPS: &str = "https";
const ROOT_PATH: &str = "/";
const JSON: HeaderValue = HeaderValue::from_static("application/json");

#[derive(Debug, Error)]
pub enum RemoteIssuerError {
    #[error("the issuer URL must be https with no path, query or fragment: {0}")]
    Url(Url),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("the issuer client does not build: {0}")]
    Http(#[from] reqwest::Error),
}

/// Why a request to the authority got no answer.
#[derive(Debug, Error)]
pub(crate) enum Unreachable {
    #[error("the issuer did not answer: {0}")]
    Http(#[from] reqwest::Error),
    #[error("the issuer request does not build: {0}")]
    Request(#[from] axum::http::Error),
    #[error("the issuer answered the sync with {0}")]
    Status(StatusCode),
    #[error("the issuer's sync answer does not parse: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the issuer request names an invalid header: {0}")]
    Header(#[from] InvalidHeaderValue),
    #[error("the issuer's answer body failed: {0}")]
    Body(#[from] axum::Error),
}

/// An issuer on another host, which the relay reaches over mutual TLS.
pub struct RemoteIssuer {
    http: reqwest::Client,
    base: Url,
}

impl RemoteIssuer {
    /// Dials `base` with `identity`, trusting only the certificate `issuer` pins. Each request
    /// gets a connection of its own, so an issuer that restarted leaves no stale one behind.
    pub fn new(base: Url, identity: &Identity, issuer: CertPin) -> Result<Self, RemoteIssuerError> {
        let bare = base.scheme() == HTTPS
            && base.path() == ROOT_PATH
            && base.query().is_none()
            && base.fragment().is_none();
        if !bare {
            return Err(RemoteIssuerError::Url(base));
        }
        Ok(Self {
            http: issuer_http(identity, issuer)?,
            base,
        })
    }
}

/// An HTTP client that presents `identity` and trusts only the server `issuer` pins.
pub(crate) fn issuer_http(
    identity: &Identity,
    issuer: CertPin,
) -> Result<reqwest::Client, RemoteIssuerError> {
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(identity.client_config(issuer)?)
        .no_proxy()
        .pool_max_idle_per_host(0)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(FORWARD_TIMEOUT)
        .build()?)
}

/// The authority a relay asks about devices.
pub enum DeviceAuthority {
    /// In process, as a single-host relay runs.
    Local(Arc<Authority>),
    Remote(RemoteIssuer),
}

/// An authority's answer, passed to the device unchanged.
pub(crate) struct Answer {
    pub status: StatusCode,
    pub content_type: Option<HeaderValue>,
    pub body: Bytes,
}

impl IntoResponse for Answer {
    fn into_response(self) -> Response {
        let mut response = (self.status, self.body).into_response();
        if let Some(content_type) = self.content_type {
            response.headers_mut().insert(CONTENT_TYPE, content_type);
        }
        response
    }
}

pub(crate) enum IssuerLink {
    Local {
        authority: Arc<Authority>,
        router: Router,
    },
    Remote(RemoteIssuer),
}

impl From<DeviceAuthority> for IssuerLink {
    fn from(authority: DeviceAuthority) -> Self {
        match authority {
            DeviceAuthority::Local(authority) => Self::Local {
                router: authority
                    .router()
                    .layer(Extension(RelayLocation::default())),
                authority,
            },
            DeviceAuthority::Remote(remote) => Self::Remote(remote),
        }
    }
}

impl IssuerLink {
    pub fn local(&self) -> Option<&Arc<Authority>> {
        match self {
            Self::Local { authority, .. } => Some(authority),
            Self::Remote(_) => None,
        }
    }

    /// Sends `request`, whose URI is a path and query, and returns the authority's answer.
    pub async fn send(&self, request: Request<Bytes>) -> Result<Answer, Unreachable> {
        match self {
            Self::Local { router, .. } => {
                let response = TowerToHyperService::new(router.clone())
                    .call(request.map(Body::from))
                    .await
                    .unwrap_or_else(|never| match never {});
                let (parts, body) = response.into_parts();
                Ok(Answer {
                    status: parts.status,
                    content_type: parts.headers.get(CONTENT_TYPE).cloned(),
                    body: to_bytes(body, usize::MAX).await?,
                })
            }
            Self::Remote(remote) => {
                let (parts, body) = request.into_parts();
                let mut url = remote.base.clone();
                url.set_path(parts.uri.path());
                url.set_query(parts.uri.query());
                let response = remote
                    .http
                    .request(parts.method, url)
                    .headers(parts.headers)
                    .body(body)
                    .send()
                    .await?;
                let status = response.status();
                let content_type = response.headers().get(CONTENT_TYPE).cloned();
                Ok(Answer {
                    status,
                    content_type,
                    body: response.bytes().await?,
                })
            }
        }
    }

    /// Reports the devices seen online and those flagged or capped, and returns the devices
    /// changed after cursor `since`.
    pub async fn sync(
        &self,
        seen: Vec<String>,
        since: u64,
        capped: Vec<CappedDevice>,
        flagged: Vec<FlaggedDevice>,
    ) -> Result<SyncAnswer, Unreachable> {
        let body = serde_json::to_vec(&SyncRequest {
            seen,
            since,
            capped,
            flagged,
        })?;
        let request = Request::builder()
            .method(Method::POST)
            .uri(PATH_SYNC)
            .header(CONTENT_TYPE, JSON)
            .body(Bytes::from(body))?;
        let answer = self.send(request).await?;
        if !answer.status.is_success() {
            return Err(Unreachable::Status(answer.status));
        }
        Ok(serde_json::from_slice(&answer.body)?)
    }
}
