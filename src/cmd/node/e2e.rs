//! A hub driving a real ACP host on a linked node: the node is built as
//! `caudra node` builds it, with a scripted model behind its sessions, and
//! the hub is `caudra serve`'s server, driven over its API as a browser
//! does. Each test runs in a child copy of this binary whose directories are
//! fresh, because a session's store resolves from the process's own.

mod messaging;
mod tui;
mod tui_stack;

use std::env;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use caudra_acp::AcpParams;
use caudra_agent::peers::{self, PeerHost, PeerStatus};
use caudra_agent::prompt::TITLE_SYSTEM;
use caudra_agent::tools::SHELL_TOOL_NAME;
use caudra_agent::worktree::Backend;
use caudra_config::{Feature, FeatureFlags, MessagingConfig, WorktreesConfig};
use caudra_providers::model::Model;
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    AgentError, CacheKey, ContentBlock, Message as ModelMessage, ModelInfo, ProviderEvent,
    RequestOptions, Role, StopReason, StreamResponse, TokenUsage,
};
use caudra_serve::{
    Access, AcpConnector, AcpInput, AcpOutput, AcpStopError, Claim, HeadlessNode, HostClaim,
    HostSessions, Instance, LOGIN_CODE_FIELD, LOGIN_FRAGMENT, LOGIN_PATH, LinkStore, ListedSession,
    NodeLabel, Projects, Server, StatusFeed, TerminalSessions, pair_hub,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::log;
use caudra_storage::sessions::OpenSession;
use caudra_terminal_host::status::PaneState;
use clap::Parser;
use flume::{Receiver, Sender};
use futures_util::{SinkExt, StreamExt};
use isahc::config::Configurable;
use isahc::http::header::{AUTHORIZATION, CONTENT_TYPE, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use isahc::http::{Method, Request, StatusCode};
use isahc::{HttpClient, ReadResponseExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::runtime::{Builder, Runtime};
use tokio::time;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, client_async};
use tracing::Level;

use super::node_parts;
use crate::cli::Cli;
use crate::cmd::acp;
use crate::cmd::serve::listed_sessions;
use crate::docs;
use crate::setup;

const CHILD_ENV: &str = "CAUDRA_NODE_E2E_CHILD";
const CAUDRA_ENV_PREFIX: &str = "CAUDRA_";
const HOME_ENV: &str = "HOME";
const ISOLATED_DIRS: [&str; 4] = [
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
];
/// Lets the real provider resolve before the script replaces it; nothing is
/// sent with it.
const API_KEY_ENV: &str = "OPENAI_API_KEY";
const FAKE_API_KEY: &str = "sk-e2e-never-sent";
const MODEL_SPEC: &str = "openai/gpt-5.6-sol";
const ONE_PASSED: &str = "1 passed";
const PRIVATE_DIR_MODE: u32 = 0o700;
const WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(20);
const CLAIM_BUDGET: Duration = Duration::from_secs(10);
const LOOPBACK: [u8; 4] = [127, 0, 0, 1];
const ANY_PORT: u16 = 0;
const HTTP_SCHEME: &str = "http://";
const WEBSOCKET_SCHEME: &str = "ws://";
const BEARER: &str = "Bearer ";
const TOKEN_FIELD: &str = "token";
const TICKET_FIELD: &str = "ticket";
const ID_FIELD: &str = "id";
const KIND_FIELD: &str = "kind";
const ONLINE_FIELD: &str = "online";
const REMOTE_KIND: &str = "remote";
const JSON_TYPE: &str = "application/json";
const NODES_PATH: &str = "/api/nodes";
const INVITATIONS_PATH: &str = "/api/nodes/invitations";
const NODES_PREFIX: &str = "/api/n/";
const ACP_PATH: &str = "/api/acp?node=";
const ACP_TICKET_PATH: &str = "/api/acp/ticket";
const ACP_PROTOCOL: &str = "caudra.acp";
const TERMINAL_PROTOCOL: &str = "caudra.terminal";
const CONTROL_TAG: u8 = 0x00;
const INPUT_TAG: u8 = 0x01;
const TERMINAL_CLIENT: &str = "node-e2e";
const FIRST_INPUT: u64 = 1;
const RAW_MODE: &str = "raw";
const TICKET_PROTOCOL_PREFIX: &str = "caudra.ticket.";
const PROTOCOL_VERSION: u64 = 1;
const INITIALIZE: &str = "initialize";
const NEW_SESSION: &str = "session/new";
const LOAD_SESSION: &str = "session/load";
const PROMPT: &str = "session/prompt";
const UPDATE: &str = "session/update";
const REQUEST_PERMISSION: &str = "session/request_permission";
const ALLOW_ONCE: &str = "allow_once";
const SELECTED: &str = "selected";
const USER_CHUNK: &str = "user_message_chunk";
const AGENT_CHUNK: &str = "agent_message_chunk";
const END_TURN: &str = "end_turn";
const WRITE_ID: &str = "write-1";
const INPUT_TOKENS: u64 = 120;
const OUTPUT_TOKENS: u64 = 8;
const NODE_NAME: &str = "gpu-01";
const HUB_LABEL: &str = "home";
const ROOT_DIRECTORY: &str = "root";
const PROJECT_DIRECTORY: &str = "project";
const WRITTEN_FILE: &str = "written.txt";
const WRITTEN: &str = "written by the agent on the node";
const TYPED_FILE: &str = "typed.log";
const TYPED: &str = "typed through the hub";
const ENTER: &str = "\n";
const FIRST_PROMPT: &str = "Write the file.";
const WROTE: &str = "The file is written.";
const CUT_PROMPT: &str = "Answer after the link drops.";
const ANSWERED_LATE: &str = "An answer the link was down for.";
const LAST_PROMPT: &str = "Answer on the new link.";
const DONE: &str = "Done.";
/// The model's requests for the first prompt: the call, then its answer.
const FIRST_TURN_REQUESTS: usize = 2;
/// The model's requests once the link came back: the last prompt's alone,
/// since the prompt the link dropped under is never sent again.
const LAST_TURN_REQUESTS: usize = 1;
const NEVER_ONLINE: &str = "the hub never listed the node as linked";
const NEVER_ANSWERED: &str = "the socket never answered in time";
const NEVER_ASKED: &str = "the agent never asked the model";
const NEVER_TYPED: &str = "the terminal never wrote what was typed";
const ASKED_AGAIN: &str = "the node's agent ran a prompt again after the link came back";
/// How much of the hub's log a request it failed shows.
const SERVER_LOG_LINES: usize = 20;
const SERVER_LOG_FLUSH: Duration = Duration::from_secs(5);
const RUNTIME_ENV: &str = "XDG_RUNTIME_DIR";
/// Where a child keeps its peer sockets: `/tmp` rather than the temporary
/// directory, whose longer path could push a socket past its length limit
/// and send peers back to the shared default.
const RUNTIME_PARENT: &str = "/tmp";
/// Where the hub's own terminals list their sessions, under its state.
const TERMINALS_DIRECTORY: &str = "peers";
const EVENTS_PATH: &str = "/api/events";
const EVENT_LINE: &str = "event: ";
const DATA_LINE: &str = "data: ";
const SNAPSHOT_EVENT: &str = "snapshot";
const SESSION_FIELD: &str = "session";
const SHOWN_TITLE: &str = "a terminal's session";
const NEVER_SNAPSHOT: &str = "the event stream ended before its snapshot";
const OUTSIDE_LISTED: &str = "the hub listed a terminal session from outside its own state";
const INSIDE_UNLISTED: &str = "the hub missed a terminal session under its own state";

/// What the hub logged in a process that installs no logging of its own.
static SERVER_LOG: OnceLock<Mutex<Vec<u8>>> = OnceLock::new();

struct KeptServerLog;

impl Write for KeptServerLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        SERVER_LOG
            .get_or_init(Mutex::default)
            .lock()
            .unwrap()
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Keeps the warnings and errors the hub logs in a process that installs
/// no logging of its own, so a request it fails says why.
fn keep_server_log() {
    SERVER_LOG.get_or_init(Mutex::default);
    let _ = tracing_subscriber::fmt()
        .with_writer(|| KeptServerLog)
        .with_ansi(false)
        .with_max_level(Level::WARN)
        .try_init();
}

/// The last lines the hub logged: those [`keep_server_log`] kept, else
/// this process's log file once its sink has drained.
fn server_log() -> String {
    let logged = match SERVER_LOG.get() {
        Some(kept) => String::from_utf8_lossy(&kept.lock().unwrap()).into_owned(),
        None => {
            log::flush_blocking(SERVER_LOG_FLUSH);
            log::tail_dir()
                .and_then(|dir| fs::read_to_string(log::file_path(&dir, 0)).ok())
                .unwrap_or_default()
        }
    };
    let lines: Vec<&str> = logged.lines().collect();
    lines[lines.len().saturating_sub(SERVER_LOG_LINES)..].join("\n")
}

/// Runs `scenario` in a child copy of this test binary, so nothing it stores
/// reaches the machine's own directories.
pub(in crate::cmd) fn isolated(scenario: impl FnOnce()) {
    if env::var_os(CHILD_ENV).is_some() {
        return scenario();
    }
    let name = thread::current()
        .name()
        .expect("libtest names each test's thread")
        .to_owned();
    let home = private_dir();
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", &name, "--nocapture"])
        .current_dir(home.path())
        .env(HOME_ENV, home.path())
        .env(CHILD_ENV, "1")
        .env(API_KEY_ENV, FAKE_API_KEY);
    for (variable, _) in env::vars_os() {
        if variable
            .to_str()
            .is_some_and(|name| name.starts_with(CAUDRA_ENV_PREFIX))
        {
            command.env_remove(variable);
        }
    }
    for dir in ISOLATED_DIRS {
        let path = home.path().join(dir);
        DirBuilder::new()
            .mode(PRIVATE_DIR_MODE)
            .create(&path)
            .unwrap();
        command.env(dir, path);
    }
    let runtime = tempfile::Builder::new()
        .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
        .tempdir_in(RUNTIME_PARENT)
        .unwrap();
    command.env(RUNTIME_ENV, runtime.path());
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(ONE_PASSED),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn private_dir() -> TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
        .tempdir()
        .unwrap()
}

/// One model turn as the scripted model plays it.
enum Reply {
    Text(&'static str),
    /// Writes [`WRITTEN`] to [`WRITTEN_FILE`] with the real shell tool,
    /// whose redirect asks for permission.
    Write,
}

/// Plays the replies a test queued, one per request, waiting for the next
/// one when none is queued. A request for a title is answered at once.
struct ScriptedModel {
    replies: Receiver<Reply>,
    asked: Sender<()>,
}

impl Provider for ScriptedModel {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        _: &'a [ModelMessage],
        system: &'a str,
        _: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let reply = if system == TITLE_SYSTEM {
                Reply::Text(FIRST_PROMPT)
            } else {
                let _ = self.asked.send(());
                self.replies.recv_async().await.expect("the script ended")
            };
            let (content, stop_reason) = match reply {
                Reply::Text(text) => {
                    let _ = event_tx.send(ProviderEvent::TextDelta { text: text.into() });
                    (
                        ContentBlock::Text { text: text.into() },
                        StopReason::EndTurn,
                    )
                }
                Reply::Write => {
                    let command = format!("printf '{WRITTEN}\\n' > {WRITTEN_FILE}");
                    let input = json!({ "command": command });
                    let _ = event_tx.send(ProviderEvent::ToolUseStart {
                        id: WRITE_ID.into(),
                        name: SHELL_TOOL_NAME.into(),
                        source_ordinal: None,
                    });
                    let _ = event_tx.send(ProviderEvent::ToolInputDelta {
                        id: WRITE_ID.into(),
                        delta: input.to_string(),
                    });
                    let call = ContentBlock::ToolUse {
                        id: WRITE_ID.into(),
                        name: SHELL_TOOL_NAME.into(),
                        input,
                        thought_signature: None,
                    };
                    (call, StopReason::ToolUse)
                }
            };
            Ok(StreamResponse {
                message: ModelMessage {
                    role: Role::Assistant,
                    content: vec![content],
                    ..Default::default()
                },
                usage: TokenUsage {
                    input: INPUT_TOKENS,
                    output: OUTPUT_TOKENS,
                    ..Default::default()
                },
                stop_reason: Some(stop_reason),
                ..Default::default()
            })
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// The test's side of the scripted model.
struct Script {
    replies: Sender<Reply>,
    asked: Receiver<()>,
}

impl Script {
    /// Puts a scripted model behind every session `params` starts.
    fn behind(params: &mut AcpParams) -> Self {
        let (replies, queued) = flume::unbounded();
        let (asking, asked) = flume::unbounded();
        let model: Arc<dyn Provider> = Arc::new(ScriptedModel {
            replies: queued,
            asked: asking,
        });
        let resolve = Arc::clone(&params.runtime_resolver);
        params.runtime_resolver = Arc::new(move |cwd, stored| {
            let mut runtime = resolve(cwd, stored)?;
            runtime.provider = Some(Arc::clone(&model));
            Ok(runtime)
        });
        Self { replies, asked }
    }

    fn reply(&self, reply: Reply) {
        self.replies.send(reply).unwrap();
    }

    /// Waits until the agent asks the model for its next reply.
    fn asked(&self) {
        self.asked.recv_timeout(WAIT).expect(NEVER_ASKED);
    }

    /// How many times the agent asked the model since the last count.
    fn asked_since(&self) -> usize {
        self.asked.drain().count()
    }
}

/// The hub's own host, which this test never asks for a session.
struct NoSessions;

impl HostSessions for NoSessions {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        Some(Vec::new())
    }

    fn claim(&self, _: &Path) -> Option<HostClaim> {
        None
    }
}

impl AcpConnector for NoSessions {
    fn connect(&self, _: AcpInput, _: AcpOutput, _: usize, _: Option<String>) -> Option<u64> {
        None
    }

    fn shutdown(&self) -> Result<(), AcpStopError> {
        Ok(())
    }
}

/// The terminals that list their sessions under the hub's own state, so
/// none of this user's own sessions reach the hub's status.
struct HubTerminals(PathBuf);

impl HubTerminals {
    fn of(state: &StateDir) -> Self {
        let directory = terminals_directory(state);
        DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_DIR_MODE)
            .create(&directory)
            .unwrap();
        Self(directory)
    }
}

impl TerminalSessions for HubTerminals {
    fn listed(&self) -> Vec<ListedSession> {
        listed_sessions(smol::block_on(peers::list_sessions_in(self.0.clone())))
    }
}

fn terminals_directory(state: &StateDir) -> PathBuf {
    state.path().join(TERMINALS_DIRECTORY)
}

/// `caudra serve`'s server on `state`, with a browser signed in to it. `server` is `None` for
/// a server another process runs.
struct Hub {
    server: Option<Server>,
    address: SocketAddr,
    token: String,
    http: HttpClient,
}

impl Hub {
    fn start(state: &StateDir, port: u16) -> Self {
        Self::serving(state, port, Access::default())
    }

    /// [`Self::start`] answering as `access` says.
    fn serving(state: &StateDir, port: u16, access: Access) -> Self {
        let Claim::Won(instance) = Instance::claim(state, CLAIM_BUDGET).unwrap() else {
            panic!("another server holds the hub's state");
        };
        let host = Arc::new(NoSessions);
        let projects = Projects::new(
            state.clone(),
            Backend::select(&WorktreesConfig::default(), None),
            Arc::clone(&host) as Arc<dyn HostSessions>,
        );
        let server = instance
            .serve(
                SocketAddr::from((LOOPBACK, port)),
                access,
                host,
                projects,
                StatusFeed::new(Arc::new(HubTerminals::of(state))),
                docs::library,
            )
            .unwrap();
        let login = server.login_url().unwrap();
        Self::signed_in(&login, Some(server))
    }

    /// A browser signed in through the one-time `login` link of a running server.
    fn signed_in(login: &str, server: Option<Server>) -> Self {
        let (origin, code) = login.split_once(LOGIN_FRAGMENT).unwrap();
        let address = origin.strip_prefix(HTTP_SCHEME).unwrap().parse().unwrap();
        let http = HttpClient::builder().proxy(None).build().unwrap();
        let request = Request::post(format!("{origin}{LOGIN_PATH}"))
            .header(ORIGIN, origin)
            .header(CONTENT_TYPE, JSON_TYPE)
            .body(json!({ LOGIN_CODE_FIELD: code }).to_string())
            .unwrap();
        let signed_in: Value =
            serde_json::from_str(&http.send(request).unwrap().text().unwrap()).unwrap();
        Self {
            server,
            address,
            token: signed_in[TOKEN_FIELD].as_str().unwrap().to_owned(),
            http,
        }
    }

    fn send(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, String) {
        let request = Request::builder()
            .method(method)
            .uri(format!("{HTTP_SCHEME}{}{path}", self.address))
            .header(AUTHORIZATION, format!("{BEARER}{}", self.token))
            .header(ORIGIN, self.origin())
            .header(CONTENT_TYPE, JSON_TYPE)
            .body(body.map(|body| body.to_string()).unwrap_or_default())
            .unwrap();
        let mut reply = self.http.send(request).unwrap();
        (reply.status(), reply.text().unwrap())
    }

    fn origin(&self) -> String {
        format!("{HTTP_SCHEME}{}", self.address)
    }

    /// The sessions the first snapshot of the hub's event stream lists.
    fn snapshot_sessions(&self) -> Vec<String> {
        let request = Request::get(format!("{}{EVENTS_PATH}", self.origin()))
            .header(AUTHORIZATION, format!("{BEARER}{}", self.token))
            .header(ORIGIN, self.origin())
            .body(())
            .unwrap();
        let mut events = BufReader::new(self.http.send(request).unwrap().into_body());
        let mut event = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            assert!(events.read_line(&mut line).unwrap() > 0, "{NEVER_SNAPSHOT}");
            if let Some(name) = line.strip_prefix(EVENT_LINE) {
                event = name.trim_end().to_owned();
            } else if let Some(data) = line.strip_prefix(DATA_LINE)
                && event == SNAPSHOT_EVENT
            {
                let statuses: Vec<Value> = serde_json::from_str(data).unwrap();
                return statuses
                    .iter()
                    .map(|status| status[SESSION_FIELD].as_str().unwrap().to_owned())
                    .collect();
            }
        }
    }

    fn json(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, body) = self.send(method, path, body);
        if status.is_server_error() {
            panic!("{status}: {body}\nthe hub's log:\n{}", server_log());
        }
        assert!(status.is_success(), "{status}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    /// The id of the one remote node, once the hub lists it as linked.
    fn until_linked(&self) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            let nodes = self.json(Method::GET, NODES_PATH, None);
            let linked = nodes.as_array().unwrap().iter().find(|node| {
                node[KIND_FIELD] == REMOTE_KIND && node[ONLINE_FIELD] == Value::Bool(true)
            });
            if let Some(node) = linked {
                return node[ID_FIELD].as_str().unwrap().to_owned();
            }
            assert!(Instant::now() < deadline, "{NEVER_ONLINE}");
            thread::sleep(POLL);
        }
    }

    fn at(&self, node: &str, path: &str) -> String {
        format!("{NODES_PREFIX}{node}{path}")
    }

    /// The text of `file` in `worktree` of `node`, as the hub reads it.
    fn read(&self, node: &str, worktree: &str, file: &str) -> String {
        let path = self.at(node, &format!("/worktrees/{worktree}/read?path={file}"));
        let (status, body) = self.send(Method::GET, &path, None);
        if status == StatusCode::OK {
            body
        } else {
            String::new()
        }
    }

    fn socket(&self, runtime: &Runtime, path: &str, protocols: &str) -> Socket {
        let mut request = format!("{WEBSOCKET_SCHEME}{}{path}", self.address)
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
        headers.insert(ORIGIN, self.origin().parse().unwrap());
        runtime.block_on(async {
            let stream = TcpStream::connect(self.address).await.unwrap();
            client_async(request, stream).await.unwrap().0
        })
    }

    /// An ACP client of `node`, initialized, as a page this hub served.
    fn acp(&self, runtime: &Runtime, node: &str) -> Acp {
        let ticket = self.json(Method::POST, ACP_TICKET_PATH, None);
        let protocols = format!(
            "{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
            ticket[TICKET_FIELD].as_str().unwrap()
        );
        let socket = self.socket(runtime, &format!("{ACP_PATH}{node}"), &protocols);
        let mut acp = Acp { socket, next_id: 0 };
        acp.call(
            runtime,
            INITIALIZE,
            json!({ "protocolVersion": PROTOCOL_VERSION }),
        );
        acp
    }

    /// Opens a terminal on `node` in `cwd` that runs `command`, and connects
    /// to it.
    fn terminal(&self, runtime: &Runtime, node: &str, cwd: &Path, command: &str) -> Socket {
        let opened = self.json(
            Method::POST,
            &self.at(node, "/terminals"),
            Some(json!({ "cwd": cwd, "command": command })),
        );
        let terminal = &opened[ID_FIELD];
        let ticket = self.json(
            Method::POST,
            &self.at(node, &format!("/terminals/{terminal}/ticket")),
            None,
        );
        let protocols = format!(
            "{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
            ticket[TICKET_FIELD].as_str().unwrap()
        );
        let path = self.at(node, &format!("/terminals/{terminal}/connect"));
        let mut socket = self.socket(runtime, &path, &protocols);
        let hello = json!({ "hello": {
            "client": TERMINAL_CLIENT, "seq": FIRST_INPUT, "cursor": 0, "mode": RAW_MODE
        } });
        let frame = [&[CONTROL_TAG], hello.to_string().as_bytes()].concat();
        runtime.block_on(socket.send(Frame::binary(frame))).unwrap();
        socket
    }
}

type Socket = WebSocketStream<TcpStream>;

/// One ACP connection to a node through its hub.
struct Acp {
    socket: Socket,
    next_id: u64,
}

impl Acp {
    fn send(&mut self, runtime: &Runtime, frame: Value) {
        runtime
            .block_on(self.socket.send(Frame::text(frame.to_string())))
            .unwrap();
    }

    /// Sends request `method`, and answers its id.
    fn ask(&mut self, runtime: &Runtime, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(
            runtime,
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        );
        id
    }

    fn next(&mut self, runtime: &Runtime) -> Value {
        runtime.block_on(async {
            time::timeout(WAIT, async {
                loop {
                    match self.socket.next().await {
                        Some(Ok(Frame::Text(text))) => return serde_json::from_str(&text).unwrap(),
                        Some(Ok(_)) => {}
                        ended => panic!("the ACP socket ended: {ended:?}"),
                    }
                }
            })
            .await
            .expect(NEVER_ANSWERED)
        })
    }

    /// The frames heard until request `id` was answered, its answer last.
    /// Each permission the agent asks for is allowed once.
    fn until_answered(&mut self, runtime: &Runtime, id: u64) -> Vec<Value> {
        let mut heard = Vec::new();
        loop {
            let frame = self.next(runtime);
            if frame["method"] == REQUEST_PERMISSION {
                let allow = frame["params"]["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|option| option["kind"] == ALLOW_ONCE)
                    .unwrap()["optionId"]
                    .clone();
                let outcome = json!({ "outcome": SELECTED, "optionId": allow });
                self.send(
                    runtime,
                    json!({ "jsonrpc": "2.0", "id": frame["id"], "result": { "outcome": outcome } }),
                );
            }
            let answered = frame["id"] == id && frame.get("method").is_none();
            heard.push(frame);
            if answered {
                return heard;
            }
        }
    }

    fn call(&mut self, runtime: &Runtime, method: &str, params: Value) -> Vec<Value> {
        let id = self.ask(runtime, method, params);
        self.until_answered(runtime, id)
    }

    /// `heard`, then the frames heard until the agent said `text`, unless
    /// it said so in `heard`.
    fn until_said(&mut self, runtime: &Runtime, mut heard: Vec<Value>, text: &str) -> Vec<Value> {
        while !chunks(&heard, AGENT_CHUNK).iter().any(|said| said == text) {
            heard.push(self.next(runtime));
        }
        heard
    }
}

/// The texts of the `kind` chunks among `frames`.
fn chunks(frames: &[Value], kind: &str) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| frame["method"] == UPDATE)
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == kind)
        .filter_map(|update| update["content"]["text"].as_str())
        .map(str::to_owned)
        .collect()
}

fn answer(frames: &[Value]) -> &Value {
    &frames.last().unwrap()["result"]
}

fn git_init(project: &Path) {
    fs::create_dir_all(project).unwrap();
    let status = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(project)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Waits until `probe` answers `Some`, failing the test with `what` once
/// [`WAIT`] has passed.
fn eventually<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(POLL);
    }
}

#[test]
fn a_hub_drives_a_real_host_on_its_node_and_a_dropped_link_replays_nothing() {
    isolated(|| {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let hub_state_root = private_dir();
        let hub_state = StateDir::from_path(hub_state_root.path().canonicalize().unwrap());
        let mut hub = Hub::start(&hub_state, ANY_PORT);
        let storage = StateDir::resolve().unwrap();
        let store = LinkStore::open(storage.persistent_path()).unwrap();
        let invitation = hub.json(Method::POST, INVITATIONS_PATH, None);
        pair_hub(
            &store,
            invitation["urls"][0].as_str().unwrap(),
            Some(HUB_LABEL),
        )
        .unwrap();
        let cli = Cli::try_parse_from(["caudra", "node"]).unwrap();
        let mut served = acp::prepare(
            Some(MODEL_SPEC),
            &cli,
            storage,
            setup::MODE_NODE,
            Instant::now(),
        )
        .unwrap();
        let script = Script::behind(&mut served.params);
        let node_home = private_dir();
        let root = node_home
            .path()
            .canonicalize()
            .unwrap()
            .join(ROOT_DIRECTORY);
        let project = root.join(PROJECT_DIRECTORY);
        git_init(&project);
        let (parts, _guards) = node_parts(
            served,
            vec![root],
            Vec::new(),
            NODE_NAME.parse::<NodeLabel>().ok(),
        )
        .unwrap();
        let node = HeadlessNode::start(store, parts).unwrap();
        let id = hub.until_linked();

        let mut acp = hub.acp(&runtime, &id);
        let created = acp.call(
            &runtime,
            NEW_SESSION,
            json!({ "cwd": project, "mcpServers": [] }),
        );
        let session = answer(&created)["sessionId"].clone();
        script.reply(Reply::Write);
        script.reply(Reply::Text(WROTE));
        let prompted = acp.call(
            &runtime,
            PROMPT,
            json!({ "sessionId": session, "prompt": [{ "type": "text", "text": FIRST_PROMPT }] }),
        );
        let asked_for_the_first = script.asked_since();
        let added = hub.json(
            Method::POST,
            &hub.at(&id, "/projects"),
            Some(json!({ "path": project })),
        );
        let worktree = added["worktrees"][0]["id"].as_str().unwrap().to_owned();
        let written = hub.read(&id, &worktree, WRITTEN_FILE);
        let mut terminal =
            hub.terminal(&runtime, &id, &project, &format!("exec cat > {TYPED_FILE}"));
        runtime
            .block_on(terminal.send(Frame::binary(
                [&[INPUT_TAG], format!("{TYPED}{ENTER}").as_bytes()].concat(),
            )))
            .unwrap();
        let typed = eventually(NEVER_TYPED, || {
            Some(hub.read(&id, &worktree, TYPED_FILE)).filter(|typed| !typed.is_empty())
        });

        acp.ask(
            &runtime,
            PROMPT,
            json!({ "sessionId": session, "prompt": [{ "type": "text", "text": CUT_PROMPT }] }),
        );
        script.asked();
        let port = hub.address.port();
        hub.server.take().unwrap().stop().unwrap();
        hub = Hub::start(&hub_state, port);
        assert_eq!(hub.until_linked(), id);
        script.reply(Reply::Text(ANSWERED_LATE));
        let mut again = hub.acp(&runtime, &id);
        let loaded = again.call(
            &runtime,
            LOAD_SESSION,
            json!({ "sessionId": session, "cwd": project, "mcpServers": [] }),
        );
        let loaded = again.until_said(&runtime, loaded, ANSWERED_LATE);
        script.reply(Reply::Text(DONE));
        let finished = again.call(
            &runtime,
            PROMPT,
            json!({ "sessionId": session, "prompt": [{ "type": "text", "text": LAST_PROMPT }] }),
        );
        let asked_after_the_cut = script.asked_since();
        let typed_after = hub.read(&id, &worktree, TYPED_FILE);
        node.stopper().cancel();
        let stopped = node.wait();

        assert_eq!(answer(&prompted)["stopReason"], END_TURN, "{prompted:?}");
        assert!(
            prompted
                .iter()
                .any(|frame| frame["method"] == REQUEST_PERMISSION),
            "{prompted:?}"
        );
        assert_eq!(asked_for_the_first, FIRST_TURN_REQUESTS);
        assert_eq!(chunks(&prompted, AGENT_CHUNK).concat(), WROTE);
        assert_eq!(written, format!("{WRITTEN}{ENTER}"));
        assert_eq!(typed, format!("{TYPED}{ENTER}"));
        assert_eq!(answer(&finished)["stopReason"], END_TURN, "{finished:?}");
        assert_eq!(asked_after_the_cut, LAST_TURN_REQUESTS, "{ASKED_AGAIN}");
        assert_eq!(typed_after, typed);
        assert_eq!(
            chunks(&loaded, USER_CHUNK),
            [FIRST_PROMPT, CUT_PROMPT],
            "{loaded:?}"
        );
        assert_eq!(chunks(&loaded, AGENT_CHUNK), [WROTE, ANSWERED_LATE]);
        assert!(stopped.is_ok(), "{stopped:?}");
    });
}

#[test]
fn the_hub_lists_only_the_terminals_under_its_own_state() {
    isolated(|| {
        let hub_state_root = private_dir();
        let hub_state = StateDir::from_path(hub_state_root.path().canonicalize().unwrap());
        let hub = Hub::start(&hub_state, ANY_PORT);
        let inside_host = PeerHost::listed_in(terminals_directory(&hub_state)).unwrap();
        let outside_host = PeerHost::start_listed(
            FeatureFlags::NONE.with(Feature::Serve),
            &MessagingConfig::default(),
        )
        .unwrap()
        .unwrap();
        let inside = SessionId::generate();
        let outside = SessionId::generate();
        let _shown: Vec<_> = [(&inside_host, inside), (&outside_host, outside)]
            .into_iter()
            .map(|(host, session)| {
                let mut presence = host.show(session).unwrap();
                presence.report(
                    SHOWN_TITLE,
                    hub_state.path(),
                    PeerStatus::new(PaneState::Idle, Vec::new(), 0),
                );
                presence
            })
            .collect();

        let listed = hub.snapshot_sessions();

        assert!(!listed.contains(&outside.to_string()), "{OUTSIDE_LISTED}");
        assert!(listed.contains(&inside.to_string()), "{INSIDE_UNLISTED}");
    });
}
