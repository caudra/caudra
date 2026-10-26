use std::process;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use caudra_storage::StateDir;
use http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderValue, StatusCode};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::acp_socket::{self, ACP_PATH, Sockets, TICKET_PATH};
#[cfg(feature = "web-ui")]
use crate::assets::pages;
use crate::auth::{
    Auth, DeviceToken, LoginCode, LoginRefusal, require_cli, require_credential,
    require_loopback_host,
};
use crate::grouped::{self, PROJECT_SESSIONS_PATH, WORKTREE_SESSIONS_PATH};
#[cfg(not(feature = "web-ui"))]
use crate::placeholder::pages;
use crate::projects::{self, PROJECT_WORKTREES_PATH, Projects, SESSION_PATH, WORKTREE_PATH};
use crate::sessions::{self, HELD_PATH, PROJECTS_PATH, SEARCH_PATH};
use crate::status::{self, STATUS_PATH, StatusHub};
use crate::terminal::{
    self, TERMINAL_CONNECT_PATH, TERMINAL_PATH, TERMINAL_TICKET_PATH, TERMINALS_PATH, Terminals,
};
use crate::{SIGNED_IN_LINE, print_line};

pub(crate) const INFO_PATH: &str = "/api/info";
pub(crate) const SHUTDOWN_PATH: &str = "/api/shutdown";
pub(crate) const LOGIN_CODE_PATH: &str = "/api/login-code";
pub const LOGIN_PATH: &str = "/auth/login";
/// The field of a login request that carries the code.
pub const LOGIN_CODE_FIELD: &str = "code";
const NO_STORE: &str = "no-store";
pub(crate) const ONLY_OWN_RESOURCES: &str =
    "default-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const NO_SNIFF: &str = "nosniff";
const NO_REFERRER: &str = "no-referrer";
const LOGIN_BODY_LIMIT: usize = 1024;

#[derive(Clone, Serialize)]
pub(crate) struct ServerInfo {
    pub version: String,
    pub pid: u32,
    pub started_at: Timestamp,
    /// Sessions live in a root that goes with the server, which a `caudra`
    /// started from a terminal does not find.
    pub ephemeral: bool,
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
    pub sockets: Arc<Sockets>,
    pub terminals: Arc<Terminals>,
    pub state_dir: StateDir,
    pub projects: Projects,
    pub status: StatusHub,
}

pub(crate) fn router(state: AppState) -> Router {
    let state = Arc::new(state);
    let command_line = Router::new()
        .route(LOGIN_CODE_PATH, post(login_code))
        .route(SHUTDOWN_PATH, post(shutdown))
        .route_layer(middleware::from_fn(require_cli));
    let api = Router::new()
        .route(INFO_PATH, get(info))
        .route(TICKET_PATH, post(acp_socket::ticket))
        .route(SEARCH_PATH, get(sessions::search))
        .route(HELD_PATH, get(sessions::held))
        .route(PROJECTS_PATH, get(sessions::projects))
        .route(
            projects::PROJECTS_PATH,
            get(projects::list).post(projects::add),
        )
        .route(
            PROJECT_WORKTREES_PATH,
            get(projects::worktrees).post(projects::create),
        )
        .route(WORKTREE_PATH, delete(projects::remove))
        .route(PROJECT_SESSIONS_PATH, get(grouped::of_project))
        .route(WORKTREE_SESSIONS_PATH, get(grouped::of_worktree))
        .route(SESSION_PATH, get(projects::session_directory))
        .route(STATUS_PATH, get(status::stream))
        .route(TERMINALS_PATH, get(terminal::list).post(terminal::open))
        .route(TERMINAL_PATH, put(terminal::resize).delete(terminal::close))
        .route(TERMINAL_TICKET_PATH, post(terminal::ticket))
        .merge(command_line)
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_credential,
        ));
    pages(Router::new())
        .route(
            LOGIN_PATH,
            post(login).layer(DefaultBodyLimit::max(LOGIN_BODY_LIMIT)),
        )
        .route(ACP_PATH, get(acp_socket::upgrade))
        .route(TERMINAL_CONNECT_PATH, get(terminal::connect))
        .merge(api)
        .with_state(state)
        .layer(middleware::from_fn(require_loopback_host))
        .layer(middleware::from_fn(harden_responses))
}

/// Caching and the CSP default to the strictest values; only the web UI's
/// own files set theirs.
async fn harden_responses(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (CACHE_CONTROL, NO_STORE),
        (CONTENT_SECURITY_POLICY, ONLY_OWN_RESOURCES),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    for (name, value) in [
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
    #[cfg(not(feature = "web-ui"))]
    use crate::placeholder::SCRIPT_PATH;
    #[cfg(not(feature = "web-ui"))]
    use crate::test_server::PAGE_PATH;
    use crate::test_server::TestServer;

    const EPHEMERAL_FIELD: &str = "ephemeral";

    #[test_case(false ; "persistent")]
    #[test_case(true ; "ephemeral")]
    fn info_says_whether_sessions_go_with_the_server(ephemeral: bool) {
        let server = if ephemeral {
            TestServer::start_ephemeral()
        } else {
            TestServer::start()
        };

        let reply = server.send(Method::GET, INFO_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        let info: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(info[EPHEMERAL_FIELD], ephemeral);
    }

    #[test]
    fn api_responses_are_never_cached_framed_or_sniffed() {
        assert_hardened(INFO_PATH);
    }

    #[cfg(not(feature = "web-ui"))]
    #[test_case(PAGE_PATH ; "page")]
    #[test_case(SCRIPT_PATH ; "script")]
    fn placeholder_is_never_cached_framed_or_sniffed(path: &str) {
        assert_hardened(path);
    }

    fn assert_hardened(path: &str) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| request);

        assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], ONLY_OWN_RESOURCES);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
        assert_eq!(reply.headers[REFERRER_POLICY], NO_REFERRER);
    }
}
