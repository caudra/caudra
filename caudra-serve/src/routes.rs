use std::process;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::middleware::{self, Next};
use axum::response::{Html, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderValue, StatusCode};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::auth::{
    Auth, DeviceToken, LoginCode, LoginRefusal, require_cli, require_credential,
    require_loopback_host,
};
use crate::{SIGNED_IN_LINE, print_line};

pub(crate) const PAGE_PATH: &str = "/";
pub(crate) const INFO_PATH: &str = "/api/info";
pub(crate) const SHUTDOWN_PATH: &str = "/api/shutdown";
pub(crate) const LOGIN_CODE_PATH: &str = "/api/login-code";
pub const LOGIN_PATH: &str = "/auth/login";
/// The field of a login request that carries the code.
pub const LOGIN_CODE_FIELD: &str = "code";
const PLACEHOLDER_SCRIPT_PATH: &str = "/placeholder.js";
const PLACEHOLDER_STYLE_PATH: &str = "/placeholder.css";
const PLACEHOLDER_PAGE: &str = include_str!("placeholder/index.html");
const PLACEHOLDER_SCRIPT: &str = include_str!("placeholder/placeholder.js");
const PLACEHOLDER_STYLE: &str = include_str!("placeholder/placeholder.css");
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const NO_STORE: &str = "no-store";
const ONLY_OWN_RESOURCES: &str =
    "default-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const NO_SNIFF: &str = "nosniff";
const NO_REFERRER: &str = "no-referrer";
const LOGIN_BODY_LIMIT: usize = 1024;

#[derive(Clone, Serialize)]
pub(crate) struct ServerInfo {
    pub version: String,
    pub pid: u32,
    pub started_at: Timestamp,
}

#[derive(Deserialize)]
pub(crate) struct LoginRequest {
    pub code: String,
}

#[derive(Serialize)]
pub(crate) struct LoginReply {
    pub token: DeviceToken,
}

/// A fresh login code, and which server minted it, so one call both proves
/// the server is the process its record names and signs a browser in.
#[derive(Serialize, Deserialize)]
pub(crate) struct LoginCodeReply {
    pub pid: u32,
    pub code: LoginCode,
}

pub(crate) struct AppState {
    pub auth: Arc<Auth>,
    pub info: ServerInfo,
    pub stop: CancellationToken,
}

pub(crate) fn router(state: AppState) -> Router {
    let state = Arc::new(state);
    let command_line = Router::new()
        .route(LOGIN_CODE_PATH, post(login_code))
        .route(SHUTDOWN_PATH, post(shutdown))
        .route_layer(middleware::from_fn(require_cli));
    let api = Router::new()
        .route(INFO_PATH, get(info))
        .merge(command_line)
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_credential,
        ));
    Router::new()
        .route(PAGE_PATH, get(Html(PLACEHOLDER_PAGE)))
        .route(
            PLACEHOLDER_SCRIPT_PATH,
            get(([(CONTENT_TYPE, JAVASCRIPT)], PLACEHOLDER_SCRIPT)),
        )
        .route(
            PLACEHOLDER_STYLE_PATH,
            get(([(CONTENT_TYPE, CSS)], PLACEHOLDER_STYLE)),
        )
        .route(
            LOGIN_PATH,
            post(login).layer(DefaultBodyLimit::max(LOGIN_BODY_LIMIT)),
        )
        .merge(api)
        .with_state(state)
        .layer(middleware::from_fn(require_loopback_host))
        .layer(middleware::from_fn(harden_responses))
}

async fn harden_responses(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (CACHE_CONTROL, NO_STORE),
        (CONTENT_SECURITY_POLICY, ONLY_OWN_RESOURCES),
        (X_CONTENT_TYPE_OPTIONS, NO_SNIFF),
        (REFERRER_POLICY, NO_REFERRER),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn info(State(state): State<Arc<AppState>>) -> Json<ServerInfo> {
    Json(state.info.clone())
}

/// The one route without a credential: it trades a login code for a device
/// token. Each sign-in shows on the server's terminal, so a code that leaked
/// does not go unnoticed.
async fn login(
    State(state): State<Arc<AppState>>,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginReply>, LoginRefusal> {
    let token = state.auth.redeem(&request.code, Instant::now())?;
    print_line(SIGNED_IN_LINE);
    Ok(Json(LoginReply { token }))
}

async fn login_code(
    State(state): State<Arc<AppState>>,
) -> Result<Json<LoginCodeReply>, StatusCode> {
    match state.auth.mint_login_code(Instant::now()) {
        Ok(code) => Ok(Json(LoginCodeReply {
            pid: process::id(),
            code,
        })),
        Err(error) => {
            tracing::error!(%error, "no login code");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn shutdown(State(state): State<Arc<AppState>>) -> StatusCode {
    tracing::info!(source = "api", "stop requested");
    state.stop.cancel();
    StatusCode::ACCEPTED
}

#[cfg(test)]
mod tests {
    use http::Method;
    use test_case::test_case;

    use super::*;
    use crate::test_server::TestServer;

    #[test_case(PAGE_PATH ; "page")]
    #[test_case(PLACEHOLDER_SCRIPT_PATH ; "script")]
    #[test_case(INFO_PATH ; "api_without_a_credential")]
    fn responses_are_never_cached_framed_or_sniffed(path: &str) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| request);

        assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], ONLY_OWN_RESOURCES);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
        assert_eq!(reply.headers[REFERRER_POLICY], NO_REFERRER);
    }
}
