use std::net::SocketAddr;
use std::process;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use caudra_storage::StateDir;
use http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderValue, StatusCode};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::acp_socket::{self, ACP_PATH, Sockets, TICKET_PATH};
#[cfg(feature = "web-ui")]
use crate::assets::pages;
use crate::auth::{
    Auth, DeviceToken, Hosts, LoginCode, LoginRefusal, require_cli, require_credential,
    require_known_host, require_same_origin,
};
use crate::devices::{self, DEVICE_PATH, DEVICES_PATH, device_label};
use crate::follow::{self, FOLLOW_PATH};
use crate::grouped::{self, PROJECT_SESSIONS_PATH, WORKTREE_SESSIONS_PATH};
#[cfg(not(feature = "web-ui"))]
use crate::placeholder::pages;
use crate::projects::{self, PROJECT_WORKTREES_PATH, Projects, SESSION_PATH, WORKTREE_PATH};
use crate::sessions::{self, HELD_PATH, PROJECTS_PATH, SEARCH_PATH};
use crate::status::{self, STATUS_PATH, StatusHub};
use crate::take_over::{self, TAKE_OVER_PATH, TakeOvers};
use crate::terminal::{
    self, TERMINAL_CONNECT_PATH, TERMINAL_PATH, TERMINAL_TICKET_PATH, TERMINALS_PATH, Terminals,
};
use crate::{Peer, SIGNED_IN_LINE, print_line};

pub(crate) const INFO_PATH: &str = "/api/info";
pub(crate) const SHUTDOWN_PATH: &str = "/api/shutdown";
pub(crate) const LOGIN_CODE_PATH: &str = "/api/login-code";
pub const LOGIN_PATH: &str = "/auth/login";
/// The field of a login request that carries the code.
pub const LOGIN_CODE_FIELD: &str = "code";
const NO_STORE: &str = "no-store";
pub(crate) const ONLY_OWN_RESOURCES: &str =
    "default-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
pub(crate) const NO_SNIFF: &str = "nosniff";
pub(crate) const NO_REFERRER: &str = "no-referrer";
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

/// A fresh login code, which server minted it, and where other devices reach
/// that server, so one call both proves the server is the process its record
/// names and signs a browser in, on this machine or another.
#[derive(Serialize, Deserialize)]
pub(crate) struct LoginCodeReply {
    pub pid: u32,
    pub code: LoginCode,
    #[serde(default)]
    pub addresses: Vec<SocketAddr>,
    /// False from a server too old to say, which then reads as loopback
    /// only, as it did.
    #[serde(default)]
    pub listens_beyond_loopback: bool,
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
    pub take_overs: TakeOvers,
    pub hosts: Hosts,
    pub allowed_origins: Vec<String>,
    /// Where other devices reach the server: none for one on loopback.
    pub pair_addresses: Vec<SocketAddr>,
    pub listens_beyond_loopback: bool,
}

pub(crate) fn router(state: AppState) -> Router {
    let state = Arc::new(state);
    let command_line = Router::new()
        .route(LOGIN_CODE_PATH, post(login_code))
        .route(SHUTDOWN_PATH, post(shutdown))
        .merge(crate::browser::command_line_routes())
        .route_layer(middleware::from_fn(require_cli));
    let following = Router::new()
        .route(FOLLOW_PATH, post(follow::upgrade))
        .route_layer(middleware::from_fn(require_cli))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_credential,
        ));
    let api = Router::new()
        .route(crate::media::PATH, get(crate::media::get))
        .route(
            crate::media::FRAME_TICKET_PATH,
            post(crate::media::frame_ticket),
        )
        .route(
            crate::media::SVG_FRAME_TICKET_PATH,
            post(crate::media::svg_frame_ticket),
        )
        .route(
            crate::media::PLAY_TICKET_PATH,
            post(crate::media::play_ticket),
        )
        .merge(crate::workbench::routes())
        .merge(crate::browser::routes())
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
        .route(
            SESSION_PATH,
            get(projects::session_directory).patch(sessions::arrange),
        )
        .route(TAKE_OVER_PATH, post(take_over::take_over))
        .route(STATUS_PATH, get(status::stream))
        .route(TERMINALS_PATH, get(terminal::list).post(terminal::open))
        .route(TERMINAL_PATH, put(terminal::resize).delete(terminal::close))
        .route(TERMINAL_TICKET_PATH, post(terminal::ticket))
        .route(
            DEVICES_PATH,
            get(devices::list).delete(devices::sign_out_all),
        )
        .route(DEVICE_PATH, delete(devices::sign_out))
        .merge(command_line)
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_credential,
        ));
    let same_origin = pages(Router::new())
        .route(crate::media::FRAME_PATH, get(crate::media::frame))
        .route(crate::media::SVG_FRAME_PATH, get(crate::media::svg_frame))
        .route(crate::media::PLAY_PATH, get(crate::media::play))
        .merge(crate::workbench::ticketed_routes())
        .merge(crate::browser::socket_routes())
        .route(
            LOGIN_PATH,
            post(login).layer(DefaultBodyLimit::max(LOGIN_BODY_LIMIT)),
        )
        .route(ACP_PATH, get(acp_socket::upgrade))
        .route(TERMINAL_CONNECT_PATH, get(terminal::connect))
        .merge(following)
        .merge(api)
        .with_state(Arc::clone(&state))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_same_origin,
        ));
    Router::new()
        .merge(crate::browser::frame_routes().with_state(Arc::clone(&state)))
        .merge(same_origin)
        .layer(middleware::from_fn_with_state(state, require_known_host))
        .layer(middleware::from_fn(harden_responses))
}

/// Caching and the CSP default to the strictest values; only the web UI's
/// own files set theirs.
async fn harden_responses(request: Request, next: Next) -> Response {
    let media = request.uri().path().starts_with(crate::media::PREFIX);
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (CACHE_CONTROL, NO_STORE),
        (
            CONTENT_SECURITY_POLICY,
            if media {
                crate::media::CSP
            } else {
                ONLY_OWN_RESOURCES
            },
        ),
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
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginReply>, LoginRefusal> {
    let label = device_label(&headers);
    let token = state
        .auth
        .redeem(&request.code, label.clone(), Instant::now())?;
    print_line(format_args!("{SIGNED_IN_LINE}: {label} from {peer}"));
    Ok(Json(LoginReply { token }))
}

async fn login_code(
    State(state): State<Arc<AppState>>,
) -> Result<Json<LoginCodeReply>, StatusCode> {
    match state.auth.mint_login_code(Instant::now()) {
        Ok(code) => Ok(Json(LoginCodeReply {
            pid: process::id(),
            code,
            addresses: state.pair_addresses.clone(),
            listens_beyond_loopback: state.listens_beyond_loopback,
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
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Mutex;

    use http::Method;
    use http::header::{AUTHORIZATION, ORIGIN, UPGRADE};
    use test_case::test_case;
    use tracing::Level;
    use tracing_subscriber::fmt::MakeWriter;

    use super::*;
    use crate::acp_socket::{BEARER_SCHEME, WEBSOCKET};
    use crate::auth::{CLI_ONLY_REFUSED, FOREIGN_ORIGIN_REFUSED, NO_CREDENTIAL_REFUSED, Principal};
    use crate::media::PREFIX;
    #[cfg(not(feature = "web-ui"))]
    use crate::placeholder::SCRIPT_PATH;
    #[cfg(not(feature = "web-ui"))]
    use crate::test_server::PAGE_PATH;
    use crate::test_server::TestServer;
    use crate::{LOOPBACK_ONLY, NO_REACHABLE_ADDRESS, REBIND_ADVICE, no_pair_line};

    const EPHEMERAL_FIELD: &str = "ephemeral";
    const TICKET_FIELD: &str = "ticket";
    const LEAKED_TICKET: &str = "nEvErLoGgEdTiCkEtnEvErLoGgEdTiCkEtnEvErLoG";
    const MEDIA_HASH: &str = "4d1e5c0f9b2a7d3e8c6f0a1b2c3d4e5f60718293a4b5c6d7e8f9011223344556";
    const WORKTREE_PLAY: &str = "/api/worktrees/AAAAAAAAAAAAAAAAAAAAAA/play";
    const DOM_FRAME: &str = "/api/browser/project/dom/frame/capability";
    const DEVTOOLS: &str = "/api/browser/project/devtools/tab";
    const UNROUTED: &str = "unrouted";
    const ANOTHER_ORIGIN: &str = "http://elsewhere.example";
    const OPAQUE_ORIGIN: &str = "null";

    /// The command line's answer when a server has no link to print: a
    /// server on a wildcard may yet have no address another device reaches,
    /// which is not the same as one on loopback.
    #[test_case(Ipv4Addr::LOCALHOST.into(), LOOPBACK_ONLY ; "loopback_bind")]
    #[test_case(Ipv4Addr::UNSPECIFIED.into(), NO_REACHABLE_ADDRESS ; "wildcard_bind")]
    fn pair_without_a_link_says_why_then_how_to_rebind(ip: IpAddr, why: &str) {
        let server = TestServer::start_bound(ip);

        let reply = server.send_without_origin(Method::POST, LOGIN_CODE_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        let reply: LoginCodeReply = serde_json::from_str(&reply.body).unwrap();

        assert_eq!(
            no_pair_line(reply.listens_beyond_loopback),
            format!("{why} {REBIND_ADVICE}")
        );
    }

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

    /// A ticket travels in the query of a frame or playback route and in the path of a DevTools
    /// socket. Requests carry one each way, also to a path no route matches. The server logs
    /// the ones it refuses, and no log line holds a ticket.
    #[test]
    fn ticketed_requests_never_log_their_tickets() {
        static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(Level::TRACE)
                .with_ansi(false)
                .with_writer(|| LOGS.make_writer())
                .finish(),
        )
        .unwrap();
        let server = TestServer::start();
        let device = format!("{BEARER_SCHEME} {}", server.device_token());
        let origin = server.origin();
        let frame = format!("{PREFIX}{MEDIA_HASH}/frame");
        let minted = server
            .server
            .auth
            .mint_workbench_ticket(frame.clone(), Principal::Cli, Instant::now())
            .unwrap();
        let tickets = [minted.expose(), LEAKED_TICKET];

        for ticket in tickets {
            let query = format!("?{TICKET_FIELD}={ticket}");
            let devtools_socket = || vec![(ORIGIN, OPAQUE_ORIGIN), (UPGRADE, WEBSOCKET)];
            for (method, path, headers) in [
                (Method::GET, format!("{frame}{query}"), vec![]),
                (
                    Method::POST,
                    format!("{frame}{query}"),
                    vec![(ORIGIN, ANOTHER_ORIGIN)],
                ),
                (
                    Method::GET,
                    format!("{PREFIX}{MEDIA_HASH}/play{query}"),
                    vec![],
                ),
                (Method::GET, format!("{WORKTREE_PLAY}{query}"), vec![]),
                (
                    Method::GET,
                    format!("{DOM_FRAME}{query}"),
                    vec![(ORIGIN, OPAQUE_ORIGIN)],
                ),
                (
                    Method::GET,
                    format!("{DEVTOOLS}/{ticket}"),
                    devtools_socket(),
                ),
                (
                    Method::GET,
                    format!("{DEVTOOLS}/{ticket}/{UNROUTED}"),
                    devtools_socket(),
                ),
                (Method::GET, format!("{INFO_PATH}{query}"), vec![]),
                (
                    Method::POST,
                    format!("{LOGIN_CODE_PATH}{query}"),
                    vec![(ORIGIN, origin.as_str()), (AUTHORIZATION, device.as_str())],
                ),
            ] {
                server.send_without_origin(method, &path, |request| {
                    headers.into_iter().fold(request, |request, (name, value)| {
                        request.header(name, value)
                    })
                });
            }
        }

        let logs = String::from_utf8(LOGS.lock().unwrap().clone()).unwrap();
        for refusal in [
            FOREIGN_ORIGIN_REFUSED,
            NO_CREDENTIAL_REFUSED,
            CLI_ONLY_REFUSED,
        ] {
            assert!(logs.contains(refusal), "no {refusal:?} in {logs}");
        }
        for ticket in tickets {
            assert!(!logs.contains(ticket), "{ticket} logged in {logs}");
        }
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
