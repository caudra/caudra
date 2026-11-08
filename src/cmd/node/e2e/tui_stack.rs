//! A linked TUI starts, links, and exits on a thread with a small stack, as
//! a platform whose main thread has 1 MiB (Windows) runs it.

use std::env;
use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use caudra_config::config_file::CONFIG_VERSION;
use caudra_config::providers::PROVIDERS_FORMAT;
use caudra_serve::{LinkStore, pair_hub};
use caudra_storage::StateDir;
use clap::Parser;
use flume::Sender;
use isahc::HttpClient;
use isahc::config::Configurable;
use isahc::http::Method;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use super::{Hub, private_dir};
use crate::cli::Cli;
use crate::cmd::{self, HeldToExit};
use crate::startup::Startup;

const ROLE: &str = "CAUDRA_TUI_STACK_TEST_ROLE";
const TUI_ROLE: &str = "tui";
const NAMESPACE: &str = "caudra-tui-stack-test";
const MODEL: &str = "fixture/model";
const UNREACHABLE_PROVIDER: &str = "http://127.0.0.1:9/v1";
const STACK_BYTES: usize = 1 << 20;
const BUDGET: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(20);
const BUFFER_BYTES: usize = 8192;
const SCREEN_LIMIT: usize = 1 << 17;
const LINK_STATUS: &str = "ADE · ";
const LEAVE_ALT_SCREEN: &str = "\x1b[?1049l";
const EXIT: &str = "exit";
const TIMEOUT: &str = "the small-stack TUI test exceeded its deadline";
const NO_PTY: &str = "SKIP small-stack TUI test: PTYs are unavailable";

fn mkdir(path: &Path) {
    DirBuilder::new()
        .recursive(true)
        .mode(super::PRIVATE_DIR_MODE)
        .create(path)
        .unwrap();
}

fn configure(config: &Path) {
    let directory = config.join(NAMESPACE);
    mkdir(&directory);
    fs::write(
        directory.join("caudra.toml"),
        format!(
            r#"version = {CONFIG_VERSION}
[experimental]
serve = true
[models]
refresh = false
[ui]
update_check = false
changelog_on_update = false
splash_animation = false
[link]
auto_local = false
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
base_url = "{UNREACHABLE_PROVIDER}"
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
}

fn linked(hub: &Hub, pid: u32) -> bool {
    hub.json(Method::GET, super::NODES_PATH, None)
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["instances"].as_array())
        .flatten()
        .any(|instance| instance["pid"] == pid)
}

fn capture(mut output: Box<dyn Read + Send>, screen: Arc<Mutex<Vec<u8>>>, wake: Sender<()>) {
    thread::spawn(move || {
        let mut bytes = [0; BUFFER_BYTES];
        while let Ok(count) = output.read(&mut bytes) {
            if count == 0 {
                break;
            }
            let mut screen = screen.lock().unwrap();
            screen.extend_from_slice(&bytes[..count]);
            let excess = screen.len().saturating_sub(SCREEN_LIMIT);
            screen.drain(..excess);
            let _ = wake.try_send(());
        }
    });
}

#[test]
fn a_linked_tui_starts_and_exits_within_a_one_mebibyte_stack() {
    if env::var(ROLE).as_deref() == Ok(TUI_ROLE) {
        let cli =
            Cli::try_parse_from(["caudra", "--model", MODEL, "--no-plugins", "--no-commands"])
                .unwrap();
        thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn(|| cmd::dispatch(cli, Startup::load(), &mut HeldToExit::default()).unwrap())
            .unwrap()
            .join()
            .unwrap();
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
    let home = private_dir();
    for directory in ["home", "state", "config", "data", "cache", "tmp", "project"] {
        mkdir(&home.path().join(directory));
    }
    configure(&home.path().join("config"));
    let hub_root = private_dir();
    super::keep_server_log();
    let mut hub = Hub::start(
        &StateDir::from_path(hub_root.path().to_owned()),
        super::ANY_PORT,
    );
    hub.http = HttpClient::builder().proxy(None).build().unwrap();
    let state = home.path().join("state").join(NAMESPACE);
    mkdir(&state);
    let invitation = hub.json(Method::POST, super::INVITATIONS_PATH, None);
    pair_hub(
        &LinkStore::open(&state).unwrap(),
        invitation["urls"][0].as_str().unwrap(),
        Some(super::HUB_LABEL),
    )
    .unwrap();

    let mut command = CommandBuilder::new(env::current_exe().unwrap());
    command.args(["--exact", thread::current().name().unwrap(), "--nocapture"]);
    command.env_clear();
    command.env("PATH", env::var_os("PATH").unwrap_or_default());
    command.env("HOME", home.path().join("home"));
    command.env("XDG_STATE_HOME", home.path().join("state"));
    command.env("XDG_CONFIG_HOME", home.path().join("config"));
    command.env("XDG_DATA_HOME", home.path().join("data"));
    command.env("XDG_CACHE_HOME", home.path().join("cache"));
    command.env("TMPDIR", home.path().join("tmp"));
    command.env("CAUDRA_NAMESPACE", NAMESPACE);
    command.env("TERM", "xterm-256color");
    command.env("SHELL", "/bin/sh");
    command.env("LANG", "C.UTF-8");
    command.env(ROLE, TUI_ROLE);
    command.cwd(home.path().join("project"));
    let screen = Arc::new(Mutex::new(Vec::new()));
    let (wake, changed) = flume::bounded(1);
    capture(
        pair.master.try_clone_reader().unwrap(),
        Arc::clone(&screen),
        wake,
    );
    let mut input = pair.master.take_writer().unwrap();
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let pid = child.process_id().unwrap();
    let until = Instant::now() + BUDGET;
    let output = || String::from_utf8_lossy(&screen.lock().unwrap()).into_owned();
    let wait = |what: &str, ready: &mut dyn FnMut() -> bool| {
        while !ready() {
            assert!(Instant::now() < until, "{TIMEOUT}: {what}: {:?}", output());
            let _ = changed.recv_timeout(POLL);
        }
    };

    wait("linked and drawn", &mut || {
        output().contains(LINK_STATUS) && linked(&hub, pid)
    });
    write!(input, "\x01\x7f\x1b[200~{EXIT}\x1b[201~\r").unwrap();
    input.flush().unwrap();
    wait("exited", &mut || matches!(child.try_wait(), Ok(Some(_))));

    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}: {:?}", output());
    assert!(output().contains(LEAVE_ALT_SCREEN));
}
