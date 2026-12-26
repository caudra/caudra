//! Local chats over the same ticketed ACP socket as the web client.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{self, Command, Stdio};

use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
use caudra_config::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT};
use caudra_storage::StateDir;
use caudra_storage::sessions::{SESSIONS_DB_LOCK_FILE, SessionDatabase, SessionLease};
use futures_util::{SinkExt, StreamExt};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;
use tokio::net::{TcpListener, TcpStream as SocketStream};
use tokio::runtime::Runtime;
use tokio::time;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use wait_timeout::ChildExt;

use super::{
    BINARY, Browser, CONFIG_HOME, EXIT_TIMEOUT, Home, NAMESPACE, OWNER_ONLY, READY_LINE, Restart,
    SERVE_ANY_PORT, Server, WAIT, eventually,
};

const HOSTS: &str = "/api/session-hosts";
const ACP_TICKET: &str = "/api/acp/ticket";
const NODE_ACP: &str = "/api/acp?node=";
const SELF_NODE: &str = "self";
const ACP_PROTOCOL: &str = "caudra.acp";
const INITIALIZE: u64 = 1;
const OPEN: u64 = 2;
pub(super) const TURN: u64 = 3;
const LIST: u64 = 4;
const OBSERVE: u64 = 5;
const DELETE: u64 = 6;
const SESSION_DELETE: &str = "session/delete";
const HOLDERS: &str = "[serve]\nsession_holders = true";
const PROMPT: &str = "Tell me when the server is back.";
const BEFORE: &str = "Still here";
const AFTER: &str = ", same turn.";
const RUNNING: &str = "running";
const STOPPED: &str = "Session host stopped. Start the host to continue.";
const START: &str = "start";
const STOP: &str = "stop";
const RESTART: &str = "restart";
const BUSY: &str = "busy";
const STOP_IDLE: [&str; 4] = ["serve", "sessions", "stop", "--idle"];
const NEVER_IDLE: &str = "session stayed busy after the last provider chunk";
const RESTART_PATH: &str = "/api/restart";
const MIGRATE_PATH: &str = "/api/restart?migrate=true";
const MIGRATE_CLI: [&str; 3] = ["serve", RESTART, "--migrate"];
const MIGRATION_OFFER: &str = "Database migration required.";
const MIGRATION_GATE: &str = "migration-required";
const PENDING_IDS: &str = "migration.prefixed_ids.pending";
const NEXT_BINARY: &str = r#"#!/bin/bash
if [[ $1 == __session-migration && -f "$2/migration-required" ]]; then
    echo migrate
    exit 0
fi
exec -a "$0" "${0%/*}/real" "$@"
"#;

struct Chats {
    server: Server,
    browser: Browser,
    home: Home,
}

impl Chats {
    fn command(home: &Home, args: &[&str]) -> Command {
        let mut command = home.caudra(args);
        command
            .env("HOME", home.0.path())
            .env("XDG_RUNTIME_DIR", home.0.path())
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null());
        command
    }

    fn new(provider: &TcpListener, enabled: bool) -> Self {
        Self::launch(Home::in_short_dir(), provider, enabled, BINARY.as_ref())
    }

    fn migrating(provider: &TcpListener) -> Self {
        let home = Home::in_short_dir();
        let wrapper = home.0.path().join("caudra");
        symlink(BINARY, home.0.path().join("real")).expect("real binary");
        fs::write(&wrapper, NEXT_BINARY).expect("migration probe wrapper");
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(OWNER_ONLY)).expect("executable");
        let chats = Self::launch(home, provider, true, &wrapper);
        fs::write(chats.home.state().join(MIGRATION_GATE), []).expect("gate migration probe");
        chats
    }

    fn launch(home: Home, provider: &TcpListener, enabled: bool, binary: &Path) -> Self {
        let config = home.0.path().join(CONFIG_HOME).join(NAMESPACE);
        let address = provider.local_addr().expect("mock address");
        let version = PROVIDERS_FORMAT.latest;
        fs::write(
            config.join(PROVIDERS_FILE),
            format!(
                r#"version = {version}
[scripted]
protocol = "openai"
base_url = "http://{address}/v1"
api_key = "local-test-only"
discover_models = false
[[scripted.models]]
id = "scripted"
context_window = 128000
max_output_tokens = 4096
"#
            ),
        )
        .expect("mock provider");
        let holders = if enabled { HOLDERS } else { "" };
        fs::write(
            config.join(CONFIG_FILE),
            format!(
                r#"version = {CONFIG_VERSION}
[provider]
default_model = "scripted/scripted"
allowed_models = ["scripted/*"]
[models]
refresh = false
[telemetry]
enabled = false
[agent]
generate_titles = false
summarize_memory = false
{holders}
"#
            ),
        )
        .expect("chat config");
        let mut command = Self::command(&home, &SERVE_ANY_PORT);
        command.arg0(binary);
        let (server, browser) = home.started(command, None);
        Self {
            server,
            browser,
            home,
        }
    }

    fn restart(&mut self, how: Restart) {
        self.home
            .restart(how, &mut self.server, &mut self.browser, |args| {
                Self::command(&self.home, args)
            });
    }

    fn enable(&mut self) {
        let config = self.home.0.path().join(CONFIG_HOME).join(NAMESPACE);
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(config.join(CONFIG_FILE))
            .expect("chat config");
        writeln!(file, "{HOLDERS}").expect("enable session holders");
        self.restart(Restart::Replace);
    }

    fn hosts(&self) -> Value {
        self.browser.json(Method::GET, HOSTS, None)
    }

    fn unhosted(&self, session: &str) {
        let status = self.hosts();
        let rows = status["hosts"].as_array().expect("hosts");
        assert!(rows.iter().all(|row| row["session"] != session), "{status}");
    }

    fn external_reader(&self) -> fs::File {
        let lock = fs::File::open(self.home.state().join(SESSIONS_DB_LOCK_FILE)).expect("DB lock");
        lock.try_lock_shared().expect("shared DB lock");
        lock
    }

    fn refused_restart(&self, path: &str) -> String {
        let (status, reason) = self.browser.send(Method::POST, path, None);
        assert_eq!(status, StatusCode::CONFLICT, "{reason}");
        reason
    }

    fn running(&self, session: &str, busy: bool) -> (u64, String) {
        let status = self.hosts();
        assert_eq!(status["enabled"], true);
        let host = entry(&status["hosts"], session);
        assert_eq!(host["state"], RUNNING, "{status}");
        assert_eq!(host[BUSY], busy, "{status}");
        assert!(status["build"].is_string(), "{status}");
        assert_eq!(host["build"], status["build"]);
        let pid = host["pid"].as_u64().expect("host pid");
        assert_ne!(pid, u64::from(self.server.child.id()));
        (
            pid,
            host["generation"].as_str().expect("generation").to_owned(),
        )
    }

    fn control(&self, action: &str, session: Option<&str>) -> Value {
        let body = match session {
            Some(id) => json!({"action": action, "session": id}),
            None => json!({"action": action, "idle": true}),
        };
        let reply = self.browser.json(Method::POST, HOSTS, Some(body));
        reply["results"].clone()
    }

    fn forced(&self, action: &str, session: &str) {
        let body = json!({"action": action, "session": session, "force": true});
        let reply = self.browser.json(Method::POST, HOSTS, Some(body));
        assert_eq!(reply["results"], json!([{"session": session}]));
    }

    fn applied(&self, action: &str, session: &str) {
        let results = self.control(action, Some(session));
        assert_eq!(results, json!([{"session": session}]));
    }
}

impl Drop for Chats {
    fn drop(&mut self) {
        // A non-interactive Ctrl+C closes even busy hosts. If Serve died during
        // replacement, use the offline command in this test's state directory.
        if matches!(self.server.child.try_wait(), Ok(None))
            && self.server.try_signal(libc::SIGINT)
            && matches!(self.server.child.wait_timeout(EXIT_TIMEOUT), Ok(Some(status)) if status.success())
        {
            return;
        }
        if let Ok(mut cleanup) = Self::command(&self.home, &STOP_IDLE).spawn()
            && !matches!(cleanup.wait_timeout(EXIT_TIMEOUT), Ok(Some(_)))
        {
            cleanup.kill().ok();
            cleanup.wait().ok();
        }
    }
}

fn entry<'a>(rows: &'a Value, session: &str) -> &'a Value {
    let mut matching = rows
        .as_array()
        .expect("sessions")
        .iter()
        .filter(|row| row["session"] == session);
    let row = matching
        .next()
        .unwrap_or_else(|| panic!("missing {session}: {rows}"));
    assert!(matching.next().is_none(), "duplicate {session}: {rows}");
    row
}

fn refused_busy(results: &Value, session: &str) {
    let row = entry(results, session);
    assert!(
        row["error"]
            .as_str()
            .is_some_and(|error| error.to_lowercase().contains(BUSY)),
        "{results}"
    );
}

pub(super) struct Acp<'a> {
    runtime: &'a Runtime,
    socket: WebSocketStream<SocketStream>,
    answer: String,
}

impl<'a> Acp<'a> {
    fn connect(runtime: &'a Runtime, chats: &Chats) -> Self {
        Self::signed_in(runtime, &chats.browser)
    }

    pub(super) fn signed_in(runtime: &'a Runtime, browser: &Browser) -> Self {
        Self::on(runtime, browser, SELF_NODE)
    }

    /// Chats with the machine `node` through the server that `browser` is signed in to.
    pub(super) fn on(runtime: &'a Runtime, browser: &Browser, node: &str) -> Self {
        let socket = browser.socket(
            runtime,
            ACP_TICKET,
            &format!("{NODE_ACP}{node}"),
            ACP_PROTOCOL,
        );
        let mut acp = Self {
            runtime,
            socket,
            answer: String::new(),
        };
        acp.send(
            INITIALIZE,
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        );
        acp.result(INITIALIZE);
        acp
    }

    fn create(&mut self, cwd: &Path) -> String {
        self.create_with(cwd, json!({}))
    }

    pub(super) fn create_with(&mut self, cwd: &Path, meta: Value) -> String {
        self.send(
            OPEN,
            "session/new",
            json!({"cwd": cwd, "mcpServers": [], "_meta": meta}),
        );
        self.result(OPEN)["sessionId"]
            .as_str()
            .expect("new session")
            .to_owned()
    }

    pub(super) fn load(&mut self, cwd: &Path, session: &str) -> Value {
        self.send(
            OPEN,
            "session/load",
            json!({"cwd": cwd, "sessionId": session, "mcpServers": []}),
        );
        self.until(|frame, _| frame["id"] == OPEN)
    }

    pub(super) fn begin(&mut self, session: &str, text: &str) {
        self.send(
            TURN,
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
        );
    }

    fn delete(&mut self, session: &str) -> Value {
        self.send(DELETE, SESSION_DELETE, json!({"sessionId": session}));
        self.until(|frame, _| frame["id"] == DELETE)
    }

    pub(super) fn send(&mut self, id: u64, method: &str, params: Value) {
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.runtime
            .block_on(self.socket.send(Message::text(frame.to_string())))
            .expect("send ACP");
    }

    pub(super) fn result(&mut self, id: u64) -> Value {
        let frame = self.until(|frame, _| frame["id"] == id);
        assert!(frame["result"].is_object(), "{frame}");
        frame["result"].clone()
    }

    pub(super) fn until(&mut self, done: impl Fn(&Value, &str) -> bool) -> Value {
        self.runtime.block_on(async {
            time::timeout(WAIT, async {
                loop {
                    let message = self
                        .socket
                        .next()
                        .await
                        .expect("ACP open")
                        .expect("ACP frame");
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let frame: Value = serde_json::from_str(&text).expect("ACP JSON");
                    let update = &frame["params"]["update"];
                    if update["sessionUpdate"] == "agent_message_chunk" {
                        self.answer
                            .push_str(update["content"]["text"].as_str().expect("text"));
                    }
                    if done(&frame, &self.answer) {
                        return frame;
                    }
                    assert!(frame["error"].is_null(), "{frame}");
                }
            })
            .await
            .expect("timed out waiting for ACP")
        })
    }
}

fn provider(runtime: &Runtime) -> TcpListener {
    runtime
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .expect("mock provider")
}

/// Accept exactly one completion. Closing the listener means only the original
/// HTTP stream can deliver the second half of the answer after replacement.
fn begin_answer(runtime: &Runtime, provider: TcpListener) -> TcpStream {
    let (mut stream, request) = loop {
        let (stream, _) = runtime
            .block_on(async { time::timeout(WAIT, provider.accept()).await })
            .expect("no completion request")
            .expect("accept");
        let mut stream = stream.into_std().expect("mock stream");
        stream.set_nonblocking(false).expect("blocking");
        if let Some(request) = completion(&mut stream) {
            break (stream, request);
        }
    };
    assert!(request.contains(PROMPT));
    chunk(
        &mut stream,
        json!({"role": "assistant", "content": BEFORE}),
        None,
    );
    stream
}

/// Reads the completion `stream` asks for, and starts the answer to it. A
/// request without a body, such as one that looks for open ports, asks for
/// none.
pub(super) fn completion(stream: &mut TcpStream) -> Option<String> {
    stream.set_read_timeout(Some(WAIT)).expect("timeout");
    let mut reader = BufReader::new(&*stream);
    let mut length = None;
    for line in reader.by_ref().lines() {
        let line = line.expect("HTTP header");
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse().expect("request length"));
        }
    }
    let mut body = vec![0; length?];
    reader.read_exact(&mut body).expect("completion");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
    )
    .expect("SSE headers");
    Some(String::from_utf8(body).expect("JSON"))
}

pub(super) fn chunk(stream: &mut TcpStream, delta: Value, finish: Option<&str>) {
    let event = json!({"id": "scripted", "object": "chat.completion.chunk", "model": "scripted",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    write!(stream, "data: {event}\n\n").expect("SSE chunk");
}

fn finish_answer(mut stream: TcpStream) {
    chunk(&mut stream, json!({"content": AFTER}), None);
    finish(stream, "stop");
}

pub(super) fn finish(mut stream: TcpStream, reason: &str) {
    chunk(&mut stream, json!({}), Some(reason));
    write!(stream, "data: [DONE]\n\n").expect("end stream");
}

#[test_case(Restart::InPlace ; "restart")]
#[test_case(Restart::Replace ; "replace")]
#[test_case(Restart::Kill ; "abrupt_kill")]
fn active_turn_survives_serve(restart: Restart) {
    let runtime = Runtime::new().expect("runtime");
    let listener = provider(&runtime);
    let mut chats = Chats::new(&listener, true);
    let mut original = Acp::connect(&runtime, &chats);
    let session = original.create(chats.home.0.path());
    let idle = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    original.begin(&session, PROMPT);
    let stream = begin_answer(&runtime, listener);
    original.until(|_, answer| answer == BEFORE);
    let active_host = chats.running(&session, true);
    let idle_host = chats.running(&idle, false);
    assert_ne!(active_host.0, idle_host.0);

    chats.restart(restart);
    drop(original);
    assert_eq!(chats.running(&session, true), active_host);
    assert_eq!(chats.running(&idle, false), idle_host);
    let mut viewer = Acp::connect(&runtime, &chats);
    let loaded = viewer.load(chats.home.0.path(), &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    for action in [STOP, RESTART] {
        refused_busy(&chats.control(action, Some(&session)), &session);
    }
    let results = chats.control(RESTART, None);
    refused_busy(&results, &session);
    assert!(entry(&results, &idle)["error"].is_null(), "{results}");
    assert_ne!(chats.running(&idle, false).1, idle_host.1);
    assert_eq!(chats.running(&session, true), active_host);

    finish_answer(stream);
    viewer.until(|_, answer| answer.ends_with(AFTER));
    eventually(NEVER_IDLE, || {
        entry(&chats.hosts()["hosts"], &session)[BUSY] == false
    });
    assert_eq!(chats.running(&session, false), active_host);
    drop(viewer);

    chats.applied(RESTART, &session);
    assert_ne!(chats.running(&session, false).1, active_host.1);
    let mut saved = Acp::connect(&runtime, &chats);
    let loaded = saved.load(chats.home.0.path(), &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    assert_eq!(saved.answer, format!("{BEFORE}{AFTER}"));
    drop(saved);
    let stopped = chats.control(STOP, None);
    for id in [&session, &idle] {
        assert!(entry(&stopped, id)["error"].is_null(), "{stopped}");
    }
}

#[test]
fn manual_stop_survives_recovery_but_opening_the_chat_starts_one_host() {
    let runtime = Runtime::new().expect("runtime");
    let mut chats = Chats::new(&provider(&runtime), true);
    let session = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    let original = chats.running(&session, false);
    chats.applied(STOP, &session);
    chats.restart(Restart::InPlace);
    chats.unhosted(&session);
    let cwd = chats.home.0.path();
    let mut first = Acp::connect(&runtime, &chats);
    first.send(OPEN, "session/load", json!({"cwd": cwd, "sessionId": session, "mcpServers": [], "_meta":{"caudra":{"recoverHost":true}}}));
    let refused = first.until(|frame, _| frame["id"] == OPEN);
    assert_eq!(refused["error"]["message"], STOPPED);
    chats.unhosted(&session);
    let mut second = Acp::connect(&runtime, &chats);
    let params = json!({"cwd": cwd, "sessionId": session, "mcpServers": []});
    first.send(OPEN, "session/load", params.clone());
    second.send(OPEN, "session/load", params);
    first.result(OPEN);
    // The host is busy while it replays to the second viewer.
    let started = entry(&chats.hosts()["hosts"], &session)["generation"].clone();
    second.result(OPEN);
    let replacement = chats.running(&session, false);
    assert_ne!(replacement.1, original.1);
    assert_eq!(started, replacement.1);
    let results = chats.control(STOP, None);
    assert!(entry(&results, &session)["error"].is_null(), "{results}");
    chats.unhosted(&session);
    chats.applied(START, &session);
    assert_ne!(chats.running(&session, false).1, replacement.1);
}

#[test]
fn one_connection_can_hold_two_chats_and_a_second_viewer_can_join_both() {
    let runtime = Runtime::new().expect("runtime");
    let chats = Chats::new(&provider(&runtime), true);
    let cwd = chats.home.0.path();
    let mut first = Acp::connect(&runtime, &chats);
    let left = first.create(cwd);
    let right = first.create(cwd);
    assert_ne!(left, right);
    let mut second = Acp::connect(&runtime, &chats);
    for session in [&right, &left] {
        let response = second.load(cwd, session);
        assert!(response["result"].is_object(), "{response}");
    }
    assert_ne!(
        chats.running(&left, false).0,
        chats.running(&right, false).0
    );
}

#[test]
fn migration_consent_cannot_evict_an_external_reader() {
    let runtime = Runtime::new().expect("runtime");
    let chats = Chats::migrating(&provider(&runtime));
    let session = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    let idle = chats.running(&session, false);
    let reader = chats.external_reader();
    let reason = chats.refused_restart(MIGRATE_PATH);
    assert!(
        reason.contains(&format!("PID {}", process::id())),
        "{reason}"
    );
    assert_eq!(chats.running(&session, false), idle);
    drop(reader);
    let offer = chats.refused_restart(RESTART_PATH);
    assert!(offer.starts_with(MIGRATION_OFFER), "{offer}");
}

#[test]
fn migration_consent_cannot_interrupt_a_busy_chat_or_drain_its_idle_peer() {
    let runtime = Runtime::new().expect("runtime");
    let listener = provider(&runtime);
    let chats = Chats::migrating(&listener);
    let mut viewer = Acp::connect(&runtime, &chats);
    let session = viewer.create(chats.home.0.path());
    let idle = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    viewer.begin(&session, PROMPT);
    let stream = begin_answer(&runtime, listener);
    viewer.until(|_, answer| answer == BEFORE);
    let original = chats.running(&session, true);
    let peer = chats.running(&idle, false);
    for path in [RESTART_PATH, MIGRATE_PATH] {
        let reason = chats.refused_restart(path);
        assert!(
            reason.contains(BUSY) && reason.contains(&session),
            "{reason}"
        );
        assert_eq!(chats.running(&session, true), original);
        assert_eq!(chats.running(&idle, false), peer);
    }
    finish_answer(stream);
    viewer.result(TURN);
    assert_eq!(viewer.answer, format!("{BEFORE}{AFTER}"));
}

#[test_case(true ; "cli")]
#[test_case(false ; "http")]
fn migration_reopens_only_running_idle_hosts_after_consent(cli: bool) {
    let runtime = Runtime::new().expect("runtime");
    let mut chats = Chats::migrating(&provider(&runtime));
    let idle = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    let stopped = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    chats.applied(STOP, &stopped);
    let original = chats.running(&idle, false);
    let offer = chats.refused_restart(RESTART_PATH);
    assert!(offer.starts_with(MIGRATION_OFFER), "{offer}");
    assert_eq!(chats.running(&idle, false), original);
    if cli {
        let reply = Home::output(Chats::command(&chats.home, &MIGRATE_CLI));
        assert!(reply.status.success(), "{reply:?}");
    } else {
        let (status, body) = chats.browser.send(Method::POST, MIGRATE_PATH, None);
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    }
    while chats.server.next_line() != READY_LINE {}
    chats.browser = Browser::signed_in(&chats.server.next_link(), Some(&chats.browser.token));
    // Check discovery before loading: a load could wake a sleeping host.
    assert_ne!(chats.running(&idle, false).1, original.1);
    chats.unhosted(&stopped);
    let loaded = Acp::connect(&runtime, &chats).load(chats.home.0.path(), &idle);
    assert!(loaded["result"].is_object(), "{loaded}");
}

#[test]
fn migration_probe_leaves_pending_work_for_the_replacement_server() {
    let runtime = Runtime::new().expect("runtime");
    let mut chats = Chats::new(&provider(&runtime), true);
    let session = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    let original = chats.running(&session, false);
    let state = StateDir::from_path(chats.home.state());
    SessionDatabase::open(&state)
        .unwrap()
        .global_state_set(PENDING_IDS, &true)
        .unwrap();
    let offer = chats.refused_restart(RESTART_PATH);
    assert!(offer.starts_with(MIGRATION_OFFER), "{offer}");
    assert!(SessionDatabase::migration_required(&state).unwrap());
    assert_eq!(chats.running(&session, false), original);
    let reply = Home::output(Chats::command(&chats.home, &MIGRATE_CLI));
    assert!(reply.status.success(), "{reply:?}");
    while chats.server.next_line() != READY_LINE {}
    chats.browser = Browser::signed_in(&chats.server.next_link(), Some(&chats.browser.token));
    assert!(!SessionDatabase::migration_required(&state).unwrap());
    assert_ne!(chats.running(&session, false).1, original.1);
}

#[test_case(false ; "individual")]
#[test_case(true ; "all_idle")]
fn offline_list_and_stop_do_not_require_the_server(all_idle: bool) {
    let runtime = Runtime::new().expect("runtime");
    let mut chats = Chats::new(&provider(&runtime), true);
    let session = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    chats.server.child.kill().expect("kill test server");
    chats.server.child.wait().expect("wait for test server");
    let _reader = chats.external_reader();
    let listing = Chats::command(&chats.home, &["serve", "sessions", "list"])
        .output()
        .unwrap();
    assert!(listing.status.success(), "{listing:?}");
    assert!(String::from_utf8_lossy(&listing.stdout).contains(&session));
    let one = ["serve", "sessions", STOP, &session];
    let stop = Chats::command(&chats.home, if all_idle { &STOP_IDLE } else { &one })
        .output()
        .unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert!(String::from_utf8_lossy(&stop.stdout).contains(&session));
}

#[test]
fn new_chats_are_unmanaged_by_default() {
    let runtime = Runtime::new().expect("runtime");
    let chats = Chats::new(&provider(&runtime), false);
    let session = Acp::connect(&runtime, &chats).create(chats.home.0.path());
    let loaded = Acp::connect(&runtime, &chats).load(chats.home.0.path(), &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    let status = chats.hosts();
    assert_eq!(status["enabled"], false);
    assert_eq!(status["hosts"], json!([]));
}

#[test]
fn loading_a_saved_unmanaged_chat_hosts_it_once() {
    let runtime = Runtime::new().expect("runtime");
    let mut chats = Chats::new(&provider(&runtime), false);
    let cwd = chats.home.0.path().to_owned();
    let session = Acp::connect(&runtime, &chats).create(&cwd);
    chats.enable();
    let mut history = Acp::connect(&runtime, &chats);
    history.send(LIST, "session/list", json!({"cwd": cwd}));
    history.result(LIST);
    history.send(
        OBSERVE,
        "_caudra/session/observe",
        json!({"sessionId": session}),
    );
    history.until(|frame, _| frame["id"] == OBSERVE);
    drop(history);
    chats.unhosted(&session);
    let mut first = Acp::connect(&runtime, &chats);
    let loaded = first.load(&cwd, &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    let host = chats.running(&session, false);
    let loaded = Acp::connect(&runtime, &chats).load(&cwd, &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    assert_eq!(chats.running(&session, false), host);
    drop(first);
    chats.applied(STOP, &session);
    chats.unhosted(&session);
    let loaded = Acp::connect(&runtime, &chats).load(&cwd, &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    assert_ne!(chats.running(&session, false).1, host.1);
}

#[test_case(false ; "attached")]
#[test_case(true ; "already_stopped")]
fn deleting_a_hosted_session_removes_only_that_session(stopped: bool) {
    let runtime = Runtime::new().expect("runtime");
    let chats = Chats::new(&provider(&runtime), true);
    let mut viewer = Acp::connect(&runtime, &chats);
    let session = viewer.create(chats.home.0.path());
    let other = viewer.create(chats.home.0.path());
    let original = chats.running(&other, false);
    let state = StateDir::from_path(chats.home.state());
    let id = session.parse().expect("session id");
    if stopped {
        chats.applied(STOP, &session);
        let lease = SessionLease::acquire(&state, id).expect("external lease");
        let refused = viewer.delete(&session);
        assert!(refused["error"].is_object(), "{refused}");
        chats.unhosted(&session);
        drop(lease);
    } else {
        let host = chats.running(&session, false);
        let mut observer = Acp::connect(&runtime, &chats);
        observer.send(
            OBSERVE,
            "_caudra/session/observe",
            json!({"sessionId": session}),
        );
        observer.result(OBSERVE);
        let refused = observer.delete(&session);
        assert!(refused["error"].is_object(), "{refused}");
        observer.send(
            OPEN,
            "session/load",
            json!({"sessionId": session, "cwd": false}),
        );
        let failed = observer.until(|frame, _| frame["id"] == OPEN);
        assert!(failed["error"].is_object(), "{failed}");
        let refused = observer.delete(&session);
        assert!(refused["error"].is_object(), "{refused}");
        assert_eq!(chats.running(&session, false), host);
        let loaded = observer.load(chats.home.0.path(), &session);
        assert!(loaded["result"].is_object(), "{loaded}");
        viewer = observer;
    }
    let deleted = viewer.delete(&session);
    assert!(deleted["result"].is_object(), "{deleted}");
    chats.unhosted(&session);
    assert_eq!(chats.running(&other, false), original);
    let database = SessionDatabase::open_read_only(&state).unwrap();
    assert!(database.local_session_cwd(id).unwrap().is_none());
}

#[test_case(RESTART ; "restart")]
#[test_case(STOP ; "stop")]
fn a_forced_change_cancels_the_turn_of_a_working_host_and_keeps_the_chat(action: &str) {
    let runtime = Runtime::new().expect("runtime");
    let listener = provider(&runtime);
    let chats = Chats::new(&listener, true);
    let mut viewer = Acp::connect(&runtime, &chats);
    let session = viewer.create(chats.home.0.path());
    viewer.send(
        TURN,
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": PROMPT}]}),
    );
    let _stream = begin_answer(&runtime, listener);
    viewer.until(|_, answer| answer == BEFORE);
    let working = chats.running(&session, true);
    refused_busy(&chats.control(action, Some(&session)), &session);
    drop(viewer);

    chats.forced(action, &session);
    if action == STOP {
        chats.unhosted(&session);
    }
    let mut reopened = Acp::connect(&runtime, &chats);
    let loaded = reopened.load(chats.home.0.path(), &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    assert!(reopened.answer.starts_with(BEFORE), "{}", reopened.answer);
    assert_ne!(chats.running(&session, false).1, working.1);
}

#[test]
fn deleting_a_working_host_stops_it_before_removing_the_session() {
    let runtime = Runtime::new().expect("runtime");
    let listener = provider(&runtime);
    let chats = Chats::new(&listener, true);
    let mut viewer = Acp::connect(&runtime, &chats);
    let session = viewer.create(chats.home.0.path());
    viewer.begin(&session, PROMPT);
    let _stream = begin_answer(&runtime, listener);
    viewer.until(|_, answer| answer == BEFORE);
    chats.running(&session, true);
    let deleted = Acp::connect(&runtime, &chats).delete(&session);
    assert!(deleted["result"].is_object(), "{deleted}");
    chats.unhosted(&session);
    let state = StateDir::from_path(chats.home.state());
    let database = SessionDatabase::open_read_only(&state).unwrap();
    assert!(
        database
            .local_session_cwd(session.parse().unwrap())
            .unwrap()
            .is_none()
    );
}

#[test]
fn loading_a_chat_another_process_holds_leaves_it_unhosted() {
    let runtime = Runtime::new().expect("runtime");
    let mut chats = Chats::new(&provider(&runtime), false);
    let cwd = chats.home.0.path().to_owned();
    let session = Acp::connect(&runtime, &chats).create(&cwd);
    chats.enable();
    let state = StateDir::from_path(chats.home.state());
    let lease = SessionLease::acquire(&state, session.parse().expect("session id")).expect("lease");
    Acp::connect(&runtime, &chats).load(&cwd, &session);
    chats.unhosted(&session);
    drop(lease);
    let loaded = Acp::connect(&runtime, &chats).load(&cwd, &session);
    assert!(loaded["result"].is_object(), "{loaded}");
    chats.running(&session, false);
}
