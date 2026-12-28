mod spaces;

use std::any::Any;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process;
use std::slice;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::browser::BrowserReach;
use caudra_agent::tools::native::html_render::MAX_HTML_BYTES;
use caudra_browser::agent::{
    AGENT_PATH, AGENT_PROTOCOL_VERSION, AWAITING_APPROVAL, AgentCall, AgentReply, AgentRequest,
    NO_DOWNLOAD,
};
use caudra_browser::capture::{
    CAPTURE_PREFIX, CaptureInfo, CaptureKind, CaptureState, NO_CAPTURE, TAKEN_OVER,
};
use caudra_browser::codrive::{BLANK_STEERS, Driving, Likely, StepStatus};
use caudra_browser::cookies::NO_DOMAINS;
use caudra_browser::deck_export::{ExportOptions, MAX_DECK_BYTES};
use caudra_browser::devtools::NO_FRONTEND;
use caudra_browser::discover::{self, Flavor, Found, Source};
use caudra_browser::dom::GRAB_CHANGED;
use caudra_browser::emulation::{Cache, Conditions, Emulation, Preset};
use caudra_browser::extensions::Extension;
#[cfg(unix)]
use caudra_browser::extensions::HEADLESS_SHELL;
use caudra_browser::hold::Held;
use caudra_browser::observe::Op;
use caudra_browser::ports::ListeningPort;
use caudra_browser::profile::{self, NAME_INVALID, NAME_RESERVED};
use caudra_browser::render::{Frame, Theme};
use caudra_browser::routes::{RouteAction, RouteSummary};
use caudra_browser::sandbox::{ROOT, ROOT_REFUSAL, Sandbox, SandboxBlocker};
use caudra_browser::supervisor::RETIRED;
use caudra_browser::wire::{
    ApprovalOp, AssignProfile, BlockedRequest, BrowserOp, BrowserStatus, CURSOR_KEYWORDS,
    ClientMessage, ConsoleEntry, CookieFormat, CookieImport, CookieReport, CreateProfile,
    DevtoolsTicketReply, DevtoolsTicketRequest, Dialog, DomFallbackReason, DomFrameTicketReply,
    DomFrameTicketRequest, DomInputError, DomInputKind, DomTarget, DomTouchPoint, DomainCookies,
    Download, DownloadState, FRAME_FORMAT_VERSION, FileChooser, FrameHeader, InstallProgress,
    InstallRequest, KeyEvent, KeyInput, MouseButton, MouseEvent, Owner, Picker, PickerOption,
    ProfileView, RegionHeader, RunningBrowser, RunningProject, STREAM_PROTOCOL_VERSION,
    ServerMessage, SetExtensions, SetFilterLists, Shot, ShotArea, TabApproval, TabHold, TabSummary,
    TouchEvent, TouchPoint, UploadFile, ViewerKind, encode_frame,
};
use caudra_browser::{BrowserError, NAVIGATED};
use caudra_config::browser::FilterList;
use caudra_config::spaces::CallerSpace;
use caudra_storage::id::SpaceId;
use caudra_storage::spaces::GENERAL;
#[cfg(unix)]
use caudra_storage::try_node_lock;
use caudra_storage::{ServeLock, StateDir, atomic_write_permissions, try_serve_lock};
use futures_lite::future::poll_once;
use futures_util::{SinkExt, StreamExt};
use http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ORIGIN,
};
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use url::Url;

use super::dom::{
    CROSS_ORIGIN, CROSS_ORIGIN_RESOURCE_POLICY, REPLAYER_SCRIPT, RESOURCE_CSP, frame_policy,
    resources,
};
use super::profiles::{
    COOKIES_OUTSIDE_ROOTS, EXTENSIONS_OUTSIDE_ROOTS, FILTER_FILES_OUTSIDE_ROOTS,
    PROFILE_COOKIES_PATH, PROFILE_COOKIES_PREVIEW_PATH, PROFILE_EXTENSIONS_PATH,
    PROFILE_FILTERS_PATH, PROFILE_PATH, PROFILES_PATH, PROJECT_COOKIES_PATH,
    PROJECT_COOKIES_PREVIEW_PATH, PROJECT_PROFILE_PATH,
};
use super::reach::{InProcess, Linked, NOT_SERVING, OverSocket, UNREACHABLE};
use super::service::{
    DELETED_SUFFIX, NO_SUCH_PROFILE, OWN_EXTENSIONS, OWN_FILTER_LISTS, PROFILE_ASSIGNED,
    PROFILE_EXISTS, PROFILE_OPEN,
};
use super::sockets::{DEVTOOLS_TICKET_REFUSED, VIEWER_PROTOCOL};
use super::{
    AGENT_BODY_LIMIT, ALREADY_INSTALLING, ANY_ORIGIN, BrowserState, Browsers, CAPTURE_TICKET_PATH,
    CAPTURES_PATH, CONSENT_REQUIRED, DEVICE_ONLY, DEVTOOLS_CSP, DOWNLOAD_PATH,
    DOWNLOAD_TICKET_PATH, NO_RUNNING_BROWSER, NO_SUCH_CAPTURE, NO_SUCH_DOWNLOAD, NO_TICKET,
    NOT_A_PROJECT, PROFILES_NEED_SERVE, RUNNING_ONE_PATH, RUNNING_PATH, SERVED_ELSEWHERE,
    browser_profiles, delete_browser_profile,
};
#[cfg(unix)]
use super::{NODE_UNREACHABLE, RUN_BY_NODE};
use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
use crate::auth::{Principal, SocketScope, UNKNOWN_SPACE};
use crate::instance::{RECORD_MODE, record_path};
use crate::node::{NodeChanges, SELF_FRAME_PREFIX, SELF_PREFIX};
use crate::projects::{PROJECT_PATH, PROJECTS_PATH};
use crate::roots::Roots;
use crate::test_server::{Reply, TestServer, closed, projects_of, self_path};
use crate::{Limits, SERVE_LIMITS};

const NO_BROWSER: &str = "no-chrome";
const FOREIGN_ORIGIN: &str = "http://evil.example";
const NULL_ORIGIN: &str = "null";
const BOGUS_TICKET: &str = "not-a-ticket";
const LIST_URL: &str = "https://lists.example/ads.txt";
const MANIFEST_FILE: &str = "manifest.json";
const MARKER_NAME: &str = "Marker";
const MARKER_VERSION: &str = "1.2";
const MARKER_MANIFEST: &str = r#"{ "manifest_version": 3, "name": "Marker", "version": "1.2" }"#;
const OLD_MANIFEST: &str = r#"{ "manifest_version": 2, "name": "Old", "version": "1" }"#;
#[cfg(unix)]
const HEADLESS_SHELL_FILE: &str = "chrome-headless-shell";
#[cfg(unix)]
const EXECUTABLE_MODE: u32 = 0o755;
const COOKIES_TXT: &str = "cookies.txt";
const COOKIE_DOMAIN: &str = "example.com";
const OTHER_COOKIE_DOMAIN: &str = "example.org";
const COOKIE_VALUE: &str = "never-shown";
const COOKIES_FILE: &str = ".example.com\tTRUE\t/\tTRUE\t0\tsid\tnever-shown\n\
    example.org\tFALSE\t/\tFALSE\t0\tother\tnever-shown\n";
const GOLDEN_EXTENSION: &str = "/home/me/extensions/marker";
const GOLDEN_GONE_EXTENSION: &str = "/home/me/extensions/gone";
const PAGE: &str = "data:text/html,<title>Fixture</title><button>Go</button>";
const PAGE_TITLE: &str = "Fixture";
const PAGE_BUTTON: &str = "Go";
const APPROVAL_REASON: &str = "Press Go";
const NEVER_ASKED: &str = "the call never asked the user to approve its op";
const NOT_WITHDRAWN: &str = "a dropped call left its approval open";
const GRAB_PAGE: &str =
    "data:text/html,<title>Fixture</title><p>Draft</p><button id=\"save\">Save</button>";
const GRAB_TAG: &str = "button";
const GRAB_ID: &str = "save";
const GRAB_SELECTOR: &str = "#save";
const SHOT_PAGE: &str = "data:text/html,<title>Fixture</title><body style=\"margin:0\"><div id=\"card\" style=\"position:absolute;left:20px;top:40px;width:300px;height:200px\"><button id=\"save\" style=\"width:100px;height:40px\">Save</button></div><div style=\"height:3000px\"></div></body>";
const SHOT_PAGE_HEIGHT: u32 = 3000;
const HOSTILE_SHOT_PAGE: &str = "data:text/html,<title>Fixture</title><script>document.createTreeWalker=()=>{throw new Error('no')}</script><p>Draft</p>";
const CARD_SELECTOR: &str = "#card";
/// Around the card of [`SHOT_PAGE`], in viewport CSS pixels: x, y, width, height.
const CARD_REGION: [f64; 4] = [10.0, 30.0, 320.0, 220.0];
const SHOT_WIDTH: u32 = 800;
const SHOT_HEIGHT: u32 = 600;
const SHOT_DPR: f64 = 2.0;
/// Where a PNG's IHDR chunk stores width and height.
const PNG_SIZE_OFFSET: usize = 16;
const SOCKET_DEADLINE: Duration = Duration::from_secs(30);
const NO_MESSAGE: &str = "the viewer socket sent no such message in time";
const SOCKET_ENDED: &str = "the viewer socket ended";
const REFUSED_SOCKET: &str = "the socket was not refused";
const FIXTURE_PATH: &str = "web/src/browser/fixtures/golden.json";
const UPDATE_FIXTURES: &str = "UPDATE_BROWSER_FIXTURES";
const MISSING_EXECUTABLE: &str = "is not an executable file";
const OLD_PROTOCOL: u32 = 0;
/// A request no version of this server knows.
const FUTURE_ACTION: &str = "teleport";
const SKIPPED: &str = "skipped: no Chrome or Chromium on this machine";
const CAPABILITY: &str = "c00112233445566778899aabbccddeeff";
const DOC: &str = "d1";
const PROJECT_ID: &str = "p1";
const SESSION: &str = "s1";
const OTHER_SESSION: &str = "s2";
const OTHER_PROJECT_ID: &str = "p2";
const WORK_PROFILE: &str = "work";
const BLANK_PAGE: &str = "about:blank";
const QA_PROFILE: &str = "qa";
const PROFILE_NAME_FIELD: &str = "{name}";
const SHARED: &str = "projects that share a named profile must share its browser";
const OWN: &str = "a project with no named profile must get a browser of its own";
const SCOPED: &str = "a project must not see or reach another project's tabs";
const VIEWER_OUTLIVED: &str = "a viewer must end once its project switches profile";
const SEEN_ELSEWHERE: &str = "another process must see which profile a project uses now";
const ADMITTED_MID_SWITCH: &str = "a viewer must not be admitted while its project switches";
const STOPPED_UNDER_A_VIEWER: &str =
    "a switch must not stop a browser another project's viewer holds";
const LEFT_BEHIND: &str = "left-behind";
const GUID_FIELD: &str = "{guid}";
const CAPTURE_FIELD: &str = "{capture}";
const HAR_LOG: &str = "log";
const HAR_ENTRIES: &str = "entries";
const THROTTLED_CPU: f64 = 4.0;
const ROUTED_PATTERN: &str = "*/routed";
const TRACE_APP: &str = "trace_app.html";
const TRACE_URL_PARAMETER: &str = "traceURL";
const BUSY_SCRIPT: &str = "for (let i = 0; i < 1e7; i++); 1";
const READY: &str = "ready";
/// The Performance panel's overview names its CPU and network tracks once it shows a trace.
const TIMELINE_SHOWN: &str =
    "['CPU', 'NET'].every(track => document.body.innerText.includes(track))";
const NEVER_HELD: &str = "the condition never held in time";
const MISSING_CAPTURE: &str = "cap_000000000000";
const DOT_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><circle cx="10" cy="10" r="8"/></svg>"#;
const SVG: &str = "image/svg+xml";
const HTML: &str = "text/html";
const DOT: &str = "/dot.svg";
const IMAGE_PAGE: &str = "<!doctype html><title>Fixture</title><img src=\"/dot.svg\">";
const FULL_SNAPSHOT: u64 = 2;
const NONCE_ATTRIBUTE: &str = "nonce=\"";
const UNKNOWN_CAPABILITY: &str = "c0000000000000000000000000000000";
const OUT_OF_RANGE: u32 = 999_999;
const POLL: Duration = Duration::from_millis(50);
const NOT_PROXIED: &str = "the copy loads its image through no capability URL";
const CAPABILITY_OUTLIVED: &str = "a closed viewer's capability still serves";
const PLAIN_CHARACTER: char = 'x';
const ESCAPED_CHARACTER: char = '\u{1}';
/// Hosts such as containers or Ubuntu's AppArmor forbid the namespaces Chromium's sandbox needs.
const ALLOW_UNSANDBOXED: bool = true;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A server with one project, whose browser is `executable`, and a device signed in once a
/// request needs it. The project is added before the server starts, so a fixture whose
/// connections live briefly sends nothing before its test does.
struct Fixture {
    project: TempDir,
    server: TestServer,
    token: OnceLock<String>,
    id: String,
    _cache: TempDir,
}

impl Fixture {
    fn browsing(browsers: impl FnOnce(&StateDir, &Path) -> Browsers) -> Self {
        Self::browsing_within(SERVE_LIMITS, browsers)
    }

    fn browsing_within(
        limits: Limits,
        browsers: impl FnOnce(&StateDir, &Path) -> Browsers,
    ) -> Self {
        Self::starting(limits, false, browsers)
    }

    /// No browser, on a hub held to link limit roots that hold only the project.
    fn rooted() -> Self {
        Self::starting(SERVE_LIMITS, true, |state, cache| {
            Browsers::new(state).configured(
                Some(cache.join(NO_BROWSER)),
                cache.to_owned(),
                ALLOW_UNSANDBOXED,
            )
        })
    }

    fn starting(
        limits: Limits,
        rooted: bool,
        browsers: impl FnOnce(&StateDir, &Path) -> Browsers,
    ) -> Self {
        let project = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        let cache_path = cache.path().to_owned();
        let root = project.path().to_owned();
        let mut added = None;
        let server = TestServer::start_with_projects(limits, |state| {
            let projects = projects_of(state).with_browsers(browsers(state, &cache_path));
            let projects = match rooted {
                true => projects.within(Arc::new(Roots::new(slice::from_ref(&root)).unwrap())),
                false => projects,
            };
            added = Some(projects.add(&root).unwrap().id);
            projects
        });
        Self {
            project,
            server,
            token: OnceLock::new(),
            id: added.unwrap(),
            _cache: cache,
        }
    }

    /// No browser: the configured executable is not there.
    fn without_browser() -> Self {
        Self::browsing(|state, cache| {
            Browsers::new(state).configured(
                Some(cache.join(NO_BROWSER)),
                cache.to_owned(),
                ALLOW_UNSANDBOXED,
            )
        })
    }

    /// A browser whose sandbox cannot run, which the user does not let start without it.
    fn refusing_to_start() -> Self {
        let executable = env::current_exe().unwrap();
        Self::browsing(move |state, cache| {
            Browsers::new(state)
                .configured(Some(executable), cache.to_owned(), false)
                .sandboxed(blocked_sandbox(false))
        })
    }

    /// The browser discovery finds on this machine, `None` without one.
    fn with_real_browser() -> Option<Self> {
        let probe = TempDir::new().unwrap();
        let found = match discover::discover(&Browsers::places(None, probe.path())) {
            Ok(found) => found,
            Err(error) => {
                eprintln!("{SKIPPED}: {error}");
                return None;
            }
        };
        Some(Self::browsing(move |state, cache| {
            Browsers::new(state).configured(Some(found.path), cache.to_owned(), ALLOW_UNSANDBOXED)
        }))
    }

    fn path(&self, suffix: &str) -> String {
        format!("{SELF_PREFIX}/browser/{}/{suffix}", self.id)
    }

    fn frame_path(&self, suffix: &str) -> String {
        format!("{SELF_FRAME_PREFIX}/browser/{}/{suffix}", self.id)
    }

    fn device(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        self.server.send(method, path, |request| {
            let request =
                request.bearer_auth(self.token.get_or_init(|| self.server.device_token()));
            match body {
                Some(body) => request.json(&body),
                None => request,
            }
        })
    }

    fn agent(&self, call: &AgentCall) -> AgentReply {
        let reply = self.cli(&self_path(AGENT_PATH), call);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn cli(&self, path: &str, body: &impl serde::Serialize) -> Reply {
        let secret = self.server.server.secret().expose().to_owned();
        self.server
            .send_without_origin(Method::POST, path, |request| {
                request.bearer_auth(secret).json(body)
            })
    }

    fn call(&self, request: AgentRequest) -> AgentCall {
        call_in(self.project.path(), request)
    }

    /// Another project on the same server, and its id.
    fn another_project(&self) -> (TempDir, String) {
        let project = TempDir::new().unwrap();
        let reply = self.device(
            Method::POST,
            &self_path(PROJECTS_PATH),
            Some(json!({"path": project.path()})),
        );
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        let id = body(&reply)["id"].as_str().unwrap().to_owned();
        (project, id)
    }

    fn create_profile(&self, name: &str) -> Reply {
        self.device(
            Method::POST,
            &self_path(PROFILES_PATH),
            Some(json!(CreateProfile {
                name: name.to_owned(),
                space: None,
            })),
        )
    }

    fn delete_profile(&self, name: &str) -> Reply {
        self.device(
            Method::DELETE,
            &self_path(&PROFILE_PATH.replace(PROFILE_NAME_FIELD, name)),
            None,
        )
    }

    fn assign_profile(&self, project: &str, profile: Option<&str>) -> Reply {
        self.device(
            Method::PUT,
            &self_path(&PROJECT_PROFILE_PATH.replace(super::PROJECT_PARAMETER, project)),
            Some(json!(AssignProfile {
                profile: profile.map(str::to_owned)
            })),
        )
    }

    fn set_filter_lists(&self, name: &str, filter_lists: Vec<FilterList>) -> Reply {
        self.device(
            Method::PUT,
            &self_path(&PROFILE_FILTERS_PATH.replace(PROFILE_NAME_FIELD, name)),
            Some(json!(SetFilterLists { filter_lists })),
        )
    }

    fn set_extensions(&self, name: &str, extensions: Vec<PathBuf>) -> Reply {
        self.device(
            Method::PUT,
            &self_path(&PROFILE_EXTENSIONS_PATH.replace(PROFILE_NAME_FIELD, name)),
            Some(json!(SetExtensions { extensions })),
        )
    }

    fn running(&self) -> Vec<RunningBrowser> {
        let reply = self.device(Method::GET, &self_path(RUNNING_PATH), None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn stop_browser(&self, profile: &str) -> Reply {
        self.device(
            Method::DELETE,
            &self_path(&RUNNING_ONE_PATH.replace(PROFILE_NAME_FIELD, profile)),
            None,
        )
    }

    fn profiles(&self) -> Vec<ProfileView> {
        let reply = self.device(Method::GET, &self_path(PROFILES_PATH), None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn viewer_path(&self, kind: ViewerKind, end: &str) -> String {
        self.path(&format!("viewer/{}/{end}", json!(kind).as_str().unwrap()))
    }

    fn viewer_ticket(&self, kind: ViewerKind) -> String {
        let reply = self.device(Method::POST, &self.viewer_path(kind, "ticket"), None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        body(&reply)["ticket"].as_str().unwrap().to_owned()
    }

    fn socket_request(&self, path: &str, origin: &str, protocols: Option<String>) -> Request<()> {
        let base = self.server.origin().replacen("http:", "ws:", 1);
        let mut request = format!("{}{path}", base.trim_end_matches('/'))
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert("origin", origin.parse().unwrap());
        if let Some(protocols) = protocols {
            headers.insert("sec-websocket-protocol", protocols.parse().unwrap());
        }
        request
    }

    /// A viewer request for `tab`'s browser, from this server's own origin.
    fn viewer_request_on(&self, ticket: &str, kind: ViewerKind, tab: Option<&str>) -> Request<()> {
        let path = self.viewer_path(kind, "connect");
        self.socket_request(
            &match tab {
                Some(tab) => format!("{path}?tab={tab}"),
                None => path,
            },
            &self.server.origin(),
            Some(format!(
                "{VIEWER_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"
            )),
        )
    }

    fn viewer_request(&self, ticket: &str, origin: &str, kind: ViewerKind) -> Request<()> {
        self.socket_request(
            &self.viewer_path(kind, "connect"),
            origin,
            Some(format!(
                "{VIEWER_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"
            )),
        )
    }
}

fn blocked_sandbox(allow_unsandboxed: bool) -> Sandbox {
    Sandbox {
        blocker: Some(SandboxBlocker::Root),
        allow_unsandboxed,
    }
}

fn call_in(directory: &Path, request: AgentRequest) -> AgentCall {
    AgentCall {
        version: AGENT_PROTOCOL_VERSION,
        directory: directory.to_owned(),
        session: Some(SESSION.to_owned()),
        space: CallerSpace::default(),
        request,
    }
}

fn open(url: String) -> AgentRequest {
    AgentRequest::Open {
        url,
        profile: None,
        incognito: false,
        name: None,
        wait_for: None,
    }
}

fn body(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap()
}

fn error_of(reply: &Reply) -> String {
    body(reply)["error"].as_str().unwrap().to_owned()
}

async fn refused(request: Request<()>) -> StatusCode {
    let Err(SocketError::Http(response)) = connect_async(request).await else {
        panic!("{REFUSED_SOCKET}")
    };
    response.status()
}

async fn until(socket: &mut Socket, wanted: impl Fn(&ServerMessage) -> bool) -> ServerMessage {
    timeout(SOCKET_DEADLINE, async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    let message: ServerMessage = serde_json::from_str(&text).unwrap();
                    if wanted(&message) {
                        return message;
                    }
                }
                Some(Ok(_)) => {}
                ended => panic!("{SOCKET_ENDED}: {ended:?}"),
            }
        }
    })
    .await
    .expect(NO_MESSAGE)
}

#[test_case(true, true, StatusCode::FORBIDDEN, DEVICE_ONLY ; "the_command_line_secret")]
#[test_case(false, false, StatusCode::BAD_REQUEST, CONSENT_REQUIRED ; "no_consent")]
fn a_download_needs_a_signed_in_browser_and_consent(
    secret: bool,
    consent: bool,
    status: StatusCode,
    error: &str,
) {
    let fixture = Fixture::without_browser();
    let request = InstallRequest {
        flavor: Flavor::HeadlessShell,
        consent,
    };
    let reply = match secret {
        true => fixture.cli(&self_path(super::INSTALL_PATH), &request),
        false => fixture.device(
            Method::POST,
            &self_path(super::INSTALL_PATH),
            Some(json!(request)),
        ),
    };
    assert_eq!((reply.status, error_of(&reply)), (status, error.to_owned()));
}

#[test]
fn one_download_runs_at_a_time() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let index = format!("http://{}/index.json", silent.local_addr().unwrap());
    let fixture = Fixture::browsing(move |state, cache| {
        Browsers::new(state)
            .configured(
                Some(cache.join(NO_BROWSER)),
                cache.to_owned(),
                ALLOW_UNSANDBOXED,
            )
            .indexed_at(index)
    });
    let consented = json!(InstallRequest {
        flavor: Flavor::HeadlessShell,
        consent: true,
    });

    let first = fixture.device(
        Method::POST,
        &self_path(super::INSTALL_PATH),
        Some(consented.clone()),
    );
    let second = fixture.device(
        Method::POST,
        &self_path(super::INSTALL_PATH),
        Some(consented),
    );
    let status = fixture.device(Method::GET, &fixture.path("status"), None);

    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    assert_eq!(
        (second.status, error_of(&second)),
        (StatusCode::CONFLICT, ALREADY_INSTALLING.to_owned())
    );
    assert_eq!(body(&status)["install"], json!(InstallProgress::Resolving));
}

#[test_case(Method::GET, "status" ; "status")]
#[test_case(Method::POST, "viewer/screencast/ticket" ; "ticket")]
fn an_unknown_project_has_no_browser(method: Method, suffix: &str) {
    let fixture = Fixture::without_browser();

    let reply = fixture.device(
        method,
        &format!("{SELF_PREFIX}/browser/unknown/{suffix}"),
        Some(json!({})),
    );

    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
}

#[test]
fn without_a_browser_status_says_why_and_no_viewer_opens() {
    let fixture = Fixture::without_browser();

    let status: BrowserStatus = serde_json::from_str(
        &fixture
            .device(Method::GET, &fixture.path("status"), None)
            .body,
    )
    .unwrap();
    let ticket = fixture.device(
        Method::POST,
        &fixture.viewer_path(ViewerKind::Screencast, "ticket"),
        None,
    );

    assert!(!status.running);
    assert!(
        status
            .missing
            .as_deref()
            .is_some_and(|why| why.contains(MISSING_EXECUTABLE)),
        "{status:?}"
    );
    assert_eq!(ticket.status, StatusCode::CONFLICT, "{}", ticket.body);
}

#[test]
fn only_the_command_line_reaches_the_agent_route() {
    let fixture = Fixture::without_browser();
    let call = fixture.call(AgentRequest::Status);

    let device = fixture.device(Method::POST, &self_path(AGENT_PATH), Some(json!(call)));
    let AgentReply::Error(why) = fixture.agent(&call) else {
        panic!("a status with no browser answered");
    };

    assert_eq!(device.status, StatusCode::FORBIDDEN, "{}", device.body);
    assert!(why.contains(MISSING_EXECUTABLE), "{why}");
}

#[test]
fn an_agent_open_without_a_browser_never_starts_a_download() {
    let fixture = Fixture::without_browser();

    let AgentReply::Error(why) = fixture.agent(&fixture.call(open(PAGE.to_owned()))) else {
        panic!("an open with no browser answered");
    };
    let status: BrowserStatus = serde_json::from_str(
        &fixture
            .device(Method::GET, &fixture.path("status"), None)
            .body,
    )
    .unwrap();

    assert!(why.contains(MISSING_EXECUTABLE), "{why}");
    assert_eq!(status.install, InstallProgress::Idle);
}

#[test]
fn an_agent_download_names_only_the_projects_finished_ones() {
    let fixture = Fixture::without_browser();
    let guid = "not-a-download";

    let answered = fixture.agent(&fixture.call(AgentRequest::Download {
        guid: guid.to_owned(),
    }));

    assert_eq!(
        answered,
        AgentReply::Error(format!("{NO_DOWNLOAD}: {guid}"))
    );
}

#[test_case(AgentRequest::CaptureStatus { capture: MISSING_CAPTURE.to_owned() } ; "status")]
#[test_case(AgentRequest::CaptureCancel { capture: MISSING_CAPTURE.to_owned() } ; "cancel")]
#[test_case(AgentRequest::CaptureFile { capture: MISSING_CAPTURE.to_owned() } ; "file")]
#[test_case(AgentRequest::CaptureStop { capture: MISSING_CAPTURE.to_owned() } ; "stop")]
#[test_case(AgentRequest::Inspect { capture: MISSING_CAPTURE.to_owned(), query: json!({ "function": "hot" }) } ; "inspect")]
#[test_case(AgentRequest::HeapDiff { a: MISSING_CAPTURE.to_owned(), b: MISSING_CAPTURE.to_owned() } ; "heap_diff")]
fn an_agent_capture_call_names_only_the_projects_captures(request: AgentRequest) {
    let fixture = Fixture::without_browser();

    let answered = fixture.agent(&fixture.call(request));

    assert_eq!(
        answered,
        AgentReply::Error(format!("{NO_CAPTURE}: {MISSING_CAPTURE}"))
    );
}

#[test_case(open(PAGE.to_owned()) ; "open")]
#[test_case(AgentRequest::Render { page: PAGE_TITLE.to_owned(), frame: Frame::new(None, None, false, Theme::Light).unwrap(), svg: false } ; "render_screenshot")]
fn an_agent_call_answers_why_the_sandbox_keeps_the_browser_from_starting(request: AgentRequest) {
    let fixture = Fixture::refusing_to_start();

    let answered = fixture.agent(&fixture.call(request));

    assert_eq!(answered, AgentReply::Error(ROOT_REFUSAL.to_owned()));
}

#[test_case(false, Some(ROOT_REFUSAL), None ; "refused_without_opt_in")]
#[test_case(true, None, Some(ROOT) ; "unsandboxed_by_opt_in")]
#[tokio::test]
async fn status_says_how_the_sandbox_stands(
    allow_unsandboxed: bool,
    refused: Option<&str>,
    unsandboxed: Option<&str>,
) {
    let state = TempDir::new().unwrap();
    let browsers = Browsers::new(&StateDir::from_path(state.path().to_owned()))
        .sandboxed(blocked_sandbox(allow_unsandboxed));

    let status = browsers.status(PROJECT_ID).await.unwrap();

    assert_eq!(
        (status.refused.as_deref(), status.unsandboxed.as_deref()),
        (refused, unsandboxed)
    );
}

#[tokio::test]
async fn the_configured_filter_lists_filter_a_projects_own_profile_and_seed_new_named_ones() {
    let state = TempDir::new().unwrap();
    let configured = vec![
        FilterList::EasyPrivacy,
        FilterList::Url(Url::parse(LIST_URL).unwrap()),
    ];
    let browsers =
        Browsers::new(&StateDir::from_path(state.path().to_owned())).filtering(configured.clone());

    let own = browsers.status(PROJECT_ID).await.unwrap();
    let created = browsers.create_profile(WORK_PROFILE, GENERAL).unwrap();
    browsers
        .set_filter_lists(WORK_PROFILE, vec![FilterList::EasyList])
        .unwrap();
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    let named = browsers.status(PROJECT_ID).await.unwrap();

    assert_eq!(own.filter_lists, configured);
    assert_eq!(created.filter_lists, configured);
    assert_eq!(named.filter_lists, [FilterList::EasyList]);
}

#[tokio::test]
async fn a_project_asked_about_is_told_from_then_on() {
    let state = TempDir::new().unwrap();
    let changes = NodeChanges::default();
    let mut told = changes.subscribe();
    let browsers = Browsers::new(&StateDir::from_path(state.path().to_owned())).telling(changes);

    browsers.status(PROJECT_ID).await.unwrap();
    assert!(told.has_changed().unwrap());
    told.borrow_and_update();
    browsers.status(PROJECT_ID).await.unwrap();

    assert!(!told.has_changed().unwrap());
    assert_eq!(
        browsers.states().unwrap(),
        [BrowserState {
            project: PROJECT_ID.to_owned(),
            running: false,
            profile: None,
            tabs: Vec::new(),
            install: InstallProgress::Idle,
        }]
    );
}

#[test]
fn a_refused_sandbox_makes_the_browser_unavailable_to_sessions() {
    let state = TempDir::new().unwrap();
    let browsers = Browsers::new(&StateDir::from_path(state.path().to_owned()))
        .sandboxed(blocked_sandbox(false));

    assert_eq!(browsers.unavailable().as_deref(), Some(ROOT_REFUSAL));
}

#[test]
fn an_agent_call_names_the_protocol_and_the_project() {
    let fixture = Fixture::without_browser();
    let old = AgentCall {
        version: OLD_PROTOCOL,
        ..fixture.call(AgentRequest::Status)
    };
    let nowhere = AgentCall {
        directory: fixture.project.path().join(NO_BROWSER),
        ..fixture.call(AgentRequest::Status)
    };

    let AgentReply::Error(version) = fixture.agent(&old) else {
        panic!("an old protocol was answered");
    };
    assert!(
        version.contains(&AGENT_PROTOCOL_VERSION.to_string()),
        "{version}"
    );
    assert_eq!(
        fixture.agent(&nowhere),
        AgentReply::Error(NOT_A_PROJECT.to_owned())
    );
}

#[test]
fn an_agent_call_from_an_unknown_space_is_refused() {
    let fixture = Fixture::without_browser();
    let call = AgentCall {
        space: CallerSpace {
            space: SpaceId::generate(),
            websites: Vec::new(),
        },
        ..fixture.call(AgentRequest::Status)
    };

    let answered = fixture.agent(&call);

    assert_eq!(answered, AgentReply::Error(UNKNOWN_SPACE.to_owned()));
}

#[test]
fn a_caller_on_a_newer_protocol_hears_which_one_the_server_speaks() {
    let fixture = Fixture::without_browser();
    let mut call = serde_json::to_value(fixture.call(AgentRequest::Status)).unwrap();
    call["version"] = json!(AGENT_PROTOCOL_VERSION + 1);
    call["request"] = json!({ "action": FUTURE_ACTION });

    let reply = fixture.cli(&self_path(AGENT_PATH), &call);

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let AgentReply::Error(version) = serde_json::from_str(&reply.body).unwrap() else {
        panic!("a newer protocol was answered: {}", reply.body);
    };
    assert!(
        version.contains(&AGENT_PROTOCOL_VERSION.to_string()),
        "{version}"
    );
}

#[test]
fn an_agent_call_carries_the_largest_deck_an_export_reads() {
    let fixture = Fixture::without_browser();
    let call = fixture.call(AgentRequest::DrawingExport {
        drawing: STANDARD.encode(vec![PLAIN_CHARACTER as u8; MAX_DECK_BYTES]),
        options: ExportOptions::default(),
    });

    let reply = fixture.cli(&self_path(AGENT_PATH), &call);

    assert_eq!(reply.status, StatusCode::OK);
}

#[test_case(MAX_HTML_BYTES, PLAIN_CHARACTER, false, StatusCode::OK ; "a_page_at_the_render_limit")]
#[test_case(MAX_HTML_BYTES, ESCAPED_CHARACTER, false, StatusCode::OK ; "the_same_page_escaped_in_full")]
#[test_case(MAX_HTML_BYTES, ESCAPED_CHARACTER, true, StatusCode::OK ; "an_svg_escaped_in_full")]
#[test_case(AGENT_BODY_LIMIT, PLAIN_CHARACTER, false, StatusCode::PAYLOAD_TOO_LARGE ; "a_call_past_the_body_limit")]
fn an_agent_call_carries_a_render_page_up_to_the_body_limit(
    page_bytes: usize,
    character: char,
    svg: bool,
    status: StatusCode,
) {
    let fixture = Fixture::without_browser();
    let call = fixture.call(AgentRequest::Render {
        page: character.to_string().repeat(page_bytes),
        frame: Frame::new(None, None, false, Theme::Light).unwrap(),
        svg,
    });

    let reply = fixture.cli(&self_path(AGENT_PATH), &call);

    assert_eq!(reply.status, status, "{}", reply.body);
}

/// The hub's ticket names who opens the viewer of the one kind it was
/// minted for, and the node still refuses a page on another origin.
#[test_case(None, StatusCode::UNAUTHORIZED ; "without_the_hubs_ticket")]
#[test_case(Some(ViewerKind::Screencast), StatusCode::FORBIDDEN ; "with_the_hubs_ticket")]
#[test_case(Some(ViewerKind::Dom), StatusCode::UNAUTHORIZED ; "with_a_ticket_for_another_kind")]
fn a_viewer_socket_opens_only_by_its_own_ticket_and_origin(
    minted_for: Option<ViewerKind>,
    expected: StatusCode,
) {
    let fixture = Fixture::without_browser();
    let ticket = match minted_for {
        Some(kind) => fixture
            .server
            .server
            .auth
            .mint_socket_ticket(
                SocketScope {
                    path: fixture.viewer_path(kind, "connect"),
                    instance: None,
                },
                Principal::Cli,
                Instant::now(),
            )
            .unwrap()
            .expose()
            .to_owned(),
        None => BOGUS_TICKET.to_owned(),
    };
    let request = fixture.viewer_request(&ticket, FOREIGN_ORIGIN, ViewerKind::Screencast);

    let status = fixture.server.block_on(refused(request));

    assert_eq!(status, expected);
}

#[test]
fn the_devtools_socket_needs_its_ticket_whatever_the_origin() {
    let fixture = Fixture::without_browser();
    let request = fixture.socket_request(
        &fixture.frame_path(&format!("devtools/tab/{BOGUS_TICKET}")),
        NULL_ORIGIN,
        None,
    );

    let Err(SocketError::Http(response)) = fixture.server.block_on(connect_async(request)) else {
        panic!("{REFUSED_SOCKET}")
    };

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = String::from_utf8(response.into_body().unwrap_or_default()).unwrap();
    assert_eq!(body, DEVTOOLS_TICKET_REFUSED);
}

#[test]
fn listening_ports_need_a_credential_and_leave_out_the_server() {
    let fixture = Fixture::without_browser();
    let own = fixture.server.server.url().addr().port();

    let anonymous = fixture
        .server
        .send(Method::GET, &self_path(super::PORTS_PATH), |request| {
            request
        });
    let listed = fixture.device(Method::GET, &self_path(super::PORTS_PATH), None);
    let ports: Vec<ListeningPort> = serde_json::from_str(&listed.body).unwrap();

    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert!(
        ports.iter().all(|listening| listening.port != own),
        "{ports:?}"
    );
}

#[test_case(false ; "a_terminal")]
#[cfg_attr(unix, test_case(true ; "a_holder_with_only_a_node_running"))]
fn a_session_without_a_server_is_told_to_start_one(serve_only: bool) {
    let state = TempDir::new().unwrap();
    let reach = OverSocket {
        state_dir: StateDir::from_path(state.path().to_owned()),
        places: Browsers::places(None, state.path()),
        serve_only,
    };
    #[cfg(unix)]
    let _node = serve_only.then(|| running_beside(Beside::Node, &reach.state_dir));
    let call = AgentCall {
        version: AGENT_PROTOCOL_VERSION,
        directory: state.path().to_owned(),
        session: None,
        space: CallerSpace::default(),
        request: AgentRequest::Status,
    };

    let answered = futures_lite::future::block_on(reach.call(call));

    assert_eq!(reach.unavailable().as_deref(), Some(NOT_SERVING));
    assert_eq!(answered, AgentReply::Error(NOT_SERVING.to_owned()));
}

/// Holds `state_dir`'s serve lock under a record that names another process, as a `caudra serve`
/// running beside this process does.
fn served_by_another(state_dir: &StateDir) -> ServeLock {
    let lock = try_serve_lock(state_dir).unwrap().unwrap();
    let record = closed().record(process::id().wrapping_add(1));
    atomic_write_permissions(
        &record_path(state_dir),
        &serde_json::to_vec(&record).unwrap(),
        RECORD_MODE,
    )
    .unwrap();
    lock
}

enum Beside {
    Server,
    #[cfg(unix)]
    Node,
}

/// Holds the lock of the process `beside` names until the guard drops, as that process running
/// beside this one does.
fn running_beside(beside: Beside, state_dir: &StateDir) -> Box<dyn Any> {
    match beside {
        Beside::Server => Box::new(served_by_another(state_dir)),
        #[cfg(unix)]
        Beside::Node => Box::new(try_node_lock(state_dir).unwrap().unwrap()),
    }
}

/// A linked process's reach to the browsers of `state`, which `executable` would run, on a
/// runtime of its own.
fn linked_reach(state: &TempDir, executable: PathBuf) -> (Linked, Arc<Browsers>, Runtime) {
    let storage = StateDir::from_path(state.path().to_owned());
    let runtime = Runtime::new().unwrap();
    let browsers = Arc::new(Browsers::new(&storage).configured(
        Some(executable),
        state.path().to_owned(),
        ALLOW_UNSANDBOXED,
    ));
    let reach = Linked {
        here: InProcess {
            browsers: Arc::clone(&browsers),
            runtime: runtime.handle().clone(),
        },
        served: OverSocket {
            state_dir: storage,
            places: browsers.own_places(),
            serve_only: false,
        },
        node_here: false,
    };
    (reach, browsers, runtime)
}

#[test_case(false ; "while_no_server_runs")]
#[test_case(true ; "while_another_process_serves")]
fn a_linked_process_reaches_the_server_only_while_another_process_serves(served: bool) {
    let state = TempDir::new().unwrap();
    let (reach, browsers, _runtime) = linked_reach(&state, state.path().join(NO_BROWSER));
    let _server = served.then(|| served_by_another(&reach.served.state_dir));
    let call = AgentCall {
        version: AGENT_PROTOCOL_VERSION,
        directory: state.path().to_owned(),
        session: None,
        space: CallerSpace::default(),
        request: AgentRequest::Status,
    };

    let answered = futures_lite::future::block_on(reach.call(call.clone()));

    if served {
        assert!(
            matches!(&answered, AgentReply::Error(error) if error.starts_with(UNREACHABLE)),
            "{answered:?}"
        );
    } else {
        let in_process = futures_lite::future::block_on(reach.here.call(call));
        assert_eq!(answered, in_process);
        assert_eq!(reach.unavailable(), browsers.unavailable());
    }
}

#[cfg(unix)]
#[test_case(false ; "beside_the_node")]
#[test_case(true ; "as_the_node")]
fn a_linked_process_reaches_the_node_unless_it_is_that_node(node_here: bool) {
    let state = TempDir::new().unwrap();
    let (mut reach, browsers, _runtime) = linked_reach(&state, state.path().join(NO_BROWSER));
    reach.node_here = node_here;
    let _node = try_node_lock(&reach.served.state_dir).unwrap().unwrap();
    let call = AgentCall {
        version: AGENT_PROTOCOL_VERSION,
        directory: state.path().to_owned(),
        session: None,
        space: CallerSpace::default(),
        request: AgentRequest::Status,
    };

    let answered = futures_lite::future::block_on(reach.call(call.clone()));

    if node_here {
        let in_process = futures_lite::future::block_on(reach.here.call(call));
        assert_eq!(answered, in_process);
        assert_eq!(reach.unavailable(), browsers.unavailable());
    } else {
        assert_eq!(answered, AgentReply::Error(NODE_UNREACHABLE.to_owned()));
        assert_eq!(reach.unavailable().as_deref(), Some(NODE_UNREACHABLE));
    }
}

#[test_case(Beside::Server ; "a_server")]
#[cfg_attr(unix, test_case(Beside::Node ; "a_node"))]
fn a_linked_process_stops_its_browsers_once_another_process_runs_them(beside: Beside) {
    let state = TempDir::new().unwrap();
    let (reach, browsers, runtime) = linked_reach(&state, env::current_exe().unwrap());
    runtime.block_on(browsers.supervisor(PROJECT_ID)).unwrap();

    reach.unavailable();
    let kept = browsers.supervises();
    let _beside = running_beside(beside, &reach.served.state_dir);
    reach.unavailable();

    assert!(kept);
    assert!(!browsers.supervises());
}

/// A session's call that asks the user to approve an op and goes before they answer stops its
/// work in the server process too, which withdraws the approval.
#[test]
fn dropping_an_in_process_call_withdraws_the_approval_it_asked_for() {
    let Some(found) = found_browser() else {
        return;
    };
    let state = TempDir::new().unwrap();
    let (reach, _browsers, _runtime) = linked_reach(&state, found.path);
    let call = |request| AgentCall {
        version: AGENT_PROTOCOL_VERSION,
        directory: state.path().to_owned(),
        session: Some(SESSION.to_owned()),
        space: CallerSpace::default(),
        request,
    };
    let asking = |status: &AgentReply| match status {
        AgentReply::Ok(status) => status.to_string().contains(AWAITING_APPROVAL),
        other => panic!("{other:?}"),
    };
    let status = || futures_lite::future::block_on(reach.here.call(call(AgentRequest::Status)));
    let AgentReply::Ok(opened) =
        futures_lite::future::block_on(reach.here.call(call(open(PAGE.to_owned()))))
    else {
        panic!("the agent could not open a page");
    };
    let approving = reach.here.call(call(AgentRequest::Perform {
        tab: opened["tab"].as_str().map(str::to_owned),
        op: Op::Click,
        element: None,
        guard: None,
        value: None,
        label: Some(PAGE_BUTTON.to_owned()),
        role: None,
        approve: Some(APPROVAL_REASON.to_owned()),
        at: None,
        to: None,
    }));
    let deadline = Instant::now() + SOCKET_DEADLINE;
    while !asking(&status()) {
        assert!(Instant::now() < deadline, "{NEVER_ASKED}");
        thread::sleep(POLL);
    }

    drop(approving);

    while asking(&status()) {
        assert!(Instant::now() < deadline, "{NOT_WITHDRAWN}");
        thread::sleep(POLL);
    }
}

#[test_case(Beside::Server => SERVED_ELSEWHERE ; "a_server")]
#[cfg_attr(unix, test_case(Beside::Node => RUN_BY_NODE ; "a_node"))]
fn a_node_refuses_its_browser_but_its_status_while_another_process_runs_it(
    beside: Beside,
) -> String {
    let fixture = Fixture::without_browser();
    let status = self_path(&super::status_path(&fixture.id));
    let ports = self_path(super::PORTS_PATH);

    let (refused, stopped) = {
        let _beside = running_beside(beside, &fixture.server.state_dir);
        (
            fixture.device(Method::GET, &ports, None),
            fixture.device(Method::GET, &status, None),
        )
    };
    let answered = fixture.device(Method::GET, &ports, None);

    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
    let stopped: BrowserStatus = serde_json::from_str(&stopped.body).unwrap();
    assert!(!stopped.running && stopped.tabs.is_empty(), "{stopped:?}");
    assert_eq!(answered.status, StatusCode::OK, "{}", answered.body);
    error_of(&refused)
}

#[test]
fn a_browser_that_does_not_run_is_not_listed_and_cannot_be_stopped() {
    let fixture = Fixture::without_browser();
    fixture.create_profile(WORK_PROFILE);
    let listed = fixture.device(Method::GET, &self_path(RUNNING_PATH), None);

    let stopped = fixture.stop_browser(WORK_PROFILE);

    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(body(&listed), json!([]));
    assert_eq!(
        (stopped.status, error_of(&stopped).as_str()),
        (StatusCode::NOT_FOUND, NO_RUNNING_BROWSER)
    );
}

#[test]
fn a_running_browser_is_listed_and_stops_under_a_viewer_and_starts_again() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let own = profile::auto_name(&fixture.id);
    let open = || fixture.agent(&fixture.call(open(BLANK_PAGE.to_owned())));
    open();
    let running = fixture.running();

    let stopped = fixture.stop_browser(&own);
    let after = fixture.running();
    open();
    let again = fixture.running();

    let [browser] = &running[..] else {
        panic!("{running:?}");
    };
    assert_eq!(browser.profile, own);
    assert_eq!(
        browser
            .projects
            .iter()
            .map(|project| (project.id.as_str(), project.name.is_some(), project.tabs))
            .collect::<Vec<_>>(),
        [(fixture.id.as_str(), true, 1)]
    );
    assert!(browser.pid.is_some());
    assert_eq!(browser.memory_bytes.is_some(), cfg!(target_os = "linux"));
    assert_eq!(stopped.status, StatusCode::NO_CONTENT, "{}", stopped.body);
    assert_eq!(after, []);
    assert_eq!(again.len(), 1);
    assert_ne!(again[0].pid, browser.pid);
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_browser_tells_its_viewers_that_its_tabs_went() {
    let Some(found) = found_browser() else {
        return;
    };
    let state = TempDir::new().unwrap();
    let browsers = Arc::new(
        Browsers::new(&StateDir::from_path(state.path().to_owned())).configured(
            Some(found.path),
            state.path().to_owned(),
            ALLOW_UNSANDBOXED,
        ),
    );
    let (supervisor, mut view) = browsers.admit(PROJECT_ID, None).await.unwrap();
    let _viewer = supervisor.hold(PROJECT_ID);
    supervisor.browser().await.unwrap();
    view.tabs_changed.mark_unchanged();

    let stopped = browsers.stop_running(&profile::auto_name(PROJECT_ID)).await;

    assert!(stopped);
    assert!(view.tabs_changed.has_changed().unwrap());
    assert!(supervisor.current().is_none());
}

#[test]
fn a_profile_command_without_a_server_says_to_start_one() {
    let state = TempDir::new().unwrap();

    let listed = browser_profiles(&StateDir::from_path(state.path().to_owned()));

    assert_eq!(
        listed.map_err(|error| error.to_string()),
        Err(PROFILES_NEED_SERVE.to_owned())
    );
}

#[test]
fn a_profile_command_checks_the_name_before_it_asks_the_server() {
    let state = TempDir::new().unwrap();

    let deleted = delete_browser_profile(&StateDir::from_path(state.path().to_owned()), "../work");

    assert_eq!(
        deleted.map_err(|error| error.to_string()),
        Err(NAME_INVALID.to_owned())
    );
}

#[test]
fn a_named_profile_is_made_once_given_to_a_project_and_removed_once_unused() {
    let fixture = Fixture::without_browser();

    let created = fixture.create_profile(WORK_PROFILE);
    let again = fixture.create_profile(WORK_PROFILE);
    let assigned = fixture.assign_profile(&fixture.id, Some(WORK_PROFILE));
    let in_use = fixture.delete_profile(WORK_PROFILE);
    let listed = fixture.profiles();
    let back = fixture.assign_profile(&fixture.id, None);
    let deleted = fixture.delete_profile(WORK_PROFILE);
    let gone = fixture.delete_profile(WORK_PROFILE);

    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(
        (again.status, error_of(&again)),
        (StatusCode::CONFLICT, PROFILE_EXISTS.to_owned())
    );
    assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.body);
    assert_eq!(body(&assigned)["profile"], WORK_PROFILE);
    assert_eq!(
        (in_use.status, error_of(&in_use)),
        (StatusCode::CONFLICT, PROFILE_ASSIGNED.to_owned())
    );
    assert_eq!(
        listed
            .iter()
            .map(|profile| (
                profile.name.as_str(),
                profile.projects.clone(),
                profile.running
            ))
            .collect::<Vec<_>>(),
        [(WORK_PROFILE, vec![fixture.id.clone()], false)]
    );
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    assert_eq!(body(&back)["profile"], Value::Null);
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(
        (gone.status, error_of(&gone)),
        (StatusCode::NOT_FOUND, NO_SUCH_PROFILE.to_owned())
    );
}

#[test_case("Work", NAME_INVALID ; "upper_case")]
#[test_case("../work", NAME_INVALID ; "a_path")]
#[test_case("project-p1", NAME_RESERVED ; "a_projects_own")]
fn a_profile_name_is_a_safe_name_of_its_own(name: &str, why: &str) {
    let fixture = Fixture::without_browser();

    let created = fixture.create_profile(name);

    assert_eq!(
        (created.status, error_of(&created)),
        (StatusCode::BAD_REQUEST, why.to_owned())
    );
}

#[test]
fn a_named_profile_keeps_the_filter_lists_it_is_given_each_once() {
    let fixture = Fixture::without_browser();
    fixture.create_profile(WORK_PROFILE);
    let custom = FilterList::Url(Url::parse(LIST_URL).unwrap());

    let set = fixture.set_filter_lists(
        WORK_PROFILE,
        vec![FilterList::EasyList, custom.clone(), FilterList::EasyList],
    );
    let listed = fixture.profiles();
    let cleared = fixture.set_filter_lists(WORK_PROFILE, Vec::new());

    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    let expected = vec![FilterList::EasyList, custom];
    assert_eq!(
        serde_json::from_str::<ProfileView>(&set.body)
            .unwrap()
            .filter_lists,
        expected
    );
    assert_eq!(listed[0].filter_lists, expected);
    assert_eq!(
        serde_json::from_str::<ProfileView>(&cleared.body)
            .unwrap()
            .filter_lists,
        Vec::<FilterList>::new()
    );
}

#[test_case(WORK_PROFILE, StatusCode::NOT_FOUND, NO_SUCH_PROFILE ; "a_missing_profile")]
#[test_case("project-p1", StatusCode::CONFLICT, OWN_FILTER_LISTS ; "a_projects_own_profile")]
#[test_case("Work", StatusCode::BAD_REQUEST, NAME_INVALID ; "an_invalid_name")]
fn filter_lists_go_only_to_a_named_profile_that_exists(name: &str, status: StatusCode, why: &str) {
    let fixture = Fixture::without_browser();

    let set = fixture.set_filter_lists(name, vec![FilterList::EasyPrivacy]);

    assert_eq!((set.status, error_of(&set)), (status, why.to_owned()));
}

#[test]
fn a_filter_list_that_is_neither_a_preset_a_url_nor_a_path_is_refused() {
    let fixture = Fixture::without_browser();
    fixture.create_profile(WORK_PROFILE);

    let set = fixture.device(
        Method::PUT,
        &self_path(&PROFILE_FILTERS_PATH.replace(PROFILE_NAME_FIELD, WORK_PROFILE)),
        Some(json!({ "filterLists": ["ftp://lists.example/ads.txt"] })),
    );

    assert_eq!(set.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", set.body);
    assert!(fixture.profiles()[0].filter_lists.is_empty());
}

/// A directory holding an unpacked extension whose manifest reads `manifest`.
fn extension_directory(manifest: &str) -> TempDir {
    let directory = TempDir::new().unwrap();
    fs::write(directory.path().join(MANIFEST_FILE), manifest).unwrap();
    directory
}

fn extensions_of(reply: &Reply) -> Vec<Extension> {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str::<ProfileView>(&reply.body)
        .unwrap()
        .extensions
}

#[test]
fn a_named_profile_keeps_the_extensions_it_is_given_each_once() {
    let fixture = Fixture::without_browser();
    fixture.create_profile(WORK_PROFILE);
    let extension = extension_directory(MARKER_MANIFEST);
    let path = extension.path().to_owned();

    let set = fixture.set_extensions(WORK_PROFILE, vec![path.clone(), path.clone()]);
    let listed = fixture.profiles();
    let cleared = fixture.set_extensions(WORK_PROFILE, Vec::new());

    let expected = vec![Extension {
        path,
        name: Some(MARKER_NAME.to_owned()),
        version: Some(MARKER_VERSION.to_owned()),
        error: None,
    }];
    assert_eq!(extensions_of(&set), expected);
    assert_eq!(listed[0].extensions, expected);
    assert_eq!(extensions_of(&cleared), Vec::new());
}

#[test_case(WORK_PROFILE, StatusCode::NOT_FOUND, NO_SUCH_PROFILE ; "a_missing_profile")]
#[test_case("project-p1", StatusCode::CONFLICT, OWN_EXTENSIONS ; "a_projects_own_profile")]
#[test_case("Work", StatusCode::BAD_REQUEST, NAME_INVALID ; "an_invalid_name")]
fn extensions_go_only_to_a_named_profile_that_exists(name: &str, status: StatusCode, why: &str) {
    let fixture = Fixture::without_browser();
    let extension = extension_directory(MARKER_MANIFEST);

    let set = fixture.set_extensions(name, vec![extension.path().to_owned()]);

    assert_eq!((set.status, error_of(&set)), (status, why.to_owned()));
}

#[test_case(OLD_MANIFEST, "Manifest V2" ; "manifest_v2")]
#[test_case("{", "is not valid" ; "bad_json")]
fn an_extension_the_browser_cannot_run_is_refused_before_it_is_kept(manifest: &str, why: &str) {
    let fixture = Fixture::without_browser();
    fixture.create_profile(WORK_PROFILE);
    let extension = extension_directory(manifest);

    let set = fixture.set_extensions(WORK_PROFILE, vec![extension.path().to_owned()]);

    assert_eq!(set.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", set.body);
    assert!(error_of(&set).contains(why), "{}", set.body);
    assert!(fixture.profiles()[0].extensions.is_empty());
}

#[cfg(unix)]
#[test]
fn a_headless_shell_takes_no_extensions() {
    let fixture = Fixture::browsing(|state, cache| {
        let shell = cache.join(HEADLESS_SHELL_FILE);
        fs::write(&shell, b"").unwrap();
        fs::set_permissions(&shell, fs::Permissions::from_mode(EXECUTABLE_MODE)).unwrap();
        Browsers::new(state).configured(Some(shell), cache.to_owned(), ALLOW_UNSANDBOXED)
    });
    fixture.create_profile(WORK_PROFILE);
    let extension = extension_directory(MARKER_MANIFEST);

    let set = fixture.set_extensions(WORK_PROFILE, vec![extension.path().to_owned()]);

    assert_eq!(set.status, StatusCode::CONFLICT, "{}", set.body);
    assert!(error_of(&set).starts_with(HEADLESS_SHELL), "{}", set.body);
}

#[tokio::test]
async fn the_configured_extensions_load_in_a_projects_own_profile_and_seed_new_named_ones() {
    let state = TempDir::new().unwrap();
    let extension = extension_directory(MARKER_MANIFEST);
    let browsers = Browsers::new(&StateDir::from_path(state.path().to_owned()))
        .extending(vec![extension.path().to_owned()]);

    let own = browsers.status(PROJECT_ID).await.unwrap();
    let created = browsers.create_profile(WORK_PROFILE, GENERAL).unwrap();
    browsers
        .set_extensions(WORK_PROFILE, Vec::new())
        .await
        .unwrap();
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    let named = browsers.status(PROJECT_ID).await.unwrap();

    let configured = [Extension::read(extension.path())];
    assert_eq!(own.extensions, configured);
    assert_eq!(created.extensions, configured);
    assert!(named.extensions.is_empty());
}

/// A cookies.txt with a cookie for each of [`COOKIE_DOMAIN`] and [`OTHER_COOKIE_DOMAIN`], and
/// a request to import `domains` from it.
fn cookie_source(domains: &[&str]) -> (TempDir, CookieImport) {
    let directory = TempDir::new().unwrap();
    let from = directory.path().join(COOKIES_TXT);
    fs::write(&from, COOKIES_FILE).unwrap();
    let domains = domains.iter().map(|domain| (*domain).to_owned()).collect();
    (
        directory,
        CookieImport {
            from,
            domains,
            declined: Vec::new(),
        },
    )
}

/// What a request asks a hub to read off its own disk.
#[derive(Clone, Copy)]
enum AnyFile {
    FilterList,
    Extension,
    Cookies,
}

#[test_case(AnyFile::FilterList, FILTER_FILES_OUTSIDE_ROOTS ; "a_filter_list_file")]
#[test_case(AnyFile::Extension, EXTENSIONS_OUTSIDE_ROOTS ; "an_extension")]
#[test_case(AnyFile::Cookies, COOKIES_OUTSIDE_ROOTS ; "a_cookie_import")]
fn a_rooted_hub_refuses_what_reads_any_file(asked: AnyFile, reason: &str) {
    let fixture = Fixture::rooted();
    assert_eq!(
        fixture.create_profile(WORK_PROFILE).status,
        StatusCode::CREATED
    );
    let (source, request) = cookie_source(&[COOKIE_DOMAIN]);

    let reply = match asked {
        AnyFile::FilterList => fixture.set_filter_lists(
            WORK_PROFILE,
            vec![FilterList::File(source.path().join(COOKIES_TXT))],
        ),
        AnyFile::Extension => {
            fixture.set_extensions(WORK_PROFILE, vec![PathBuf::from(GOLDEN_EXTENSION)])
        }
        AnyFile::Cookies => fixture.device(
            Method::POST,
            &self_path(&PROFILE_COOKIES_PREVIEW_PATH.replace(PROFILE_NAME_FIELD, WORK_PROFILE)),
            Some(json!(request)),
        ),
    };

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert!(reply.body.contains(reason), "{}", reply.body);
}

#[test]
fn a_rooted_hub_still_takes_presets_and_no_extensions() {
    let fixture = Fixture::rooted();
    assert_eq!(
        fixture.create_profile(WORK_PROFILE).status,
        StatusCode::CREATED
    );

    let filtered = fixture.set_filter_lists(WORK_PROFILE, vec![FilterList::EasyList]);
    let unloaded = fixture.set_extensions(WORK_PROFILE, Vec::new());

    assert_eq!(filtered.status, StatusCode::OK, "{}", filtered.body);
    assert_eq!(unloaded.status, StatusCode::OK, "{}", unloaded.body);
}

fn report_of(reply: &Reply) -> CookieReport {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(!reply.body.contains(COOKIE_VALUE), "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

fn one_cookie_for(domain: &str) -> Vec<DomainCookies> {
    vec![DomainCookies {
        domain: domain.to_owned(),
        cookies: 1,
        ..DomainCookies::default()
    }]
}

#[test_case(true ; "a_named_profile")]
#[test_case(false ; "a_projects_profile")]
fn a_cookie_preview_counts_the_domains_asked_for_without_their_values(named: bool) {
    let fixture = Fixture::without_browser();
    fixture.create_profile(WORK_PROFILE);
    let (_source, request) = cookie_source(&[COOKIE_DOMAIN]);
    let path = match named {
        true => PROFILE_COOKIES_PREVIEW_PATH.replace(PROFILE_NAME_FIELD, WORK_PROFILE),
        false => PROJECT_COOKIES_PREVIEW_PATH.replace(super::PROJECT_PARAMETER, &fixture.id),
    };

    let reply = fixture.device(Method::POST, &self_path(&path), Some(json!(request)));

    let report = report_of(&reply);
    assert_eq!(report.format, CookieFormat::Netscape);
    assert_eq!(report.domains, one_cookie_for(COOKIE_DOMAIN));
}

#[test_case(WORK_PROFILE, &[], StatusCode::BAD_REQUEST, NO_DOMAINS ; "without_a_domain")]
#[test_case(QA_PROFILE, &[COOKIE_DOMAIN], StatusCode::NOT_FOUND, NO_SUCH_PROFILE ; "into_a_missing_profile")]
#[test_case("project-p1", &[COOKIE_DOMAIN], StatusCode::BAD_REQUEST, NAME_RESERVED ; "into_a_projects_profile_by_name")]
fn a_cookie_preview_is_refused(name: &str, domains: &[&str], status: StatusCode, why: &str) {
    let fixture = Fixture::without_browser();
    fixture.create_profile(WORK_PROFILE);
    let (_source, request) = cookie_source(domains);

    let reply = fixture.device(
        Method::POST,
        &self_path(&PROFILE_COOKIES_PREVIEW_PATH.replace(PROFILE_NAME_FIELD, name)),
        Some(json!(request)),
    );

    assert_eq!((reply.status, error_of(&reply)), (status, why.to_owned()));
}

#[test]
fn a_cookie_source_that_is_not_there_is_named() {
    let fixture = Fixture::without_browser();
    let (source, mut request) = cookie_source(&[COOKIE_DOMAIN]);
    request.from = source.path().join(NO_BROWSER);

    let reply = fixture.device(
        Method::POST,
        &self_path(&PROJECT_COOKIES_PREVIEW_PATH.replace(super::PROJECT_PARAMETER, &fixture.id)),
        Some(json!(request)),
    );

    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.body
    );
    assert!(error_of(&reply).contains(NO_BROWSER), "{}", reply.body);
}

#[test]
fn a_cookie_import_without_a_browser_says_so() {
    let fixture = Fixture::without_browser();
    let (_source, request) = cookie_source(&[COOKIE_DOMAIN]);

    let reply = fixture.device(
        Method::POST,
        &self_path(&PROJECT_COOKIES_PATH.replace(super::PROJECT_PARAMETER, &fixture.id)),
        Some(json!(request)),
    );

    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
}

#[test]
fn a_cookie_import_writes_the_confirmed_domains_into_the_profiles_browser() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    fixture.create_profile(WORK_PROFILE);
    let (_source, request) = cookie_source(&[OTHER_COOKIE_DOMAIN]);

    let reply = fixture.device(
        Method::POST,
        &self_path(&PROFILE_COOKIES_PATH.replace(PROFILE_NAME_FIELD, WORK_PROFILE)),
        Some(json!(request)),
    );

    assert_eq!(
        report_of(&reply).domains,
        one_cookie_for(OTHER_COOKIE_DOMAIN)
    );
    assert!(fixture.profiles()[0].running);
}

#[test]
fn only_a_profile_that_exists_is_given_or_opened_in() {
    let fixture = Fixture::without_browser();

    let unknown = fixture.assign_profile(&fixture.id, Some(QA_PROFILE));
    fixture.create_profile(QA_PROFILE);
    let nowhere = fixture.assign_profile(OTHER_PROJECT_ID, Some(QA_PROFILE));
    let opened = fixture.agent(&fixture.call(AgentRequest::Open {
        url: PAGE.to_owned(),
        profile: Some(WORK_PROFILE.to_owned()),
        incognito: false,
        name: None,
        wait_for: None,
    }));

    assert_eq!(
        (unknown.status, error_of(&unknown)),
        (StatusCode::NOT_FOUND, NO_SUCH_PROFILE.to_owned())
    );
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND, "{}", nowhere.body);
    assert_eq!(opened, AgentReply::Error(NO_SUCH_PROFILE.to_owned()));
}

#[tokio::test]
async fn projects_that_share_a_named_profile_share_its_browser() {
    let state = TempDir::new().unwrap();
    let storage = StateDir::from_path(state.path().to_owned());
    let executable = env::current_exe().unwrap();
    let browsers = Browsers::new(&storage).configured(
        Some(executable),
        state.path().to_owned(),
        ALLOW_UNSANDBOXED,
    );
    let other_process = Browsers::new(&storage);
    let before = other_process.profile_for(PROJECT_ID).await.unwrap().name;
    browsers.create_profile(WORK_PROFILE, GENERAL).unwrap();
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    browsers
        .assign(OTHER_PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();

    let first = browsers.supervisor(PROJECT_ID).await.unwrap();
    let second = browsers.supervisor(OTHER_PROJECT_ID).await.unwrap();
    browsers.assign(OTHER_PROJECT_ID, None).await.unwrap();
    let own = browsers.supervisor(OTHER_PROJECT_ID).await.unwrap();

    assert!(Arc::ptr_eq(&first, &second), "{SHARED}");
    assert_eq!(first.profile().name, WORK_PROFILE);
    assert_eq!(
        own.profile().name,
        profile::auto_name(OTHER_PROJECT_ID),
        "{OWN}"
    );
    assert_eq!(before, profile::auto_name(PROJECT_ID));
    assert_eq!(
        other_process.profile_for(PROJECT_ID).await.unwrap().name,
        WORK_PROFILE,
        "{SEEN_ELSEWHERE}"
    );
    assert_eq!(
        browsers
            .states()
            .unwrap()
            .iter()
            .map(|state| (state.project.as_str(), state.profile.as_deref()))
            .collect::<Vec<_>>(),
        [(PROJECT_ID, Some(WORK_PROFILE)), (OTHER_PROJECT_ID, None)]
    );
}

#[test]
fn a_shared_profile_keeps_each_projects_tabs_to_itself() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let (other, other_id) = fixture.another_project();
    fixture.create_profile(WORK_PROFILE);
    for project in [&fixture.id, &other_id] {
        let assigned = fixture.assign_profile(project, Some(WORK_PROFILE));
        assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.body);
    }

    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(open(PAGE.to_owned()))) else {
        panic!("the agent could not open a page");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let AgentReply::Ok(own) = fixture.agent(&fixture.call(AgentRequest::Status)) else {
        panic!("no status for the project that opened the tab");
    };
    let AgentReply::Ok(theirs) = fixture.agent(&call_in(other.path(), AgentRequest::Status)) else {
        panic!("no status for the other project");
    };
    let reached = fixture.agent(&call_in(
        other.path(),
        AgentRequest::Observe {
            tab: Some(tab.clone()),
            marks: false,
            crops: Vec::new(),
            run: None,
            origins: None,
        },
    ));

    assert_eq!(
        (&own["profile"], &theirs["profile"]),
        (&json!(WORK_PROFILE), &json!(WORK_PROFILE))
    );
    assert_eq!(own["profiles"], json!([WORK_PROFILE]));
    assert_eq!(
        own["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|summary| summary["id"].clone())
            .collect::<Vec<_>>(),
        [json!(tab)]
    );
    assert_eq!(theirs["running"], true, "{SHARED}");
    assert_eq!(theirs["tabs"], json!([]), "{SCOPED}");
    assert_eq!(
        reached,
        AgentReply::Error(BrowserError::NoTab(tab).to_string()),
        "{SCOPED}"
    );
}

#[test]
fn a_tab_opened_in_another_profile_stays_the_projects_and_the_user_can_take_it_from_the_session() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    fixture.create_profile(WORK_PROFILE);

    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(AgentRequest::Open {
        url: PAGE.to_owned(),
        profile: Some(WORK_PROFILE.to_owned()),
        incognito: false,
        name: None,
        wait_for: None,
    })) else {
        panic!("the agent could not open a page in a named profile");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let observed = fixture.agent(&fixture.call(AgentRequest::Observe {
        tab: Some(tab.clone()),
        marks: false,
        crops: Vec::new(),
        run: None,
        origins: None,
    }));
    let AgentReply::Ok(listed) = fixture.agent(&fixture.call(AgentRequest::Status)) else {
        panic!("no status for the project");
    };
    let deleted = fixture.delete_profile(WORK_PROFILE);
    let taken = taken_by_the_user(&fixture, &tab);
    let status: BrowserStatus = serde_json::from_str(
        &fixture
            .device(Method::GET, &fixture.path("status"), None)
            .body,
    )
    .unwrap();
    let AgentReply::Ok(held) = fixture.agent(&fixture.call(AgentRequest::Status)) else {
        panic!("no status for the project once the user took its tab");
    };
    let reopened = fixture.agent(&fixture.call(open(PAGE.to_owned())));

    assert!(matches!(observed, AgentReply::Ok(_)), "{observed:?}");
    assert_eq!(listed["profile"], profile::auto_name(&fixture.id));
    let held = &held["tabs"][0];
    assert_eq!(
        (&held["held_by_user"], held.get("title"), held.get("url")),
        (&json!(true), None, None),
        "{held}"
    );
    assert!(
        matches!(&reopened, AgentReply::Held(Held { tab: held, .. }) if *held == tab),
        "{reopened:?}"
    );
    assert_eq!(
        listed["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|summary| summary["id"].clone())
            .collect::<Vec<_>>(),
        [json!(tab)]
    );
    assert_eq!(
        (deleted.status, error_of(&deleted)),
        (StatusCode::CONFLICT, PROFILE_OPEN.to_owned())
    );
    assert!(matches!(taken, ServerMessage::Tabs { .. }));
    assert_eq!(status.profile, None);
    assert!(status.running);
    assert_eq!(
        status
            .tabs
            .iter()
            .map(|summary| (summary.id.as_str(), summary.owner))
            .collect::<Vec<_>>(),
        [(tab.as_str(), Owner::User)]
    );
}

/// The tabs a viewer shows once the user took control of tab `tab` in it.
fn taken_by_the_user(fixture: &Fixture, tab: &str) -> ServerMessage {
    let ticket = fixture.viewer_ticket(ViewerKind::Screencast);
    fixture.server.block_on(async {
        let (mut socket, _) = connect_async(fixture.viewer_request_on(
            &ticket,
            ViewerKind::Screencast,
            Some(tab),
        ))
        .await
        .unwrap();
        until(&mut socket, |message| matches!(message, ServerMessage::Hello { .. })).await;
        for message in [
            ClientMessage::Attach {
                id: Some(tab.to_owned()),
            },
            ClientMessage::TakeControl,
        ] {
            let text = serde_json::to_string(&message).unwrap();
            socket.send(Message::Text(text.into())).await.unwrap();
        }
        until(&mut socket, |message| {
            matches!(message, ServerMessage::Tabs { tabs, .. } if tabs.iter().any(|summary| summary.id == tab && summary.owner == Owner::User))
        })
        .await
    })
}

#[test]
fn switching_profile_closes_the_old_tabs_and_ends_the_viewers() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    fixture.create_profile(WORK_PROFILE);
    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(open(PAGE.to_owned()))) else {
        panic!("the agent could not open a page");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let ticket = fixture.viewer_ticket(ViewerKind::Screencast);
    let origin = fixture.server.origin();

    let mut socket = fixture.server.block_on(async {
        let (mut socket, _) =
            connect_async(fixture.viewer_request(&ticket, &origin, ViewerKind::Screencast))
                .await
                .unwrap();
        until(&mut socket, |message| {
            matches!(message, ServerMessage::Hello { .. })
        })
        .await;
        socket
    });

    let assigned = fixture.assign_profile(&fixture.id, Some(WORK_PROFILE));
    let ended = fixture.server.block_on(async {
        timeout(SOCKET_DEADLINE, async {
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        })
        .await
    });

    assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.body);
    let status: BrowserStatus = serde_json::from_str(&assigned.body).unwrap();
    assert_eq!(status.profile.as_deref(), Some(WORK_PROFILE));
    assert!(
        status.tabs.iter().all(|summary| summary.id != tab),
        "{status:?}"
    );
    assert!(ended.is_ok(), "{VIEWER_OUTLIVED}");
}

#[test]
fn removing_a_project_leaves_the_others_tabs_in_a_shared_profile() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let (other, other_id) = fixture.another_project();
    fixture.create_profile(WORK_PROFILE);
    for project in [&fixture.id, &other_id] {
        let assigned = fixture.assign_profile(project, Some(WORK_PROFILE));
        assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.body);
    }
    let AgentReply::Ok(theirs) = fixture.agent(&call_in(other.path(), open(PAGE.to_owned())))
    else {
        panic!("the other project could not open a page");
    };
    let AgentReply::Ok(_) = fixture.agent(&fixture.call(open(PAGE.to_owned()))) else {
        panic!("the agent could not open a page");
    };

    let removed = fixture.device(
        Method::DELETE,
        &self_path(&PROJECT_PATH.replace("{id}", &fixture.id)),
        None,
    );
    let AgentReply::Ok(status) = fixture.agent(&call_in(other.path(), AgentRequest::Status)) else {
        panic!("no status for the other project");
    };

    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!(status["running"], true);
    assert_eq!(
        status["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|summary| summary["id"].clone())
            .collect::<Vec<_>>(),
        [theirs["tab"].clone()]
    );
    assert_eq!(fixture.profiles()[0].projects, [other_id]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_profile_deleted_while_its_browser_starts_stops_for_good_and_comes_back_empty() {
    let probe = TempDir::new().unwrap();
    let found = match discover::discover(&Browsers::places(None, probe.path())) {
        Ok(found) => found,
        Err(error) => {
            eprintln!("{SKIPPED}: {error}");
            return;
        }
    };
    let state = TempDir::new().unwrap();
    let browsers = Browsers::new(&StateDir::from_path(state.path().to_owned())).configured(
        Some(found.path),
        state.path().to_owned(),
        ALLOW_UNSANDBOXED,
    );
    browsers.create_profile(WORK_PROFILE, GENERAL).unwrap();
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    let old = browsers.supervisor(PROJECT_ID).await.unwrap();
    let directory = old.profile().dir.clone();
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(LEFT_BEHIND), LEFT_BEHIND).unwrap();
    browsers.assign(PROJECT_ID, None).await.unwrap();

    let starting = tokio::spawn({
        let old = Arc::clone(&old);
        async move { old.browser().await.map(drop) }
    });
    browsers.delete_profile(WORK_PROFILE).await.unwrap();
    let _ = starting.await.unwrap();
    browsers.create_profile(WORK_PROFILE, GENERAL).unwrap();
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    let new = browsers.supervisor(PROJECT_ID).await.unwrap();
    new.browser().await.unwrap();

    assert!(old.current().is_none());
    assert!(matches!(old.browser().await, Err(BrowserError::Refused(reason)) if reason == RETIRED));
    assert!(!Arc::ptr_eq(&old, &new));
    assert_eq!(new.profile().dir, directory);
    assert!(!directory.join(LEFT_BEHIND).exists());
    assert!(
        fs::read_dir(directory.parent().unwrap())
            .unwrap()
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().contains(DELETED_SUFFIX))
    );
    browsers.stop_all().await;
}

/// The browser discovery finds on this machine, `None` with the reason printed.
fn found_browser() -> Option<Found> {
    let probe = TempDir::new().unwrap();
    discover::discover(&Browsers::places(None, probe.path()))
        .inspect_err(|error| eprintln!("{SKIPPED}: {error}"))
        .ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn one_process_at_a_time_runs_or_deletes_a_profile() {
    let Some(found) = found_browser() else {
        return;
    };
    let state = TempDir::new().unwrap();
    let storage = StateDir::from_path(state.path().to_owned());
    let process = || {
        Browsers::new(&storage).configured(
            Some(found.path.clone()),
            state.path().to_owned(),
            ALLOW_UNSANDBOXED,
        )
    };
    let (serving, linked) = (process(), process());
    serving.create_profile(WORK_PROFILE, GENERAL).unwrap();
    serving
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    serving
        .supervisor(PROJECT_ID)
        .await
        .unwrap()
        .browser()
        .await
        .unwrap();

    let started_elsewhere = linked
        .supervisor(PROJECT_ID)
        .await
        .unwrap()
        .browser()
        .await
        .map(drop);
    linked.assign(PROJECT_ID, None).await.unwrap();
    let deleted_elsewhere = linked
        .delete_profile(WORK_PROFILE)
        .await
        .map_err(|error| error.to_string());
    serving.stop_all().await;
    let deleted_once_free = linked
        .delete_profile(WORK_PROFILE)
        .await
        .map_err(|error| error.to_string());

    let busy = BrowserError::ProfileBusy {
        profile: WORK_PROFILE.to_owned(),
        holder: Some(process::id()),
    };
    assert_eq!(started_elsewhere, Err(busy.clone()));
    assert_eq!(deleted_elsewhere, Err(busy.to_string()));
    assert_eq!(deleted_once_free, Ok(()));
    assert!(serving.profiles().unwrap().is_empty());
    serving.stop_all().await;
    linked.stop_all().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_profile_another_process_deleted_never_starts_here() {
    let state = TempDir::new().unwrap();
    let storage = StateDir::from_path(state.path().to_owned());
    let process = || {
        Browsers::new(&storage).configured(
            Some(env::current_exe().unwrap()),
            state.path().to_owned(),
            ALLOW_UNSANDBOXED,
        )
    };
    let (serving, deleting) = (process(), process());
    serving.create_profile(WORK_PROFILE, GENERAL).unwrap();
    serving
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    let supervisor = serving.supervisor(PROJECT_ID).await.unwrap();
    deleting.assign(PROJECT_ID, None).await.unwrap();

    deleting.delete_profile(WORK_PROFILE).await.unwrap();
    let started = supervisor.browser().await.map(drop);

    assert_eq!(
        started,
        Err(BrowserError::ProfileGone(WORK_PROFILE.to_owned()))
    );
    assert!(!supervisor.profile().dir.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_profile_a_project_uses_leaves_its_browser_running() {
    let Some(found) = found_browser() else {
        return;
    };
    let state = TempDir::new().unwrap();
    let browsers = Browsers::new(&StateDir::from_path(state.path().to_owned())).configured(
        Some(found.path),
        state.path().to_owned(),
        ALLOW_UNSANDBOXED,
    );
    browsers.create_profile(WORK_PROFILE, GENERAL).unwrap();
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    let work = browsers.supervisor(PROJECT_ID).await.unwrap();
    work.browser().await.unwrap();

    let refused = browsers
        .delete_profile(WORK_PROFILE)
        .await
        .map_err(|error| error.to_string());

    assert_eq!(refused, Err(PROFILE_ASSIGNED.to_owned()));
    assert!(work.current().is_some());
    browsers.stop_all().await;
}

#[tokio::test]
async fn a_viewer_is_admitted_around_a_switch_never_during_it() {
    let state = TempDir::new().unwrap();
    let browsers = Arc::new(
        Browsers::new(&StateDir::from_path(state.path().to_owned())).configured(
            Some(env::current_exe().unwrap()),
            state.path().to_owned(),
            ALLOW_UNSANDBOXED,
        ),
    );
    browsers.create_profile(WORK_PROFILE, GENERAL).unwrap();

    let (before, early) = browsers.admit(PROJECT_ID, None).await.unwrap();
    let switch = browsers.switch(PROJECT_ID);
    let switching = switch.write().await;
    let mut admitting = pin!(browsers.admit(PROJECT_ID, None));
    let during = poll_once(&mut admitting).await;
    drop(switching);
    admitting.await.unwrap();
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    let (after, late) = browsers.admit(PROJECT_ID, None).await.unwrap();

    assert!(during.is_none(), "{ADMITTED_MID_SWITCH}");
    assert_eq!(before.profile().name, profile::auto_name(PROJECT_ID));
    assert!(early.retired.is_cancelled(), "{VIEWER_OUTLIVED}");
    assert_eq!(after.profile().name, WORK_PROFILE);
    assert!(!late.retired.is_cancelled());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_switch_stops_the_old_browser_unless_another_projects_viewer_holds_it() {
    let Some(found) = found_browser() else {
        return;
    };
    let state = TempDir::new().unwrap();
    let browsers = Browsers::new(&StateDir::from_path(state.path().to_owned())).configured(
        Some(found.path),
        state.path().to_owned(),
        ALLOW_UNSANDBOXED,
    );
    browsers.create_profile(WORK_PROFILE, GENERAL).unwrap();
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    let work = browsers.supervisor(PROJECT_ID).await.unwrap();
    work.browser().await.unwrap();
    let leaving = work.hold(PROJECT_ID);
    let other = work.hold(OTHER_PROJECT_ID);

    browsers.assign(PROJECT_ID, None).await.unwrap();
    let kept = work.current().is_some();
    drop(other);
    browsers
        .assign(PROJECT_ID, Some(WORK_PROFILE))
        .await
        .unwrap();
    browsers.assign(PROJECT_ID, None).await.unwrap();

    assert!(kept, "{STOPPED_UNDER_A_VIEWER}");
    assert!(work.current().is_none());
    drop(leaving);
    browsers.stop_all().await;
}

#[test]
fn a_viewer_lists_a_tab_its_project_opens_in_another_profile_as_it_opens() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    fixture.create_profile(WORK_PROFILE);
    let ticket = fixture.viewer_ticket(ViewerKind::Screencast);
    let origin = fixture.server.origin();
    let mut socket = fixture.server.block_on(async {
        let (mut socket, _) =
            connect_async(fixture.viewer_request(&ticket, &origin, ViewerKind::Screencast))
                .await
                .unwrap();
        until(&mut socket, |message| {
            matches!(message, ServerMessage::Tabs { .. })
        })
        .await;
        socket
    });

    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(AgentRequest::Open {
        url: PAGE.to_owned(),
        profile: Some(WORK_PROFILE.to_owned()),
        incognito: false,
        name: None,
        wait_for: None,
    })) else {
        panic!("the agent could not open a page in a named profile");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();

    fixture.server.block_on(until(&mut socket, |message| {
        matches!(message, ServerMessage::Tabs { tabs, .. } if tabs.iter().any(|summary| summary.id == tab))
    }));
}

#[test]
fn an_assignment_must_name_its_profile() {
    let fixture = Fixture::without_browser();
    fixture.create_profile(WORK_PROFILE);
    fixture.assign_profile(&fixture.id, Some(WORK_PROFILE));

    let unnamed = fixture.device(
        Method::PUT,
        &self_path(&PROJECT_PROFILE_PATH.replace(super::PROJECT_PARAMETER, &fixture.id)),
        Some(json!({})),
    );
    let status: BrowserStatus = serde_json::from_str(
        &fixture
            .device(Method::GET, &fixture.path("status"), None)
            .body,
    )
    .unwrap();

    assert_eq!(
        unnamed.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        unnamed.body
    );
    assert_eq!(status.profile.as_deref(), Some(WORK_PROFILE));
}

#[test_case(Method::GET, RUNNING_PATH ; "list_running_browsers")]
#[test_case(Method::DELETE, RUNNING_ONE_PATH ; "stop_a_browser")]
#[test_case(Method::GET, PROFILES_PATH ; "list_profiles")]
#[test_case(Method::POST, PROFILES_PATH ; "create_a_profile")]
#[test_case(Method::DELETE, PROFILE_PATH ; "delete_a_profile")]
#[test_case(Method::PUT, PROJECT_PROFILE_PATH ; "assign_a_profile")]
#[test_case(Method::PUT, PROFILE_FILTERS_PATH ; "set_a_profiles_filter_lists")]
#[test_case(Method::PUT, PROFILE_EXTENSIONS_PATH ; "set_a_profiles_extensions")]
#[test_case(Method::GET, DOWNLOAD_PATH ; "fetch_a_download")]
#[test_case(Method::POST, DOWNLOAD_TICKET_PATH ; "ticket_a_download")]
#[test_case(Method::GET, CAPTURES_PATH ; "list_captures")]
#[test_case(Method::POST, CAPTURE_TICKET_PATH ; "ticket_a_capture")]
fn the_profile_download_and_capture_routes_need_a_credential(method: Method, route: &str) {
    let fixture = Fixture::without_browser();
    let path = route
        .replace(PROFILE_NAME_FIELD, WORK_PROFILE)
        .replace(super::PROJECT_PARAMETER, &fixture.id)
        .replace(GUID_FIELD, BOGUS_TICKET)
        .replace(CAPTURE_FIELD, MISSING_CAPTURE);

    let reply = fixture.server.send(method, &self_path(&path), |request| {
        request.json(&json!({ "name": WORK_PROFILE, "profile": WORK_PROFILE }))
    });

    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert!(fixture.profiles().is_empty());
}

#[test]
fn a_download_the_project_never_finished_gets_no_ticket() {
    let fixture = Fixture::without_browser();
    let path = DOWNLOAD_TICKET_PATH
        .replace(super::PROJECT_PARAMETER, &fixture.id)
        .replace(GUID_FIELD, BOGUS_TICKET);

    let reply = fixture.device(Method::POST, &self_path(&path), None);

    assert_eq!(
        (reply.status, error_of(&reply).as_str()),
        (StatusCode::NOT_FOUND, NO_SUCH_DOWNLOAD)
    );
}

#[test]
fn a_capture_the_project_never_made_gets_no_ticket() {
    let fixture = Fixture::without_browser();
    let path = CAPTURE_TICKET_PATH
        .replace(super::PROJECT_PARAMETER, &fixture.id)
        .replace(CAPTURE_FIELD, MISSING_CAPTURE);

    let reply = fixture.device(Method::POST, &self_path(&path), None);

    assert_eq!(
        (reply.status, error_of(&reply).as_str()),
        (StatusCode::NOT_FOUND, NO_SUCH_CAPTURE)
    );
}

#[test]
fn a_capture_link_needs_its_ticket() {
    let fixture = Fixture::without_browser();
    let path = fixture.frame_path(&format!("captures/{MISSING_CAPTURE}?ticket={BOGUS_TICKET}"));

    let reply = fixture.server.send(Method::GET, &path, |request| request);

    assert_eq!(
        (reply.status, error_of(&reply).as_str()),
        (StatusCode::UNAUTHORIZED, NO_TICKET)
    );
}

#[test]
fn a_download_link_needs_its_ticket() {
    let fixture = Fixture::without_browser();
    let path = fixture.frame_path(&format!("downloads/{BOGUS_TICKET}?ticket={BOGUS_TICKET}"));

    let reply = fixture.server.send(Method::GET, &path, |request| request);

    assert_eq!(
        (reply.status, error_of(&reply).as_str()),
        (StatusCode::UNAUTHORIZED, NO_TICKET)
    );
}

#[test]
fn the_agent_and_a_viewer_share_a_real_browser() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };

    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(open(PAGE.to_owned()))) else {
        panic!("the agent could not open a page");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let ticket = fixture.viewer_ticket(ViewerKind::Screencast);

    fixture.server.block_on(async {
        let (mut socket, _) = connect_async(fixture.viewer_request(&ticket, &fixture.server.origin(), ViewerKind::Screencast))
            .await
            .unwrap();
        let hello = until(&mut socket, |message| matches!(message, ServerMessage::Hello { .. })).await;
        let listed = until(&mut socket, |message| {
            matches!(message, ServerMessage::Tabs { tabs, .. } if tabs.iter().any(|summary| summary.id == tab && summary.title == PAGE_TITLE))
        })
        .await;
        let reused = refused(fixture.viewer_request(&ticket, &fixture.server.origin(), ViewerKind::Screencast)).await;

        assert!(matches!(hello, ServerMessage::Hello { kind: ViewerKind::Screencast, protocol: STREAM_PROTOCOL_VERSION, .. }), "{hello:?}");
        let ServerMessage::Tabs { tabs, .. } = listed else { unreachable!() };
        assert_eq!(tabs.iter().find(|summary| summary.id == tab).map(|summary| summary.owner), Some(Owner::Agent));
        assert_eq!(reused, StatusCode::UNAUTHORIZED);
    });
    let status: BrowserStatus = serde_json::from_str(
        &fixture
            .device(Method::GET, &fixture.path("status"), None)
            .body,
    )
    .unwrap();
    assert!(status.running && status.tabs.iter().any(|summary| summary.id == tab));
}

#[test]
fn only_the_project_lists_its_captures_and_fetches_one_by_ticket() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let tab = agent_tab(&fixture);
    let AgentReply::Ok(written) =
        fixture.agent(&fixture.call(agent_request(json!({ "action": "har", "tab": tab }))))
    else {
        panic!("the agent could not write a HAR file");
    };
    let capture = written["capture"].as_str().unwrap().to_owned();
    let (_other_root, other) = fixture.another_project();
    let in_project = |project: &str, route: &str| {
        self_path(
            &route
                .replace(super::PROJECT_PARAMETER, project)
                .replace(CAPTURE_FIELD, &capture),
        )
    };

    let listed = fixture.device(Method::GET, &in_project(&fixture.id, CAPTURES_PATH), None);
    let elsewhere = fixture.device(Method::GET, &in_project(&other, CAPTURES_PATH), None);
    let refused = fixture.device(Method::POST, &in_project(&other, CAPTURE_TICKET_PATH), None);
    let ticket = fixture.device(
        Method::POST,
        &in_project(&fixture.id, CAPTURE_TICKET_PATH),
        None,
    );
    let link = body(&ticket)["url"].as_str().unwrap().to_owned();
    let fetched = fixture.server.send(Method::GET, &link, |request| request);

    let listed: Vec<CaptureInfo> = serde_json::from_str(&listed.body).unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|info| (info.capture.as_str(), info.kind, &info.state))
            .collect::<Vec<_>>(),
        [(capture.as_str(), CaptureKind::Har, &CaptureState::Ready)]
    );
    assert!(
        listed[0]
            .summary
            .as_ref()
            .is_some_and(|summary| summary[HAR_ENTRIES].is_u64())
    );
    assert_eq!(body(&elsewhere), json!([]));
    assert_eq!(
        (refused.status, error_of(&refused).as_str()),
        (StatusCode::NOT_FOUND, NO_SUCH_CAPTURE)
    );
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.body);
    assert!(serde_json::from_str::<Value>(&fetched.body).unwrap()[HAR_LOG][HAR_ENTRIES].is_array());
    assert!(
        fetched.headers[CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains(&format!("{capture}.har"))
    );
    assert!(!fetched.headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
}

#[test]
fn a_viewer_clears_the_agents_emulation_and_routes_and_leaves_it_the_tab() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let tab = agent_tab(&fixture);
    for request in [
        json!({ "action": "emulate", "tab": tab, "cpu": THROTTLED_CPU }),
        json!({ "action": "route", "tab": tab, "url": ROUTED_PATTERN, "block": true }),
    ] {
        let reply = fixture.agent(&fixture.call(agent_request(request)));
        assert!(matches!(reply, AgentReply::Ok(_)), "{reply:?}");
    }
    let ticket = fixture.viewer_ticket(ViewerKind::Screencast);
    let origin = fixture.server.origin();

    let cleared = fixture.server.block_on(async {
        let (mut socket, _) = connect_async(fixture.viewer_request(&ticket, &origin, ViewerKind::Screencast))
            .await
            .unwrap();
        let send = |message: ClientMessage| Message::Text(serde_json::to_string(&message).unwrap().into());
        let shown = |message: &ServerMessage, test: &dyn Fn(&TabSummary) -> bool| {
            matches!(message, ServerMessage::Tabs { tabs, .. } if tabs.iter().any(|summary| summary.id == tab && test(summary)))
        };
        until(&mut socket, |message| {
            shown(message, &|summary| summary.emulating.is_some() && !summary.routes.is_empty())
        })
        .await;
        socket.send(send(ClientMessage::ClearEmulation { id: tab.clone() })).await.unwrap();
        socket.send(send(ClientMessage::ClearRoutes { id: tab.clone() })).await.unwrap();
        let ServerMessage::Tabs { tabs, .. } = until(&mut socket, |message| {
            shown(message, &|summary| summary.emulating.is_none() && summary.routes.is_empty())
        })
        .await
        else {
            unreachable!()
        };
        tabs.into_iter().find(|summary| summary.id == tab).unwrap()
    });

    assert_eq!(cleared.owner, Owner::Agent);
}

/// Chromium's own trace viewer opens a trace from the link a capture ticket makes, from the
/// project's DevTools files, as the Browser panel's Open in DevTools does.
#[test]
fn devtools_loads_a_trace_capture_from_its_link() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let tab = agent_tab(&fixture);
    let run = |request: Value| match fixture.agent(&fixture.call(agent_request(request))) {
        AgentReply::Ok(value) => value,
        other => panic!("{other:?}"),
    };
    let status: BrowserStatus = serde_json::from_str(
        &fixture
            .device(Method::GET, &fixture.path("status"), None)
            .body,
    )
    .unwrap();
    if !status.devtools {
        eprintln!("skipped: {NO_FRONTEND}");
        return;
    }
    let started = run(json!({ "action": "capture_start", "tab": tab, "kind": "trace" }));
    let capture = started["capture"].as_str().unwrap().to_owned();
    run(json!({ "action": "evaluate", "tab": tab, "expression": BUSY_SCRIPT }));
    run(json!({ "action": "capture_stop", "capture": capture }));
    eventually_true(|| {
        run(json!({ "action": "capture_status", "capture": capture }))["state"] == READY
    });
    let ticket = fixture.device(
        Method::POST,
        &fixture.path(&format!("captures/{capture}/ticket")),
        None,
    );
    let link = body(&ticket)["url"].as_str().unwrap().to_owned();
    let viewer = format!(
        "{}{}?{TRACE_URL_PARAMETER}={}",
        fixture.server.origin().trim_end_matches('/'),
        fixture.frame_path(&format!("devtools-ui/{TRACE_APP}")),
        url::form_urlencoded::byte_serialize(link.as_bytes()).collect::<String>()
    );

    let opened = run(json!({ "action": "open", "url": viewer }));
    let devtools = opened["tab"].as_str().unwrap().to_owned();

    eventually_true(|| {
        run(json!({ "action": "evaluate", "tab": devtools, "expression": TIMELINE_SHOWN }))["value"]
            == json!(true)
    });
}

/// Waits until `holds`, at most [`SOCKET_DEADLINE`].
fn eventually_true(mut holds: impl FnMut() -> bool) {
    let deadline = Instant::now() + SOCKET_DEADLINE;
    while !holds() {
        assert!(Instant::now() < deadline, "{NEVER_HELD}");
        thread::sleep(POLL);
    }
}

/// A tab the agent opened on [`PAGE`].
fn agent_tab(fixture: &Fixture) -> String {
    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(open(PAGE.to_owned()))) else {
        panic!("the agent could not open a page");
    };
    opened["tab"].as_str().unwrap().to_owned()
}

fn agent_request(request: Value) -> AgentRequest {
    serde_json::from_value(request).unwrap()
}

#[test]
fn devtools_files_allow_any_origin_and_tickets_do_not() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(open(PAGE.to_owned()))) else {
        panic!("the agent could not open a page");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();

    let devtools_ticket = fixture.device(
        Method::POST,
        &fixture.path("devtools-ticket"),
        Some(json!(DevtoolsTicketRequest { tab })),
    );
    if devtools_ticket.status == StatusCode::CONFLICT && error_of(&devtools_ticket) == NO_FRONTEND {
        eprintln!("skipped: {NO_FRONTEND}");
        return;
    }
    let viewer_ticket = fixture.device(
        Method::POST,
        &fixture.viewer_path(ViewerKind::Screencast, "ticket"),
        None,
    );
    let reply: DevtoolsTicketReply = serde_json::from_str(&devtools_ticket.body).unwrap();
    let asset = fixture
        .server
        .send_without_origin(Method::GET, &reply.frontend, |request| {
            request.header(ORIGIN, NULL_ORIGIN)
        });

    assert_eq!(asset.status, StatusCode::OK, "{}", asset.body);
    assert_eq!(asset.headers[ACCESS_CONTROL_ALLOW_ORIGIN], ANY_ORIGIN);
    assert_eq!(asset.headers[CONTENT_SECURITY_POLICY], DEVTOOLS_CSP);
    for ticket in [devtools_ticket, viewer_ticket] {
        assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
        assert!(!ticket.headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
    }
}

/// A site with [`IMAGE_PAGE`] and its image, [`DOT_SVG`]. A `data:` page may not load from
/// loopback, so the page comes from the site too.
fn serve_site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut request = String::new();
                BufReader::new(&stream)
                    .read_line(&mut request)
                    .unwrap_or_default();
                let (content_type, body) = match request.contains(DOT) {
                    true => (SVG, DOT_SVG),
                    false => (HTML, IMAGE_PAGE),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    site
}

#[test]
fn the_dom_frame_and_resources_open_only_for_a_live_viewer() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(open(serve_site()))) else {
        panic!("the agent could not open a page");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let ticket = fixture.viewer_ticket(ViewerKind::Dom);
    let origin = fixture.server.origin();
    let (socket, capability, events) = fixture.server.block_on(async {
        let (mut socket, _) = connect_async(fixture.viewer_request(&ticket, &origin, ViewerKind::Dom))
            .await
            .unwrap();
        let attach = serde_json::to_string(&ClientMessage::Attach { id: Some(tab) }).unwrap();
        socket.send(Message::Text(attach.into())).await.unwrap();
        let ServerMessage::DomSession { capability } =
            until(&mut socket, |message| matches!(message, ServerMessage::DomSession { .. })).await
        else {
            unreachable!()
        };
        let ServerMessage::DomBatch { events, .. } = until(&mut socket, |message| {
            matches!(message, ServerMessage::DomBatch { events, .. } if events.iter().any(|event| event["type"] == FULL_SNAPSHOT))
        })
        .await
        else {
            unreachable!()
        };
        (socket, capability, events)
    });
    let served = fixture.frame_path(&format!("dom/res/{capability}/"));
    let copy = serde_json::to_string(&events).unwrap();
    let at = copy.find(&served).expect(NOT_PROXIED) + served.len();
    let number: String = copy[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let live = format!("{served}{number}");
    let frame_ticket = |capability: &str| {
        fixture.device(
            Method::POST,
            &fixture.path("dom/frame-ticket"),
            Some(json!(DomFrameTicketRequest {
                capability: capability.to_owned()
            })),
        )
    };
    let from_frame = |path: &str| {
        fixture
            .server
            .send_without_origin(Method::GET, path, |request| {
                request.header(ORIGIN, NULL_ORIGIN)
            })
    };

    let minted = frame_ticket(&capability);
    assert_eq!(minted.status, StatusCode::OK, "{}", minted.body);
    let url = serde_json::from_str::<DomFrameTicketReply>(&minted.body)
        .unwrap()
        .url;
    let frame = from_frame(&url);
    let reused = from_frame(&url);
    let resource = from_frame(&live);

    let (_, rest) = frame.body.split_once(NONCE_ATTRIBUTE).unwrap();
    let nonce = rest.split_once('"').unwrap().0;
    let host = origin.trim_start_matches("http://").trim_end_matches('/');
    assert_eq!(frame.status, StatusCode::OK, "{}", frame.body);
    assert_eq!(
        frame.headers[CONTENT_SECURITY_POLICY],
        frame_policy(
            host,
            &resources(SELF_FRAME_PREFIX, &fixture.id),
            &capability,
            nonce
        )
        .as_str()
    );
    assert!(frame.body.contains(REPLAYER_SCRIPT), "{}", frame.body);
    assert_eq!(reused.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        (resource.status, resource.body.as_str()),
        (StatusCode::OK, DOT_SVG)
    );
    for (name, value) in [
        (CONTENT_TYPE, SVG),
        (CONTENT_SECURITY_POLICY, RESOURCE_CSP),
        (ACCESS_CONTROL_ALLOW_ORIGIN, ANY_ORIGIN),
        (CROSS_ORIGIN_RESOURCE_POLICY, CROSS_ORIGIN),
    ] {
        assert_eq!(resource.headers[&name], value, "{name}");
    }
    for path in [
        format!("{served}{OUT_OF_RANGE}"),
        fixture.frame_path(&format!("dom/res/{UNKNOWN_CAPABILITY}/{number}")),
    ] {
        assert_eq!(from_frame(&path).status, StatusCode::NOT_FOUND, "{path}");
    }
    assert_eq!(
        frame_ticket(UNKNOWN_CAPABILITY).status,
        StatusCode::NOT_FOUND
    );

    drop(socket);
    let deadline = Instant::now() + SOCKET_DEADLINE;
    while from_frame(&live).status != StatusCode::NOT_FOUND {
        assert!(Instant::now() < deadline, "{CAPABILITY_OUTLIVED}");
        thread::sleep(POLL);
    }
    assert_eq!(frame_ticket(&capability).status, StatusCode::NOT_FOUND);
}

/// The id rrweb gave the first element named `tag` with `id`, in a serialized node tree.
fn node_id(node: &Value, tag: &str, id: &str) -> Option<u64> {
    if node["tagName"] == tag && node["attributes"]["id"] == id {
        return node["id"].as_u64();
    }
    node["childNodes"]
        .as_array()?
        .iter()
        .find_map(|child| node_id(child, tag, id))
}

#[test]
fn a_dom_viewer_grabs_an_element_of_a_tab_the_agent_drives() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(open(GRAB_PAGE.to_owned()))) else {
        panic!("the agent could not open a page");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let ticket = fixture.viewer_ticket(ViewerKind::Dom);
    let origin = fixture.server.origin();

    let (picked, changed) = fixture.server.block_on(async {
        let (mut socket, _) = connect_async(fixture.viewer_request(&ticket, &origin, ViewerKind::Dom))
            .await
            .unwrap();
        let send = |message: ClientMessage| Message::Text(serde_json::to_string(&message).unwrap().into());
        socket.send(send(ClientMessage::Attach { id: Some(tab.clone()) })).await.unwrap();
        let ServerMessage::DomBatch { doc, generation, events } = until(&mut socket, |message| {
            matches!(message, ServerMessage::DomBatch { events, .. } if events.iter().any(|event| event["type"] == FULL_SNAPSHOT))
        })
        .await
        else {
            unreachable!()
        };
        let snapshot = events.iter().find(|event| event["type"] == FULL_SNAPSHOT).unwrap();
        let node = node_id(&snapshot["data"]["node"], GRAB_TAG, GRAB_ID).unwrap() as u32;
        let target = DomTarget { doc, generation, node, fx: 0.5, fy: 0.5 };
        let mut grab = async |target: DomTarget| {
            socket.send(send(ClientMessage::DomGrab { target })).await.unwrap();
            until(&mut socket, |message| matches!(message, ServerMessage::Grab { .. })).await
        };
        let picked = grab(target.clone()).await;
        let changed = grab(DomTarget { generation: target.generation + 1, ..target }).await;
        (picked, changed)
    });

    let ServerMessage::Grab {
        payload: Some(payload),
        error: None,
    } = picked
    else {
        panic!("{picked:?}");
    };
    assert_eq!(
        (payload["tag"].as_str(), payload["selector"].as_str()),
        (Some(GRAB_TAG), Some(GRAB_SELECTOR))
    );
    assert_eq!(
        changed,
        ServerMessage::Grab {
            payload: None,
            error: Some(GRAB_CHANGED.to_owned())
        }
    );
    let status: BrowserStatus = serde_json::from_str(
        &fixture
            .device(Method::GET, &fixture.path("status"), None)
            .body,
    )
    .unwrap();
    assert_eq!(
        status
            .tabs
            .iter()
            .find(|summary| summary.id == tab)
            .map(|summary| summary.owner),
        Some(Owner::Agent)
    );
}

/// The width and height a PNG's header gives.
fn png_size(shot: &Shot) -> (u32, u32) {
    let png = STANDARD.decode(&shot.data).unwrap();
    let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    (side(PNG_SIZE_OFFSET), side(PNG_SIZE_OFFSET + 4))
}

/// Screenshots of each area of `pages`, in order, through one screencast viewer.
fn screenshots(fixture: &Fixture, pages: &[(&str, ShotArea)]) -> Vec<ServerMessage> {
    let ticket = fixture.viewer_ticket(ViewerKind::Screencast);
    let origin = fixture.server.origin();
    let opened: Vec<(String, ShotArea)> = pages
        .iter()
        .map(|(url, area)| {
            let AgentReply::Ok(opened) = fixture.agent(&fixture.call(open((*url).to_owned())))
            else {
                panic!("the agent could not open a page");
            };
            (opened["tab"].as_str().unwrap().to_owned(), area.clone())
        })
        .collect();
    fixture.server.block_on(async {
        let (mut socket, _) =
            connect_async(fixture.viewer_request(&ticket, &origin, ViewerKind::Screencast))
                .await
                .unwrap();
        let send =
            |message: ClientMessage| Message::Text(serde_json::to_string(&message).unwrap().into());
        let mut shots = Vec::new();
        for (tab, area) in opened {
            socket
                .send(send(ClientMessage::Attach { id: Some(tab) }))
                .await
                .unwrap();
            socket
                .send(send(ClientMessage::Resize {
                    width: SHOT_WIDTH,
                    height: SHOT_HEIGHT,
                    dpr: SHOT_DPR,
                    mobile: false,
                }))
                .await
                .unwrap();
            socket
                .send(send(ClientMessage::Screenshot { area }))
                .await
                .unwrap();
            shots.push(
                until(&mut socket, |message| {
                    matches!(message, ServerMessage::Screenshot { .. })
                })
                .await,
            );
        }
        shots
    })
}

#[test]
fn a_screenshot_of_an_agent_tab_carries_the_elements_it_shows() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let [x, y, width, height] = CARD_REGION;
    let card = ShotArea::Region {
        x,
        y,
        width,
        height,
    };
    let shots = screenshots(
        &fixture,
        &[
            (SHOT_PAGE, ShotArea::Visible),
            (SHOT_PAGE, card),
            (SHOT_PAGE, ShotArea::Full),
            (HOSTILE_SHOT_PAGE, ShotArea::Visible),
        ],
    );

    let taken: Vec<(Shot, Option<Value>)> = shots
        .into_iter()
        .map(|message| match message {
            ServerMessage::Screenshot {
                shot: Some(shot),
                context,
                error: None,
                ..
            } => (shot, context),
            other => panic!("{other:?}"),
        })
        .collect();
    let [
        (visible, _),
        (region, elements),
        (full, _),
        (hostile, hostile_elements),
    ] = taken.as_slice()
    else {
        unreachable!()
    };
    let dense = |side: f64| (side * SHOT_DPR) as u32;
    assert_eq!(
        png_size(visible),
        (dense(f64::from(SHOT_WIDTH)), dense(f64::from(SHOT_HEIGHT)))
    );
    assert_eq!(png_size(region), (dense(width), dense(height)));
    assert_eq!(png_size(full), (SHOT_WIDTH, SHOT_PAGE_HEIGHT));
    assert_eq!(png_size(hostile), (hostile.width, hostile.height));
    let elements = elements.as_ref().unwrap();
    let selectors: Vec<&str> = elements["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|element| element["selector"].as_str())
        .collect();
    assert_eq!(
        (elements["match"]["selector"].as_str(), selectors),
        (Some(CARD_SELECTOR), vec![CARD_SELECTOR, GRAB_SELECTOR])
    );
    assert_eq!(hostile_elements, &None);
    let status: BrowserStatus = serde_json::from_str(
        &fixture
            .device(Method::GET, &fixture.path("status"), None)
            .body,
    )
    .unwrap();
    assert!(
        !status
            .tabs
            .iter()
            .any(|summary| summary.owner == Owner::User)
    );
}

fn golden_extension() -> Extension {
    Extension {
        path: PathBuf::from(GOLDEN_EXTENSION),
        name: Some(MARKER_NAME.to_owned()),
        version: Some(MARKER_VERSION.to_owned()),
        error: None,
    }
}

fn tab_summary() -> TabSummary {
    TabSummary {
        id: "tab_github-pulls".to_owned(),
        url: "http://localhost:5173/".to_owned(),
        title: "Dev server".to_owned(),
        loading: false,
        favicon: Some("data:image/png;base64,iVBORw0KGgo=".to_owned()),
        owner: Owner::User,
        incognito: false,
        active: true,
        can_back: true,
        can_forward: false,
        dialog: Some(Dialog {
            id: 7,
            kind: "prompt".to_owned(),
            message: "Your name?".to_owned(),
            default_prompt: "Ada".to_owned(),
        }),
        file_chooser: Some(FileChooser {
            mode: "selectMultiple".to_owned(),
            session: String::new(),
            backend_node_id: 0,
        }),
        driving: None,
        blocked: 3,
        hold: None,
        approval: None,
        emulating: None,
        routes: Vec::new(),
    }
}

/// A tab the user took from a session, which waits for them to hand it back.
fn held_tab_summary() -> TabSummary {
    TabSummary {
        id: "8A21".to_owned(),
        active: false,
        dialog: None,
        file_chooser: None,
        hold: Some(TabHold {
            session: "7f9c2ba4-e88f-4c3b-9d1e-2a6b0f0c3d55".to_owned(),
            title: Some("Order the parts".to_owned()),
            reason: Some("log in to the shop".to_owned()),
            since: 1_764_400_000_000,
        }),
        ..tab_summary()
    }
}

/// A tab a run drives, which waits for the user.
fn driven_tab_summary() -> TabSummary {
    TabSummary {
        id: "8A20".to_owned(),
        owner: Owner::Agent,
        active: false,
        dialog: None,
        file_chooser: None,
        driving: Some(Driving {
            run: "brn_sign-up".to_owned(),
            goal: "Sign up for the newsletter".to_owned(),
            paused: true,
            waiting: Some("the page shows a human check".to_owned()),
        }),
        emulating: Some(Emulation {
            network: Some(Conditions {
                preset: Some(Preset::Slow3g),
                offline: false,
                latency_ms: 2000.0,
                download_kbps: 400.0,
                upload_kbps: 400.0,
            }),
            cpu: Some(4.0),
            cache: Cache::Disabled,
        }),
        routes: vec![RouteSummary {
            id: "rt_7".to_owned(),
            url: "*://api.example.com/*".to_owned(),
            method: Some("POST".to_owned()),
            action: RouteAction::Fulfill,
            remaining: Some(2),
        }],
        ..tab_summary()
    }
}

/// An agent tab with an op that waits for the user's approval.
fn approval_tab_summary() -> TabSummary {
    TabSummary {
        id: "8A22".to_owned(),
        owner: Owner::Agent,
        active: false,
        dialog: None,
        file_chooser: None,
        approval: Some(TabApproval {
            id: "apr_place-order-1".to_owned(),
            session: "7f9c2ba4-e88f-4c3b-9d1e-2a6b0f0c3d55".to_owned(),
            title: Some("Order the parts".to_owned()),
            reason: "places the order for 3 parts".to_owned(),
            op: ApprovalOp::Page(Op::Click),
            label: Some("Place order".to_owned()),
            role: Some("button".to_owned()),
            value: None,
            clipped: false,
            rect: Some([640, 512, 180, 40]),
            since: 1_764_400_000_000,
        }),
        ..tab_summary()
    }
}

/// An agent tab where the agent asks the user to show it one request's secrets.
fn reveal_tab_summary() -> TabSummary {
    let mut summary = approval_tab_summary();
    summary.id = "9B31".to_owned();
    summary.approval = summary.approval.map(|approval| TabApproval {
        id: "apr_check-session-cookie-2".to_owned(),
        reason: "check the session cookie the login set".to_owned(),
        op: ApprovalOp::Browser(BrowserOp::Reveal),
        label: Some("POST https://shop.example/login?next=%2Fcart".to_owned()),
        role: None,
        rect: None,
        ..approval
    });
    summary
}

fn server_messages() -> Vec<ServerMessage> {
    let tab = || "tab_github-pulls".to_owned();
    vec![
        ServerMessage::Hello {
            protocol: STREAM_PROTOCOL_VERSION,
            frame_format: FRAME_FORMAT_VERSION,
            kind: ViewerKind::Screencast,
            devtools: true,
        },
        ServerMessage::Tabs {
            tabs: vec![
                tab_summary(),
                driven_tab_summary(),
                held_tab_summary(),
                approval_tab_summary(),
                reveal_tab_summary(),
            ],
            active: Some(tab()),
        },
        ServerMessage::Viewport {
            width: 1280,
            height: 800,
            dpr: 2.0,
            mobile: false,
        },
        ServerMessage::Console {
            tab: tab(),
            entry: ConsoleEntry {
                level: "error".to_owned(),
                text: "Uncaught TypeError".to_owned(),
                url: Some("http://localhost:5173/main.js".to_owned()),
                ts: 1_730_000_000_000.0,
            },
        },
        ServerMessage::BlockedRequests {
            tab: tab(),
            requests: vec![BlockedRequest {
                url: "https://ads.example/banner.js".to_owned(),
                resource: "Script".to_owned(),
                reason: "easylist: ||ads.example^".to_owned(),
            }],
        },
        ServerMessage::Picker {
            tab: tab(),
            picker: Picker {
                selected: 1,
                rect: [10.0, 20.0, 200.0, 24.0],
                options: vec![
                    PickerOption {
                        label: "Small".to_owned(),
                        disabled: false,
                        group: None,
                    },
                    PickerOption {
                        label: "Large".to_owned(),
                        disabled: true,
                        group: Some("Sizes".to_owned()),
                    },
                ],
            },
        },
        ServerMessage::Selection {
            tab: tab(),
            text: "copied text".to_owned(),
        },
        ServerMessage::Download {
            download: Download {
                guid: "d1".to_owned(),
                url: "http://localhost:5173/report.csv".to_owned(),
                name: "report.csv".to_owned(),
                state: DownloadState::Completed,
                bytes: Some(2048),
            },
            path: Some(PathBuf::from("/srv/caudra/browser/files/work/downloads/d1")),
            project: String::new(),
        },
        ServerMessage::AgentCursor {
            tab: tab(),
            x: 120.5,
            y: 64.0,
            action: "click".to_owned(),
        },
        ServerMessage::Cursor {
            tab: tab(),
            cursor: "pointer".to_owned(),
        },
        ServerMessage::RunStep {
            tab: tab(),
            run: "brn_sign-up".to_owned(),
            op: Some("click".to_owned()),
            target: Some([12.0, 40.0, 96.0, 32.0]),
            top: vec![
                Likely {
                    label: "click \"Subscribe\"".to_owned(),
                    probability: 0.82,
                },
                Likely {
                    label: "scroll_down page".to_owned(),
                    probability: 0.08,
                },
            ],
            status: StepStatus::Acting,
        },
        ServerMessage::RunStep {
            tab: tab(),
            run: "brn_sign-up".to_owned(),
            op: None,
            target: None,
            top: Vec::new(),
            status: StepStatus::Waiting,
        },
        ServerMessage::NeedSwitch { id: Some(tab()) },
        ServerMessage::Stats {
            produced: 600,
            sent: 590,
            acked: 588,
            bytes: 12_000_000,
            rtt_ms: 4.5,
            level: 1,
            quality: 70,
            scale: 1.0,
        },
        ServerMessage::Grab {
            payload: Some(json!({"selector": "button.primary", "component": "SaveButton"})),
            error: None,
        },
        ServerMessage::Screenshot {
            tab: tab(),
            area: ShotArea::Region {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 50.0,
            },
            shot: Some(Shot {
                mime: "image/png".to_owned(),
                data: "iVBORw0KGgo=".to_owned(),
                width: 200,
                height: 100,
                scale: 2.0,
                clip: [10.0, 340.0, 100.0, 50.0],
            }),
            context: Some(
                json!({"url": "http://localhost:5173/", "elements": [{"tag": "button", "selector": "#save"}]}),
            ),
            error: None,
        },
        ServerMessage::Screenshot {
            tab: tab(),
            area: ShotArea::Full,
            shot: None,
            context: None,
            error: Some(NAVIGATED.to_owned()),
        },
        ServerMessage::Restarted {
            reason: "Chromium exited".to_owned(),
        },
        ServerMessage::Pong { t: 12.5 },
        ServerMessage::Error {
            message: "no tab tab_github-pulls".to_owned(),
        },
        ServerMessage::Hello {
            protocol: STREAM_PROTOCOL_VERSION,
            frame_format: FRAME_FORMAT_VERSION,
            kind: ViewerKind::Dom,
            devtools: false,
        },
        ServerMessage::DomSession {
            capability: CAPABILITY.to_owned(),
        },
        ServerMessage::DomBatch {
            doc: DOC.to_owned(),
            generation: 2,
            events: vec![
                json!({"type": 4, "data": {"href": "http://localhost:5173/", "width": 1280, "height": 800}, "timestamp": 1_730_000_000_000_u64}),
                json!({"type": 2, "data": {"node": {"type": 0, "childNodes": [], "id": 1}, "initialOffset": {"left": 0, "top": 0}}, "timestamp": 1_730_000_000_001_u64}),
            ],
        },
        ServerMessage::DomInputResult {
            seq: 7,
            error: None,
        },
        ServerMessage::DomInputResult {
            seq: 8,
            error: Some(DomInputError::Stale),
        },
        ServerMessage::DomFallback {
            reason: DomFallbackReason::NoSnapshot,
        },
    ]
}

fn dom_target(node: u32) -> DomTarget {
    DomTarget {
        doc: DOC.to_owned(),
        generation: 2,
        node,
        fx: 0.25,
        fy: 0.75,
    }
}

fn dom_inputs() -> Vec<DomInputKind> {
    vec![
        DomInputKind::Mouse {
            target: dom_target(7),
            event: MouseEvent::Pressed,
            button: MouseButton::Left,
            buttons: 1,
            click_count: 1,
            modifiers: 0,
        },
        DomInputKind::Wheel {
            target: dom_target(7),
            dx: 0.0,
            dy: 120.0,
            modifiers: 0,
        },
        DomInputKind::Scroll {
            target: dom_target(1),
            left: 0.0,
            top: 320.0,
        },
        DomInputKind::Value {
            target: dom_target(9),
            value: "2026-10-31".to_owned(),
        },
        DomInputKind::Focus {
            target: dom_target(9),
        },
        DomInputKind::Select {
            target: dom_target(9),
            start: 0,
            end: 4,
            direction: Some("forward".to_owned()),
        },
        DomInputKind::Key(key_input()),
        DomInputKind::Text {
            text: "日本".to_owned(),
        },
        DomInputKind::Ime {
            text: "にほ".to_owned(),
            sel_start: 2,
            sel_end: 2,
        },
        DomInputKind::Drag {
            target: dom_target(7),
            to: dom_target(8),
        },
        DomInputKind::Touch {
            event: TouchEvent::TouchStart,
            points: vec![DomTouchPoint {
                target: dom_target(7),
                id: 0,
            }],
        },
    ]
}

fn key_input() -> KeyInput {
    KeyInput {
        event: KeyEvent::KeyDown,
        key: "a".to_owned(),
        code: "KeyA".to_owned(),
        key_code: 65,
        text: "a".to_owned(),
        modifiers: 2,
        location: 0,
        repeat: false,
        commands: vec!["selectAll".to_owned()],
    }
}

fn client_messages() -> Vec<ClientMessage> {
    let tab = || "tab_github-pulls".to_owned();
    vec![
        ClientMessage::Ack { seq: 42 },
        ClientMessage::Attach { id: Some(tab()) },
        ClientMessage::Resize {
            width: 1280,
            height: 800,
            dpr: 2.0,
            mobile: false,
        },
        ClientMessage::Mouse {
            event: MouseEvent::Pressed,
            x: 10.0,
            y: 20.0,
            button: MouseButton::Left,
            buttons: 1,
            click_count: 1,
            modifiers: 0,
        },
        ClientMessage::Wheel {
            x: 10.0,
            y: 20.0,
            dx: 0.0,
            dy: 120.0,
            modifiers: 0,
        },
        ClientMessage::Key(key_input()),
        ClientMessage::Touch {
            event: TouchEvent::TouchStart,
            points: vec![TouchPoint {
                x: 5.0,
                y: 6.0,
                id: 0,
            }],
        },
        ClientMessage::Ime {
            text: "にほ".to_owned(),
            sel_start: 2,
            sel_end: 2,
        },
        ClientMessage::InsertText {
            text: "日本".to_owned(),
        },
        ClientMessage::Paste {
            text: "pasted".to_owned(),
        },
        ClientMessage::Navigate {
            url: "http://localhost:5173/".to_owned(),
        },
        ClientMessage::Back,
        ClientMessage::Forward,
        ClientMessage::Reload,
        ClientMessage::Stop,
        ClientMessage::NewTab {
            url: None,
            incognito: true,
        },
        ClientMessage::CloseTab { id: tab() },
        ClientMessage::ClearEmulation { id: tab() },
        ClientMessage::ClearRoutes { id: tab() },
        ClientMessage::SwitchTab { id: tab() },
        ClientMessage::Grab { on: true },
        ClientMessage::Screenshot {
            area: ShotArea::Visible,
        },
        ClientMessage::Screenshot {
            area: ShotArea::Region {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 50.0,
            },
        },
        ClientMessage::Pick { index: 1 },
        ClientMessage::Dialog {
            id: 7,
            accept: true,
            text: "Ada".to_owned(),
        },
        ClientMessage::Files {
            files: vec![UploadFile {
                name: "notes.txt".to_owned(),
                data: "aGVsbG8=".to_owned(),
            }],
        },
        ClientMessage::TakeControl,
        ClientMessage::BlockedRequests,
        ClientMessage::HandBack {
            note: Some("logged in, the cart is ready".to_owned()),
        },
        ClientMessage::HandBack { note: None },
        ClientMessage::StopWaiting,
        ClientMessage::Approve {
            approval: "apr_place-order-1".to_owned(),
        },
        ClientMessage::Reject {
            approval: "apr_place-order-1".to_owned(),
            note: Some("use the cheaper shipping".to_owned()),
        },
        ClientMessage::Reject {
            approval: "apr_place-order-1".to_owned(),
            note: None,
        },
        ClientMessage::TakeOverApproval {
            approval: "apr_place-order-1".to_owned(),
        },
        ClientMessage::Steer {
            text: "use the work address".to_owned(),
        },
        ClientMessage::Pause,
        ClientMessage::Resume,
        ClientMessage::Step,
        ClientMessage::Ping { t: 12.5 },
    ]
    .into_iter()
    .chain(
        (0..)
            .zip(dom_inputs())
            .map(|(seq, input)| ClientMessage::DomInput { seq, input }),
    )
    .chain([
        ClientMessage::DomRegions {
            nodes: vec![12, 14],
        },
        ClientMessage::DomSnapshot,
        ClientMessage::DomGrab {
            target: dom_target(14),
        },
    ])
    .collect()
}

/// A project's captures as the Browser panel lists them: one of each kind and state.
fn golden_captures() -> Vec<CaptureInfo> {
    let capture =
        |id: &str, kind: CaptureKind, state: CaptureState, summary: Option<Value>| CaptureInfo {
            capture: format!("{CAPTURE_PREFIX}{id}"),
            kind,
            tab: "tab_github-pulls".to_owned(),
            session: Some(SESSION.to_owned()),
            bytes: u64::from(summary.is_some()) * 48_213,
            created: 1_795_188_198_000,
            state,
            summary,
        };
    let failed = CaptureState::Failed {
        reason: "the capture outgrew the space the browser keeps for captures".to_owned(),
    };
    let cancelled = CaptureState::Cancelled {
        reason: TAKEN_OVER.to_owned(),
    };
    vec![
        capture(
            "000000000001",
            CaptureKind::Har,
            CaptureState::Ready,
            Some(json!({ "entries": 42, "bodies": 0 })),
        ),
        capture(
            "000000000002",
            CaptureKind::Body,
            CaptureState::Ready,
            Some(json!({ "request": 7, "mime": "application/json", "bytes": 48_213 })),
        ),
        capture(
            "000000000003",
            CaptureKind::Cpu,
            CaptureState::Ready,
            Some(
                json!({ "duration_ms": 1_520.5, "samples": 1_200, "self": [{ "function": "render", "file": "src/app.ts", "line": 12, "column": 4, "self_ms": 320.1, "total_ms": 410.2, "mapped": true }], "untrusted": true }),
            ),
        ),
        capture(
            "000000000004",
            CaptureKind::Trace,
            CaptureState::Ready,
            Some(
                json!({ "duration_ms": 3_100.0, "long_tasks": { "count": 3, "total_ms": 410.0, "top": [] }, "vitals": { "fcp_ms": 820.0, "lcp": { "ms": 1_240.5, "size": 90_000, "type": "image", "node_id": 12, "element": "IMG" }, "cls": { "score": 0.012, "total": 0.02, "shifts": 2, "top": [] } }, "untrusted": true }),
            ),
        ),
        capture(
            "000000000005",
            CaptureKind::HeapSnapshot,
            CaptureState::Ready,
            Some(
                json!({ "nodes": 120_000, "self_bytes": 9_800_000, "by_count": [], "untrusted": true }),
            ),
        ),
        capture(
            "000000000006",
            CaptureKind::HeapSampling,
            CaptureState::Ready,
            Some(json!({ "total_bytes": 2_400_000, "samples": 310, "untrusted": true })),
        ),
        capture(
            "000000000007",
            CaptureKind::Coverage,
            CaptureState::Ready,
            Some(
                json!({ "js": { "files": 4, "bytes": 200_000, "used_bytes": 80_000, "unused_bytes": 120_000, "used_pct": 40.0 }, "css": { "files": 1, "bytes": 10_000, "used_bytes": 2_500, "unused_bytes": 7_500, "used_pct": 25.0 }, "untrusted": true }),
            ),
        ),
        capture(
            "000000000008",
            CaptureKind::Cpu,
            CaptureState::Recording,
            None,
        ),
        capture(
            "000000000009",
            CaptureKind::Trace,
            CaptureState::Finishing,
            None,
        ),
        capture("00000000000a", CaptureKind::HeapSnapshot, failed, None),
        capture("00000000000b", CaptureKind::Har, cancelled, None),
    ]
}

/// Every message and reply the Browser panel reads or sends, as the server writes them. The web
/// UI's schemas parse the same file, so either side changing shape fails a test.
#[test]
fn golden_wire_fixtures_match() {
    let header = FrameHeader {
        seq: 42,
        ts: 1_730_000_000.25,
        width: 1280,
        height: 800,
        level: 1,
        offset_top: 0.0,
        scroll_x: 0.0,
        scroll_y: 320.0,
        still: false,
    };
    let region = RegionHeader {
        node: 12,
        doc: DOC.to_owned(),
        generation: 2,
        width: 300,
        height: 150,
        part: [0.0, 0.0, 1.0, 0.5],
    };
    let found = Found {
        path: PathBuf::from("/opt/chrome/chrome"),
        source: Source::Config,
        flavor: Flavor::Full,
    };
    let cookie_reports = [
        CookieFormat::Chrome,
        CookieFormat::Netscape,
        CookieFormat::Json,
    ]
    .map(|format| CookieReport {
        format,
        domains: vec![
            DomainCookies {
                domain: COOKIE_DOMAIN.to_owned(),
                cookies: 12,
                expired: 2,
                undecryptable: 3,
                unsupported: 1,
                refused: 1,
            },
            DomainCookies {
                domain: OTHER_COOKIE_DOMAIN.to_owned(),
                ..DomainCookies::default()
            },
        ],
        notes: vec!["Skipped 3 encrypted cookies: the Secret Service gave no key".to_owned()],
    });
    let value = json!({
        "protocol": STREAM_PROTOCOL_VERSION,
        "frameFormat": FRAME_FORMAT_VERSION,
        "server": server_messages(),
        "client": client_messages(),
        "frameHeader": header,
        "frame": encode_frame(&header, &[0xFF, 0xD8, 0xFF, 0xD9]),
        "regionHeader": region,
        "region": encode_frame(&region, &[0xFF, 0xD8, 0xFF, 0xD9]),
        "domInputErrors": [
            DomInputError::Document,
            DomInputError::Generation,
            DomInputError::Stale,
            DomInputError::Detached,
            DomInputError::NotFormControl,
            DomInputError::Blocked,
            DomInputError::Failed,
        ],
        "cursors": CURSOR_KEYWORDS,
        "blankSteers": BLANK_STEERS.map(|text| ClientMessage::Steer { text: text.to_owned() }),
        "runStepStatuses": [
            StepStatus::Acting,
            StepStatus::Waiting,
            StepStatus::Stopped,
            StepStatus::Done,
        ],
        "domFallbackReasons": [
            DomFallbackReason::TooLarge,
            DomFallbackReason::NoSnapshot,
            DomFallbackReason::NotHtml,
            DomFallbackReason::RecorderFailed,
        ],
        "domFrameTicketRequest": DomFrameTicketRequest { capability: CAPABILITY.to_owned() },
        "domFrameTicketReply": DomFrameTicketReply {
            url: format!("{SELF_FRAME_PREFIX}/browser/p1/dom/frame/{CAPABILITY}?ticket=t1"),
        },
        "devtoolsTicketRequest": DevtoolsTicketRequest { tab: "tab_github-pulls".to_owned() },
        "devtoolsTicketReply": DevtoolsTicketReply {
            frontend: format!("{SELF_FRAME_PREFIX}/browser/p1/devtools-ui/devtools_app.html"),
            socket: format!("{SELF_FRAME_PREFIX}/browser/p1/devtools/tab_github-pulls/t1"),
        },
        "status": BrowserStatus {
            executable: Some(found),
            missing: None,
            refused: None,
            unsandboxed: Some(SandboxBlocker::AppArmor.cause().to_owned()),
            running: true,
            devtools: true,
            profile: Some(WORK_PROFILE.to_owned()),
            filter_lists: vec![FilterList::EasyList, FilterList::Url(Url::parse(LIST_URL).unwrap())],
            extensions: vec![golden_extension(), Extension {
                path: PathBuf::from(GOLDEN_GONE_EXTENSION),
                name: None,
                version: None,
                error: Some(format!("no extension directory {GOLDEN_GONE_EXTENSION}")),
            }],
            tabs: vec![tab_summary()],
            install: InstallProgress::Idle,
        },
        "profiles": [ProfileView {
            name: WORK_PROFILE.to_owned(),
            created_ms: 1_795_188_198_000,
            running: true,
            projects: vec!["p1".to_owned()],
            filter_lists: vec![FilterList::EasyPrivacy],
            extensions: vec![golden_extension()],
        }],
        "running": [
            RunningBrowser {
                profile: WORK_PROFILE.to_owned(),
                projects: vec![
                    RunningProject { id: "p1".to_owned(), name: Some("shop".to_owned()), tabs: 2 },
                    RunningProject { id: "p2".to_owned(), name: Some("blog".to_owned()), tabs: 0 },
                ],
                pid: Some(4242),
                memory_bytes: Some(327_155_712),
            },
            RunningBrowser {
                profile: profile::auto_name("p3"),
                projects: vec![RunningProject { id: "p3".to_owned(), name: None, tabs: 0 }],
                pid: None,
                memory_bytes: None,
            },
        ],
        "createProfile": CreateProfile { name: WORK_PROFILE.to_owned(), space: None },
        "setExtensions": SetExtensions { extensions: vec![PathBuf::from(GOLDEN_EXTENSION)] },
        "setFilterLists": SetFilterLists { filter_lists: vec![FilterList::EasyList, FilterList::Url(Url::parse(LIST_URL).unwrap())] },
        "cookieImport": CookieImport {
            from: PathBuf::from("/home/me/.config/google-chrome/Default"),
            domains: vec![COOKIE_DOMAIN.to_owned()],
            declined: vec![OTHER_COOKIE_DOMAIN.to_owned()],
        },
        "cookieReports": cookie_reports,
        "assignProfile": [
            AssignProfile { profile: Some(WORK_PROFILE.to_owned()) },
            AssignProfile { profile: None },
        ],
        "installRequest": InstallRequest { flavor: Flavor::Full, consent: true },
        "install": [
            InstallProgress::Idle,
            InstallProgress::Resolving,
            InstallProgress::Downloading { version: "131.0.6778.85".to_owned(), received: 1024, total: Some(4096) },
            InstallProgress::Unpacking { version: "131.0.6778.85".to_owned() },
            InstallProgress::Done { version: "131.0.6778.85".to_owned(), path: PathBuf::from("/home/me/.cache/caudra/browser/chrome") },
            InstallProgress::Failed { error: "the download stopped".to_owned() },
        ],
        "ports": [ListeningPort {
            port: 5173,
            url: "http://localhost:5173/".to_owned(),
            status: 200,
            html: true,
            title: Some("Vite App".to_owned()),
            server: None,
            pid: Some(4242),
            command: "node".to_owned(),
            framework: Some("Vite".to_owned()),
            likely_dev_server: true,
            cwd: Some("/home/user/app".to_owned()),
        }],
        "captures": golden_captures(),
    });
    let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH);
    if std::env::var_os(UPDATE_FIXTURES).is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(fs::read_to_string(path).unwrap(), rendered);
}

#[cfg(unix)]
mod slow_launch {
    use std::fs::{self, File, OpenOptions, Permissions};
    use std::io::{ErrorKind, Read, Write};
    use std::net::TcpStream;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::Duration;

    use caudra_browser::agent::AgentReply;
    use tempfile::TempDir;

    use super::{ALLOW_UNSANDBOXED, Browsers, Fixture, PAGE, open};
    use crate::test_server::UNFINISHED_BODY;
    use crate::{Limits, SERVE_LIMITS};

    const SHORT_LIFETIME: Duration = Duration::from_millis(500);
    const HEARD_WITHIN: Duration = Duration::from_secs(30);
    const MKFIFO: &str = "mkfifo";
    const EXECUTABLE: &str = "chrome";
    const STARTED_FIFO: &str = "started";
    const RELEASE_FIFO: &str = "release";
    const OWNER_ONLY: u32 = 0o700;
    const RELEASE_LINE: &[u8] = b"\n";
    const NOT_DROPPED: &str = "the server must drop a connection past its lifetime";
    const NOT_AN_ERROR: &str = "a browser that quit before answering CDP answered the call";

    /// A browser that says it started, then answers nothing until released, when it quits and
    /// so closes its end of the CDP pipe.
    struct GatedBrowser {
        executable: PathBuf,
        started: PathBuf,
        release: File,
        _directory: TempDir,
    }

    impl GatedBrowser {
        fn new() -> Self {
            let directory = TempDir::new().unwrap();
            let started = directory.path().join(STARTED_FIFO);
            let release = directory.path().join(RELEASE_FIFO);
            for fifo in [&started, &release] {
                assert!(Command::new(MKFIFO).arg(fifo).status().unwrap().success());
            }
            let executable = directory.path().join(EXECUTABLE);
            fs::write(
                &executable,
                format!(
                    "#!/bin/sh\necho > '{}'\nread -r line < '{}'\n",
                    started.display(),
                    release.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&executable, Permissions::from_mode(OWNER_ONLY)).unwrap();
            Self {
                executable,
                started,
                // Read and write, so neither this open nor the browser's waits for the other.
                release: OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&release)
                    .unwrap(),
                _directory: directory,
            }
        }

        /// Hears the start on a thread of its own, so a browser that never starts fails the test
        /// rather than hanging it.
        fn on_start(&self) -> Receiver<()> {
            let (heard, on_heard) = mpsc::channel();
            let started = self.started.clone();
            thread::spawn(move || {
                fs::read(started).unwrap();
                heard.send(()).unwrap();
            });
            on_heard
        }

        fn release(mut self) {
            self.release.write_all(RELEASE_LINE).unwrap();
        }
    }

    #[test]
    fn an_agent_call_whose_browser_launch_outlasts_the_connection_lifetime_still_answers() {
        let browser = GatedBrowser::new();
        let executable = browser.executable.clone();
        let fixture = Fixture::browsing_within(
            Limits {
                lifetime: SHORT_LIFETIME,
                ..SERVE_LIMITS
            },
            move |state, cache| {
                Browsers::new(state).configured(
                    Some(executable),
                    cache.to_owned(),
                    ALLOW_UNSANDBOXED,
                )
            },
        );
        let started = browser.on_start();
        let call = fixture.call(open(PAGE.to_owned()));

        let reply = thread::scope(|scope| {
            let agent = scope.spawn(|| fixture.agent(&call));
            started.recv_timeout(HEARD_WITHIN).unwrap();
            let mut later = TcpStream::connect(fixture.server.server.url().addr()).unwrap();
            later.set_read_timeout(Some(HEARD_WITHIN)).unwrap();
            later.write_all(UNFINISHED_BODY.as_bytes()).unwrap();
            let dropped = later.read(&mut [0; 1]);
            browser.release();
            assert!(
                matches!(dropped, Ok(0))
                    || dropped.is_err_and(|error| error.kind() == ErrorKind::ConnectionReset),
                "{NOT_DROPPED}"
            );
            agent.join().unwrap()
        });

        assert!(
            matches!(reply, AgentReply::Error(_)),
            "{NOT_AN_ERROR}: {reply:?}"
        );
    }
}
