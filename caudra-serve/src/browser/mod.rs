//! The built-in browser's routes: one Chromium per profile, which profile each project uses, its
//! viewer and DevTools sockets, the download the user consents to, the ports this user listens
//! on, and the agent calls a terminal sends over the control socket.

mod asker;
mod command;
mod dom;
mod profiles;
mod reach;
mod service;
mod sockets;
pub(crate) use dom::{CROSS_ORIGIN, CROSS_ORIGIN_RESOURCE_POLICY, RESOURCE_CSP};
pub(crate) use sockets::relay_config;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, MatchedPath, Path, Query, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use caudra_agent::tools::native::browser::{self, BrowserReach};
use caudra_agent::tools::native::html_render::MAX_HTML_BYTES;
use caudra_browser::agent::{
    AGENT_PATH, AGENT_PROTOCOL_VERSION, AgentCall, AgentError, AgentReply,
};
use caudra_browser::capture::{CaptureInfo, CaptureKind};
use caudra_browser::deck_export::MAX_ENCODED_DECK_BYTES;
use caudra_browser::devtools::{FRONTEND_PAGE, NO_FRONTEND};
use caudra_browser::ports::{self, ListeningPort};
use caudra_browser::upload::MAX_ENCODED_UPLOAD_BYTES;
use caudra_browser::wire::{
    BrowserStatus, DevtoolsTicketReply, DevtoolsTicketRequest, InstallProgress, InstallRequest,
    RunningBrowser, ViewerKind,
};
use caudra_link::control::ProcessKind;
use caudra_storage::StateDir;
use http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderValue, StatusCode, Uri};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use crate::auth::{Principal, calling_space, request_host};
use crate::instance::{ServiceHost, serves_here, service_host};
use crate::lifetime::Lifetime;
use crate::link::{Selection, spawn_blocking};
use crate::media::{self, PLAYBACK_CACHE, PlayTicketReply, TicketQuery};
use crate::node::NodeState;
use crate::routes::{NO_SNIFF, attachment};
use crate::websocket;

pub use command::{
    BrowserProfileError, CookieProfile, PROFILES_NEED_SERVE, browser_profiles,
    create_browser_profile, delete_browser_profile, import_browser_cookies,
    preview_browser_cookies, running_browsers, set_browser_profile_extensions,
    set_browser_profile_filter_lists, stop_browser, use_browser_profile,
};
pub use reach::browser_reach;
#[cfg(all(test, not(feature = "web-ui")))]
pub(crate) use service::NO_PRINT_PAGE;
use service::ServingError;
pub(crate) use service::{BrowserState, Browsers, ExportError, export_drawing, project_downloads};

use asker::Asker;
use reach::{AGENT_CALL_TIMEOUT, InProcess, Linked, OverSocket, keep_linked};
#[cfg(all(test, unix))]
pub(crate) use reach::{NODE_UNREACHABLE, NOT_SERVING};

const INSTALL_PATH: &str = "/browser/install";
pub(crate) const RUNNING_PATH: &str = "/browser/running";
pub(crate) const RUNNING_ONE_PATH: &str = "/browser/running/{name}";
pub(crate) const PORTS_PATH: &str = "/browser/ports";
pub(crate) const STATUS_PATH: &str = "/browser/{project}/status";
const PROJECT_PARAMETER: &str = "{project}";
pub(crate) const VIEWER_TICKET_PATH: &str = "/browser/{project}/viewer/{kind}/ticket";
const VIEWER_PATH: &str = "/browser/{project}/viewer/{kind}/connect";
const DEVTOOLS_TICKET_PATH: &str = "/browser/{project}/devtools-ticket";
const DEVTOOLS_PATH: &str = "/browser/{project}/devtools/{tab}/{ticket}";
const DEVTOOLS_UI_PATH: &str = "/browser/{project}/devtools-ui/{*path}";
const DOWNLOAD_PATH: &str = "/browser/{project}/downloads/{guid}";
const DOWNLOAD_TICKET_PATH: &str = "/browser/{project}/downloads/{guid}/ticket";
const GUID_PARAMETER: &str = "{guid}";
const CAPTURES_PATH: &str = "/browser/{project}/captures";
const CAPTURE_PATH: &str = "/browser/{project}/captures/{capture}";
const CAPTURE_TICKET_PATH: &str = "/browser/{project}/captures/{capture}/ticket";
const CAPTURE_PARAMETER: &str = "{capture}";
/// A download link opens a file of the server, so it gets no script and no subresource.
const DOWNLOAD_CSP: &str = "sandbox; default-src 'none'";
/// DevTools runs with an opaque origin wherever it is framed, so it never reaches the device
/// token or `/api`: its own socket's ticket is all it holds.
pub(crate) const DEVTOOLS_CSP: &str =
    "sandbox allow-scripts allow-popups allow-modals allow-downloads; frame-ancestors 'self'";
const ASSET_CACHE: &str = "private, max-age=3600";
/// Longer than DevTools' page takes to load its files on a busy machine.
const DEVTOOLS_ASSET_WAIT: Duration = Duration::from_secs(60);
/// The sandboxed frame's opaque origin loads DevTools' module scripts in CORS mode. The files are
/// Chrome's own and hold no data, so any origin may read them.
pub(crate) const ANY_ORIGIN: &str = "*";
const OCTET_STREAM: &str = "application/octet-stream";
const CONSENT_REQUIRED: &str = "Downloading a browser needs the user's consent";
const ALREADY_INSTALLING: &str = "A browser download is already under way";
const DEVICE_ONLY: &str =
    "Only a signed-in browser may download a browser, with the user's consent";
pub(crate) const NOT_RUNNING: &str = "This project's browser is not running";
pub(crate) const NO_RUNNING_BROWSER: &str = "No browser runs with that profile";
const NO_SUCH_TAB: &str = "No such tab in this project's browser";
pub(crate) const DEVTOOLS_OUTSIDE_ROOTS: &str = "DevTools can open any file on this machine, so it does not open for a hub held to the roots of the link limits";
const NO_SUCH_DOWNLOAD: &str = "No finished download by that id";
const NO_TICKET: &str = "This download link has expired or was never issued";
const NO_SUCH_CAPTURE: &str = "No ready capture of this project by that id";
pub(crate) const NOT_A_PROJECT: &str = "the session's directory is in no project";
pub(crate) const SERVED_ELSEWHERE: &str =
    "This machine's browser runs in `caudra serve`. Link that server to the hub to use it.";
#[cfg(unix)]
pub(crate) const RUN_BY_NODE: &str = "This machine's browser runs in `caudra node`.";
/// The largest agent call is `render.screenshot` of HTML or SVG at the render limit, where JSON
/// escapes a control character to six bytes, a drawing export of the largest deck in base64, or
/// an upload of the most files it takes in base64, whichever is largest; the rest of the call fits
/// in the headroom.
const AGENT_BODY_LIMIT: usize = larger(
    larger(6 * MAX_HTML_BYTES, MAX_ENCODED_DECK_BYTES),
    MAX_ENCODED_UPLOAD_BYTES,
) + AGENT_CALL_HEADROOM;
const AGENT_CALL_HEADROOM: usize = 64 * 1024;

const fn larger(one: usize, other: usize) -> usize {
    if one > other { one } else { other }
}

#[derive(Debug, Serialize)]
pub(crate) struct ApiError {
    #[serde(skip)]
    status: StatusCode,
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

impl ApiError {
    fn new(status: StatusCode, error: impl ToString) -> Self {
        Self {
            status,
            error: error.to_string(),
            reason: None,
        }
    }
}

impl From<ServingError> for ApiError {
    fn from(error: ServingError) -> Self {
        let status = match &error {
            ServingError::Browser(_) => StatusCode::CONFLICT,
            ServingError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self)).into_response()
    }
}

/// The routes a device token or the secret opens.
pub(crate) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(INSTALL_PATH, post(install))
        .route(RUNNING_PATH, get(running))
        .route(RUNNING_ONE_PATH, delete(stop))
        .route(PORTS_PATH, get(listening))
        .route(STATUS_PATH, get(status))
        .route(VIEWER_TICKET_PATH, post(ticket))
        .route(DEVTOOLS_TICKET_PATH, post(devtools_ticket))
        .route(dom::FRAME_TICKET_PATH, post(dom::frame_ticket))
        .route(DOWNLOAD_PATH, get(download))
        .route(DOWNLOAD_TICKET_PATH, post(download_ticket))
        .route(CAPTURES_PATH, get(captures))
        .route(CAPTURE_TICKET_PATH, post(capture_ticket))
        .merge(profiles::routes())
}

/// The routes only the command line's secret opens.
pub(crate) fn command_line_routes() -> Router<Arc<NodeState>> {
    Router::new().route(
        AGENT_PATH,
        post(agent).layer(DefaultBodyLimit::max(AGENT_BODY_LIMIT)),
    )
}

/// Refuses every browser route but the status while another process runs this node's state
/// directory's browsers, as its `caudra serve` or its `caudra node` does, and stops this
/// process's own. The status then says this process runs none, so a hub's lists let go of them.
pub(crate) async fn unless_served_elsewhere(
    State(state): State<Arc<NodeState>>,
    request: Request,
    next: Next,
) -> Response {
    if serves_here() {
        return next.run(request).await;
    }
    let state_dir = state.state_dir.clone();
    let node_here = state.kind == ProcessKind::Headless;
    let host = spawn_blocking(move || service_host(&state_dir, node_here))
        .await
        .unwrap_or(ServiceHost::Here);
    if host == ServiceHost::Here {
        return next.run(request).await;
    }
    state
        .projects
        .browsers()
        .yield_to_server(&Handle::current());
    let status = request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|matched| matched.as_str() == STATUS_PATH);
    if status {
        return next.run(request).await;
    }
    let refusal = match host {
        #[cfg(unix)]
        ServiceHost::Node => RUN_BY_NODE,
        ServiceHost::Serve | ServiceHost::Here => SERVED_ELSEWHERE,
    };
    ApiError::new(StatusCode::CONFLICT, refusal).into_response()
}

/// The viewer socket: a page this server served offers a ticket for it.
pub(crate) fn socket_routes() -> Router<Arc<NodeState>> {
    Router::new().route(VIEWER_PATH, websocket::route(sockets::viewer))
}

/// What sandboxed frames reach from an origin no Origin check admits: DevTools' files and its
/// socket, whose single-use ticket is the credential, and the DOM view's frame, through its
/// single-use ticket, and resources, through the capability in their path.
pub(crate) fn frame_routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(DEVTOOLS_PATH, websocket::route(sockets::devtools))
        .route(DEVTOOLS_UI_PATH, get(devtools_asset))
        .route(dom::FRAME_PATH, get(dom::frame))
        .route(dom::RESOURCE_PATH, get(dom::resource))
        .route(DOWNLOAD_PATH, get(ticketed_download))
        .route(CAPTURE_PATH, get(ticketed_capture))
}

fn devtools_scope(project: &str, tab: &str) -> String {
    format!("browser/{project}/devtools/{tab}")
}

/// Where project `project`'s browser says how it stands.
pub(crate) fn status_path(project: &str) -> String {
    STATUS_PATH.replace(PROJECT_PARAMETER, project)
}

/// Refuses an id no listed project has, so a profile is made only for a project.
async fn known(state: &Arc<NodeState>, project: &str) -> Result<(), ApiError> {
    let listing = Arc::clone(state);
    let id = project.to_owned();
    spawn_blocking(move || listing.projects.project(&id))
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .map(drop)
        .map_err(|error| ApiError::new(error.status(), error.message()))
}

async fn status(
    State(state): State<Arc<NodeState>>,
    Path(project): Path<String>,
) -> Result<Json<BrowserStatus>, ApiError> {
    known(&state, &project).await?;
    Ok(Json(state.projects.browsers().status(&project).await?))
}

/// The running browsers the caller may know of: a hub held to the roots of the link limits learns
/// of those whose every project they hold.
async fn visible(state: &Arc<NodeState>) -> Result<Vec<RunningBrowser>, ApiError> {
    let listing = Arc::clone(state);
    let names: HashMap<String, String> = spawn_blocking(move || listing.projects.list())
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .map_err(|error| ApiError::new(error.status(), error.message()))?
        .into_iter()
        .map(|project| (project.id, project.name))
        .collect();
    let mut running = state
        .projects
        .browsers()
        .running_list(&names)
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if state.projects.roots().is_some() {
        running.retain(|browser| {
            browser
                .projects
                .iter()
                .all(|project| project.name.is_some())
        });
    }
    Ok(running)
}

async fn running(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Vec<RunningBrowser>>, ApiError> {
    visible(&state).await.map(Json)
}

/// Stops the browser of profile `name`, with every tab in it.
async fn stop(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    let shown = state.projects.roots().is_none()
        || visible(&state)
            .await?
            .iter()
            .any(|browser| browser.profile == name);
    match shown && state.projects.browsers().stop_running(&name).await {
        true => Ok(StatusCode::NO_CONTENT),
        false => Err(ApiError::new(StatusCode::NOT_FOUND, NO_RUNNING_BROWSER)),
    }
}

/// Starts the download the user agreed to in the web UI. The secret is refused: the agent holds
/// it whenever it runs in a terminal, and it never downloads a browser.
async fn install(
    State(state): State<Arc<NodeState>>,
    Extension(holder): Extension<Principal>,
    Json(request): Json<InstallRequest>,
) -> Result<(StatusCode, Json<InstallProgress>), ApiError> {
    if holder == Principal::Cli {
        return Err(ApiError::new(StatusCode::FORBIDDEN, DEVICE_ONLY));
    }
    if !request.consent {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, CONSENT_REQUIRED));
    }
    let browsers = state.projects.browsers();
    match browsers.install(request.flavor) {
        true => Ok((StatusCode::ACCEPTED, Json(InstallProgress::Resolving))),
        false => Err(ApiError::new(StatusCode::CONFLICT, ALREADY_INSTALLING)),
    }
}

/// Starts project `project`'s browser for a viewer socket of a known kind,
/// for which the hub hands the page a ticket of its own.
async fn ticket(
    State(state): State<Arc<NodeState>>,
    Path((project, _)): Path<(String, ViewerKind)>,
) -> Result<StatusCode, ApiError> {
    known(&state, &project).await?;
    state.projects.browsers().supervisor(&project).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn devtools_ticket(
    State(state): State<Arc<NodeState>>,
    Path(project): Path<String>,
    Extension(holder): Extension<Principal>,
    Json(request): Json<DevtoolsTicketRequest>,
) -> Result<Json<DevtoolsTicketReply>, ApiError> {
    if state.projects.roots().is_some() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, DEVTOOLS_OUTSIDE_ROOTS));
    }
    known(&state, &project).await?;
    let browser = state
        .projects
        .browsers()
        .holding(&project, &request.tab)
        .and_then(|supervisor| supervisor.current())
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_SUCH_TAB))?;
    if !browser.devtools() {
        return Err(ApiError::new(StatusCode::CONFLICT, NO_FRONTEND));
    }
    let ticket = state
        .auth
        .mint_workbench_ticket(
            devtools_scope(&project, &request.tab),
            holder,
            Instant::now(),
        )
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(DevtoolsTicketReply {
        frontend: format!(
            "{}/browser/{project}/devtools-ui/{FRONTEND_PAGE}",
            state.frame_prefix
        ),
        socket: format!(
            "{}/browser/{project}/devtools/{}/{}",
            state.frame_prefix,
            request.tab,
            ticket.expose()
        ),
    }))
}

/// Chrome's own DevTools files, from the project's running browser.
/// Holds its connection, since the first file waits for DevTools' own page to load.
async fn devtools_asset(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    Path((project, path)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let _hold = lifetime.hold(DEVTOOLS_ASSET_WAIT);
    let browsers = state.projects.browsers();
    let browser = browsers
        .running(&project)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NOT_RUNNING))?;
    let asset = browsers
        .assets()
        .get(&browser, &path)
        .await
        .map_err(|error| ApiError::new(StatusCode::NOT_FOUND, error))?;
    let content_type = HeaderValue::from_str(&asset.content_type)
        .unwrap_or(HeaderValue::from_static(OCTET_STREAM));
    Ok((
        [
            (CONTENT_TYPE, content_type),
            (
                CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(DEVTOOLS_CSP),
            ),
            (CACHE_CONTROL, HeaderValue::from_static(ASSET_CACHE)),
            (
                ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static(ANY_ORIGIN),
            ),
        ],
        asset.body.clone(),
    )
        .into_response())
}

async fn download(
    State(state): State<Arc<NodeState>>,
    Path((project, guid)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let (download, path) = state
        .projects
        .browsers()
        .download(&project, &guid)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_SUCH_DOWNLOAD))?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| ApiError::new(StatusCode::NOT_FOUND, error))?;
    let disposition = attachment(&download.name)
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static(OCTET_STREAM)),
            (CONTENT_DISPOSITION, disposition),
        ],
        Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    )
        .into_response())
}

/// Where a link fetches finished download `guid` of project `project`, which a ticket opens.
fn download_scope(prefix: &str, project: &str, guid: &str) -> String {
    let path = DOWNLOAD_PATH
        .replace(PROJECT_PARAMETER, project)
        .replace(GUID_PARAMETER, guid);
    format!("{prefix}{path}")
}

/// A ticket that fetches a finished download for a link, which sends no bearer token.
async fn download_ticket(
    State(state): State<Arc<NodeState>>,
    Path((project, guid)): Path<(String, String)>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
) -> Result<Json<PlayTicketReply>, ApiError> {
    state
        .projects
        .browsers()
        .download(&project, &guid)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_SUCH_DOWNLOAD))?;
    let scope = download_scope(&state.frame_prefix, &project, &guid);
    media::play_ticket_reply(&state.auth, scope, holder, selection.instance.as_deref())
        .map(Json)
        .map_err(|status| ApiError::new(status, NO_TICKET))
}

/// A finished download as an attachment, in the ranges a link asks for, until the ticket's device
/// signs out.
async fn ticketed_download(
    State(state): State<Arc<NodeState>>,
    Path((project, guid)): Path<(String, String)>,
    Query(ticket): Query<TicketQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let closed = state
        .auth
        .admit_playback_ticket(
            ticket.ticket(),
            &download_scope(&state.frame_prefix, &project, &guid),
            Instant::now(),
        )
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, NO_TICKET))?;
    let (download, path) = state
        .projects
        .browsers()
        .download(&project, &guid)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_SUCH_DOWNLOAD))?;
    ticketed_file(path, &download.name, &headers, closed, NO_SUCH_DOWNLOAD).await
}

/// Project `project`'s captures in every running browser, with what the ready ones found.
async fn captures(
    State(state): State<Arc<NodeState>>,
    Path(project): Path<String>,
) -> Json<Vec<CaptureInfo>> {
    Json(state.projects.browsers().captures(&project))
}

/// Where a link fetches ready capture `capture` of project `project`, which a ticket opens.
fn capture_scope(prefix: &str, project: &str, capture: &str) -> String {
    let path = CAPTURE_PATH
        .replace(PROJECT_PARAMETER, project)
        .replace(CAPTURE_PARAMETER, capture);
    format!("{prefix}{path}")
}

/// A ticket that fetches a ready capture for a link, or for DevTools to load a trace.
async fn capture_ticket(
    State(state): State<Arc<NodeState>>,
    Path((project, capture)): Path<(String, String)>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
) -> Result<Json<PlayTicketReply>, ApiError> {
    state
        .projects
        .browsers()
        .capture_file(&project, &capture)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_SUCH_CAPTURE))?;
    let scope = capture_scope(&state.frame_prefix, &project, &capture);
    media::play_ticket_reply(&state.auth, scope, holder, selection.instance.as_deref())
        .map(Json)
        .map_err(|status| ApiError::new(status, NO_TICKET))
}

/// A ready capture as an attachment, as [`ticketed_download`] sends a download. Any origin may
/// read a trace, since DevTools loads one from its sandboxed frame, whose origin is opaque: the
/// ticket is the credential. Other kinds only download.
async fn ticketed_capture(
    State(state): State<Arc<NodeState>>,
    Path((project, capture)): Path<(String, String)>,
    Query(ticket): Query<TicketQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let closed = state
        .auth
        .admit_playback_ticket(
            ticket.ticket(),
            &capture_scope(&state.frame_prefix, &project, &capture),
            Instant::now(),
        )
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, NO_TICKET))?;
    let file = state
        .projects
        .browsers()
        .capture_file(&project, &capture)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_SUCH_CAPTURE))?;
    let name = format!("{}.{}", file.capture, file.kind.extension());
    let mut response = ticketed_file(file.path, &name, &headers, closed, NO_SUCH_CAPTURE).await?;
    if file.kind == CaptureKind::Trace {
        response.headers_mut().insert(
            ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static(ANY_ORIGIN),
        );
    }
    Ok(response)
}

/// The file at `path` as attachment `name`, in the ranges `headers` ask for, until `closed`.
async fn ticketed_file(
    path: PathBuf,
    name: &str,
    headers: &HeaderMap,
    closed: CancellationToken,
    missing: &str,
) -> Result<Response, ApiError> {
    let file = spawn_blocking(move || std::fs::File::open(path))
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .map_err(|error| ApiError::new(StatusCode::NOT_FOUND, error))?;
    let size = file
        .metadata()
        .map_err(|error| ApiError::new(StatusCode::NOT_FOUND, error))?
        .len();
    let mut response = media::ranged(file, size, None, headers, closed.cancelled_owned())
        .await
        .map_err(|status| ApiError::new(status, missing))?;
    let disposition = attachment(name)
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let sent = response.headers_mut();
    sent.insert(CONTENT_TYPE, HeaderValue::from_static(OCTET_STREAM));
    sent.insert(CONTENT_DISPOSITION, disposition);
    sent.insert(CACHE_CONTROL, HeaderValue::from_static(PLAYBACK_CACHE));
    sent.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static(NO_SNIFF));
    sent.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(DOWNLOAD_CSP),
    );
    Ok(response)
}

/// The ports this user listens on, but the one the page reached this server at.
async fn listening(uri: Uri, headers: HeaderMap) -> Json<Vec<ListeningPort>> {
    let own = request_host(&uri, &headers)
        .and_then(|host| host.rsplit_once(':'))
        .and_then(|(_, port)| port.parse().ok());
    Json(ports::scan(&own.into_iter().collect::<Vec<u16>>()).await)
}

/// One agent call from a terminal's session.
/// Holds its connection past the connection's own lifetime: a call launches the browser or
/// waits on a page, which takes seconds, longer still on a busy machine.
/// The body is read as its version first, so a caller on another protocol hears which one this
/// server speaks even when its call names a request this server does not know.
async fn agent(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    body: Bytes,
) -> Response {
    let _hold = lifetime.hold(AGENT_CALL_TIMEOUT);
    let call = match serde_json::from_slice::<Versioned>(&body) {
        Ok(Versioned { version }) if version != AGENT_PROTOCOL_VERSION => {
            return Json(other_protocol(version)).into_response();
        }
        Ok(_) => serde_json::from_slice::<AgentCall>(&body),
        Err(error) => Err(error),
    };
    match call {
        Ok(call) => Json(answer(state.projects.browsers(), call).await).into_response(),
        Err(error) => ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, error).into_response(),
    }
}

/// The part of an [`AgentCall`] every protocol version shares.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

fn other_protocol(version: u32) -> AgentReply {
    AgentReply::Error(format!(
        "this server speaks browser protocol {AGENT_PROTOCOL_VERSION}, the caller {version}; run the same Caudra version in both"
    ))
}

async fn answer(browsers: Arc<Browsers>, call: AgentCall) -> AgentReply {
    if call.version != AGENT_PROTOCOL_VERSION {
        return other_protocol(call.version);
    }
    answered(&browsers, call).await.into()
}

async fn answered(browsers: &Browsers, call: AgentCall) -> Result<Value, AgentError> {
    if let Some(ended) = browsers.end_own_run(call.session.as_deref(), &call.request) {
        return Ok(ended);
    }
    let state_dir = browsers.state_dir().clone();
    let space = calling_space(&state_dir, call.session.as_deref(), call.space).await?;
    let asker = spawn_blocking(move || Asker::at(&state_dir, &call.directory, call.session, space))
        .await
        .map_err(|error| error.to_string())??;
    browsers.agent(&asker, call.request).await
}

/// Makes this server's browsers the ones the sessions this process hosts reach.
pub(crate) fn serve_sessions(browsers: Arc<Browsers>, runtime: Handle) {
    browser::install(Arc::new(InProcess { browsers, runtime }));
}

/// A session holder keeps using Serve across settings reloads, even when only a node runs.
#[cfg(unix)]
pub fn serve_holder_browser(state_dir: StateDir, executable: Option<PathBuf>, cache: PathBuf) {
    let reach: Arc<dyn BrowserReach> = Arc::new(OverSocket {
        state_dir,
        places: Browsers::places(executable, &cache),
        serve_only: true,
    });
    keep_linked(Arc::clone(&reach), CancellationToken::new());
    browser::install(reach);
}

/// Makes the browsers of the `caudra serve` of `state_dir` the ones the sessions a linked
/// process hosts reach while one runs, else those of its `caudra node` unless `node_here` says
/// this process is that node, and `browsers` while neither runs. A settings reload keeps it
/// until `stop`, through [`browser_reach`].
pub(crate) fn serve_linked_sessions(
    browsers: Arc<Browsers>,
    runtime: Handle,
    state_dir: StateDir,
    node_here: bool,
    stop: CancellationToken,
) {
    let reach = linked_reach(browsers, runtime, state_dir, node_here);
    keep_linked(Arc::clone(&reach), stop);
    browser::install(reach);
}

/// The reach [`serve_linked_sessions`] installs.
pub(crate) fn linked_reach(
    browsers: Arc<Browsers>,
    runtime: Handle,
    state_dir: StateDir,
    node_here: bool,
) -> Arc<dyn BrowserReach> {
    let places = browsers.own_places();
    Arc::new(Linked {
        here: InProcess { browsers, runtime },
        served: OverSocket {
            state_dir,
            places,
            serve_only: false,
        },
        node_here,
    })
}
