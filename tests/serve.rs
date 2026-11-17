//! `caudra serve` as a user runs it, in a home of its own: one server per
//! state directory, and a second start that points at the first.

#![cfg(unix)]

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
use caudra_config::{Feature, FeatureDisabled};
use caudra_serve::{
    HTTP_SCHEME, LOGIN_CODE_FIELD, LOGIN_FRAGMENT, LOGIN_PATH, NO_SERVER_LINE, PAIR_LINE,
    READY_LINE, RECORD_FILE, RUNNING_LINE, SIGNED_IN_LINE, SOCKET_DIRECTORY, SOCKET_FILE,
    STOPPED_LINE, no_interface_line, no_pair_line, pid_line,
};
use tempfile::TempDir;
use test_case::test_case;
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
    let config = format!(
        "version = {CONFIG_VERSION}\n[experimental]\nserve = true\nconnect = true\n[connect]\nenabled = false\n"
    );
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

struct Home(TempDir);

impl Home {
    /// Owner-only, as the state directory a user's Caudra trusts must be,
    /// with the web server turned on.
    fn new() -> Self {
        let home = Self::without_serve();
        let config = home.0.path().join(CONFIG_HOME).join(NAMESPACE);
        fs::create_dir_all(&config).expect("config directory");
        fs::write(
            config.join(CONFIG_FILE),
            format!(
                "version = {CONFIG_VERSION}\n\n[experimental]\n{} = true\n",
                Feature::Serve.key()
            ),
        )
        .expect("global config");
        home
    }

    fn without_serve() -> Self {
        let home = TempDir::new().expect("tempdir");
        fs::set_permissions(home.path(), fs::Permissions::from_mode(OWNER_ONLY))
            .expect("owner-only home");
        Self(home)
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

    fn signal(&self, signal: libc::c_int) {
        let pid = libc::pid_t::try_from(self.child.id()).expect("pid fits");
        // SAFETY: `pid` is this test's own child, not yet reaped.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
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
    let login_url = server.next_line();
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

#[test_case(&SERVE_ANY_PORT ; "serve")]
#[test_case(&SERVE_PAIR ; "pair")]
fn serve_needs_the_experiment(args: &[&str]) {
    let home = Home::without_serve();

    let refused = Home::output(home.caudra(args));

    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&FeatureDisabled(Feature::Serve).to_string()),
        "{stderr}"
    );
    assert!(!home.state().join(RECORD_FILE).exists());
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
