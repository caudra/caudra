use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use caudra_config::LinkService;
use caudra_config::config_file::{CONFIG_VERSION, project_init_lua_path};
use caudra_config::link_limits::{LimitsStore, LinkLimits};
use caudra_config::providers::PROVIDERS_FORMAT;
use caudra_lua::{MANIFEST_FORMAT, ProjectInit};
use caudra_serve::{
    Claim, Instance, LinkStore, NOT_ON_HUB, READY_LINE, hub_lines, hub_status, pair_hub,
};
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::{StateDir, init_lua_trust};
use clap::Parser;
use flume::{Receiver, Sender};
use futures_util::{SinkExt, StreamExt};
use http::header::{AUTHORIZATION, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use http::{Method, Request, StatusCode};
use portable_pty::{Child, CommandBuilder, MasterPty, PtyPair, PtySize, native_pty_system};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};
use tokio::time::timeout;
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::tui_stack::linked;
use super::{Hub, Socket, private_dir};
use crate::cli::Cli;
use crate::cmd::worktree::MOVE_FAILED;
use crate::cmd::{self, HeldToExit};
use crate::startup::Startup;

const ROLE: &str = "CAUDRA_TUI_LINK_TEST_ROLE";
const TEST_EXE: &str = "CAUDRA_TUI_LINK_TEST_EXE";
const TEST_NAME: &str = "CAUDRA_TUI_LINK_TEST_NAME";
const NAMESPACE: &str = "caudra-tui-link-test";
const MODEL: &str = "fixture/model";
const PROMPT: &str = "fixture native tab";
const REPLY: &str = "fixture completed";
const TEST_BUDGET: Duration = Duration::from_secs(28);
const IO_BUDGET: Duration = Duration::from_secs(5);
const POLL_BUDGET: Duration = Duration::from_millis(20);
const PRIVATE_MODE: u32 = 0o700;
const BUFFER_BYTES: usize = 8192;
const SCREEN_LIMIT: usize = 1 << 17;
const ALT_SCREEN: &str = "\x1b[?1049h";
const DEVICE_ATTRIBUTES_REQUEST: &[u8] = b"\x1b[c";
const DEVICE_ATTRIBUTES_REPLY: &[u8] = b"\x1b[?62;22c";
const OFF_REASON: &str = "linking turned off in the TUI";
const REVOKED_REASON: &str = "this hub revoked the machine";
const EVENT_FIELD: &str = "event: ";
const DATA_FIELD: &str = "data: ";
const SNAPSHOT_EVENT: &str = "snapshot";
const STATUS_EVENT: &str = "status";
const OFF_CODE: u16 = 1008;
const REVOKED_CODE: u16 = 4003;
const TIMEOUT: &str = "the native TUI link acceptance test exceeded its deadline";
const NO_PTY: &str = "SKIP native TUI link acceptance: PTYs are unavailable";
const BROWSER_WRAPPER: &str = "#!/bin/sh\nexport CAUDRA_TUI_LINK_TEST_ROLE=browser\nexec \"$CAUDRA_TUI_LINK_TEST_EXE\" --exact \"$CAUDRA_TUI_LINK_TEST_NAME\" --nocapture\n";
const TURN_LOG: &str = "turns.log";
const TURN_START: &str = "TurnStart";
const TURN_END: &str = "TurnEnd";
const PROMPTS: usize = 2;
const FIRED_ONCE_PER_PROMPT: &str =
    "a project init.lua autocmd fires once per prompt, for the tab's own session";
const DRAFT: &str = "an unsent draft";
const ENTER: &str = "\r";
const FIRST_BRANCH: &str = "first";
const SECOND_BRANCH: &str = "second";
const NEW_WORKTREE: &str = "New worktree";
const MOVED: &str = "This session moved into worktree";
const WORKTREE_KEEPS_THE_TUI: &str = "a worktree change never ends the TUI";
const TUI_ROLE: &str = "tui";
const SERVE_ROLE: &str = "serve";
const ATTACHER_ROLE: &str = "attacher";
const EMBEDDED_ROLE: &str = "embedded";
const REMOTE_ROLE: &str = "remote";
const EMBEDDED_PROMPT: &str = "a-prompt-the-embedded-host-ran";
const REMOTE_PROMPT: &str = "a-prompt-the-remote-host-ran";
const DETACHED: &str = "Detached";
const ATTACH_FAILED: &str = "Could not attach";
const SESSION_STAYS: &str = "The session stays here";
const NO_AUTO_LOCAL: &str = "auto_local = false";
const AUTO_LOCAL: &str = "auto_local = true";
const NOT_SERVING: &str = "the server never ran for the TUIs' state";
const PICKER_TITLE: &str = "Attach a session";
const ATTACH_ADDRESS: &str = "CAUDRA_TUI_LINK_TEST_ATTACH";

fn mkdir(path: &Path) {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_MODE)
        .create(path)
        .unwrap();
}

struct Tui {
    child: Box<dyn Child + Send + Sync>,
    _master: Box<dyn MasterPty + Send>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    screen: Arc<Mutex<Vec<u8>>>,
}

impl Tui {
    fn spawn(pair: PtyPair, root: &Path, config: &Path, cwd: &Path, wake: Sender<()>) -> Self {
        Self::spawn_as(TUI_ROLE, pair, root, config, cwd, wake)
    }

    /// A copy of this test on `pair` that plays `role`.
    fn spawn_as(
        role: &str,
        pair: PtyPair,
        root: &Path,
        config: &Path,
        cwd: &Path,
        wake: Sender<()>,
    ) -> Self {
        Self::spawn_with(role, &[], pair, root, config, cwd, wake)
    }

    /// [`Self::spawn_as`], with `vars` set in the copy's environment.
    fn spawn_with(
        role: &str,
        vars: &[(&str, &str)],
        pair: PtyPair,
        root: &Path,
        config: &Path,
        cwd: &Path,
        wake: Sender<()>,
    ) -> Self {
        let mut command = CommandBuilder::new(env::current_exe().unwrap());
        let name = thread::current().name().unwrap().to_owned();
        command.args(["--exact", &name, "--nocapture"]);
        command.env_clear();
        command.env("PATH", env::var_os("PATH").unwrap_or_default());
        command.env("HOME", root.join("home"));
        command.env("XDG_STATE_HOME", root.join("state"));
        command.env("XDG_CONFIG_HOME", config);
        command.env("XDG_DATA_HOME", root.join("data"));
        command.env("XDG_CACHE_HOME", root.join("cache"));
        command.env("TMPDIR", root.join("tmp"));
        command.env("CAUDRA_NAMESPACE", NAMESPACE);
        command.env("TERM", "xterm-256color");
        command.env("SHELL", "/bin/sh");
        command.env("LANG", "C.UTF-8");
        command.env(ROLE, role);
        command.env(TEST_EXE, env::current_exe().unwrap());
        command.env(TEST_NAME, name);
        for (key, value) in vars {
            command.env(key, value);
        }
        command.cwd(cwd);
        let mut output = pair.master.try_clone_reader().unwrap();
        let input = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let screen = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&screen);
        let terminal = Arc::clone(&input);
        thread::spawn(move || {
            let mut bytes = [0; BUFFER_BYTES];
            let mut unanswered = Vec::new();
            while let Ok(count) = output.read(&mut bytes) {
                if count == 0 {
                    break;
                }
                for _ in 0..device_attribute_requests(&mut unanswered, &bytes[..count]) {
                    let mut terminal = terminal.lock().unwrap();
                    let _ = terminal
                        .write_all(DEVICE_ATTRIBUTES_REPLY)
                        .and_then(|()| terminal.flush());
                }
                let mut screen = captured.lock().unwrap();
                screen.extend_from_slice(&bytes[..count]);
                let excess = screen.len().saturating_sub(SCREEN_LIMIT);
                screen.drain(..excess);
                let _ = wake.try_send(());
            }
        });
        Self {
            child,
            _master: pair.master,
            input,
            screen,
        }
    }

    fn pid(&self) -> u32 {
        self.child.process_id().unwrap()
    }

    fn command(&mut self, command: &str) {
        self.screen.lock().unwrap().clear();
        self.input(command);
    }

    fn input(&mut self, command: &str) {
        self.send(&format!("\x01\x7f\x1b[200~{command}\x1b[201~\r"));
    }

    fn send(&mut self, keys: &str) {
        let mut input = self.input.lock().unwrap();
        input.write_all(keys.as_bytes()).unwrap();
        input.flush().unwrap();
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.screen.lock().unwrap()).into_owned()
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("TUI {} screen: {:?}", self.pid(), self.output());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The primary device attributes requests completed by `bytes`, which every
/// terminal answers and every startup probe ends with, so a probe here takes
/// one round trip as it does in a real terminal, not its whole timeout.
/// `pending` carries a request split across reads.
fn device_attribute_requests(pending: &mut Vec<u8>, bytes: &[u8]) -> usize {
    pending.extend_from_slice(bytes);
    let requests = pending
        .windows(DEVICE_ATTRIBUTES_REQUEST.len())
        .filter(|window| *window == DEVICE_ATTRIBUTES_REQUEST)
        .count();
    let kept = pending.len().min(DEVICE_ATTRIBUTES_REQUEST.len() - 1);
    pending.drain(..pending.len() - kept);
    requests
}

struct Check {
    until: Instant,
    wake: Receiver<()>,
}

impl Check {
    fn wait<T>(&self, what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
        loop {
            if let Some(value) = ready() {
                return value;
            }
            assert!(Instant::now() < self.until, "{TIMEOUT}: {what}");
            let _ = self.wake.recv_timeout(
                POLL_BUDGET.min(self.until.saturating_duration_since(Instant::now())),
            );
        }
    }
}

/// Trusts the project's `init.lua` as the user would after reading it.
fn trust_project_init(state: &Path, cwd: &Path) {
    let init = ProjectInit::read(cwd).unwrap().unwrap();
    init_lua_trust::trust(&StateDir::from_path(state.to_owned()), cwd, init.digest()).unwrap();
}

fn configure(
    root: &Path,
    name: &str,
    browser: &Path,
    provider: &str,
    broad: bool,
    init_lua: Option<&str>,
) -> (PathBuf, PathBuf) {
    let config = root.join(name);
    let directory = config.join(NAMESPACE);
    let cwd = root.join(format!("project-{name}"));
    mkdir(&directory);
    mkdir(&cwd);
    let state = root.join("state").join(NAMESPACE);
    mkdir(&state);
    let lua = init_lua.is_some();
    if let Some(source) = init_lua {
        let init = project_init_lua_path(&cwd);
        let project = init.parent().unwrap();
        mkdir(project);
        fs::write(&init, source).unwrap();
        fs::write(
            project.join(MANIFEST_FORMAT.file),
            format!("version = {}\n", MANIFEST_FORMAT.latest),
        )
        .unwrap();
        trust_project_init(&state, &cwd);
    }
    let services = if broad {
        [
            LinkService::Workbench,
            LinkService::Terminal,
            LinkService::Browser,
        ]
        .into()
    } else {
        BTreeSet::new()
    };
    LimitsStore::open(&state.canonicalize().unwrap())
        .unwrap()
        .set_own(
            None,
            LinkLimits {
                roots: None,
                allow_new_sessions: Some(broad),
                max_permission_mode: Some(if broad {
                    PermissionMode::Auto
                } else {
                    PermissionMode::Ask
                }),
                services: Some(services),
            },
        )
        .unwrap();
    fs::write(
        directory.join("caudra.toml"),
        format!(
            r#"version = {CONFIG_VERSION}
[experimental]
serve = true
lua_plugins = {lua}
[models]
refresh = false
[ui]
update_check = false
changelog_on_update = false
theme = "caudra-dark"
splash_animation = false
[link]
auto_local = false
[browser]
executable = {browser:?}
allow_unsandboxed = true
"#
        ),
    )
    .unwrap();
    fs::write(
        directory.join("providers.toml"),
        format!(
            r#"version = {}
[fixture]
protocol = "openai"
base_url = "{provider}"
default_model = "model"
[[fixture.models]]
id = "model"
context_window = 65536
max_output_tokens = 1024
"#,
            PROVIDERS_FORMAT.latest
        ),
    )
    .unwrap();
    (config, cwd)
}

fn fake_provider(runtime: &Runtime) -> String {
    let listener = runtime
        .block_on(TcpListener::bind(SocketAddr::from((
            super::LOOPBACK,
            super::ANY_PORT,
        ))))
        .unwrap();
    let address = listener.local_addr().unwrap();
    runtime.spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let request = async {
                    let mut bytes = Vec::new();
                    let mut chunk = [0; BUFFER_BYTES];
                    loop {
                        let count = socket.read(&mut chunk).await.unwrap();
                        if count == 0 {
                            return;
                        }
                        bytes.extend_from_slice(&chunk[..count]);
                        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&bytes[..end]);
                            let length = head
                                .lines()
                                .find_map(|line| {
                                    line.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|length| length.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if bytes.len() >= end + 4 + length {
                                break;
                            }
                        }
                    }
                    let content = json!({"id":"fixture", "choices":[{"index":0,"delta":{"content":REPLY},"finish_reason":null}]});
                    let done = json!({"id":"fixture", "choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}});
                    let body = format!("data: {content}\n\ndata: {done}\n\ndata: [DONE]\n\n");
                    let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    socket.write_all(reply.as_bytes()).await.unwrap();
                };
                let _ = timeout(IO_BUDGET, request).await;
            });
        }
    });
    format!("http://{address}/v1")
}

fn fake_browser() {
    let mut input = BufReader::new(File::open("/dev/fd/3").unwrap());
    let mut output = OpenOptions::new().write(true).open("/dev/fd/4").unwrap();
    let mut frame = Vec::new();
    while input.read_until(0, &mut frame).unwrap() != 0 {
        frame.pop();
        let request: Value = serde_json::from_slice(&frame).unwrap();
        let result = if request["method"] == "Target.getTargets" {
            json!({"targetInfos":[{
                "targetId": "launch-page",
                "type": "page",
                "url": "about:blank",
                "browserContextId": "default-context",
            }]})
        } else {
            json!({})
        };
        let reply = json!({"id":request["id"],"result":result});
        write!(output, "{reply}\0").unwrap();
        output.flush().unwrap();
        if request["method"] == "Browser.close" {
            return;
        }
        frame.clear();
    }
}

fn instance(hub: &Hub, node: &str, pid: u32) -> Option<Value> {
    let nodes = hub.json(Method::GET, super::NODES_PATH, None);
    nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == node)?["instances"]
        .as_array()?
        .iter()
        .find(|instance| instance["pid"] == pid)
        .cloned()
}

fn bounded<T>(runtime: &Runtime, future: impl Future<Output = T>) -> T {
    runtime.block_on(async { timeout(IO_BUDGET, future).await.unwrap() })
}

fn socket(hub: &Hub, runtime: &Runtime, path: &str, protocols: &str) -> Socket {
    let mut request = format!("ws://{}{path}", hub.address)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
    request
        .headers_mut()
        .insert(ORIGIN, hub.origin().parse().unwrap());
    bounded(runtime, async {
        let stream = TcpStream::connect(hub.address).await.unwrap();
        client_async(request, stream).await.unwrap().0
    })
}

struct Rpc {
    socket: Socket,
    sequence: u64,
}

impl Rpc {
    fn open(hub: &Hub, runtime: &Runtime, node: &str, instance: &str) -> Self {
        let ticket = hub.json(Method::POST, super::ACP_TICKET_PATH, None);
        let protocols = format!(
            "{}, {}{}",
            super::ACP_PROTOCOL,
            super::TICKET_PROTOCOL_PREFIX,
            ticket["ticket"].as_str().unwrap()
        );
        let path = format!("{}{}&instance={instance}", super::ACP_PATH, node);
        let mut rpc = Self {
            socket: socket(hub, runtime, &path, &protocols),
            sequence: 0,
        };
        rpc.call(runtime, "initialize", json!({"protocolVersion":1}));
        rpc
    }

    fn call(&mut self, runtime: &Runtime, method: &str, params: Value) -> Value {
        self.sequence += 1;
        bounded(runtime, async {
            self.socket
                .send(Message::text(
                    json!({"jsonrpc":"2.0","id":self.sequence,"method":method,"params":params})
                        .to_string(),
                ))
                .await
                .unwrap();
            loop {
                let frame = self.socket.next().await.expect(method).unwrap();
                assert!(!matches!(frame, Message::Close(_)), "{method}: {frame:?}");
                if let Message::Text(text) = frame {
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    if frame["id"] == self.sequence && frame.get("method").is_none() {
                        assert!(frame.get("error").is_none(), "{frame}");
                        return frame["result"].clone();
                    }
                }
            }
        })
    }

    fn sessions(&mut self, runtime: &Runtime) -> Vec<String> {
        self.call(runtime, "session/list", json!({}))["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|session| session["sessionId"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn closed(runtime: &Runtime, socket: &mut Socket, code: u16, reason: &str) {
    bounded(runtime, async {
        loop {
            if let Message::Close(Some(frame)) = socket.next().await.unwrap().unwrap() {
                assert_eq!(u16::from(frame.code), code);
                assert_eq!(frame.reason, reason);
                socket.flush().await.unwrap();
                break;
            }
        }
    });
}

#[test]
fn two_native_tuis_keep_their_own_tabs_policy_and_link_lifecycle() {
    match env::var(ROLE).as_deref() {
        Ok("tui") => {
            let cli = Cli::try_parse_from([
                "caudra",
                "--model",
                MODEL,
                "--no-plugins",
                "--no-commands",
                "--prompt",
                PROMPT,
            ])
            .unwrap();
            cmd::dispatch(cli, Startup::load(), &mut HeldToExit::default()).unwrap();
            return;
        }
        Ok("browser") => return fake_browser(),
        _ => {}
    }
    let pty = native_pty_system();
    let size = PtySize {
        rows: 40,
        cols: 140,
        pixel_width: 0,
        pixel_height: 0,
    };
    let (Ok(first_pty), Ok(second_pty)) = (pty.openpty(size), pty.openpty(size)) else {
        eprintln!("{NO_PTY}");
        return;
    };
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let home = private_dir();
    for directory in ["home", "state", "data", "cache", "tmp"] {
        mkdir(&home.path().join(directory));
    }
    let browser = home.path().join("chrome-fixture");
    fs::write(&browser, BROWSER_WRAPPER).unwrap();
    fs::set_permissions(&browser, Permissions::from_mode(PRIVATE_MODE)).unwrap();
    let provider = fake_provider(&runtime);
    let (first_config, first_cwd) =
        configure(home.path(), "first", &browser, &provider, true, None);
    let (second_config, second_cwd) =
        configure(home.path(), "second", &browser, &provider, true, None);
    let hub_root = private_dir();
    let hub_state = StateDir::from_path(hub_root.path().to_owned());
    super::keep_server_log();
    let mut hub = Hub::start(&hub_state, super::ANY_PORT);
    hub.http = super::loopback_http(Some(IO_BUDGET));
    let state = home.path().join("state").join(NAMESPACE);
    mkdir(&state);
    let store = LinkStore::open(&state).unwrap();
    let invitation = hub.json(Method::POST, super::INVITATIONS_PATH, None);
    pair_hub(
        &store,
        invitation["urls"][0].as_str().unwrap(),
        Some(super::HUB_LABEL),
        true,
    )
    .unwrap();
    let node = hub.json(Method::GET, super::NODES_PATH, None)[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (wake, changed) = flume::bounded(1);
    let check = Check {
        until: Instant::now() + TEST_BUDGET,
        wake: changed,
    };
    let mut first = Tui::spawn(
        first_pty,
        home.path(),
        &first_config,
        &first_cwd,
        wake.clone(),
    );
    let mut second = Tui::spawn(second_pty, home.path(), &second_config, &second_cwd, wake);
    let first_instance = check.wait("first instance", || instance(&hub, &node, first.pid()));
    let second_instance = check.wait("second instance", || instance(&hub, &node, second.pid()));
    let nodes = hub.json(Method::GET, super::NODES_PATH, None);
    assert_eq!(nodes.as_array().unwrap().len(), 1);
    assert_eq!(nodes[0]["instances"].as_array().unwrap().len(), 2);
    for (process, record, cwd) in [
        (&first, &first_instance, &first_cwd),
        (&second, &second_instance, &second_cwd),
    ] {
        assert_eq!(record["process_kind"], "tui");
        assert_eq!(record["pid"], process.pid());
        assert_eq!(record["policy"]["roots"], json!([cwd]));
        assert_eq!(record["policy"]["allow_new_sessions"], true);
        let mut services: Vec<_> = record["policy"]["services"]
            .as_array()
            .unwrap()
            .iter()
            .map(|service| service.as_str().unwrap())
            .collect();
        services.sort_unstable();
        assert_eq!(services, vec!["browser", "terminal", "workbench"]);
        assert_eq!(record["policy"]["max_permission_mode"], "auto");
    }
    assert_ne!(first.pid(), second.pid());
    assert_ne!(first_instance["instance"], second_instance["instance"]);
    let mut first_id = first_instance["instance"].as_str().unwrap().to_owned();
    let second_id = second_instance["instance"].as_str().unwrap();
    let mut first_rpc = Rpc::open(&hub, &runtime, &node, &first_id);
    let mut second_rpc = Rpc::open(&hub, &runtime, &node, second_id);
    let initial = check.wait("native first tab", || {
        let sessions = first_rpc.sessions(&runtime);
        (sessions.len() == 1).then_some(sessions)
    });
    let other = check.wait("native second tab", || {
        let sessions = second_rpc.sessions(&runtime);
        (sessions.len() == 1).then_some(sessions)
    });
    assert_ne!(initial, other);
    check.wait("first native reply", || {
        first.output().contains(REPLY).then_some(())
    });
    first.command("/fork");
    let private = check.wait("second native tab", || {
        let sessions = first_rpc.sessions(&runtime);
        (sessions.len() == 2).then(|| {
            sessions
                .into_iter()
                .find(|id| !initial.contains(id))
                .unwrap()
        })
    });
    first.command("/link private");
    check.wait("private tab withdrawn", || {
        (first_rpc.sessions(&runtime) == initial).then_some(())
    });
    first.command("/link pause");
    check.wait("paused policy", || {
        instance(&hub, &node, first.pid()).filter(|record| record["policy"]["paused"] == true)
    });
    first.command("/reload");
    let reloaded = check.wait("reloaded private TUI linked and drawn", || {
        let drawn = first
            .output()
            .rsplit_once(ALT_SCREEN)
            .is_some_and(|(_, redrawn)| redrawn.contains(MODEL));
        instance(&hub, &node, first.pid()).filter(|record| drawn && record["instance"] != first_id)
    });
    assert_eq!(reloaded["policy"]["paused"], true);
    first_id = reloaded["instance"].as_str().unwrap().to_owned();
    first_rpc = Rpc::open(&hub, &runtime, &node, &first_id);
    check.wait("public tab readopted", || {
        (first_rpc.sessions(&runtime) == initial).then_some(())
    });
    let private_path = format!("/api/n/{node}/sessions/{private}?instance={first_id}");
    assert_eq!(
        hub.send(Method::GET, &private_path, None).0,
        StatusCode::NOT_FOUND
    );
    first.command("/link resume");
    check.wait("resumed policy", || {
        instance(&hub, &node, first.pid()).filter(|record| record["policy"]["paused"] == false)
    });

    let path = |suffix: &str| format!("/api/n/{node}{suffix}?instance={first_id}");
    let terminal = hub.json(
        Method::POST,
        &path("/terminals"),
        Some(json!({"cwd":first_cwd,"command":"cat"})),
    )["id"]
        .to_string();
    let ticket = hub.json(
        Method::POST,
        &path(&format!("/terminals/{terminal}/ticket")),
        None,
    );
    let mut terminal = socket(
        &hub,
        &runtime,
        &path(&format!("/terminals/{terminal}/connect")),
        &format!(
            "caudra.terminal, caudra.ticket.{}",
            ticket["ticket"].as_str().unwrap()
        ),
    );
    let projects = hub.json(Method::GET, &path("/projects"), None);
    let project = projects.as_array().unwrap()[0]["id"].as_str().unwrap();
    let sessions = hub.json(
        Method::GET,
        &path(&format!("/projects/{project}/sessions")),
        None,
    );
    let visible: Vec<_> = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["id"].as_str().unwrap())
        .collect();
    assert_eq!(visible, initial);
    let ticket = hub.json(
        Method::POST,
        &path(&format!("/browser/{project}/viewer/screencast/ticket")),
        None,
    );
    let mut browser = socket(
        &hub,
        &runtime,
        &path(&format!("/browser/{project}/viewer/screencast/connect")),
        &format!(
            "caudra.browser, caudra.ticket.{}",
            ticket["ticket"].as_str().unwrap()
        ),
    );
    let hello = bounded(&runtime, browser.next()).unwrap().unwrap();
    let hello: Value = serde_json::from_str(hello.to_text().unwrap()).unwrap();
    assert_eq!(hello["type"], "hello", "{hello}");

    let request = Request::get(format!("{}/api/events", hub.origin()))
        .header(AUTHORIZATION, format!("Bearer {}", hub.token))
        .header(ORIGIN, hub.origin())
        .body(Vec::new())
        .unwrap();
    let events = super::loopback_stream(check.until.saturating_duration_since(Instant::now()));
    let mut status = BufReader::new(events.send_blocking(request).unwrap().into_body());
    let mut line = String::new();
    let mut event = String::new();
    let mut statuses: HashMap<String, Value> = HashMap::new();
    let held_by = |statuses: &HashMap<String, Value>, pid: u32| {
        statuses.values().any(|entry| {
            entry["node"] == node
                && entry["held_by"]["kind"] == "tui"
                && entry["held_by"]["pid"] == pid
        })
    };
    while ![first.pid(), second.pid()]
        .into_iter()
        .all(|pid| held_by(&statuses, pid))
    {
        line.clear();
        assert!(status.read_line(&mut line).unwrap() > 0);
        if let Some(name) = line.strip_prefix(EVENT_FIELD) {
            event = name.trim_end().to_owned();
        } else if let Some(data) = line.strip_prefix(DATA_FIELD) {
            let told: Vec<Value> = match event.as_str() {
                SNAPSHOT_EVENT => serde_json::from_str(data).unwrap(),
                STATUS_EVENT => vec![serde_json::from_str(data).unwrap()],
                _ => Vec::new(),
            };
            for entry in told {
                statuses.insert(entry["session"].as_str().unwrap().to_owned(), entry);
            }
        }
    }
    drop(status);
    first.command("/link off");
    closed(&runtime, &mut first_rpc.socket, OFF_CODE, OFF_REASON);
    closed(&runtime, &mut terminal, OFF_CODE, OFF_REASON);
    closed(&runtime, &mut browser, OFF_CODE, OFF_REASON);
    check.wait("only first instance removed", || {
        instance(&hub, &node, first.pid()).is_none().then_some(())
    });
    assert!(instance(&hub, &node, second.pid()).is_some());
    assert_eq!(second_rpc.sessions(&runtime), other);
    first.command("/reload");
    check.wait("off survives reload", || {
        assert!(instance(&hub, &node, first.pid()).is_none());
        let screen = first.output();
        (screen.contains(ALT_SCREEN) && screen.contains("ADE · private")).then_some(())
    });
    first.command("/link status");
    check.wait("reloaded process stays off", || {
        first.output().contains("ADE · off").then_some(())
    });
    assert!(instance(&hub, &node, first.pid()).is_none());
    first.command("/link on");
    let online = check.wait("on restores same process", || {
        instance(&hub, &node, first.pid())
    });
    assert_eq!(online["pid"], first.pid());
    let mut restored = Rpc::open(&hub, &runtime, &node, online["instance"].as_str().unwrap());
    check.wait("private tab remains absent", || {
        (restored.sessions(&runtime) == initial).then_some(())
    });
    assert_eq!(
        hub.send(Method::DELETE, &format!("/api/nodes/{node}"), None)
            .0,
        StatusCode::NO_CONTENT
    );
    closed(&runtime, &mut restored.socket, REVOKED_CODE, REVOKED_REASON);
    closed(
        &runtime,
        &mut second_rpc.socket,
        REVOKED_CODE,
        REVOKED_REASON,
    );
    check.wait("both TUIs revoked", || {
        let nodes = hub.json(Method::GET, super::NODES_PATH, None);
        (nodes[0]["online"] == false && nodes[0]["revoked_at"].is_number()).then_some(())
    });
    check.wait("revocation recorded by the native dialers", || {
        hub_status(&store, Some(super::HUB_LABEL))
            .unwrap()
            .contains("revoked")
            .then_some(())
    });
    first.command("/link status");
    second.command("/link status");
    check.wait("revocation stops both dialers", || {
        let mut revoked = true;
        for process in [&mut first, &mut second] {
            let screen = process.output();
            if !screen.contains("revoked") {
                revoked = false;
                if screen.contains("connecting") {
                    process.input("/link status");
                }
            }
        }
        revoked.then_some(())
    });
    assert!(instance(&hub, &node, first.pid()).is_none());
    assert!(instance(&hub, &node, second.pid()).is_none());
}

/// A project `init.lua` that logs each turn's start and end with the session it is about, in
/// that session's directory. Writes take turns, so the log ends up holding every line.
fn turn_recorder() -> String {
    format!(
        r#"
local recorded = {{}}
local writes = caudra.async.semaphore(1)
caudra.api.create_autocmd({{ "{TURN_START}", "{TURN_END}" }}, {{
    callback = function(ev)
        table.insert(recorded, ev.event .. " " .. ev.data.session_id)
        local log = caudra.fs.abspath("{TURN_LOG}")
        caudra.async.run(function()
            local permit = writes:acquire()
            caudra.fs.atomic_write(log, table.concat(recorded, "\n"))
            permit:release()
        end)
    end,
}})
"#
    )
}

#[test]
fn a_prompt_submit_autocmd_fires_once_in_the_tabs_session() {
    if env::var(ROLE).as_deref() == Ok("tui") {
        let cli = Cli::try_parse_from([
            "caudra",
            "--model",
            MODEL,
            "--no-commands",
            "--prompt",
            PROMPT,
        ])
        .unwrap();
        cmd::dispatch(cli, Startup::load(), &mut HeldToExit::default()).unwrap();
        return;
    }
    let Ok(pair) = native_pty_system().openpty(PtySize {
        rows: 40,
        cols: 140,
        pixel_width: 0,
        pixel_height: 0,
    }) else {
        eprintln!("{NO_PTY}");
        return;
    };
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let home = private_dir();
    for directory in ["home", "state", "data", "cache", "tmp"] {
        mkdir(&home.path().join(directory));
    }
    let provider = fake_provider(&runtime);
    let (config, cwd) = configure(
        home.path(),
        "autocmd",
        &home.path().join("browser"),
        &provider,
        false,
        Some(&turn_recorder()),
    );
    let (wake, changed) = flume::bounded(1);
    let check = Check {
        until: Instant::now() + TEST_BUDGET,
        wake: changed,
    };
    let mut tui = Tui::spawn(pair, home.path(), &config, &cwd, wake);
    let log = cwd.join(TURN_LOG);
    let ended = |turns: usize| {
        let text = fs::read_to_string(&log).ok()?;
        let ends = text.lines().filter(|line| line.starts_with(TURN_END));
        (ends.count() >= turns).then_some(text)
    };
    check.wait("the startup prompt's turn ended", || ended(1));
    tui.command(PROMPT);
    let recorded = check.wait("the typed prompt's turn ended", || ended(PROMPTS));
    let state = StateDir::from_path(home.path().join("state").join(NAMESPACE));
    let session = check.wait("the tab's session saved", || {
        let sessions = SessionDatabase::open_read_only(&state)
            .ok()?
            .local_session_locations()
            .ok()?;
        (sessions.len() == 1).then(|| sessions[0].id.to_string())
    });
    let expected: Vec<_> = (0..PROMPTS)
        .flat_map(|_| [TURN_START, TURN_END])
        .map(|event| format!("{event} {session}"))
        .collect();
    assert_eq!(
        recorded.lines().collect::<Vec<_>>(),
        expected,
        "{FIRED_ONCE_PER_PROMPT}"
    );
}

fn session_ids(state: &StateDir) -> Option<Vec<String>> {
    Some(
        SessionDatabase::open_read_only(state)
            .ok()?
            .local_session_locations()
            .ok()?
            .into_iter()
            .map(|location| location.id.to_string())
            .collect(),
    )
}

fn git(cwd: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// Asks for a new worktree on `branch`, confirms it once `settled`, and waits until the UI is
/// back, saying whether the session moved. The TUI must outlive the change.
fn new_worktree(
    tui: &mut Tui,
    check: &Check,
    branch: &str,
    settled: impl FnMut() -> Option<()>,
) -> bool {
    tui.command(&format!("/worktree new {branch}"));
    check.wait("the new worktree form", || {
        tui.output().contains(NEW_WORKTREE).then_some(())
    });
    check.wait("the form settled", settled);
    tui.screen.lock().unwrap().clear();
    tui.send(ENTER);
    check.wait("the UI back after the worktree change", || {
        assert!(
            tui.child.try_wait().unwrap().is_none(),
            "{WORKTREE_KEEPS_THE_TUI}"
        );
        let screen = tui.output();
        if screen.contains(MOVED) {
            Some(true)
        } else {
            screen.contains(MOVE_FAILED).then_some(false)
        }
    })
}

/// A fresh tab whose draft wrote its record, which emptying it dropped again, goes through
/// a worktree change, saves its first prompt, and goes through another, all in one TUI.
#[test]
fn a_fresh_tab_saves_and_moves_after_a_worktree_change() {
    if env::var(ROLE).as_deref() == Ok("tui") {
        let cli = Cli::try_parse_from(["caudra", "--model", MODEL, "--no-commands"]).unwrap();
        cmd::dispatch(cli, Startup::load(), &mut HeldToExit::default()).unwrap();
        return;
    }
    let Ok(pair) = native_pty_system().openpty(PtySize {
        rows: 40,
        cols: 140,
        pixel_width: 0,
        pixel_height: 0,
    }) else {
        eprintln!("{NO_PTY}");
        return;
    };
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let home = private_dir();
    for directory in ["home", "state", "data", "cache", "tmp"] {
        mkdir(&home.path().join(directory));
    }
    let provider = fake_provider(&runtime);
    let (config, cwd) = configure(
        home.path(),
        "worktree",
        &home.path().join("browser"),
        &provider,
        false,
        Some(&turn_recorder()),
    );
    git(&cwd, &["init", "--quiet", "--initial-branch=main"]);
    git(
        &cwd,
        &[
            "-c",
            "user.email=caudra@example.com",
            "-c",
            "user.name=Caudra",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--allow-empty",
            "--message",
            "initial",
        ],
    );
    let (wake, changed) = flume::bounded(1);
    let check = Check {
        until: Instant::now() + TEST_BUDGET,
        wake: changed,
    };
    let mut tui = Tui::spawn(pair, home.path(), &config, &cwd, wake);
    let state = StateDir::from_path(home.path().join("state").join(NAMESPACE));
    check.wait("the composer", || {
        tui.output().contains(MODEL).then_some(())
    });
    tui.send(&format!("\x1b[200~{DRAFT}\x1b[201~"));
    let session = check.wait("the draft's record", || {
        session_ids(&state)?.into_iter().next()
    });

    new_worktree(&mut tui, &check, FIRST_BRANCH, || {
        session_ids(&state)?.is_empty().then_some(())
    });
    tui.command(PROMPT);
    let log = cwd.join(TURN_LOG);
    check.wait("the prompt's turn ended", || {
        fs::read_to_string(&log)
            .ok()?
            .lines()
            .any(|line| line.starts_with(TURN_END))
            .then_some(())
    });
    check.wait("the tab's record after its prompt", || {
        session_ids(&state)?.contains(&session).then_some(())
    });

    assert!(new_worktree(&mut tui, &check, SECOND_BRANCH, || Some(())));
}

/// Lets the TUIs `config` configures link to the server of their own state.
fn link_locally(config: &Path) {
    let file = config.join(NAMESPACE).join("caudra.toml");
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace(NO_AUTO_LOCAL, AUTO_LOCAL)).unwrap();
}

/// Whether the node of process `pid` is linked and showed the hub a session.
fn announced(hub: &Hub, pid: u32) -> bool {
    hub.json(Method::GET, super::NODES_PATH, None)
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["sessions"]["total"].as_u64() > Some(0))
        .filter_map(|node| node["instances"].as_array())
        .flatten()
        .any(|instance| instance["pid"] == pid)
}

/// Whether `screen` drew `prompt` and its reply. The reply's words are matched one by one,
/// since a redraw skips the cells between them that already held a blank.
fn shows_transcript(screen: &str, prompt: &str) -> bool {
    screen.contains(prompt) && REPLY.split(' ').all(|word| screen.contains(word))
}

/// Attaches `tui` to `address`, detaches, and attaches and detaches again. The tab shows
/// `prompt` and its reply each time it opens.
fn attached_twice(tui: &mut Tui, check: &Check, address: &str, prompt: &str) {
    for _ in 0..2 {
        tui.command(&format!("/attach {address}"));
        check.wait("the attached session's transcript", || {
            shows_transcript(&tui.output(), prompt).then_some(())
        });
        tui.command("/detach");
        check.wait("the remote tab detached", || {
            tui.output().contains(DETACHED).then_some(())
        });
    }
}

/// A TUI attaches a session on each kind of host, detaches, and attaches again to the same
/// transcript. The server relays sessions that run on another TUI's embedded host on its own
/// machine and on a paired node. The paired node's own TUI attaches to nothing through the
/// server. Once the TUI on the server's machine moves its session to the server, it opens there
/// in a remote tab of that TUI, and the server joins it on its own host for both TUIs.
#[test]
fn a_tui_attaches_detaches_and_attaches_again_to_each_kind_of_host() {
    if let Ok(role) = env::var(ROLE) {
        let mut args = match role.as_str() {
            SERVE_ROLE => vec!["caudra", "serve", "--port", "0"],
            _ => vec!["caudra", "--model", MODEL, "--no-plugins", "--no-commands"],
        };
        match role.as_str() {
            EMBEDDED_ROLE => args.extend(["--prompt", EMBEDDED_PROMPT]),
            REMOTE_ROLE => args.extend(["--prompt", REMOTE_PROMPT]),
            _ => {}
        }
        let cli = Cli::try_parse_from(args).unwrap();
        cmd::dispatch(cli, Startup::load(), &mut HeldToExit::default()).unwrap();
        return;
    }
    let pty = native_pty_system();
    let size = PtySize {
        rows: 40,
        cols: 140,
        pixel_width: 0,
        pixel_height: 0,
    };
    let Ok(mut ptys) = (0..4)
        .map(|_| pty.openpty(size))
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("{NO_PTY}");
        return;
    };
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let local = private_dir();
    let remote = private_dir();
    for root in [&local, &remote] {
        for directory in ["home", "state", "data", "cache", "tmp"] {
            mkdir(&root.path().join(directory));
        }
    }
    let provider = fake_provider(&runtime);
    let browser = local.path().join("browser");
    let configured = |root: &Path, role| configure(root, role, &browser, &provider, false, None);
    let (serve_config, serve_cwd) = configured(local.path(), SERVE_ROLE);
    let (attacher_config, attacher_cwd) = configured(local.path(), ATTACHER_ROLE);
    let (embedded_config, embedded_cwd) = configured(local.path(), EMBEDDED_ROLE);
    let (remote_config, remote_cwd) = configured(remote.path(), REMOTE_ROLE);
    link_locally(&attacher_config);
    link_locally(&embedded_config);
    let (wake, changed) = flume::bounded(1);
    let check = Check {
        until: Instant::now() + TEST_BUDGET,
        wake: changed,
    };

    let serve = Tui::spawn_as(
        SERVE_ROLE,
        ptys.pop().unwrap(),
        local.path(),
        &serve_config,
        &serve_cwd,
        wake.clone(),
    );
    check.wait("the server ready", || {
        serve.output().contains(READY_LINE).then_some(())
    });
    let local_state = StateDir::from_path(local.path().join("state").join(NAMESPACE));
    let Claim::Running(running) = Instance::claim(&local_state, super::CLAIM_BUDGET).unwrap()
    else {
        panic!("{NOT_SERVING}");
    };
    let mut hub = Hub::signed_in(&running.login_url, None);
    hub.http = super::loopback_http(Some(IO_BUDGET));
    let remote_state = remote.path().join("state").join(NAMESPACE);
    mkdir(&remote_state);
    let remote_store = LinkStore::open(&remote_state).unwrap();
    let invitation = hub.json(Method::POST, super::INVITATIONS_PATH, None);
    pair_hub(
        &remote_store,
        invitation["urls"][0].as_str().unwrap(),
        Some(super::HUB_LABEL),
        true,
    )
    .unwrap();
    let pins = hub_lines(&remote_store).unwrap();
    let hub_key = pins.split_whitespace().next().unwrap();

    let mut embedded = Tui::spawn_as(
        EMBEDDED_ROLE,
        ptys.pop().unwrap(),
        local.path(),
        &embedded_config,
        &embedded_cwd,
        wake.clone(),
    );
    let mut paired = Tui::spawn_as(
        REMOTE_ROLE,
        ptys.pop().unwrap(),
        remote.path(),
        &remote_config,
        &remote_cwd,
        wake.clone(),
    );
    let remote_node = hub.until_linked();
    for host in [&embedded, &paired] {
        check.wait("the host's reply", || {
            host.output().contains(REPLY).then_some(())
        });
        check.wait("the host's session shown to the hub", || {
            announced(&hub, host.pid()).then_some(())
        });
    }
    let embedded_session = check.wait("the embedded host's session stored", || {
        session_ids(&local_state)?.into_iter().next()
    });
    let remote_state = StateDir::from_path(remote_state);
    let remote_session = check.wait("the paired node's session stored", || {
        session_ids(&remote_state)?.into_iter().next()
    });
    let mut attacher = Tui::spawn_as(
        ATTACHER_ROLE,
        ptys.pop().unwrap(),
        local.path(),
        &attacher_config,
        &attacher_cwd,
        wake,
    );
    check.wait("the attaching TUI linked and drawn", || {
        (attacher.output().contains(MODEL) && linked(&hub, attacher.pid())).then_some(())
    });

    let on_embedded = format!("{hub_key}/{embedded_session}");
    attached_twice(&mut attacher, &check, &on_embedded, EMBEDDED_PROMPT);
    let on_paired = format!("{remote_node}/{remote_session}");
    attached_twice(&mut attacher, &check, &on_paired, REMOTE_PROMPT);
    paired.command(&format!("/attach {on_embedded}"));
    check.wait(
        "the paired node's TUI told it attaches only on the hub's machine",
        || {
            let screen = paired.output();
            (screen.contains(ATTACH_FAILED)
                && NOT_ON_HUB
                    .rsplit(". ")
                    .next()
                    .is_some_and(|advice| screen.contains(advice)))
            .then_some(())
        },
    );

    embedded.command("/move-to-server");
    let landed = check.wait("the moved session opened in a remote tab", || {
        let screen = embedded.output();
        if screen.contains(ATTACH_FAILED) || screen.contains(SESSION_STAYS) {
            return Some(Err(screen));
        }
        shows_transcript(&screen, EMBEDDED_PROMPT).then_some(Ok(()))
    });
    assert!(landed.is_ok(), "{landed:?}");
    attached_twice(&mut attacher, &check, &on_embedded, EMBEDDED_PROMPT);
}

/// A server, and a TUI on the same machine running a session the hub shows, for a third TUI
/// to attach. Fields drop in order, so the TUIs stop before their provider and directory go.
struct OneHost {
    embedded: Tui,
    _serve: Tui,
    hub: Hub,
    check: Check,
    wake: Sender<()>,
    pty: Option<PtyPair>,
    attacher_config: PathBuf,
    attacher_cwd: PathBuf,
    _runtime: Runtime,
    local: TempDir,
}

impl OneHost {
    /// Plays the copy's `role`, attaching what [`ATTACH_ADDRESS`] names when it is set.
    fn play(role: &str) {
        let mut args = match role {
            SERVE_ROLE => vec!["caudra", "serve", "--port", "0"],
            _ => vec!["caudra", "--model", MODEL, "--no-plugins", "--no-commands"],
        };
        if role == EMBEDDED_ROLE {
            args.extend(["--prompt", EMBEDDED_PROMPT]);
        }
        let address = env::var(ATTACH_ADDRESS).ok();
        if let Some(address) = &address {
            args.extend(["--attach", address]);
        }
        let cli = Cli::try_parse_from(args).unwrap();
        cmd::dispatch(cli, Startup::load(), &mut HeldToExit::default()).unwrap();
    }

    /// `None` when PTYs are unavailable.
    fn start() -> Option<Self> {
        let pty = native_pty_system();
        let size = PtySize {
            rows: 40,
            cols: 140,
            pixel_width: 0,
            pixel_height: 0,
        };
        let Ok(mut ptys) = (0..3)
            .map(|_| pty.openpty(size))
            .collect::<Result<Vec<_>, _>>()
        else {
            eprintln!("{NO_PTY}");
            return None;
        };
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let local = private_dir();
        for directory in ["home", "state", "data", "cache", "tmp"] {
            mkdir(&local.path().join(directory));
        }
        let provider = fake_provider(&runtime);
        let browser = local.path().join("browser");
        let configured = |role| configure(local.path(), role, &browser, &provider, false, None);
        let (serve_config, serve_cwd) = configured(SERVE_ROLE);
        let (attacher_config, attacher_cwd) = configured(ATTACHER_ROLE);
        let (embedded_config, embedded_cwd) = configured(EMBEDDED_ROLE);
        link_locally(&attacher_config);
        link_locally(&embedded_config);
        let (wake, changed) = flume::bounded(1);
        let check = Check {
            until: Instant::now() + TEST_BUDGET,
            wake: changed,
        };

        let serve = Tui::spawn_as(
            SERVE_ROLE,
            ptys.pop().unwrap(),
            local.path(),
            &serve_config,
            &serve_cwd,
            wake.clone(),
        );
        check.wait("the server ready", || {
            serve.output().contains(READY_LINE).then_some(())
        });
        let local_state = StateDir::from_path(local.path().join("state").join(NAMESPACE));
        let Claim::Running(running) = Instance::claim(&local_state, super::CLAIM_BUDGET).unwrap()
        else {
            panic!("{NOT_SERVING}");
        };
        let mut hub = Hub::signed_in(&running.login_url, None);
        hub.http = super::loopback_http(Some(IO_BUDGET));
        let embedded = Tui::spawn_as(
            EMBEDDED_ROLE,
            ptys.pop().unwrap(),
            local.path(),
            &embedded_config,
            &embedded_cwd,
            wake.clone(),
        );
        check.wait("the host's reply", || {
            embedded.output().contains(REPLY).then_some(())
        });
        check.wait("the host's session shown to the hub", || {
            announced(&hub, embedded.pid()).then_some(())
        });
        Some(Self {
            _runtime: runtime,
            local,
            _serve: serve,
            embedded,
            hub,
            check,
            wake,
            pty: ptys.pop(),
            attacher_config,
            attacher_cwd,
        })
    }

    /// The address of the embedded TUI's session, under the node the hub lists it by.
    fn address(&self) -> String {
        let node = self.check.wait("the embedded TUI's node", || {
            self.hub
                .json(Method::GET, super::NODES_PATH, None)
                .as_array()?
                .iter()
                .find(|node| {
                    node["instances"].as_array().is_some_and(|instances| {
                        instances
                            .iter()
                            .any(|instance| instance["pid"] == self.embedded.pid())
                    })
                })?["id"]
                .as_str()
                .map(str::to_owned)
        });
        let state = StateDir::from_path(self.local.path().join("state").join(NAMESPACE));
        let session = self.check.wait("the embedded TUI's session stored", || {
            session_ids(&state)?.into_iter().next()
        });
        format!("{node}/{session}")
    }

    /// The attaching TUI, started with `vars` in its environment, once it linked.
    fn attacher(&mut self, vars: &[(&str, &str)]) -> Tui {
        let attacher = Tui::spawn_with(
            ATTACHER_ROLE,
            vars,
            self.pty.take().unwrap(),
            self.local.path(),
            &self.attacher_config,
            &self.attacher_cwd,
            self.wake.clone(),
        );
        self.check.wait("the attaching TUI linked", || {
            linked(&self.hub, attacher.pid()).then_some(())
        });
        attacher
    }
}

/// A TUI's bare `/attach` lists the session another TUI on the same machine runs, under the
/// node that runs it, and choosing it opens that session's transcript in a remote tab.
#[test]
fn a_tui_finds_a_session_in_the_attach_picker_and_attaches_to_it() {
    if let Ok(role) = env::var(ROLE) {
        return OneHost::play(&role);
    }
    let Some(mut host) = OneHost::start() else {
        return;
    };
    let mut attacher = host.attacher(&[]);
    host.check.wait("the attaching TUI drawn", || {
        attacher.output().contains(MODEL).then_some(())
    });

    attacher.command("/attach");
    host.check.wait("the attach picker", || {
        PICKER_TITLE
            .split(' ')
            .all(|word| attacher.output().contains(word))
            .then_some(())
    });
    attacher.send(ENTER);

    host.check.wait("the chosen session's transcript", || {
        shows_transcript(&attacher.output(), EMBEDDED_PROMPT).then_some(())
    });
}

/// `caudra --attach` opens the session another TUI on the same machine runs in a remote tab
/// as it starts, and `/detach` closes only that tab.
#[test]
fn a_tui_started_with_attach_opens_the_session_in_a_remote_tab() {
    if let Ok(role) = env::var(ROLE) {
        return OneHost::play(&role);
    }
    let Some(mut host) = OneHost::start() else {
        return;
    };
    let address = host.address();

    let mut attacher = host.attacher(&[(ATTACH_ADDRESS, &address)]);

    host.check.wait("the attached session's transcript", || {
        shows_transcript(&attacher.output(), EMBEDDED_PROMPT).then_some(())
    });
    attacher.command("/detach");
    host.check.wait("the remote tab detached", || {
        attacher.output().contains(DETACHED).then_some(())
    });
}

#[test_case(&[b"\x1b[c"], 1 ; "whole_request")]
#[test_case(&[b"probe\x1b[", b"c\x1b[c"], 2 ; "request_split_across_reads")]
#[test_case(&[b"\x1b", b"[", b"c"], 1 ; "request_split_byte_by_byte")]
#[test_case(&[b"\x1b[c", b"c"], 1 ; "answered_request_is_not_counted_again")]
#[test_case(&[b"\x1b[?62;22c\x1b[0m"], 0 ; "no_request")]
fn device_attribute_requests_are_counted_once(reads: &[&[u8]], expected: usize) {
    let mut pending = Vec::new();
    let requests: usize = reads
        .iter()
        .map(|bytes| device_attribute_requests(&mut pending, bytes))
        .sum();
    assert_eq!(requests, expected);
}
