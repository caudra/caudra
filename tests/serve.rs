//! `caudra serve` as a user runs it, in a home of its own: one server per
//! state directory, and a second start that points at the first.

#![cfg(unix)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

#[cfg(caudra_computers)]
#[path = "serve/computer_sessions.rs"]
mod computer_sessions;
#[path = "serve/session_holders.rs"]
mod session_holders;
#[cfg(caudra_computers)]
#[path = "serve/space_hub.rs"]
mod space_hub;
#[cfg(caudra_computers)]
#[path = "serve/space_limits.rs"]
mod space_limits;
#[cfg(caudra_computers)]
#[path = "serve/space_machine.rs"]
mod space_machine;
#[cfg(caudra_computers)]
#[path = "serve/spaces.rs"]
mod spaces;

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use caudra_config::ProxyRoute;
use caudra_config::client::{self, HttpClient};
use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
use caudra_serve::{
    HTTP_SCHEME, LOGIN_CODE_FIELD, LOGIN_FRAGMENT, LOGIN_PATH, NO_SERVER_LINE, PAIR_LINE,
    READY_LINE, RECORD_FILE, RUNNING_LINE, SIGNED_IN_LINE, SOCKET_DIRECTORY, SOCKET_FILE,
    STOPPED_LINE, no_interface_line, no_pair_line, pid_line,
};
use caudra_terminal_holder::{close_all, holders as held, socket_path};
use futures_util::{SinkExt, StreamExt};
use http::header::{AUTHORIZATION, CONTENT_TYPE, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tempfile::{Builder, TempDir};
use test_case::test_case;
use tokio::net::TcpStream as SocketStream;
use tokio::runtime::Runtime;
use tokio::time;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, client_async};
use wait_timeout::ChildExt;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const CAUDRA_ENV_PREFIX: &str = "CAUDRA_";
const NAMESPACE_ENV: &str = "CAUDRA_NAMESPACE";
const NAMESPACE: &str = "caudra-serve-it";
const XDG_HOMES: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", CONFIG_HOME),
    ("XDG_STATE_HOME", "state"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
];
const OWNER_ONLY: u32 = 0o700;
const CONFIG_HOME: &str = "config";
const STATE_HOME: &str = "state";
const SERVE_ANY_PORT: [&str; 3] = ["serve", "--port", "0"];
const SERVE_RESTART: [&str; 2] = ["serve", "restart"];
const SERVE_PAIR: [&str; 2] = ["serve", "pair"];
const PAIR_AT_NO_INTERFACE: [&str; 4] = ["serve", "pair", "--interface", NO_SUCH_INTERFACE];
const NO_SUCH_INTERFACE: &str = "nowhere0";
const LABEL_SEPARATOR: &str = ": ";
const NOT_ONE_LINK: &str = "pair printed no single labelled link";
const LOOPBACK_ADDRESS: &str = "127.0.0.1:";
const LINE_TIMEOUT: Duration = Duration::from_secs(60);
const NO_LINE: &str = "caudra serve printed no line in time";
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);
const NO_EXIT: &str = "caudra serve did not exit in time";
/// `HTTP/1.1 <status> <reason>`: the field after the version.
const STATUS_FIELD: usize = 1;
const SIGNED_IN: &str = "200";
const REFUSED: &str = "401";
const SIGNED_IN_FROM: &str = " from ";
/// The ready line and the login link.
const STARTED_LINES: usize = 2;
const LEGACY_CONNECT_DEVICE: &str = r#"{"id":"legacy-device","name":"legacy-device","host":"legacy-device.d.caudra.net","relay":"https://relay.caudra.net"}"#;
const CONNECT_CONFIRMATION: &str = "Run with --yes to confirm without a terminal.";
#[cfg(not(target_os = "macos"))]
const SHORT_PARENT: &str = "/tmp";
#[cfg(target_os = "macos")]
const SHORT_PARENT: &str = "/private/tmp";
const SERVE_REPLACING: [&str; 4] = ["serve", "--port", "0", "--replace"];
const HOLDERS_DIRECTORY: [&str; 2] = ["serve", "terminals"];
const TERMINALS_PATH: &str = "/api/n/self/terminals";
const PROJECTS_PATH: &str = "/api/n/self/projects";
const ROOT_FIELD: &str = "root";
const STARTED_IN: &str = "app";
const BEARER: &str = "Bearer ";
const JSON_TYPE: &str = "application/json";
const TOKEN_FIELD: &str = "token";
const TICKET_FIELD: &str = "ticket";
const ID_FIELD: &str = "id";
const EXITED_FIELD: &str = "exited";
const WEBSOCKET_SCHEME: &str = "ws://";
const TERMINAL_PROTOCOL: &str = "caudra.terminal";
const TICKET_PROTOCOL_PREFIX: &str = "caudra.ticket.";
const CONTROL_TAG: u8 = 0x00;
const OUTPUT_TAG: u8 = 0x01;
const TERMINAL_CLIENT: &str = "serve-it";
const FIRST_INPUT: u64 = 1;
const RAW_MODE: &str = "raw";
const STARTED_MARKER: &str = "held-terminal-started";
const TYPED: &str = "after-restart";
const ANSWERED: &str = "answered-after-restart";
/// Prints a marker, then answers each line typed until its input ends.
const ANSWERING: &str =
    "echo held-terminal-started; while read line; do echo \"answered-$line\"; done";
const WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(20);
const NEVER_PRINTED: &str = "the terminal never printed what was expected";
const HOLDER_STAYED: &str = "the closed terminal's holder kept listening";
const HOLDERS_LEFT: &str = "other holders than expected kept listening after the stop";
/// Prints a marker, then reads nothing.
const NEVER_READING: &str = "echo held-terminal-started; sleep 1000";
const PASTED: &str = "x";
/// A paste past the megabyte a holder lets wait for its terminal, in
/// frames a page may send, and fewer than the server queues.
const PASTE_FRAME_BYTES: usize = 32 * 1024;
const PASTE_FRAMES: usize = 48;
/// Far more than a close takes: the hangup, the kill after its grace, and
/// the wait for the exit.
const CLOSE_BOUND: Duration = Duration::from_secs(15);
const SLOW_CLOSE: &str = "closing a terminal took too long";
const SECOND_LINE: &str = "second";
const SECOND_ANSWERED: &str = "answered-second";

#[test_case(false; "offline")]
#[test_case(true; "running")]
fn plain_connect_requires_confirmation_before_moving_a_legacy_device(running: bool) {
    let home = Home::new();
    let config_path = home
        .0
        .path()
        .join(CONFIG_HOME)
        .join(NAMESPACE)
        .join(CONFIG_FILE);
    let config = format!("version = {CONFIG_VERSION}\n[connect]\nenabled = false\n");
    fs::write(&config_path, &config).unwrap();
    let directory = home.state().join("connect");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(
        home.0.path().join(STATE_HOME),
        fs::Permissions::from_mode(OWNER_ONLY),
    )
    .unwrap();
    fs::set_permissions(home.state(), fs::Permissions::from_mode(OWNER_ONLY)).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(OWNER_ONLY)).unwrap();
    let device = directory.join("device.json");
    fs::write(&device, LEGACY_CONNECT_DEVICE).unwrap();
    fs::set_permissions(&device, fs::Permissions::from_mode(0o600)).unwrap();
    let _server = running.then(|| {
        let server = home.start();
        for _ in 0..STARTED_LINES {
            server.next_line();
        }
        server
    });
    let mut command = home.caudra(&["connect"]);
    command.stdin(Stdio::null());
    let output = Home::output(command);
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(CONNECT_CONFIRMATION), "{error}");
    assert!(error.contains("legacy-device.d.caudra.net"), "{error}");
    assert_eq!(fs::read_to_string(config_path).unwrap(), config);
    assert_eq!(fs::read_to_string(device).unwrap(), LEGACY_CONNECT_DEVICE);
}

#[test]
fn a_first_server_lists_the_folder_it_starts_in_as_a_project() {
    let home = Home::new();
    let folder = home.0.path().join(STARTED_IN);
    fs::create_dir(&folder).unwrap();
    let mut command = home.serve();
    command.current_dir(&folder);
    let (mut server, browser) = home.started(command, None);

    let projects = browser.json(Method::GET, PROJECTS_PATH, None);

    let roots: Vec<&str> = projects
        .as_array()
        .expect("a list of projects")
        .iter()
        .filter_map(|project| project[ROOT_FIELD].as_str())
        .collect();
    let folder = folder.canonicalize().unwrap();
    assert_eq!(roots, [folder.to_str().unwrap()]);
    let (status, _) = server.stop(libc::SIGTERM);
    assert!(status.success(), "{status}");
}

struct Home(TempDir);

impl Home {
    /// Owner-only, as the state directory a user's Caudra trusts must be,
    /// with a current global config.
    fn new() -> Self {
        Self::owner_only(TempDir::new().expect("tempdir")).configured()
    }

    /// In `/tmp` rather than the temporary directory, whose longer path
    /// could push a terminal holder's socket past its length limit.
    fn in_short_dir() -> Self {
        Self::owner_only(Builder::new().tempdir_in(SHORT_PARENT).expect("tempdir")).configured()
    }

    fn owner_only(home: TempDir) -> Self {
        fs::set_permissions(home.path(), fs::Permissions::from_mode(OWNER_ONLY))
            .expect("owner-only home");
        Self(home)
    }

    fn configured(self) -> Self {
        let config = self.0.path().join(CONFIG_HOME).join(NAMESPACE);
        fs::create_dir_all(&config).expect("config directory");
        fs::write(
            config.join(CONFIG_FILE),
            format!("version = {CONFIG_VERSION}\n"),
        )
        .expect("global config");
        self
    }

    fn serve(&self) -> Command {
        self.caudra(&SERVE_ANY_PORT)
    }

    fn caudra(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BINARY);
        for (variable, _) in env::vars_os() {
            if variable
                .to_str()
                .is_some_and(|name| name.starts_with(CAUDRA_ENV_PREFIX))
            {
                command.env_remove(variable);
            }
        }
        command
            .args(args)
            .env(NAMESPACE_ENV, NAMESPACE)
            .current_dir(self.0.path());
        for (variable, dir) in XDG_HOMES {
            command.env(variable, self.0.path().join(dir));
        }
        command
    }

    /// The command with SIGHUP ignored, as `nohup` runs it.
    fn serve_under_nohup(&self) -> Command {
        let mut command = self.serve();
        // SAFETY: between fork and exec the child only calls `signal`, which
        // is async-signal-safe.
        unsafe {
            command.pre_exec(|| match libc::signal(libc::SIGHUP, libc::SIG_IGN) {
                libc::SIG_ERR => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        command
    }

    fn start(&self) -> Server {
        Self::spawn(self.serve(), None)
    }

    /// With `read_only`, closes its stdout after that many lines, as a
    /// terminal that went away does, before it passes them on.
    fn spawn(mut command: Command, read_only: Option<usize>) -> Server {
        let mut child = command
            .stdout(Stdio::piped())
            .spawn()
            .expect("caudra serve starts");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || match read_only {
            None => {
                for line in stdout.lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            }
            Some(count) => {
                let read: Vec<_> = stdout.lines().map_while(Result::ok).take(count).collect();
                for line in read {
                    sender.send(line).ok();
                }
            }
        });
        Server { child, lines }
    }

    fn run_to_exit(&self) -> Output {
        Self::output(self.serve())
    }

    fn pair(&self) -> Output {
        Self::output(self.caudra(&SERVE_PAIR))
    }

    fn output(mut command: Command) -> Output {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("caudra serve runs");
        exit_status(&mut child);
        child.wait_with_output().expect("output")
    }

    fn state(&self) -> PathBuf {
        self.0.path().join(STATE_HOME).join(NAMESPACE)
    }

    /// What a running server keeps in the state directory.
    fn served(&self) -> [PathBuf; 2] {
        let state = self.state();
        [
            state.join(RECORD_FILE),
            state.join(SOCKET_DIRECTORY).join(SOCKET_FILE),
        ]
    }
}

/// A running `caudra serve`, killed if the test fails before it stops it.
struct Server {
    child: Child,
    lines: Receiver<String>,
}

impl Server {
    fn next_line(&self) -> String {
        self.lines.recv_timeout(LINE_TIMEOUT).expect(NO_LINE)
    }

    /// The sign-in link of the next line, which a started server labels.
    fn next_link(&self) -> String {
        let line = self.next_line();
        line.split_whitespace().last().expect(NO_LINE).to_owned()
    }

    fn signal(&self, signal: libc::c_int) {
        assert!(self.try_signal(signal));
    }

    fn try_signal(&self, signal: libc::c_int) -> bool {
        let pid = libc::pid_t::try_from(self.child.id()).expect("pid fits");
        // SAFETY: `pid` is this test's own child, not yet reaped.
        unsafe { libc::kill(pid, signal) == 0 }
    }

    fn stop(&mut self, signal: libc::c_int) -> (ExitStatus, Vec<String>) {
        self.signal(signal);
        let status = exit_status(&mut self.child);
        (status, self.lines.iter().collect())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.child.kill().ok();
            self.child.wait().ok();
        }
    }
}

/// Kills `child` and fails the test when it does not exit in time.
fn exit_status(child: &mut Child) -> ExitStatus {
    if let Some(status) = child.wait_timeout(EXIT_TIMEOUT).expect("wait") {
        return status;
    }
    child.kill().ok();
    child.wait().ok();
    panic!("{NO_EXIT}");
}

/// Trades `code` for a device token the way the page `origin` served does,
/// and returns the status code the server answered.
/// The line a sign-in prints names the browser and where it came from.
fn assert_signed_in_from_loopback(line: &str) {
    let peer = line
        .strip_prefix(SIGNED_IN_LINE)
        .and_then(|signed_in| signed_in.split_once(SIGNED_IN_FROM))
        .map(|(_, peer)| peer);
    assert!(
        peer.is_some_and(|peer| peer.starts_with(LOOPBACK_ADDRESS)),
        "{line}"
    );
}

fn redeem(origin: &str, code: &str) -> String {
    let address = origin.strip_prefix(HTTP_SCHEME).expect(origin);
    let body = format!(r#"{{"{LOGIN_CODE_FIELD}":"{code}"}}"#);
    let mut stream = TcpStream::connect(address).expect("connect to caudra serve");
    stream
        .set_read_timeout(Some(LINE_TIMEOUT))
        .expect("read timeout");
    write!(
        stream,
        "POST {LOGIN_PATH} HTTP/1.1\r\nhost: {address}\r\norigin: {origin}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("send the login request");
    let mut reply = String::new();
    stream.read_to_string(&mut reply).expect("read the reply");
    reply
        .split_whitespace()
        .nth(STATUS_FIELD)
        .expect(&reply)
        .to_owned()
}

#[test]
fn second_start_points_at_the_running_server() {
    let home = Home::new();
    let mut server = home.start();
    assert_eq!(server.next_line(), READY_LINE);
    let login_url = server.next_link();
    assert!(
        login_url.starts_with(&format!("{HTTP_SCHEME}{LOOPBACK_ADDRESS}")),
        "{login_url}"
    );
    let (origin, first_code) = login_url.split_once(LOGIN_FRAGMENT).expect(&login_url);

    assert_eq!(redeem(origin, first_code), SIGNED_IN);
    assert_signed_in_from_loopback(&server.next_line());
    assert_eq!(redeem(origin, first_code), REFUSED);

    let second = home.run_to_exit();

    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let stdout = String::from_utf8(second.stdout).expect("utf-8 output");
    let lines: Vec<_> = stdout.lines().collect();
    let [running, fresh_url, pid] = lines[..] else {
        panic!("{stdout}");
    };
    assert_eq!(running, RUNNING_LINE);
    assert_eq!(pid, pid_line(server.child.id()));
    let (fresh_origin, fresh_code) = fresh_url.split_once(LOGIN_FRAGMENT).expect(fresh_url);
    assert_eq!(fresh_origin, origin);
    assert_eq!(redeem(origin, fresh_code), SIGNED_IN);
    assert_signed_in_from_loopback(&server.next_line());
    let record = home.state().join(RECORD_FILE);
    let socket = home.state().join(SOCKET_DIRECTORY).join(SOCKET_FILE);
    assert!(record.exists() && socket.exists());

    let (status, rest) = server.stop(libc::SIGTERM);
    assert!(status.success(), "{status}");
    assert_eq!(rest, [STOPPED_LINE]);
    assert!(!record.exists());
    assert!(!socket.exists());
}

#[test_case(None, &[STOPPED_LINE] ; "stdout_still_read")]
#[test_case(Some(STARTED_LINES), &[] ; "stdout_closed")]
fn hangup_runs_the_same_stop(read_only: Option<usize>, after_stop: &[&str]) {
    let home = Home::new();
    let mut server = Home::spawn(home.serve(), read_only);
    assert_eq!(server.next_line(), READY_LINE);
    server.next_line();
    let served = home.served();
    assert!(served.iter().all(|path| path.exists()));

    let (status, rest) = server.stop(libc::SIGHUP);

    assert!(status.success(), "{status}");
    assert_eq!(rest, after_stop);
    assert!(served.iter().all(|path| !path.exists()));
}

#[test]
fn hangup_under_nohup_leaves_the_server_running() {
    let home = Home::new();
    let mut server = Home::spawn(home.serve_under_nohup(), None);
    assert_eq!(server.next_line(), READY_LINE);
    server.next_line();

    server.signal(libc::SIGHUP);
    let second = home.run_to_exit();

    let stdout = String::from_utf8(second.stdout).expect("utf-8 output");
    let lines: Vec<_> = stdout.lines().collect();
    let [running, _, pid] = lines[..] else {
        panic!("{stdout}");
    };
    assert_eq!(running, RUNNING_LINE);
    assert_eq!(pid, pid_line(server.child.id()));
    let (status, rest) = server.stop(libc::SIGTERM);
    assert!(status.success(), "{status}");
    assert_eq!(rest, [STOPPED_LINE]);
}

#[test]
fn pair_without_a_server_says_so_and_fails() {
    let home = Home::new();

    let pair = home.pair();

    assert!(!pair.status.success());
    assert!(pair.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&pair.stderr).trim_end(),
        NO_SERVER_LINE
    );
}

/// A loopback server's own link works on this machine and through `ssh -L`,
/// so pair prints it, and says why no other device reaches it.
#[test]
fn pair_with_a_loopback_server_prints_its_link_and_how_to_rebind() {
    let home = Home::new();
    let mut server = home.start();
    assert_eq!(server.next_line(), READY_LINE);
    server.next_line();

    let pair = home.pair();

    assert!(pair.status.success());
    let stdout = String::from_utf8(pair.stdout).expect("utf-8 output");
    let [header, link] = stdout.lines().collect::<Vec<_>>()[..] else {
        panic!("{NOT_ONE_LINK}: {stdout}");
    };
    assert_eq!(header, PAIR_LINE);
    let (_, url) = link.split_once(LABEL_SEPARATOR).expect(NOT_ONE_LINK);
    assert!(
        url.starts_with(&format!("{HTTP_SCHEME}{LOOPBACK_ADDRESS}")),
        "{url}"
    );
    let stderr = String::from_utf8(pair.stderr).expect("utf-8 output");
    assert_eq!(stderr.lines().collect::<Vec<_>>(), [no_pair_line(false)]);
    let (status, _) = server.stop(libc::SIGTERM);
    assert!(status.success(), "{status}");
}

#[test]
fn pair_at_an_interface_the_server_lacks_names_the_ones_it_has_and_fails() {
    let home = Home::new();
    let mut server = home.start();
    assert_eq!(server.next_line(), READY_LINE);
    server.next_line();

    let pair = Home::output(home.caudra(&PAIR_AT_NO_INTERFACE));

    assert!(!pair.status.success());
    assert!(pair.stdout.is_empty());
    let stderr = String::from_utf8(pair.stderr).expect("utf-8 output");
    assert!(
        stderr.starts_with(&no_interface_line(NO_SUCH_INTERFACE, &[])),
        "{stderr}"
    );
    assert!(
        stderr.contains(LOOPBACK_ADDRESS.trim_end_matches(':')),
        "{stderr}"
    );
    let (status, _) = server.stop(libc::SIGTERM);
    assert!(status.success(), "{status}");
}

/// How a server makes way for the next on the same state directory.
#[derive(Clone, Copy, Debug)]
enum Restart {
    Replace,
    Kill,
    /// `caudra serve restart`, which has the server start its binary again
    /// in its own process.
    InPlace,
}

impl Home {
    fn holders(&self) -> PathBuf {
        HOLDERS_DIRECTORY
            .iter()
            .fold(self.state(), |dir, part| dir.join(part))
    }

    /// A server started on this home, with the page signed in to it.
    fn started(&self, command: Command, token: Option<&str>) -> (Server, Browser) {
        let server = Self::spawn(command, None);
        assert_eq!(server.next_line(), READY_LINE);
        let login = server.next_link();
        let browser = Browser::signed_in(&login, token);
        (server, browser)
    }

    fn restart(
        &self,
        restart: Restart,
        server: &mut Server,
        browser: &mut Browser,
        command: impl Fn(&[&str]) -> Command,
    ) {
        let token = Some(browser.token.as_str());
        match restart {
            Restart::Replace => {
                let replacing = self.started(command(&SERVE_REPLACING), token);
                exit_status(&mut server.child);
                (*server, *browser) = replacing;
            }
            Restart::Kill => {
                server.signal(libc::SIGKILL);
                exit_status(&mut server.child);
                (*server, *browser) = self.started(command(&SERVE_ANY_PORT), token);
            }
            Restart::InPlace => {
                let restarted = Self::output(command(&SERVE_RESTART));
                let stdout = String::from_utf8_lossy(&restarted.stdout);
                assert!(
                    restarted.status.success(),
                    "{stdout}{}",
                    String::from_utf8_lossy(&restarted.stderr)
                );
                assert!(stdout.contains(&pid_line(server.child.id())), "{stdout}");
                while server.next_line() != READY_LINE {}
                *browser = Browser::signed_in(&server.next_link(), token);
            }
        }
    }
}

/// Closes every holder left in a home's directory as the test ends, passed
/// or not, so none outlives it.
struct HoldersClosed(PathBuf);

impl Drop for HoldersClosed {
    fn drop(&mut self) {
        close_all(&self.0);
    }
}

/// A page signed in to a server with its device token.
struct Browser {
    origin: String,
    token: String,
    http: HttpClient,
}

impl Browser {
    /// Signs in through `login`, or carries `token` over from the server
    /// before, which the state directory still knows.
    fn signed_in(login: &str, token: Option<&str>) -> Self {
        let (origin, code) = login.split_once(LOGIN_FRAGMENT).expect(login);
        // The server ends each connection a fixed time after it opened, also one kept for reuse.
        let builder = client::builder(&ProxyRoute::direct())
            .expect("http client builder")
            .pool_max_idle_per_host(0);
        let http = HttpClient::build(builder).expect("http client");
        let mut browser = Self {
            origin: origin.to_owned(),
            token: token.unwrap_or_default().to_owned(),
            http,
        };
        if token.is_none() {
            let signed_in = browser.json(
                Method::POST,
                LOGIN_PATH,
                Some(json!({ LOGIN_CODE_FIELD: code })),
            );
            browser.token = signed_in[TOKEN_FIELD].as_str().expect("a token").to_owned();
        }
        browser
    }

    fn send(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, String) {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.origin))
            .header(AUTHORIZATION, format!("{BEARER}{}", self.token))
            .header(ORIGIN, &self.origin);
        if body.is_some() {
            request = request.header(CONTENT_TYPE, JSON_TYPE);
        }
        let request = request
            .body(body.map(|body| body.to_string()).unwrap_or_default())
            .expect("request");
        let mut reply = self.http.send_blocking(request).expect("reply");
        let text = io::read_to_string(reply.body_mut()).expect("reply text");
        (reply.status(), text)
    }

    fn json(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, body) = self.send(method, path, body);
        assert!(status.is_success(), "{status}: {body}");
        serde_json::from_str(&body).expect("json")
    }

    fn open_terminal(&self, cwd: &Path) -> u64 {
        self.open_running(cwd, ANSWERING)
    }

    fn open_running(&self, cwd: &Path, command: &str) -> u64 {
        let opened = self.json(
            Method::POST,
            TERMINALS_PATH,
            Some(json!({ "cwd": cwd, "command": command })),
        );
        opened[ID_FIELD].as_u64().expect("a terminal id")
    }

    fn terminals(&self) -> Vec<Value> {
        let listed = self.json(Method::GET, TERMINALS_PATH, None);
        listed.as_array().expect("a list").clone()
    }

    fn close_terminal(&self, id: u64) {
        let (status, body) = self.send(Method::DELETE, &format!("{TERMINALS_PATH}/{id}"), None);
        assert!(status.is_success(), "{status}: {body}");
    }

    fn socket(
        &self,
        runtime: &Runtime,
        ticket_path: &str,
        path: &str,
        protocol: &str,
    ) -> WebSocketStream<SocketStream> {
        let ticket = self.json(Method::POST, ticket_path, None);
        let protocols = format!(
            "{protocol}, {TICKET_PROTOCOL_PREFIX}{}",
            ticket[TICKET_FIELD].as_str().expect("a ticket")
        );
        let address = self.origin.strip_prefix(HTTP_SCHEME).expect("http origin");
        let mut request = format!("{WEBSOCKET_SCHEME}{address}{path}")
            .into_client_request()
            .expect("socket request");
        let headers = request.headers_mut();
        headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            protocols.parse().expect("protocols"),
        );
        headers.insert(ORIGIN, self.origin.parse().expect("origin"));
        runtime.block_on(async {
            let stream = SocketStream::connect(address)
                .await
                .expect("connect to caudra serve");
            let (socket, _) = client_async(request, stream).await.expect("websocket");
            socket
        })
    }

    /// A raw socket to terminal `id` that replays its output from the start.
    fn connect(&self, runtime: &Runtime, id: u64) -> TerminalSocket {
        let mut socket = self.socket(
            runtime,
            &format!("{TERMINALS_PATH}/{id}/ticket"),
            &format!("{TERMINALS_PATH}/{id}/connect"),
            TERMINAL_PROTOCOL,
        );
        runtime.block_on(async {
            let hello = json!({ "hello": {
                "client": TERMINAL_CLIENT, "seq": FIRST_INPUT, "cursor": 0, "mode": RAW_MODE
            } });
            let frame = [&[CONTROL_TAG], hello.to_string().as_bytes()].concat();
            socket
                .send(Message::binary(frame))
                .await
                .expect("send the hello");
            TerminalSocket {
                socket,
                output: String::new(),
            }
        })
    }
}

struct TerminalSocket {
    socket: WebSocketStream<SocketStream>,
    output: String,
}

impl TerminalSocket {
    /// Reads output until it holds `text`.
    fn until_printed(&mut self, runtime: &Runtime, text: &str) {
        runtime.block_on(async {
            time::timeout(WAIT, async {
                while !self.output.contains(text) {
                    match self.socket.next().await {
                        Some(Ok(Message::Binary(frame))) if frame.first() == Some(&OUTPUT_TAG) => {
                            self.output.push_str(&String::from_utf8_lossy(&frame[1..]));
                        }
                        Some(Ok(_)) => {}
                        ended => panic!("the terminal socket ended: {ended:?}"),
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{NEVER_PRINTED}: {text}\n{}", self.output));
        });
    }

    fn type_line(&mut self, runtime: &Runtime, line: &str) {
        self.type_text(runtime, &format!("{line}\n"));
    }

    fn type_text(&mut self, runtime: &Runtime, text: &str) {
        let frame = [&[OUTPUT_TAG], text.as_bytes()].concat();
        runtime
            .block_on(self.socket.send(Message::binary(frame)))
            .expect("type into the terminal");
    }
}

/// Polls `done` until it holds, failing with `what` once [`WAIT`] passed.
fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(POLL);
    }
}

/// A terminal outlives its server: the next server lists it under its id,
/// replays what it printed and types into it; closing it ends its holder,
/// and a new terminal never takes the id of one closed before the restart.
#[test_case(Restart::Replace ; "replace")]
#[test_case(Restart::Kill ; "kill")]
#[test_case(Restart::InPlace ; "in_place")]
fn a_terminal_outlives_a_restart_of_its_server(restart: Restart) {
    let runtime = Runtime::new().expect("runtime");
    let home = Home::in_short_dir();
    let _holders = HoldersClosed(home.holders());
    let (mut server, mut browser) = home.started(home.serve(), None);
    let kept = browser.open_terminal(home.0.path());
    let closed = browser.open_terminal(home.0.path());
    browser.close_terminal(closed);
    browser
        .connect(&runtime, kept)
        .until_printed(&runtime, STARTED_MARKER);

    home.restart(restart, &mut server, &mut browser, |args| home.caudra(args));

    let listed = browser.terminals();
    let [terminal] = &listed[..] else {
        panic!("{listed:?}");
    };
    assert_eq!(terminal[ID_FIELD], kept);
    assert_eq!(terminal[EXITED_FIELD], false);
    let mut socket = browser.connect(&runtime, kept);
    socket.until_printed(&runtime, STARTED_MARKER);
    socket.type_line(&runtime, TYPED);
    socket.until_printed(&runtime, ANSWERED);

    let fresh = browser.open_terminal(home.0.path());
    assert!(fresh > closed, "{fresh} reused an id up to {closed}");

    browser.close_terminal(kept);
    let socket = socket_path(&home.holders(), kept);
    eventually(HOLDER_STAYED, || !socket.exists());
    let ids: Vec<_> = browser
        .terminals()
        .iter()
        .map(|terminal| terminal[ID_FIELD].clone())
        .collect();
    assert_eq!(ids, [fresh]);
}

/// Ctrl+C stops the server on purpose, and with no terminal to ask on, its
/// terminals close with it. A service manager's SIGTERM keeps them for the
/// next server.
#[test_case(libc::SIGINT, 0 ; "interrupt_closes_them")]
#[test_case(libc::SIGTERM, 1 ; "terminate_keeps_them")]
fn a_stop_by_signal_closes_or_keeps_the_terminals(signal: libc::c_int, left_running: usize) {
    let runtime = Runtime::new().expect("runtime");
    let home = Home::in_short_dir();
    let holders = home.holders();
    let _holders = HoldersClosed(holders.clone());
    let mut command = home.serve();
    command.stdin(Stdio::null());
    let (mut server, browser) = home.started(command, None);
    let terminal = browser.open_terminal(home.0.path());
    browser
        .connect(&runtime, terminal)
        .until_printed(&runtime, STARTED_MARKER);

    let (status, _) = server.stop(signal);

    assert!(status.success(), "{status}");
    eventually(HOLDERS_LEFT, || {
        held(&holders)
            .iter()
            .filter(|info| info.exit.is_none())
            .count()
            == left_running
    });
}

/// A paste the terminal's program never reads holds up neither closing the
/// terminal nor the end of its holder.
#[test]
fn closing_behind_a_paste_its_program_never_reads_ends_the_terminal_promptly() {
    let runtime = Runtime::new().expect("runtime");
    let home = Home::in_short_dir();
    let _holders = HoldersClosed(home.holders());
    let (_server, browser) = home.started(home.serve(), None);
    let terminal = browser.open_running(home.0.path(), NEVER_READING);
    let mut socket = browser.connect(&runtime, terminal);
    socket.until_printed(&runtime, STARTED_MARKER);
    let paste = PASTED.repeat(PASTE_FRAME_BYTES);
    for _ in 0..PASTE_FRAMES {
        socket.type_text(&runtime, &paste);
    }

    let closing = Instant::now();
    browser.close_terminal(terminal);

    assert!(closing.elapsed() < CLOSE_BOUND, "{SLOW_CLOSE}");
    let holder = socket_path(&home.holders(), terminal);
    eventually(HOLDER_STAYED, || !holder.exists());
}

/// A page that sends again an input the shell got before the server
/// restarted, as it does with one it heard no answer for, has it run once.
#[test]
fn an_input_sent_again_after_a_restart_runs_once() {
    let runtime = Runtime::new().expect("runtime");
    let home = Home::in_short_dir();
    let _holders = HoldersClosed(home.holders());
    let (mut first, browser) = home.started(home.serve(), None);
    let terminal = browser.open_terminal(home.0.path());
    let mut socket = browser.connect(&runtime, terminal);
    socket.until_printed(&runtime, STARTED_MARKER);
    socket.type_line(&runtime, TYPED);
    socket.until_printed(&runtime, ANSWERED);
    first.stop(libc::SIGKILL);

    let (_second, browser) = home.started(home.serve(), Some(&browser.token));
    let mut socket = browser.connect(&runtime, terminal);
    socket.type_line(&runtime, TYPED);
    socket.type_line(&runtime, SECOND_LINE);
    socket.until_printed(&runtime, SECOND_ANSWERED);

    assert_eq!(
        socket.output.matches(ANSWERED).count(),
        1,
        "{}",
        socket.output
    );
}

/// The workbench's git routes, whose reads of a repository's objects run in the server's git
/// engines.
#[cfg(all(debug_assertions, target_os = "linux"))]
mod git_engine {
    use std::iter;

    use caudra_files::scm::engine::{
        ENGINE_COMMAND, INTERACTIVE_LIMITS, MAX_ENGINES, MERGE_LIMITS,
    };
    use caudra_files::scm::repo::ScmError;
    use gix::Repository;
    use gix::object::Kind;
    use gix::objs::Write as _;
    use workcell_git::UNBOUNDED_VARIABLE;
    use workcell_git::testing::{Link, write_pack, write_pack_of};

    use super::*;

    const PROJECTS_API: &str = "/api/n/self/projects";
    const WORKTREES_API: &str = "/api/n/self/worktrees";
    const WORKTREES_FIELD: &str = "worktrees";
    const REPOSITORY_FOLDER: &str = "repository";
    const OBJECTS: &str = "objects";
    const INDEX: &str = "index";
    const HEAD: &str = "HEAD";
    const TRACKED: &str = "tracked.txt";
    const MKFIFO: &str = "mkfifo";
    const MEBIBYTE: u64 = 1024 * 1024;
    /// A delta chain's base, which [`DOUBLINGS`] swell to 4 GiB on the way to [`TIP`], past the
    /// memory cap of every git engine.
    const SWELLING_BASE: u64 = MEBIBYTE;
    const DOUBLINGS: usize = 12;
    const TIP: &[u8] = b"tip";
    const FILE_MODE: &str = "100644";
    const SIGNATURES: &str =
        "author A <a@caudra.invalid> 0 +0000\ncommitter A <a@caudra.invalid> 0 +0000";
    /// Requests past those the git engines take, which wait for one and are refused.
    const EXCESS: usize = 2;
    /// How long a request may take to end its git engine once its page left: the engine hears
    /// of it within a twentieth of a second.
    const ENDED_PROMPTLY: Duration = Duration::from_secs(1);
    const TAG: &str = "swollen";
    const TAG_REF: &str = "refs/tags/swollen";
    const TAGGER: &str = "tagger A <a@caudra.invalid> 0 +0000";
    /// A tag's base, which the server would hold whole were it to read the tag itself.
    const SWOLLEN_TAG_BASE: u64 = 320 * MEBIBYTE;
    /// How much more the server may hold at its peak once it answered: far less than
    /// [`SWOLLEN_TAG_BASE`].
    const SERVER_GROWTH: u64 = 160 * MEBIBYTE;
    const PEAK_FIELD: &str = "VmHWM:";
    const KIBIBYTE: u64 = 1024;
    const CONFLICTS: &str = "conflicts";
    const STALLED_FOLDER: &str = "stalled";
    const LINKED_ADMIN: &str = ".git/worktrees/linked";
    const GITDIR: &str = "gitdir";
    const ANSWERED: &[u8] = b"HTTP/1.1 200";
    /// How long a request may take to answer while another project's records stall: far
    /// longer than a listing takes.
    const ANSWERED_WITHIN: Duration = Duration::from_secs(10);
    const HELD_UP: &str = "a stalled project's records held up a request for another";
    /// Lines of each side of a merge whose preview would have the server hold a slice of each
    /// line of all three, far more than [`SERVER_GROWTH`].
    const MANY_LINES: usize = 4 * MEBIBYTE as usize;
    const OUR_LINE: &str = "ours\n";
    const THEIR_LINE: &str = "theirs\n";
    const NO_MERGE_READ: &str = "the merge never waited on the index";
    /// Where Linux tells what a thread waits in, and what it tells for a FIFO's open.
    const WAIT_CHANNEL: &str = "wchan";
    const FIFO_OPEN_WAIT: &str = "wait_for_partner";
    const NO_ENGINE: &str = "the diff started no git engine";
    const ENGINES_LEFT: &str = "a git engine outlived the request that started it";

    /// A repository in `home`, with nothing committed.
    fn repository(home: &Home) -> (PathBuf, Repository) {
        let root = home.0.path().join(REPOSITORY_FOLDER);
        let repo = gix::init(&root).expect("a repository");
        (root.canonicalize().expect("a canonical root"), repo)
    }

    /// A repository in `home` whose `HEAD` holds [`TRACKED`] as a blob that deltas rebuild
    /// through an object of 4 GiB, and that commit's id.
    fn swollen_repository(home: &Home) -> (PathBuf, String) {
        let (root, repo) = repository(home);
        let chain: Vec<_> = iter::repeat_n(Link::Double, DOUBLINGS)
            .chain(iter::once(Link::Insert(TIP)))
            .collect();
        let blob = write_pack(&repo.git_dir().join(OBJECTS), SWELLING_BASE, &chain);
        let mut tree = format!("{FILE_MODE} {TRACKED}\0").into_bytes();
        tree.extend(blob.as_bytes());
        let tree = repo.objects.write_buf(Kind::Tree, &tree).expect("a tree");
        let commit = format!("tree {tree}\n{SIGNATURES}\n\nswollen\n");
        let commit = repo
            .objects
            .write_buf(Kind::Commit, commit.as_bytes())
            .expect("a commit");
        fs::write(repo.git_dir().join(HEAD), format!("{commit}\n")).expect("a HEAD");
        (root, commit.to_string())
    }

    /// Has the index of the repository at `root` be a FIFO no one writes, which stalls the git
    /// engine that reads it until that engine is ended.
    fn stall_index(root: &Path) {
        let made = Command::new(MKFIFO)
            .arg(root.join(".git").join(INDEX))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "{made}");
    }

    /// The diff of [`TRACKED`] in the worktree `worktree` against its index.
    fn working_diff(worktree: &str) -> String {
        format!("{WORKTREES_API}/{worktree}/git/diff?path={TRACKED}&target=working")
    }

    /// The git engines the process `pid` runs.
    fn engines(pid: u32) -> usize {
        engine_pids(pid).len()
    }

    /// The process ids of the git engines the process `pid` runs.
    fn engine_pids(pid: u32) -> Vec<String> {
        fs::read_dir(format!("/proc/{pid}/task"))
            .expect("the server's threads")
            .flat_map(|task| {
                let children = task.expect("a thread").path().join("children");
                let children = fs::read_to_string(children).unwrap_or_default();
                children
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .filter(|child| {
                fs::read(format!("/proc/{child}/cmdline")).is_ok_and(|cmdline| {
                    cmdline
                        .split(|&byte| byte == 0)
                        .any(|argument| argument == ENGINE_COMMAND.as_bytes())
                })
            })
            .collect()
    }

    impl Browser {
        /// The id of the main worktree of the project at `root`, which this page adds.
        fn worktree(&self, root: &Path) -> String {
            let project = self.json(Method::POST, PROJECTS_API, Some(json!({ "path": root })));
            project[WORKTREES_FIELD][0][ID_FIELD]
                .as_str()
                .expect("a worktree id")
                .to_owned()
        }

        /// A request for `path` sent on a connection of its own, which dropping closes, as a
        /// page that leaves does.
        fn hold(&self, path: &str) -> TcpStream {
            let address = self.origin.strip_prefix(HTTP_SCHEME).expect(&self.origin);
            let mut stream = TcpStream::connect(address).expect("connect to caudra serve");
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nhost: {address}\r\norigin: {}\r\nauthorization: {BEARER}{}\r\n\r\n",
                self.origin, self.token
            )
            .expect("send the request");
            stream
        }
    }

    /// A diff and a merge's preview of a file whose blob rebuilds past their engine's memory cap
    /// are refused with that cap, and the server answers the next request.
    #[test]
    fn reads_past_the_git_engines_memory_cap_are_refused_while_the_server_answers_on() {
        let home = Home::new();
        let (root, commit) = swollen_repository(&home);
        let mut serve = home.serve();
        serve.env(UNBOUNDED_VARIABLE, "1");
        let (_server, browser) = home.started(serve, None);
        let worktree = browser.worktree(&root);
        let reads = [
            (
                format!(
                    "{WORKTREES_API}/{worktree}/git/diff?path={TRACKED}&target=commit&revision={commit}"
                ),
                INTERACTIVE_LIMITS.memory,
            ),
            (
                format!(
                    "{WORKTREES_API}/{worktree}/git/compare/conflict?base={commit}&head={commit}&path={TRACKED}"
                ),
                MERGE_LIMITS.memory,
            ),
        ];
        for (read, cap) in reads {
            let (status, body) = browser.send(Method::GET, &read, None);
            assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{read}: {body}");
            let refusal = ScmError::MemoryLimit(cap / MEBIBYTE).to_string();
            assert!(body.contains(&refusal), "{read}: {body}");
        }
        browser.json(
            Method::GET,
            &format!("{WORKTREES_API}/{worktree}/git/refs"),
            None,
        );
    }

    /// A commit's page names the tags at the commit as its engine reads them, so a tag that a
    /// delta rebuilds over hundreds of mebibytes never swells the server.
    #[test]
    fn a_commits_refs_never_swell_the_server() {
        let home = Home::new();
        let (root, repo) = repository(&home);
        let tree = repo.objects.write_buf(Kind::Tree, b"").expect("a tree");
        let commit = format!("tree {tree}\n{SIGNATURES}\n\ntagged\n");
        let commit = repo
            .objects
            .write_buf(Kind::Commit, commit.as_bytes())
            .expect("a commit");
        fs::write(repo.git_dir().join(HEAD), format!("{commit}\n")).expect("a HEAD");
        let tag = format!("object {commit}\ntype commit\ntag {TAG}\n{TAGGER}\n\nswollen\n");
        let tag = write_pack_of(
            &repo.git_dir().join(OBJECTS),
            Kind::Tag,
            SWOLLEN_TAG_BASE,
            &[Link::Insert(tag.leak().as_bytes())],
        );
        fs::write(repo.git_dir().join(TAG_REF), format!("{tag}\n")).expect("a tag");
        let mut serve = home.serve();
        serve.env(UNBOUNDED_VARIABLE, "1");
        let (server, browser) = home.started(serve, None);
        let worktree = browser.worktree(&root);
        let pid = server.child.id();
        let before = peak_memory(pid);
        let detail = browser.json(
            Method::GET,
            &format!("{WORKTREES_API}/{worktree}/git/commit?id={commit}"),
            None,
        );
        assert_eq!(detail["refs"], json!([{ "kind": "tag", "name": TAG }]));
        let grown = peak_memory(pid).saturating_sub(before);
        assert!(grown < SERVER_GROWTH, "{grown}");
    }

    /// A merge's preview of a file whose sides run to millions of lines works their merge out in
    /// its engine, so the server never holds a slice of each line.
    #[test]
    fn a_merge_previews_lines_never_swell_the_server() {
        let home = Home::new();
        let lines = "\n".repeat(MANY_LINES);
        let (root, [ours, theirs]) = diverged_repository_of(
            &home,
            [
                &lines,
                &format!("{OUR_LINE}{lines}"),
                &format!("{THEIR_LINE}{lines}"),
            ],
        );
        let (server, browser) = home.started(home.serve(), None);
        let worktree = browser.worktree(&root);
        let pid = server.child.id();
        let before = peak_memory(pid);
        let preview = browser.json(
            Method::GET,
            &format!(
                "{WORKTREES_API}/{worktree}/git/compare/conflict?base={ours}&head={theirs}&path={TRACKED}"
            ),
            None,
        );
        let kinds: Vec<_> = preview["regions"]
            .as_array()
            .expect("regions")
            .iter()
            .map(|region| region["kind"].clone())
            .collect();
        assert_eq!(kinds, [json!("conflict"), json!("unchanged")]);
        let grown = peak_memory(pid).saturating_sub(before);
        assert!(grown < SERVER_GROWTH, "{grown}");
    }

    /// A checkout record that is a FIFO no one writes, a linked worktree's `gitdir` here, never
    /// holds up a request for another project, though every request lists them all.
    #[test]
    fn a_checkout_record_that_is_a_fifo_never_holds_up_another_project() {
        let home = Home::new();
        let (root, _) = repository(&home);
        let stalled = home.0.path().join(STALLED_FOLDER);
        gix::init(&stalled).expect("a repository");
        let (_server, browser) = home.started(home.serve(), None);
        let worktree = browser.worktree(&root);
        browser.worktree(&stalled);
        let admin = stalled.join(LINKED_ADMIN);
        fs::create_dir_all(&admin).expect("an admin directory");
        let made = Command::new(MKFIFO)
            .arg(admin.join(GITDIR))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "{made}");
        let mut request = browser.hold(&format!("{WORKTREES_API}/{worktree}/git/refs"));
        request
            .set_read_timeout(Some(ANSWERED_WITHIN))
            .expect("a read timeout");
        let mut status = [0; ANSWERED.len()];
        request.read_exact(&mut status).expect(HELD_UP);
        assert_eq!(status, ANSWERED, "{}", String::from_utf8_lossy(&status));
    }

    /// The most memory the process `pid` has held at once.
    fn peak_memory(pid: u32) -> u64 {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).expect("a status");
        let kibibytes = status
            .lines()
            .find_map(|line| line.strip_prefix(PEAK_FIELD))
            .expect("a peak")
            .trim()
            .trim_end_matches("kB")
            .trim();
        kibibytes.parse::<u64>().expect("kibibytes") * KIBIBYTE
    }

    /// A repository in `home` whose two commits each change [`TRACKED`] from their parent's
    /// differently, and the ids of both.
    fn diverged_repository(home: &Home) -> (PathBuf, [String; 2]) {
        diverged_repository_of(home, ["parent\n", "ours\n", "theirs\n"])
    }

    /// A repository in `home` of three commits of [`TRACKED`]: one holding the first of `texts`,
    /// and two on top of it holding the others, and the ids of those two.
    fn diverged_repository_of(
        home: &Home,
        [parent, ours, theirs]: [&str; 3],
    ) -> (PathBuf, [String; 2]) {
        let (root, repo) = repository(home);
        let commit = |text: &str, parents: &[String]| {
            let blob = repo
                .objects
                .write_buf(Kind::Blob, text.as_bytes())
                .expect("a blob");
            let mut tree = format!("{FILE_MODE} {TRACKED}\0").into_bytes();
            tree.extend(blob.as_bytes());
            let tree = repo.objects.write_buf(Kind::Tree, &tree).expect("a tree");
            let parents: String = parents.iter().map(|id| format!("parent {id}\n")).collect();
            let commit = format!("tree {tree}\n{parents}{SIGNATURES}\n\ndiverged\n");
            repo.objects
                .write_buf(Kind::Commit, commit.as_bytes())
                .expect("a commit")
                .to_string()
        };
        let parent = commit(parent, &[]);
        let ours = commit(ours, std::slice::from_ref(&parent));
        let theirs = commit(theirs, &[parent]);
        fs::write(repo.git_dir().join(HEAD), format!("{ours}\n")).expect("a HEAD");
        (root, [ours, theirs])
    }

    /// Whether a git engine of the process `pid` waits to open a FIFO.
    fn engine_waits_on_a_fifo(pid: u32) -> bool {
        engine_pids(pid).iter().any(|engine| {
            fs::read_dir(format!("/proc/{engine}/task"))
                .into_iter()
                .flatten()
                .flatten()
                .any(|task| {
                    fs::read_to_string(task.path().join(WAIT_CHANNEL))
                        .is_ok_and(|channel| channel == FIFO_OPEN_WAIT)
                })
        })
    }

    /// A mergeability check whose page left while its engine reads ends that engine at once,
    /// and the next check works the merge out afresh.
    #[test]
    fn a_mergeability_whose_page_left_ends_its_git_engine_promptly() {
        let home = Home::new();
        let (root, [ours, theirs]) = diverged_repository(&home);
        let (server, browser) = home.started(home.serve(), None);
        let worktree = browser.worktree(&root);
        stall_index(&root);
        let mergeability =
            format!("{WORKTREES_API}/{worktree}/git/mergeability?base={ours}&head={theirs}");
        let request = browser.hold(&mergeability);
        let pid = server.child.id();
        eventually(NO_MERGE_READ, || engine_waits_on_a_fifo(pid));
        drop(request);
        let left = Instant::now();
        eventually(ENGINES_LEFT, || engines(pid) == 0);
        assert!(left.elapsed() < ENDED_PROMPTLY, "{:?}", left.elapsed());
        fs::remove_file(root.join(".git").join(INDEX)).expect("the FIFO removed");
        let answered = browser.json(Method::GET, &mergeability, None);
        assert_eq!(answered["state"], CONFLICTS);
    }

    /// A diff whose page left while its engine reads ends that engine at once.
    #[test]
    fn a_diff_whose_page_left_ends_its_git_engine_promptly() {
        let home = Home::new();
        let (root, _) = repository(&home);
        let (server, browser) = home.started(home.serve(), None);
        let worktree = browser.worktree(&root);
        stall_index(&root);
        let request = browser.hold(&working_diff(&worktree));
        let pid = server.child.id();
        eventually(NO_ENGINE, || engines(pid) == 1);
        drop(request);
        let left = Instant::now();
        eventually(ENGINES_LEFT, || engines(pid) == 0);
        assert!(left.elapsed() < ENDED_PROMPTLY, "{:?}", left.elapsed());
    }

    /// Diffs past the engines a server runs at once wait for one, and are refused as busy once
    /// none came free, while those running go on.
    #[test]
    fn diffs_past_the_git_engines_a_server_runs_are_refused_as_busy() {
        let home = Home::new();
        let (root, _) = repository(&home);
        let (server, browser) = home.started(home.serve(), None);
        let worktree = browser.worktree(&root);
        stall_index(&root);
        let diff = working_diff(&worktree);
        let running: Vec<_> = (0..MAX_ENGINES).map(|_| browser.hold(&diff)).collect();
        let pid = server.child.id();
        eventually(NO_ENGINE, || engines(pid) == MAX_ENGINES);
        let refused: Vec<_> = thread::scope(|scope| {
            let excess: Vec<_> = (0..EXCESS)
                .map(|_| scope.spawn(|| browser.send(Method::GET, &diff, None)))
                .collect();
            excess
                .into_iter()
                .map(|request| request.join().expect("a reply"))
                .collect()
        });
        let busy = ScmError::Busy.to_string();
        for (status, body) in refused {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            assert!(body.contains(&busy), "{body}");
        }
        assert_eq!(engines(pid), MAX_ENGINES);
        drop(running);
        eventually(ENGINES_LEFT, || engines(pid) == 0);
    }
}
