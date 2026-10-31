use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use caudra_agent::tools::native::browser::BrowserReach;
use caudra_browser::agent::{
    AGENT_PATH, AGENT_PROTOCOL_VERSION, AgentCall, AgentReply, AgentRequest,
};
use caudra_browser::discover::{self, Flavor, Found, Source};
use caudra_browser::ports::ListeningPort;
use caudra_browser::wire::{
    BrowserStatus, ClientMessage, ConsoleEntry, DevtoolsTicketReply, DevtoolsTicketRequest, Dialog,
    Download, DownloadState, FRAME_FORMAT_VERSION, FileChooser, FrameHeader, InstallProgress,
    InstallRequest, KeyEvent, MouseButton, MouseEvent, Owner, Picker, PickerOption,
    STREAM_PROTOCOL_VERSION, ServerMessage, TabSummary, TicketRequest, TouchEvent, TouchPoint,
    UploadFile, ViewerKind, encode_frame,
};
use caudra_storage::StateDir;
use futures_util::StreamExt;
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use super::reach::{NOT_SERVING, OverSocket};
use super::sockets::{DEVTOOLS_TICKET_REFUSED, VIEWER_PROTOCOL};
use super::{ALREADY_INSTALLING, Browsers, CONSENT_REQUIRED, DEVICE_ONLY, NOT_A_PROJECT};
use crate::SERVE_LIMITS;
use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
use crate::projects::PROJECTS_PATH;
use crate::test_server::{Reply, TestServer, projects_of};

const NO_BROWSER: &str = "no-chrome";
const FOREIGN_ORIGIN: &str = "http://evil.example";
const NULL_ORIGIN: &str = "null";
const BOGUS_TICKET: &str = "not-a-ticket";
const PAGE: &str = "data:text/html,<title>Fixture</title><button>Go</button>";
const PAGE_TITLE: &str = "Fixture";
const SOCKET_DEADLINE: Duration = Duration::from_secs(30);
const NO_MESSAGE: &str = "the viewer socket sent no such message in time";
const SOCKET_ENDED: &str = "the viewer socket ended";
const REFUSED_SOCKET: &str = "the socket was not refused";
const FIXTURE_PATH: &str = "web/src/browser/fixtures/golden.json";
const UPDATE_FIXTURES: &str = "UPDATE_BROWSER_FIXTURES";
const MISSING_EXECUTABLE: &str = "is not an executable file";
const OLD_PROTOCOL: u32 = 0;
const SKIPPED: &str = "skipped: no Chrome or Chromium on this machine";

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A server with one project, whose browser is `executable`, and a signed-in device.
struct Fixture {
    project: TempDir,
    server: TestServer,
    token: String,
    id: String,
    _cache: TempDir,
}

impl Fixture {
    fn browsing(browsers: impl FnOnce(&StateDir, &Path) -> Browsers) -> Self {
        let project = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        let cache_path = cache.path().to_owned();
        let server = TestServer::start_with_projects(SERVE_LIMITS, move |state| {
            projects_of(state).with_browsers(browsers(state, &cache_path))
        });
        let token = server.device_token();
        let reply = server.send(Method::POST, PROJECTS_PATH, |request| {
            request
                .bearer_auth(&token)
                .json(&json!({"path": project.path()}))
        });
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        let id = body(&reply)["id"].as_str().unwrap().to_owned();
        Self {
            project,
            server,
            token,
            id,
            _cache: cache,
        }
    }

    /// No browser: the configured executable is not there.
    fn without_browser() -> Self {
        Self::browsing(|state, cache| {
            Browsers::new(state).configured(Some(cache.join(NO_BROWSER)), cache.to_owned())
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
            Browsers::new(state).configured(Some(found.path), cache.to_owned())
        }))
    }

    fn path(&self, suffix: &str) -> String {
        format!("/api/browser/{}/{suffix}", self.id)
    }

    fn device(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        self.server.send(method, path, |request| {
            let request = request.bearer_auth(&self.token);
            match body {
                Some(body) => request.json(&body),
                None => request,
            }
        })
    }

    fn agent(&self, call: &AgentCall) -> AgentReply {
        let reply = self.cli(AGENT_PATH, call);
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
        AgentCall {
            version: AGENT_PROTOCOL_VERSION,
            directory: self.project.path().to_owned(),
            request,
        }
    }

    fn viewer_ticket(&self) -> String {
        let reply = self.device(
            Method::POST,
            &self.path("ticket"),
            Some(json!(TicketRequest {
                kind: ViewerKind::Screencast
            })),
        );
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

    fn viewer_request(&self, ticket: &str, origin: &str) -> Request<()> {
        self.socket_request(
            &self.path("viewer/screencast"),
            origin,
            Some(format!(
                "{VIEWER_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"
            )),
        )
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
        true => fixture.cli(super::INSTALL_PATH, &request),
        false => fixture.device(Method::POST, super::INSTALL_PATH, Some(json!(request))),
    };
    assert_eq!((reply.status, error_of(&reply)), (status, error.to_owned()));
}

#[test]
fn one_download_runs_at_a_time() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let index = format!("http://{}/index.json", silent.local_addr().unwrap());
    let fixture = Fixture::browsing(move |state, cache| {
        Browsers::new(state)
            .configured(Some(cache.join(NO_BROWSER)), cache.to_owned())
            .indexed_at(index)
    });
    let consented = json!(InstallRequest {
        flavor: Flavor::HeadlessShell,
        consent: true,
    });

    let first = fixture.device(Method::POST, super::INSTALL_PATH, Some(consented.clone()));
    let second = fixture.device(Method::POST, super::INSTALL_PATH, Some(consented));
    let status = fixture.device(Method::GET, &fixture.path("status"), None);

    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    assert_eq!(
        (second.status, error_of(&second)),
        (StatusCode::CONFLICT, ALREADY_INSTALLING.to_owned())
    );
    assert_eq!(body(&status)["install"], json!(InstallProgress::Resolving));
}

#[test_case(Method::GET, "status" ; "status")]
#[test_case(Method::POST, "ticket" ; "ticket")]
fn an_unknown_project_has_no_browser(method: Method, suffix: &str) {
    let fixture = Fixture::without_browser();

    let reply = fixture.device(
        method,
        &format!("/api/browser/unknown/{suffix}"),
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
    let ticket = fixture.device(Method::POST, &fixture.path("ticket"), Some(json!({})));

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

    let device = fixture.device(Method::POST, AGENT_PATH, Some(json!(call)));
    let AgentReply::Error(why) = fixture.agent(&call) else {
        panic!("a status with no browser answered");
    };

    assert_eq!(device.status, StatusCode::FORBIDDEN, "{}", device.body);
    assert!(why.contains(MISSING_EXECUTABLE), "{why}");
}

#[test]
fn an_agent_open_without_a_browser_never_starts_a_download() {
    let fixture = Fixture::without_browser();

    let AgentReply::Error(why) = fixture.agent(&fixture.call(AgentRequest::Open {
        url: PAGE.to_owned(),
    })) else {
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
fn a_viewer_socket_from_another_origin_is_refused() {
    let fixture = Fixture::without_browser();
    let request = fixture.viewer_request(BOGUS_TICKET, FOREIGN_ORIGIN);

    let status = fixture.server.block_on(refused(request));

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[test]
fn the_devtools_socket_needs_its_ticket_whatever_the_origin() {
    let fixture = Fixture::without_browser();
    let request = fixture.socket_request(
        &fixture.path(&format!("devtools/tab/{BOGUS_TICKET}")),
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
        .send(Method::GET, super::PORTS_PATH, |request| request);
    let listed = fixture.device(Method::GET, super::PORTS_PATH, None);
    let ports: Vec<ListeningPort> = serde_json::from_str(&listed.body).unwrap();

    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert!(
        ports.iter().all(|listening| listening.port != own),
        "{ports:?}"
    );
}

#[test]
fn a_terminal_without_a_server_is_told_to_start_one() {
    let state = TempDir::new().unwrap();
    let reach = OverSocket {
        state_dir: StateDir::from_path(state.path().to_owned()),
        places: Browsers::places(None, state.path()),
    };
    let call = AgentCall {
        version: AGENT_PROTOCOL_VERSION,
        directory: state.path().to_owned(),
        request: AgentRequest::Status,
    };

    let answered = futures_lite::future::block_on(reach.call(call));

    assert_eq!(reach.unavailable().as_deref(), Some(NOT_SERVING));
    assert_eq!(answered, AgentReply::Error(NOT_SERVING.to_owned()));
}

#[test]
fn the_agent_and_a_viewer_share_a_real_browser() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };

    let AgentReply::Ok(opened) = fixture.agent(&fixture.call(AgentRequest::Open {
        url: PAGE.to_owned(),
    })) else {
        panic!("the agent could not open a page");
    };
    let tab = opened["tab"].as_str().unwrap().to_owned();
    let ticket = fixture.viewer_ticket();

    fixture.server.block_on(async {
        let (mut socket, _) = connect_async(fixture.viewer_request(&ticket, &fixture.server.origin()))
            .await
            .unwrap();
        let hello = until(&mut socket, |message| matches!(message, ServerMessage::Hello { .. })).await;
        let listed = until(&mut socket, |message| {
            matches!(message, ServerMessage::Tabs { tabs, .. } if tabs.iter().any(|summary| summary.id == tab && summary.title == PAGE_TITLE))
        })
        .await;
        let reused = refused(fixture.viewer_request(&ticket, &fixture.server.origin())).await;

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

fn tab_summary() -> TabSummary {
    TabSummary {
        id: "8A1F".to_owned(),
        url: "http://localhost:5173/".to_owned(),
        title: "Dev server".to_owned(),
        loading: false,
        favicon: Some("data:image/png;base64,iVBORw0KGgo=".to_owned()),
        owner: Owner::User,
        active: true,
        can_back: true,
        can_forward: false,
        dialog: Some(Dialog {
            kind: "prompt".to_owned(),
            message: "Your name?".to_owned(),
            default_prompt: "Ada".to_owned(),
        }),
        file_chooser: Some(FileChooser {
            mode: "selectMultiple".to_owned(),
            backend_node_id: 0,
        }),
    }
}

fn server_messages() -> Vec<ServerMessage> {
    let tab = || "8A1F".to_owned();
    vec![
        ServerMessage::Hello {
            protocol: STREAM_PROTOCOL_VERSION,
            frame_format: FRAME_FORMAT_VERSION,
            kind: ViewerKind::Screencast,
            devtools: true,
        },
        ServerMessage::Tabs {
            tabs: vec![tab_summary()],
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
        },
        ServerMessage::OwnerBlocked { tab: tab() },
        ServerMessage::AgentCursor {
            tab: tab(),
            x: 120.5,
            y: 64.0,
            action: "click".to_owned(),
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
        ServerMessage::Restarted {
            reason: "Chromium exited".to_owned(),
        },
        ServerMessage::Pong { t: 12.5 },
        ServerMessage::Error {
            message: "no tab 8A1F".to_owned(),
        },
    ]
}

fn client_messages() -> Vec<ClientMessage> {
    let tab = || "8A1F".to_owned();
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
        ClientMessage::Key {
            event: KeyEvent::KeyDown,
            key: "a".to_owned(),
            code: "KeyA".to_owned(),
            key_code: 65,
            text: "a".to_owned(),
            modifiers: 2,
            location: 0,
            repeat: false,
            commands: vec!["selectAll".to_owned()],
        },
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
        ClientMessage::NewTab { url: None },
        ClientMessage::CloseTab { id: tab() },
        ClientMessage::SwitchTab { id: tab() },
        ClientMessage::Grab { on: true },
        ClientMessage::Pick { index: 1 },
        ClientMessage::Dialog {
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
        ClientMessage::Release,
        ClientMessage::Ping { t: 12.5 },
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
    let found = Found {
        path: PathBuf::from("/opt/chrome/chrome"),
        source: Source::Config,
        flavor: Flavor::Full,
    };
    let value = json!({
        "protocol": STREAM_PROTOCOL_VERSION,
        "frameFormat": FRAME_FORMAT_VERSION,
        "server": server_messages(),
        "client": client_messages(),
        "frameHeader": header,
        "frame": encode_frame(&header, &[0xFF, 0xD8, 0xFF, 0xD9]),
        "ticketRequest": TicketRequest { kind: ViewerKind::Screencast },
        "devtoolsTicketRequest": DevtoolsTicketRequest { tab: "8A1F".to_owned() },
        "devtoolsTicketReply": DevtoolsTicketReply {
            frontend: "/api/browser/p1/devtools-ui/devtools_app.html".to_owned(),
            socket: "/api/browser/p1/devtools/8A1F/t1".to_owned(),
        },
        "status": BrowserStatus {
            executable: Some(found),
            missing: None,
            running: true,
            devtools: true,
            tabs: vec![tab_summary()],
            install: InstallProgress::Idle,
        },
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
        }],
    });
    let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH);
    if std::env::var_os(UPDATE_FIXTURES).is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(fs::read_to_string(path).unwrap(), rendered);
}
