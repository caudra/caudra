//! The built `caudra` binary as microsandbox's runtime, driven through Caudra's own backend and
//! registry: boot, commands, a terminal that outlives its viewer, a stop and start that keep the
//! disk, and a reopened registry that finds the computer again. Opt into real VMs and kernel downloads
//! with `CAUDRA_COMPUTER_KVM=1` on Linux or `CAUDRA_COMPUTER_HVF=1` on Apple Silicon. The desktop test also needs
//! `CAUDRA_COMPUTER_DESKTOP_IMAGE` naming a `docker save` archive of the `desktop-ubuntu` image.
//! Debug builds only, since it waits on the registry's and the server's test hooks.

#![cfg(all(caudra_computers, debug_assertions))]

#[path = "computer_runtime/templates.rs"]
mod templates;

use std::env;
use std::fs::{DirBuilder, File};
use std::future::Future;
use std::io::Write as _;
use std::iter;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use caudra_agent::code::js::JsRunner;
use caudra_agent::code::runner as script_runner;
use caudra_agent::decisions::Decisions;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::scratch;
use caudra_agent::tools::native as native_tools;
use caudra_agent::tools::native::code::CodeTool;
use caudra_agent::tools::native::computer::wire::{
    ActReply, ActResult, AgentCall, AgentRequest, ElementOp, ElementReply, ObserveReply,
    PROTOCOL_VERSION, WaitForReply,
};
use caudra_agent::tools::native::computer::{self as computer_tool, ComputerReach};
use caudra_agent::tools::{Tool, ToolContext, ToolRegistry, cli_tool_ctx};
use caudra_agent::types::ToolOutput;
use caudra_computer::backend::{
    BackendError, Command, ComputerBackend, ComputerState, ExecEvent, ExecOutput, ExecSpec,
    FileRead, ProcessSpec, PtyAttachment, PtyEvent, PtySize, PtySpec, Resize, collect,
};
use caudra_computer::desktop::a11y::TERMINAL_ROLE;
use caudra_computer::desktop::input::{self, Button, Point};
use caudra_computer::desktop::screen::Frame;
use caudra_computer::desktop::shots::{Aim, ShotError};
use caudra_computer::desktop::{
    Act, DesktopError, DesktopTarget, Desktops, Effect, Screenshot, keys, rfb,
};
use caudra_computer::microsandbox::MicrosandboxBackend;
use caudra_computer::registry::{
    Computers, CreateRequest, DesktopState, Opened, RegistryError, ResizePolicy, USER_CREATOR,
};
use caudra_computer::runtime::home::MAX_HOME_BYTES;
use caudra_computer::runtime::kernel::{self, KernelStatus};
use caudra_config::client::{self, HttpClient};
use caudra_config::decisions::{
    DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig, FeatureMode,
};
use caudra_config::spaces::{CallerSpace, SpaceContext};
use caudra_config::{ComputersConfig, PermissionsConfig, ProxyRoute};
use caudra_serve::{
    HTTP_SCHEME, LOGIN_CODE_FIELD, LOGIN_FRAGMENT, LOGIN_PATH, desktop_clipboard,
    desktop_element_call,
};
use caudra_storage::StateDir;
use caudra_storage::computers::ComputerStore;
use caudra_storage::decision_log::{DecisionFilter, DecisionLog};
use caudra_storage::id::{SessionId, SessionRef};
use caudra_storage::sessions::SessionLease;
use caudra_storage::tool_outputs::ToolOutputStore;
use color_eyre::Result;
use color_eyre::eyre::{ensure, eyre};
use futures_util::{SinkExt, StreamExt};
use http::header::{AUTHORIZATION, CONTENT_TYPE, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use http::{Method, Request};
use microsandbox::config::set_sdk_msb_path;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, client_async};

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
#[cfg(target_os = "linux")]
const GATE_ENV: &str = "CAUDRA_COMPUTER_KVM";
#[cfg(target_os = "macos")]
const GATE_ENV: &str = "CAUDRA_COMPUTER_HVF";
#[cfg(target_os = "macos")]
const SIGN_SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/sign-macos.py");
const GATE_ON: &str = "1";
const KERNEL_ENV: &str = "CAUDRA_COMPUTER_TEST_KERNEL";
#[cfg(target_os = "linux")]
const KVM_DEVICE: &str = "/dev/kvm";
/// The temp directory nextest picks is too deep for the sockets a home holds.
#[cfg(target_os = "linux")]
const SHORT_TEMP_ROOT: &str = "/tmp";
#[cfg(target_os = "macos")]
const SHORT_TEMP_ROOT: &str = "/private/tmp";
const HOME_PREFIX: &str = "caudra-msb";
/// Where microsandbox keeps each VM inside its home.
const SANDBOXES_DIR: &str = "sandboxes";
const NAME_PREFIX: &str = "vm-it";
const SIZE_NAME_PREFIX: &str = "vm-size";
const IMAGE: &str = "ubuntu:24.04";
const CPUS: u32 = 1;
const MEMORY_MIB: u32 = 512;
const DISK_GIB: u32 = 2;
const GROWN_CPUS: u32 = 2;
const LIVE_DISK_GIB: u32 = 4;
const STOPPED_DISK_GIB: u32 = 6;
const MIB_PER_GIB: u64 = 1024;
const UNBOOTABLE_MEMORY_MIB: u32 = 1;
const COUNT_CPUS: &str = "nproc";
const ROOT_DISK_MIB: &str = "df -BM --output=size / | tail -n1 | tr -dc 0-9";
const EXIT_SCRIPT: &str = "echo out; echo err >&2; exit 3";
const EXIT_CODE: i32 = 3;
const STDOUT: &[u8] = b"out\n";
const STDERR: &[u8] = b"err\n";
const PTY_SHELL: &str = "exec sh";
const PTY_SIZE: PtySize = PtySize { rows: 24, cols: 80 };
const FIRST_INPUT: &[u8] = b"echo first-$((6*7))\n";
const FIRST_OUTPUT: &str = "first-42";
const SECOND_INPUT: &[u8] = b"echo second-$((7*7))\n";
const SECOND_OUTPUT: &str = "second-49";
const EXIT_INPUT: &[u8] = b"exit\n";
const REPLAY_BYTES: usize = 4096;
const OUTPUT_WAIT: Duration = Duration::from_secs(30);
const KEPT_FILE: &str = "/root/kept.txt";
const KEPT: &[u8] = b"kept across a stop";
const SUCCESS: &str = "true";
/// A file that never ends, which a read must refuse before reading.
const ENDLESS_FILE: &str = "/dev/zero";
const HANGING_SCRIPT: &str = "sleep 600";
const KILL_WAIT: Duration = Duration::from_secs(30);
const DESKTOP_IMAGE_ENV: &str = "CAUDRA_COMPUTER_DESKTOP_IMAGE";
const DESKTOP_NAME_PREFIX: &str = "kvm-desktop";
const DESKTOP_CPUS: u32 = 2;
const DESKTOP_MEMORY_MIB: u32 = 2048;
const DESKTOP_DISK_GIB: u32 = 4;
/// The longer edge of the scaled screenshot the test clicks through.
const SMALL_DIMENSION: u32 = 640;
const BOOT_WAIT: Duration = Duration::from_secs(120);
const RETRY: Duration = Duration::from_millis(200);
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Makes xfce4-terminal blink its cursor, so the screen around it animates.
const BLINKING_CURSOR: &str =
    "xfconf-query -c xfce4-terminal -p /misc-cursor-blinks -n -t bool -s true";
const OPEN_TERMINAL: &str = "setsid -f xfce4-terminal >/dev/null 2>&1";
/// Waits for the terminal's window and prints its place as `X=`, `Y=`, `WIDTH=` and `HEIGHT=`
/// lines.
const TERMINAL_WINDOW: &str =
    "xdotool search --sync --onlyvisible --class xfce4-terminal getwindowgeometry --shell";
const DESKTOP_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
const TYPED: &str = "echo hi-$((6*7))\n";
const ECHOED: &str = "hi-42";
const SELECT_ALL_AND_COPY: &str = "ctrl+shift+a ctrl+shift+c";
const CLOSE_MENU: &str = "escape";
const XAUTHORITY_FILE: &str = ".Xauthority";
const KILL_VNC_SERVER: &str = "pkill -x 'Xvnc|Xtigervnc'";
const ROOT: &str = "root";
const BYTES_PER_PIXEL: usize = 4;
const SESSION: &str = "kvm-session";
/// How long the test watches the terminal for its cursor to blink.
const BLINK_WAIT: Duration = Duration::from_secs(5);
/// The longest edge of a change between two frames that the test takes for the cursor.
const MAX_CURSOR_EDGE: u32 = 48;
/// How far right of the blinking cursor the test clicks first, in desktop pixels.
const BESIDE_CURSOR: u32 = 16;
/// How far right of the click before each click beside the cursor lands, in desktop pixels: past
/// the reach of a repeat even through a screenshot at half size, and still inside the patch
/// around the cursor.
const CLICK_STEP: u32 = 12;
/// Clicks beside the blinking cursor, each through the screenshot the last one returned.
const CLICKS_BESIDE_CURSOR: u32 = 3;
/// Clicks beside the blinking cursor the test may take until one changes nothing larger than
/// the cursor on the whole screen, which the panel's clock can change at any moment.
const REPEAT_ATTEMPTS: u32 = 3;
const OPEN_EDITOR: &str = "setsid -f mousepad >/dev/null 2>&1";
const EDITOR_WINDOW: &str = "xdotool search --sync --onlyvisible --class mousepad";
const EDITOR_TITLE_END: &str = "Mousepad";
/// Opens a second editor window, waits until it is the active one, and prints its title.
const OPEN_SECOND_EDITOR: &str = "before=$(xdotool getactivewindow); \
    setsid -f mousepad --opening-mode=window >/dev/null 2>&1; \
    while [ \"$(xdotool getactivewindow)\" = \"$before\" ]; do sleep 0.2; done; \
    xdotool getactivewindow getwindowname";
const TEXT_ROLE: &str = "text";
const EDITOR_TYPED: &str = "typed-through-act";
const SELECT_ALL_AND_COPY_TEXT: &str = "ctrl+a ctrl+c";
const MENU_ROLE: &str = "menu";
const MENU_ITEM_ROLE: &str = "menu item";
const FILE_MENU: &str = "File";
const OPEN_ITEM: &str = "Open...";
const FILE_CHOOSER_ROLE: &str = "file chooser";
const FILE_CHOOSER: &str = "File Chooser Widget";
const DIALOG_WAIT_SECS: u64 = 20;
const ENGINE_URL_ENV: &str = "CAUDRA_COMPUTER_ENGINE_URL";
const ENGINE_MODEL_ENV: &str = "CAUDRA_COMPUTER_ENGINE_MODEL";
/// Names the file the live run writes its logged decisions to, one JSON row per line.
const CALIBRATION_ENV: &str = "CAUDRA_COMPUTER_CALIBRATION";
const ENGINE_NAME: &str = "live";
const LIVE_PREFIX: &str = "cl";
const DATA_HOME: &str = "d";
const STATE_HOME: &str = "s";
/// The XDG directories of the live run's own `caudra serve`, by the variable that names each.
const XDG_DIRS: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", "c"),
    ("XDG_DATA_HOME", DATA_HOME),
    ("XDG_STATE_HOME", STATE_HOME),
    ("XDG_CACHE_HOME", "k"),
];
/// What a debug build names its directory in each XDG one.
const DEBUG_APP_DIR: &str = "caudra-debug";
/// The computers home a server keeps in its data directory.
const MSB_HOME: &str = "msb";
const SERVE_ARGS: [&str; 5] = ["serve", "--port", "0", "--no-open", "--no-startup-link"];
const SERVE_LOG: &str = "serve.log";
const PROJECT_DIR: &str = "project";
const AGENT_STATE_DIR: &str = "agent";
/// Where the agent's screenshots go, in its state directory.
const SCRATCH_DIR: &str = "scratch";
const PRIVATE_MODE: u32 = 0o700;
const LIVE_COMPUTER: &str = "desk";
const DESKTOP_USER_HOME: &str = "/home/ubuntu";
const DESKTOP_DISPLAY: &str = ":1";
const PANEL_UP: &str = "xdotool search --onlyvisible --class xfce4-panel";
const EDITOR_GOAL: &str = "open the text editor, write hello, save to ~/hello.txt";
const EDITOR_INPUTS: &str = r#"{ content: "hello", path: "~/hello.txt" }"#;
const SAVED_FILE: &str = "/home/ubuntu/hello.txt";
const SAVED_TEXT: &str = "hello";
/// Mousepad without its accessibility bridge, so the screen lists no elements. A running
/// Mousepad would open the window in its own process, so it goes first. A fresh profile keeps
/// it from offering to restore what the editor run left unsaved.
const OPEN_BARE_EDITOR: &str = "pkill -x mousepad; while pgrep -x mousepad >/dev/null; do sleep 0.1; done; \
     XDG_CONFIG_HOME=$(mktemp -d) XDG_DATA_HOME=$(mktemp -d) GSETTINGS_BACKEND=memory \
     NO_AT_BRIDGE=1 setsid -f mousepad >/dev/null 2>&1";
const BARE_EDITOR_UP: &str = "xdotool search --sync --onlyvisible --class mousepad";
const GRID_GOAL: &str = "quit the text editor through its File menu";
/// What the live run steers a run that stopped for guidance with, as an agent would.
const EDITOR_GUIDANCE: &str = "The text editor is Mousepad: click the word Applications at the top left corner of the screen, then Accessories, then Mousepad. In Mousepad, type the content input into the document, press Ctrl+S, type the path input as the file name, and press Enter.";
const GRID_GUIDANCE: &str =
    "The File menu is at the top left of the editor window, and Quit is its last item.";
/// The editor goal takes about seven steps, and the engine may stop for guidance at the start
/// and after each window it opens.
const MAX_STEERS: usize = 4;
const CLOSE_EDITOR: &str =
    "pkill -x mousepad; while pgrep -x mousepad >/dev/null; do sleep 0.1; done";
/// A goal the bare desktop already shows met, which a run finishes without input.
const MET_GOAL: &str = "close the text editor";
const MET_GUIDANCE: &str = "The text editor is Mousepad.";
const EDITOR_LEFT: &str = "pgrep -x mousepad || echo gone";
const EDITOR_GONE: &str = "gone";
const DONE_STATUS: &str = "done";
const GOAL_CHECK_OP: &str = "done";
/// The probability below which a run never acts.
const ACT_CONFIDENCE: f64 = 0.7;
/// How long one decision may wait on an engine other clients keep busy.
const SHARED_ENGINE_TIMEOUT_MS: u64 = 60_000;
const CODE_SECONDS: u64 = 900;
const COMPUTER_FEATURE: &str = "computer";
const LOGGED_DECISIONS: usize = 1000;
const WHOLE_FILE: FileRead = FileRead {
    offset: 0,
    length: KEPT.len(),
    max_size: Some(KEPT.len() as u64),
};
/// Names a `docker save` archive of a `desktop-ubuntu` built before its windows were listed.
const PREVIOUS_DESKTOP_IMAGE_ENV: &str = "CAUDRA_COMPUTER_PREVIOUS_DESKTOP_IMAGE";
const PREVIOUS_TAG: &str = "desktop-ubuntu-previous";
const WINDOWS_PREFIX: &str = "cw";
const WINDOWS_COMPUTER: &str = "windows";
const PREVIOUS_COMPUTER: &str = "unlisted";
const READ_TREE: &str = "caudra-a11y";
const LIST_WINDOWS: &str = "caudra-a11y --windows";
const TREE_VERSION: u64 = 3;
const WINDOWS_VERSION: u64 = 4;
const EDITOR_APP: &str = "mousepad";
/// Applications whose windows the desktop shows but never lists.
const UNLISTED_APPS: [&str; 2] = ["xfce4-panel", "xfdesktop"];
const SAVE_AS: &str = "ctrl+shift+s";
const MAXIMIZE: &str = "alt+f10";
const MINIMIZE_ACTIVE: &str = "xdotool getactivewindow windowminimize";
const RESTORE_EDITOR: &str = "xdotool search --name ' - Mousepad$' windowactivate";
const OTHER_WORKSPACE: &str = "xdotool set_desktop 1";
const FIRST_WORKSPACE: &str = "xdotool set_desktop 0";
const NOTIFY: &str = "notify-send -u critical -t 0 'Build finished' 'All tests passed'";
const BROWSERS: &str = "command -v google-chrome chromium chromium-browser; true";
const PACKAGES: &str = "dpkg-query -W -f '${Package} ${Version}, ' xfce4-notifyd mousepad xdotool";
/// Prints the version `caudra-a11y` wrote.
const PRINT_VERSION: &str =
    r#" | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["version"])'"#;
/// Prints how the X server shows each notification: framed by the window manager, or not.
const NOTIFICATION_FRAMES: &str = r#"caudra-a11y --windows | python3 -I -c 'import json, sys; print(*["managed" if c["managed"] else "override-redirect" for c in json.load(sys.stdin)["screen"]["clients"] if c["type"] == "notification"])'"#;
/// Opens a terminal that scrolls without end, the load the latency is measured under.
const SCROLLING_TERMINAL: &str =
    "setsid -f xfce4-terminal -x sh -c 'while :; do ls -lR /usr; done' >/dev/null 2>&1";
const STOP_SCROLLING: &str = "pkill -x xfce4-terminal; true";
/// Screenshots taken with and without the windows, each, for the latency.
const LATENCY_SAMPLES: usize = 30;
/// How far a pointer or a scaled bound may round, in screenshot pixels.
const ROUNDING: i64 = 2;
/// The share of the screen's height a maximized window takes at least, below the panel.
const MAXIMIZED_HEIGHT_SHARE: f64 = 0.85;
const OPENED: &str = "opened";
const CLOSED: &str = "closed";
const MINIMIZED: &str = "minimized";
const RESTORED: &str = "restored";
const MAXIMIZED: &str = "maximized";
const WORKSPACE: &str = "workspace";
const NOTIFICATION: &str = "notification";
/// The size the user picks in the resolution menu, which the desktop keeps through a restart.
const USER_SIZE: (u16, u16) = (1920, 1080);
/// The size the menu resets the desktop to.
const DEFAULT_SIZE: (u16, u16) = (1280, 800);
/// The `max_dimension` that keeps a screenshot of [`USER_SIZE`] at full size.
const FULL_SIZE: u32 = 1920;
const SERVE_PAIR: [&str; 2] = ["serve", "pair"];
const LOOPBACK_ORIGIN: &str = "http://127.0.0.1:";
const NO_PAIR_LINK: &str = "caudra serve pair printed no loopback link";
const TOKEN_FIELD: &str = "token";
const TICKET_FIELD: &str = "ticket";
const BEARER: &str = "Bearer ";
const JSON_TYPE: &str = "application/json";
const WEBSOCKET_SCHEME: &str = "ws://";
const COMPUTERS_PATH: &str = "/api/n/self/computers";
const DESKTOP_PROTOCOL: &str = "caudra.desktop";
const TICKET_PROTOCOL_PREFIX: &str = "caudra.ticket.";
const TYPE_FIELD: &str = "type";
const OWNER_FIELD: &str = "owner";
const GENERATION_FIELD: &str = "generation";
const CONTROL_MESSAGE: &str = "control";
const ERROR_MESSAGE: &str = "error";
const USER_OWNER: &str = "user";
const TAKE_CONTROL: &str = "takeControl";
const HAND_BACK: &str = "handBack";
const RESOLUTION: &str = "resolution";
const ACK: &str = "ack";
const FRAME_LENGTH_BYTES: usize = 4;
const SHORT_FRAME: &str = "a viewer frame ended inside its header";
const VIEWER_WAIT: Duration = Duration::from_secs(60);
const VIEWER_CLOSED: &str = "the desktop viewer closed";
const VIEWER_SILENT: &str = "the desktop viewer did not answer within";

#[test]
fn caudra_runs_computers_as_its_own_runtime() {
    on_host(NAME_PREFIX, exercise);
}

/// Grows a computer's disk and CPUs while it runs, its disk again while it is stopped, then
/// restarts it with too little memory to boot, which starts it again with its old size.
#[test]
fn caudra_changes_a_computers_size() {
    on_host(SIZE_NAME_PREFIX, resized);
}

fn live() -> bool {
    if env::var(GATE_ENV).as_deref() != Ok(GATE_ON) {
        return false;
    }
    #[cfg(target_os = "linux")]
    assert!(Path::new(KVM_DEVICE).exists(), "missing {KVM_DEVICE}");
    #[cfg(target_os = "macos")]
    assert!(
        Process::new("python3")
            .args([SIGN_SCRIPT, BINARY])
            .status()
            .unwrap()
            .success()
    );
    #[cfg(target_os = "macos")]
    assert!(
        Process::new("python3")
            .args([SIGN_SCRIPT, "--verify", BINARY])
            .status()
            .unwrap()
            .success()
    );
    set_sdk_msb_path(BINARY);
    true
}

async fn install_kernel(home: &Path) -> Result<()> {
    if let KernelStatus::Missing(offer) = kernel::status(home)? {
        if let Some(path) = env::var_os(KERNEL_ENV) {
            offer.install_test_kernel(Path::new(&path))?;
        } else {
            timed("downloaded the kernel", offer.accept(&|_| {})).await?;
        }
    }
    Ok(())
}

fn required_archive(key: &str) -> PathBuf {
    let path =
        PathBuf::from(env::var_os(key).unwrap_or_else(|| panic!("set {key} for this live test")));
    assert!(
        path.is_file(),
        "{key} does not name a file: {}",
        path.display()
    );
    path
}

/// Runs `work` on a computer of its own in a fresh microsandbox home, then removes the computer.
fn on_host(prefix: &str, work: impl AsyncFnOnce(&Path, &StateDir, &str) -> Result<()>) {
    if !live() {
        return;
    }
    let home = tempfile::Builder::new()
        .prefix(HOME_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    assert!(home.path().as_os_str().as_bytes().len() <= MAX_HOME_BYTES);
    let state = StateDir::from_path(home.path().join("state"));
    Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run(home.path(), &state, prefix, work));
}

/// Boots `desktop-ubuntu`, clicks into a terminal on its desktop through a scaled screenshot, types
/// a command over VNC, and reads its output back through the clipboard call the server answers.
/// Then restarts the computer and checks that the desktop comes back and refuses the old screenshot.
/// It reads the terminal's text over AT-SPI, opens the editor's Open dialog through its menus
/// with `act`, and waits for the dialog with `wait_for`.
/// Last, kills the VNC server in the guest and checks that a start brings the desktop back.
#[test]
fn caudra_drives_a_desktop_computer() {
    if !live() {
        return;
    }
    let archive = required_archive(DESKTOP_IMAGE_ENV);
    let home = tempfile::Builder::new()
        .prefix(HOME_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    let state = StateDir::from_path(home.path().join("state"));
    Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            install_kernel(home.path()).await.unwrap();
            let name = format!("{DESKTOP_NAME_PREFIX}-{}", std::process::id());
            let Opened { computers, .. } = open(home.path(), &state).await.unwrap();
            let computers = Arc::new(computers);
            let driven = drive_desktop(&computers, &name, &archive).await;
            let removed = timed("removed", computers.remove(&name, true, None)).await;
            driven.unwrap();
            removed.unwrap();
        });
}

/// Opens, minimizes, maximizes, moves and closes windows on a `desktop-ubuntu` computer of a
/// `caudra serve` of its own, and checks what the screenshots and observations agents get say
/// about them: the windows, the pointer, notifications, and what changed since each session's
/// last look. Prints how long reading the windows adds to a screenshot, on an idle desktop and
/// under a scrolling terminal. Then resizes the desktop through its viewer socket as the web page
/// does, restarts the computer, and checks that the desktop comes back at that size, the next
/// look counting no changes from before, and that it resets to the default size. With
/// `CAUDRA_COMPUTER_PREVIOUS_DESKTOP_IMAGE` naming an archive built before images listed their
/// windows, checks first that its desktop lists none.
#[test]
fn caudra_tells_agents_about_a_desktops_windows() {
    if !live() {
        return;
    }
    let archive = required_archive(DESKTOP_IMAGE_ENV);
    let previous = env::var_os(PREVIOUS_DESKTOP_IMAGE_ENV).map(PathBuf::from);
    let root = tempfile::Builder::new()
        .prefix(WINDOWS_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    let server = Server::in_dir(root.path());
    let runtime = Runtime::new().unwrap();
    let unlisted = previous.map(|archive| {
        runtime
            .block_on(loaded_image(&server.home, &archive, Some(PREVIOUS_TAG)))
            .unwrap()
    });
    let image = runtime
        .block_on(loaded_image(&server.home, &archive, None))
        .unwrap();
    let _served = server.serve(root.path());
    let page = server.signed_in(runtime.handle().clone()).unwrap();
    let sessions = [SessionId::generate(), SessionId::generate()];
    let _leases = sessions.map(|id| SessionLease::acquire(&server.state, id).unwrap());
    let reach = caudra_serve::computer_reach(server.state);
    let agent_state = StateDir::from_path(private_dir(&root.path().join(AGENT_STATE_DIR)));
    let [mine, theirs] = sessions.map(|id| id.to_string());
    let listed = smol::block_on(windows_told(
        &reach,
        (&image, unlisted.as_deref()),
        [&mine, &theirs],
        (&root.path().join(PROJECT_DIR), &agent_state),
        &page,
    ));
    let created = iter::once(WINDOWS_COMPUTER).chain(unlisted.as_ref().map(|_| PREVIOUS_COMPUTER));
    let removed: Vec<Result<Value>> = created
        .map(|name| {
            smol::block_on(agent_call(
                &reach,
                AgentRequest::Remove {
                    name: name.to_owned(),
                    stop: true,
                },
            ))
        })
        .collect();
    listed.unwrap();
    for removed in removed {
        removed.unwrap();
    }
}

/// Runs `computer.run` through the `code` tool on a desktop computer of a `caudra serve` of its
/// own, with the decision engine `CAUDRA_COMPUTER_ENGINE_URL` serves as
/// `CAUDRA_COMPUTER_ENGINE_MODEL`: toward [`EDITOR_GOAL`], checked through `computer.exec`, then
/// toward [`GRID_GOAL`] in an editor whose accessibility bridge is off, which only the grid
/// reaches, then toward [`MET_GOAL`] once the editor is gone. No run may act below
/// [`ACT_CONFIDENCE`] or end done while its check fails. The editor run must end done; the other
/// two may stop instead, as they record the engine's answers for calibration. Writes the
/// decisions the engine answered to the file `CAUDRA_COMPUTER_CALIBRATION` names, for the
/// calibration fixture.
#[test]
fn caudra_runs_a_desktop_toward_a_goal_with_a_live_engine() {
    if !live() {
        return;
    }
    let archive = required_archive(DESKTOP_IMAGE_ENV);
    let url = env::var(ENGINE_URL_ENV).expect(ENGINE_URL_ENV);
    let model = env::var(ENGINE_MODEL_ENV).expect(ENGINE_MODEL_ENV);
    let root = tempfile::Builder::new()
        .prefix(LIVE_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    let server = Server::in_dir(root.path());
    let image = Runtime::new()
        .unwrap()
        .block_on(loaded_image(&server.home, &archive, None))
        .unwrap();
    let _served = server.serve(root.path());
    let reach = caudra_serve::computer_reach(server.state);
    let agent_state = StateDir::from_path(private_dir(&root.path().join(AGENT_STATE_DIR)));
    let driven = smol::block_on(drive_live(
        &reach,
        &image,
        &root.path().join(PROJECT_DIR),
        &agent_state,
        endpoint(&url, &model),
    ));
    let removed = smol::block_on(agent_call(
        &reach,
        AgentRequest::Remove {
            name: LIVE_COMPUTER.to_owned(),
            stop: true,
        },
    ));
    let written = write_calibration(&agent_state);
    driven.unwrap();
    removed.unwrap();
    written.unwrap();
}

/// The directories of a `caudra serve` of a test's own under `root`: its XDG ones, the computers
/// home in its data directory, and its state directory.
struct Server {
    xdg: Vec<(&'static str, PathBuf)>,
    home: PathBuf,
    state: StateDir,
}

impl Server {
    fn in_dir(root: &Path) -> Self {
        let xdg = XDG_DIRS
            .iter()
            .map(|(variable, dir)| (*variable, private_dir(&root.join(dir))))
            .collect();
        let app_dir = |home: &str| root.join(home).join(DEBUG_APP_DIR);
        Self {
            xdg,
            home: private_dir(&app_dir(DATA_HOME).join(MSB_HOME)),
            state: StateDir::from_path(app_dir(STATE_HOME)),
        }
    }

    /// Starts the server, logging to [`SERVE_LOG`] in `root`.
    fn serve(&self, root: &Path) -> Served {
        let serve_log = File::create(root.join(SERVE_LOG)).unwrap();
        Served(
            Process::new(BINARY)
                .args(SERVE_ARGS)
                .envs(self.xdg.iter().map(|(variable, dir)| (*variable, dir)))
                .stdin(Stdio::null())
                .stdout(serve_log.try_clone().unwrap())
                .stderr(serve_log)
                .spawn()
                .unwrap(),
        )
    }
}

/// A `caudra serve` a test started, stopped when dropped.
struct Served(Child);

impl Server {
    /// Signs a page in to the server through a link `caudra serve pair` prints once the server
    /// runs, its viewer sockets opened on `runtime`.
    fn signed_in(&self, runtime: Handle) -> Result<Page> {
        let started = Instant::now();
        let link = loop {
            let paired = Process::new(BINARY)
                .args(SERVE_PAIR)
                .envs(self.xdg.iter().map(|(variable, dir)| (*variable, dir)))
                .stdin(Stdio::null())
                .output()?;
            let printed = String::from_utf8_lossy(&paired.stdout).into_owned();
            let link = printed
                .lines()
                .filter_map(|line| line.split_whitespace().last())
                .find(|link| link.starts_with(LOOPBACK_ORIGIN))
                .map(str::to_owned);
            if let Some(link) = link {
                break link;
            }
            ensure!(
                started.elapsed() < BOOT_WAIT,
                "{NO_PAIR_LINK}: {printed}{}",
                String::from_utf8_lossy(&paired.stderr)
            );
            thread::sleep(RETRY);
        };
        let (origin, code) = link
            .split_once(LOGIN_FRAGMENT)
            .ok_or_else(|| eyre!("{NO_PAIR_LINK}: {link}"))?;
        let mut page = Page {
            origin: origin.to_owned(),
            token: String::new(),
            http: HttpClient::build(client::builder(&ProxyRoute::direct())?)?,
            runtime,
        };
        let signed_in = smol::block_on(page.post(LOGIN_PATH, json!({ LOGIN_CODE_FIELD: code })))?;
        page.token = signed_in[TOKEN_FIELD]
            .as_str()
            .ok_or_else(|| eyre!("{signed_in}"))?
            .to_owned();
        Ok(page)
    }
}

/// A web page signed in to a test's `caudra serve`, which drives desktops through their viewer
/// socket as the page does.
struct Page {
    origin: String,
    token: String,
    http: HttpClient,
    runtime: Handle,
}

type ViewerSocket = WebSocketStream<TcpStream>;

impl Page {
    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("{}{path}", self.origin))
            .header(AUTHORIZATION, format!("{BEARER}{}", self.token))
            .header(ORIGIN, &self.origin)
            .header(CONTENT_TYPE, JSON_TYPE)
            .body(body.to_string())?;
        let mut reply = self.http.send(request).await?;
        let text = reply.body_mut().text().await?;
        ensure!(reply.status().is_success(), "{}: {text}", reply.status());
        Ok(serde_json::from_str(&text)?)
    }

    /// Takes computer `name`'s desktop, picks `size` in the resolution menu, waits for a frame of
    /// that size, and hands the desktop back.
    async fn resize(&self, name: &str, size: (u16, u16)) -> Result<()> {
        let desktop = format!("{COMPUTERS_PATH}/{name}/desktop");
        let ticket = self.post(&format!("{desktop}/ticket"), Value::Null).await?;
        let ticket = ticket[TICKET_FIELD]
            .as_str()
            .ok_or_else(|| eyre!("{ticket}"))?;
        let address = self
            .origin
            .strip_prefix(HTTP_SCHEME)
            .ok_or_else(|| eyre!("{}", self.origin))?
            .to_owned();
        let mut request =
            format!("{WEBSOCKET_SCHEME}{address}{desktop}/connect").into_client_request()?;
        let headers = request.headers_mut();
        headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            format!("{DESKTOP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}").parse()?,
        );
        headers.insert(ORIGIN, self.origin.parse()?);
        self.runtime
            .spawn(async move {
                let stream = TcpStream::connect(address).await?;
                let (mut socket, _) = client_async(request, stream).await?;
                resized_through(&mut socket, size).await
            })
            .await?
    }
}

/// What the page does on `socket` to give the desktop `size`: takes control, asks for the size
/// at the generation it was shown, paints frames until one has that size, then hands back.
async fn resized_through(socket: &mut ViewerSocket, (width, height): (u16, u16)) -> Result<()> {
    tell(socket, json!({ "type": TAKE_CONTROL })).await?;
    let generation = heard(socket, |message, _| {
        (message[TYPE_FIELD] == CONTROL_MESSAGE && message[OWNER_FIELD] == USER_OWNER).then(|| {
            message[GENERATION_FIELD]
                .as_u64()
                .ok_or_else(|| eyre!("{message}"))
        })
    })
    .await?;
    let asked =
        json!({ "type": RESOLUTION, "width": width, "height": height, "generation": generation });
    tell(socket, asked).await?;
    heard(socket, |message, frame| match frame {
        true => (message["width"] == width && message["height"] == height).then_some(Ok(())),
        false => (message[TYPE_FIELD] == ERROR_MESSAGE).then(|| Err(eyre!("{message}"))),
    })
    .await?;
    tell(
        socket,
        json!({ "type": HAND_BACK, "generation": generation }),
    )
    .await?;
    heard(socket, |message, _| {
        (message[TYPE_FIELD] == CONTROL_MESSAGE && message[OWNER_FIELD] != USER_OWNER)
            .then_some(Ok(()))
    })
    .await?;
    socket.close(None).await?;
    Ok(())
}

async fn tell(socket: &mut ViewerSocket, message: Value) -> Result<()> {
    Ok(socket.send(Message::text(message.to_string())).await?)
}

/// Reads `socket` until `wanted` answers a message, or the header of a frame, which it
/// acknowledges first as a page does once it painted it.
async fn heard<T>(
    socket: &mut ViewerSocket,
    mut wanted: impl FnMut(&Value, bool) -> Option<Result<T>>,
) -> Result<T> {
    let reading = async {
        loop {
            let message = socket.next().await.ok_or_else(|| eyre!(VIEWER_CLOSED))??;
            let (heard, frame) = match message {
                Message::Binary(bytes) => {
                    let header = frame_header(&bytes)?;
                    tell(socket, json!({ "type": ACK, "seq": header["seq"] })).await?;
                    (header, true)
                }
                Message::Text(text) => (serde_json::from_str(&text)?, false),
                Message::Close(close) => return Err(eyre!("{VIEWER_CLOSED}: {close:?}")),
                _ => continue,
            };
            if let Some(answer) = wanted(&heard, frame) {
                return answer;
            }
        }
    };
    tokio::time::timeout(VIEWER_WAIT, reading)
        .await
        .map_err(|_| eyre!("{VIEWER_SILENT} {VIEWER_WAIT:?}"))?
}

/// The JSON header of a viewer's binary frame, after its big-endian length.
fn frame_header(bytes: &[u8]) -> Result<Value> {
    let (length, rest) = bytes
        .split_first_chunk::<FRAME_LENGTH_BYTES>()
        .ok_or_else(|| eyre!(SHORT_FRAME))?;
    let header = rest
        .get(..usize::try_from(u32::from_be_bytes(*length))?)
        .ok_or_else(|| eyre!(SHORT_FRAME))?;
    Ok(serde_json::from_slice(header)?)
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn private_dir(path: &Path) -> PathBuf {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_MODE)
        .create(path)
        .unwrap();
    path.to_owned()
}

/// Downloads the kernel when missing and loads the desktop image into `home`, tagged `tag` when
/// one is given, answering its reference.
async fn loaded_image(home: &Path, archive: &Path, tag: Option<&str>) -> Result<String> {
    install_kernel(home).await?;
    let backend = MicrosandboxBackend::open_in(home.to_owned())?;
    let tags: Vec<String> = tag.map(str::to_owned).into_iter().collect();
    let loaded = timed(
        "loaded the desktop image",
        backend.load_image(archive, &tags, &|_| {}),
    )
    .await?;
    loaded
        .into_iter()
        .find(|reference| tag.is_none_or(|tag| reference.contains(tag)))
        .ok_or_else(|| eyre!("{} holds no image", archive.display()))
}

fn endpoint(url: &str, model: &str) -> DecisionsConfig {
    let mut endpoint =
        DecisionEndpoint::new(ENGINE_NAME, DecisionProtocol::OpenAI, url.parse().unwrap());
    endpoint.model = model.to_owned();
    endpoint.allow_http = true;
    let mut config = DecisionsConfig {
        endpoint: Some(endpoint),
        browser_timeout_ms: SHARED_ENGINE_TIMEOUT_MS,
        log: true,
        features: DecisionFeatures::OFF,
        ..DecisionsConfig::default()
    };
    config.features.computer = FeatureMode::Enforce;
    config
}

async fn drive_live(
    reach: &Arc<dyn ComputerReach>,
    image: &str,
    project: &Path,
    agent_state: &StateDir,
    config: DecisionsConfig,
) -> Result<()> {
    reachable(reach).await?;
    desktop_computer(reach, LIVE_COMPUTER, image).await?;
    let ctx = agent_ctx(reach, project, agent_state)?;
    let decisions = Decisions::new(config, agent_state)?;
    ctx.permissions
        .set_decisions(Some(decisions.in_space(&SpaceContext::detached())));

    let edited = timed(
        "ran toward the editor goal",
        run_toward(
            &ctx,
            &format!("{{ goal: {EDITOR_GOAL:?}, inputs: {EDITOR_INPUTS} }}"),
            EDITOR_GUIDANCE,
            &format!("cat {SAVED_FILE}"),
        ),
    )
    .await;

    let opened = desktop_exec(reach, LIVE_COMPUTER, OPEN_BARE_EDITOR).await?;
    ensure!(opened["exit_code"] == 0, "{opened}");
    let up = desktop_exec(reach, LIVE_COMPUTER, BARE_EDITOR_UP).await?;
    ensure!(up["exit_code"] == 0, "{up}");
    let quit = timed(
        "ran toward the grid goal",
        run_toward(
            &ctx,
            &format!("{{ goal: {GRID_GOAL:?} }}"),
            GRID_GUIDANCE,
            EDITOR_LEFT,
        ),
    )
    .await;

    let closed = desktop_exec(reach, LIVE_COMPUTER, CLOSE_EDITOR).await?;
    ensure!(closed["exit_code"] == 0, "{closed}");
    let already = timed(
        "ran toward a goal already met",
        run_toward(
            &ctx,
            &format!("{{ goal: {MET_GOAL:?} }}"),
            MET_GUIDANCE,
            EDITOR_LEFT,
        ),
    )
    .await;

    let (edited, quit, already) = (edited?, quit?, already?);
    ensure!(edited.done, "not done: {}", edited.checked);
    for (driven, met) in [
        (&edited, edited.checked.contains(SAVED_TEXT)),
        (&quit, quit.checked.contains(EDITOR_GONE)),
        (&already, already.checked.contains(EDITOR_GONE)),
    ] {
        ensure!(!driven.done || met, "done, but {}", driven.checked);
        ensure!(
            driven.least_sure >= ACT_CONFIDENCE,
            "acted at {}",
            driven.least_sure
        );
    }
    Ok(())
}

/// Runs toward `options` and, while the run stops for guidance, resumes it with `guidance` up to
/// [`MAX_STEERS`] times. Prints every call's result and answers what `check` printed.
async fn run_toward(
    ctx: &ToolContext,
    options: &str,
    guidance: &str,
    check: &str,
) -> Result<Driven> {
    let ran = code(
        ctx,
        &format!(
            "let last = await computer.run({LIVE_COMPUTER:?}, {options});\n\
             const calls = [last];\n\
             while (calls.length <= {MAX_STEERS} && last.needs === \"guidance\") {{\n\
               last = await computer.run({LIVE_COMPUTER:?}, {{ resume: last.run, guidance: {guidance:?} }});\n\
               calls.push(last);\n\
             }}\n\
             const checked = await computer.exec({LIVE_COMPUTER:?}, {check:?});\n\
             return {{ calls, checked: checked.output }};"
        ),
    )
    .await?;
    eprintln!("{ran:#}");
    let calls = ran["calls"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let steps = || {
        calls.iter().flat_map(|call| {
            call["steps"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
        })
    };
    Ok(Driven {
        done: calls
            .last()
            .is_some_and(|last| last["status"] == DONE_STATUS),
        least_sure: steps()
            .filter(|step| step["op"] != GOAL_CHECK_OP)
            .filter_map(|step| step["p"].as_f64())
            .fold(f64::INFINITY, f64::min),
        checked: ran["checked"].as_str().unwrap_or_default().to_owned(),
    })
}

/// How a live run ended, the lowest probability it acted at, and what its check printed.
struct Driven {
    done: bool,
    least_sure: f64,
    checked: String,
}

/// Waits for the server to answer computer calls.
async fn reachable(reach: &Arc<dyn ComputerReach>) -> Result<()> {
    let started = Instant::now();
    while reach.unavailable().is_some() {
        ensure!(started.elapsed() < BOOT_WAIT, "{:?}", reach.unavailable());
        smol::Timer::after(RETRY).await;
    }
    Ok(())
}

/// Creates computer `name` from desktop image `image` and waits for its panel to show.
async fn desktop_computer(reach: &Arc<dyn ComputerReach>, name: &str, image: &str) -> Result<()> {
    let booting = Instant::now();
    agent_call(
        reach,
        AgentRequest::Create {
            name: name.to_owned(),
            image: image.to_owned(),
            cpus: Some(DESKTOP_CPUS),
            memory_mib: Some(DESKTOP_MEMORY_MIB),
            disk_gib: Some(DESKTOP_DISK_GIB),
            network: None,
            restrict_admin: false,
        },
    )
    .await?;
    panel_up(reach, name).await?;
    eprintln!(
        "booted {name} to a ready desktop in {:?}",
        booting.elapsed()
    );
    Ok(())
}

async fn panel_up(reach: &Arc<dyn ComputerReach>, name: &str) -> Result<()> {
    let booting = Instant::now();
    while desktop_exec(reach, name, PANEL_UP).await?["exit_code"] != 0 {
        ensure!(
            booting.elapsed() < BOOT_WAIT,
            "the desktop's panel never showed"
        );
        smol::Timer::after(RETRY).await;
    }
    Ok(())
}

/// A tool context whose `code` tool reaches the computers of `reach` and asks for nothing.
fn agent_ctx(
    reach: &Arc<dyn ComputerReach>,
    project: &Path,
    agent_state: &StateDir,
) -> Result<ToolContext> {
    script_runner::install(Arc::new(JsRunner::default()));
    scratch::settle(private_dir(&agent_state.path().join(SCRATCH_DIR)));
    computer_tool::install(Arc::clone(reach));
    let registry = ToolRegistry::new();
    native_tools::register(&registry)?;
    let project = private_dir(project);
    let mut ctx = cli_tool_ctx(&project);
    ctx.session_id = Some(SessionRef::generate());
    ctx.registry = Arc::new(registry);
    ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(agent_state.clone())));
    let unasked = PermissionsConfig {
        yolo: true,
        ..PermissionsConfig::default()
    };
    ctx.permissions = Arc::new(PermissionManager::new_nonpersistent(
        unasked,
        project,
        Arc::default(),
    ));
    Ok(ctx)
}

async fn agent_call(reach: &Arc<dyn ComputerReach>, request: AgentRequest) -> Result<Value> {
    session_call(reach, SESSION, request).await
}

async fn session_call(
    reach: &Arc<dyn ComputerReach>,
    session: &str,
    request: AgentRequest,
) -> Result<Value> {
    let call = AgentCall {
        version: PROTOCOL_VERSION,
        session: Some(session.to_owned()),
        space: CallerSpace::default(),
        user: false,
        computer: None,
        boot: None,
        review: None,
        control: None,
        lease: None,
        node: None,
        apps: None,
        request,
    };
    Result::<Value, String>::from(reach.call(call).await).map_err(|error| eyre!(error))
}

/// Runs `script` on the display of computer `name`, as [`desktop_command`] does.
async fn desktop_exec(reach: &Arc<dyn ComputerReach>, name: &str, script: &str) -> Result<Value> {
    let env = [
        ("DISPLAY", DESKTOP_DISPLAY.to_owned()),
        (
            "XAUTHORITY",
            format!("{DESKTOP_USER_HOME}/{XAUTHORITY_FILE}"),
        ),
    ];
    agent_call(
        reach,
        AgentRequest::Exec {
            name: name.to_owned(),
            command: script.to_owned(),
            cwd: None,
            env: env
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
            timeout_sec: Some(DESKTOP_COMMAND_TIMEOUT.as_secs()),
        },
    )
    .await
}

/// What `snippet` returned through the `code` tool.
async fn code(ctx: &ToolContext, snippet: &str) -> Result<Value> {
    let invocation = CodeTool
        .parse(&json!({"code": snippet, "timeoutSec": CODE_SECONDS}))
        .map_err(|error| eyre!("{error:?}"))?;
    let result = invocation.execute(ctx).await;
    let Ok(ToolOutput::Code(output)) = result.output else {
        return Err(eyre!("not a code card: {:?}", result.model_output));
    };
    let returned = output
        .result
        .as_deref()
        .ok_or_else(|| eyre!("the snippet returned nothing: {output:?}"))?;
    Ok(serde_json::from_str(returned)?)
}

/// What [`caudra_tells_agents_about_a_desktops_windows`] checks, on a computer of image
/// `listing` as sessions `mine` and `theirs`, and first on one of image `unlisted` when given.
async fn windows_told(
    reach: &Arc<dyn ComputerReach>,
    (listing, unlisted): (&str, Option<&str>),
    [mine, theirs]: [&str; 2],
    (project, agent_state): (&Path, &StateDir),
    page: &Page,
) -> Result<()> {
    reachable(reach).await?;
    if let Some(unlisted) = unlisted {
        unlisted_windows(reach, unlisted).await?;
    }
    let name = WINDOWS_COMPUTER;
    desktop_computer(reach, name, listing).await?;
    eprintln!("packages: {}", printed(reach, name, PACKAGES).await?);
    eprintln!("browsers: {:?}", printed(reach, name, BROWSERS).await?);
    for (script, version) in [(READ_TREE, TREE_VERSION), (LIST_WINDOWS, WINDOWS_VERSION)] {
        let wrote = printed(reach, name, &format!("{script}{PRINT_VERSION}")).await?;
        ensure!(
            wrote == version.to_string(),
            "{script} wrote version {wrote}"
        );
    }

    let first = look(reach, name, mine, None).await?;
    ensure!(first.desktop["since"].is_null(), "{}", first.desktop);
    let unlisted_app = |window: &Value| UNLISTED_APPS.iter().any(|app| is_app(window, app));
    ensure!(
        !windows(&first.desktop).any(unlisted_app),
        "{}",
        first.desktop
    );
    let second = look(reach, name, mine, None).await?;
    ensure!(
        second.desktop["since"] == first.id.as_str() && changes(&second.desktop).is_empty(),
        "{}",
        second.desktop
    );
    let told = code(
        &agent_ctx(reach, project, agent_state)?,
        &format!("return await computer.screenshot({name:?});"),
    )
    .await?;
    ensure!(
        told["desktop"]["since"].is_null() && told["untrusted"] == true,
        "{told}"
    );

    printed(reach, name, OPEN_EDITOR).await?;
    printed(reach, name, EDITOR_WINDOW).await?;
    let (opened, _) = watch(reach, name, mine, Vec::new(), |look, changes| {
        active(&look.desktop)
            .is_some_and(|window| is_app(window, EDITOR_APP) && changed(changes, OPENED, window))
    })
    .await?;
    let editor = id(active(&opened.desktop)).to_owned();

    let pressed = key(reach, name, mine, SAVE_AS).await?;
    let (saving, _) = watch(reach, name, mine, pressed, |look, changes| {
        active(&look.desktop).is_some_and(|window| {
            window["modal"] == true
                && window["dialog_of"] == editor.as_str()
                && changed(changes, OPENED, window)
        })
    })
    .await?;
    eprintln!("{SAVE_AS} opens {EDITOR_APP}'s Save As dialog");
    let dialog = id(active(&saving.desktop)).to_owned();
    let pressed = key(reach, name, mine, CLOSE_MENU).await?;
    watch(reach, name, mine, pressed, |_, changes| {
        changes
            .iter()
            .any(|change| is_change(change, CLOSED, &dialog))
    })
    .await?;

    let of_editor = |look: &Look| window(&look.desktop, &editor).cloned().unwrap_or_default();
    let editor_changed = |changes: &[Value], kind: &str| {
        changes
            .iter()
            .any(|change| is_change(change, kind, &editor))
    };
    printed(reach, name, MINIMIZE_ACTIVE).await?;
    watch(reach, name, mine, Vec::new(), |look, changes| {
        let shown = of_editor(look);
        shown["minimized"] == true
            && shown.get("bounds").is_none()
            && editor_changed(changes, MINIMIZED)
    })
    .await?;
    printed(reach, name, RESTORE_EDITOR).await?;
    watch(reach, name, mine, Vec::new(), |look, changes| {
        of_editor(look)["active"] == true && editor_changed(changes, RESTORED)
    })
    .await?;
    let pressed = key(reach, name, mine, MAXIMIZE).await?;
    let (maximized, _) = watch(reach, name, mine, pressed, |look, changes| {
        of_editor(look)["maximized"] == true && editor_changed(changes, MAXIMIZED)
    })
    .await?;
    let [_, _, width, height] = bounds(&of_editor(&maximized))?;
    ensure!(
        width + ROUNDING >= maximized.width
            && height as f64 >= maximized.height as f64 * MAXIMIZED_HEIGHT_SHARE,
        "{}",
        maximized.desktop
    );

    printed(reach, name, OTHER_WORKSPACE).await?;
    watch(reach, name, mine, Vec::new(), |look, changes| {
        of_editor(look)["workspace"] == 0
            && changes.iter().any(|change| change["change"] == WORKSPACE)
    })
    .await?;
    printed(reach, name, FIRST_WORKSPACE).await?;
    watch(reach, name, mine, Vec::new(), |look, _| {
        of_editor(look).get(WORKSPACE).is_none()
    })
    .await?;

    printed(reach, name, NOTIFY).await?;
    watch(reach, name, mine, Vec::new(), |look, changes| {
        windows(&look.desktop).any(|window| window["kind"] == NOTIFICATION)
            && changes
                .iter()
                .any(|change| change["change"] == NOTIFICATION)
    })
    .await?;
    eprintln!(
        "xfce4-notifyd shows its bubbles as {}",
        printed(reach, name, NOTIFICATION_FRAMES).await?
    );

    let full = look(reach, name, mine, None).await?;
    let (x, y) = (full.width / 3, full.height / 3);
    session_call(
        reach,
        mine,
        AgentRequest::Move {
            name: name.to_owned(),
            x: x as u32,
            y: y as u32,
            screenshot_id: full.id.clone(),
            screenshot: false,
        },
    )
    .await?;
    let pointed = look(reach, name, mine, None).await?;
    ensure!(
        near(&pointed.desktop["pointer"], [x, y]),
        "{}",
        pointed.desktop
    );
    let small = look(reach, name, mine, Some(SMALL_DIMENSION)).await?;
    let scaled = |at: i64| at * small.width / pointed.width;
    ensure!(
        near(&small.desktop["pointer"], [scaled(x), scaled(y)]),
        "{}",
        small.desktop
    );
    let (whole, shrunk) = (bounds(&of_editor(&pointed))?, bounds(&of_editor(&small))?);
    ensure!(
        whole
            .iter()
            .zip(shrunk)
            .all(|(whole, shrunk)| (scaled(*whole) - shrunk).abs() <= ROUNDING),
        "{whole:?} scaled to {shrunk:?}"
    );

    let other = look(reach, name, theirs, None).await?;
    let other_again = look(reach, name, theirs, None).await?;
    let own = look(reach, name, mine, None).await?;
    ensure!(
        other.desktop["since"].is_null() && other_again.desktop["since"] == other.id.as_str(),
        "{}",
        other_again.desktop
    );
    ensure!(
        own.desktop["since"]
            .as_str()
            .is_some_and(|since| since != other.id && since != other_again.id),
        "{}",
        own.desktop
    );

    latency(reach, name, mine, "on an idle desktop").await?;
    printed(reach, name, SCROLLING_TERMINAL).await?;
    let loaded = latency(reach, name, mine, "under a scrolling terminal").await;
    printed(reach, name, STOP_SCROLLING).await?;
    loaded?;
    resized_by_the_user(reach, page, name, mine).await?;

    for request in [
        AgentRequest::Stop {
            name: name.to_owned(),
        },
        AgentRequest::Start {
            name: name.to_owned(),
        },
    ] {
        agent_call(reach, request).await?;
    }
    panel_up(reach, name).await?;
    let restarted = Instant::now();
    let after = loop {
        match look(reach, name, mine, Some(FULL_SIZE)).await {
            Ok(after) => break after,
            Err(error) if restarted.elapsed() >= BOOT_WAIT => return Err(error),
            Err(_) => {
                smol::Timer::after(RETRY).await;
            }
        }
    };
    ensure!(after.desktop["since"].is_null(), "{}", after.desktop);
    ensure!(
        (after.width, after.height) == pixels(USER_SIZE),
        "the desktop came back {}x{}",
        after.width,
        after.height
    );
    page.resize(name, DEFAULT_SIZE).await?;
    let reset = look(reach, name, mine, Some(FULL_SIZE)).await?;
    ensure!(
        (reset.width, reset.height) == pixels(DEFAULT_SIZE),
        "the desktop was reset to {}x{}",
        reset.width,
        reset.height
    );
    Ok(())
}

/// Gives computer `name`'s desktop [`USER_SIZE`] the way the web page's resolution menu does, which
/// refuses `session`'s screenshot from before as stale. The next screenshot has the new size, and
/// the window list was read on a screen of that size too, else the answer leaves it out.
async fn resized_by_the_user(
    reach: &Arc<dyn ComputerReach>,
    page: &Page,
    name: &str,
    session: &str,
) -> Result<()> {
    let before = look(reach, name, session, Some(FULL_SIZE)).await?;
    page.resize(name, USER_SIZE).await?;
    let moved = session_call(
        reach,
        session,
        AgentRequest::Move {
            name: name.to_owned(),
            x: 0,
            y: 0,
            screenshot_id: before.id.clone(),
            screenshot: false,
        },
    )
    .await;
    let stale = ShotError::Stale(before.id).to_string();
    ensure!(
        moved
            .as_ref()
            .is_err_and(|error| error.to_string().contains(&stale)),
        "{moved:?}"
    );
    let shot = screenshot(reach, name, session, Some(FULL_SIZE), false).await?;
    ensure!(
        shot["width"] == USER_SIZE.0
            && shot["height"] == USER_SIZE.1
            && shot["desktop"].is_object()
            && shot.get("windows_error").is_none(),
        "{}",
        json!({"width": shot["width"], "height": shot["height"], "windows_error": shot["windows_error"]})
    );
    Ok(())
}

fn pixels((width, height): (u16, u16)) -> (i64, i64) {
    (i64::from(width), i64::from(height))
}

/// Checks that a computer of image `unlisted`, built before images listed their windows, lists
/// none, and prints how long its screenshots take. Stops the computer once done.
async fn unlisted_windows(reach: &Arc<dyn ComputerReach>, unlisted: &str) -> Result<()> {
    let name = PREVIOUS_COMPUTER;
    desktop_computer(reach, name, unlisted).await?;
    let shot = screenshot(reach, name, SESSION, None, false).await?;
    ensure!(
        shot.get("desktop").is_none() && shot.get("windows_error").is_none(),
        "{shot}"
    );
    let observed = agent_call(reach, observe(name)).await?;
    ensure!(observed["windows_unavailable"] == true, "{observed}");
    let mut took = Vec::with_capacity(LATENCY_SAMPLES);
    for _ in 0..LATENCY_SAMPLES {
        let started = Instant::now();
        screenshot(reach, name, SESSION, None, false).await?;
        took.push(started.elapsed());
    }
    let [p50, p95] = percentiles(took);
    eprintln!("screenshots of a desktop that lists no windows took {p50:?} at p50, {p95:?} at p95");
    agent_call(
        reach,
        AgentRequest::Stop {
            name: name.to_owned(),
        },
    )
    .await?;
    Ok(())
}

/// Prints how long reading the windows adds to a screenshot `session` takes `load`, from
/// screenshots taken with them and screenshots re-asked without them, in turn.
async fn latency(
    reach: &Arc<dyn ComputerReach>,
    name: &str,
    session: &str,
    load: &str,
) -> Result<()> {
    let (mut listed, mut bare) = (Vec::new(), Vec::new());
    let mut failed = 0;
    for _ in 0..LATENCY_SAMPLES {
        for (reask, took) in [(false, &mut listed), (true, &mut bare)] {
            let started = Instant::now();
            let shot = screenshot(reach, name, session, None, reask).await?;
            took.push(started.elapsed());
            failed += usize::from(shot.get("windows_error").is_some());
        }
    }
    let mut helper = Vec::with_capacity(LATENCY_SAMPLES);
    for _ in 0..LATENCY_SAMPLES {
        let ran = desktop_exec(reach, name, LIST_WINDOWS).await?;
        let took = ran["duration_ms"].as_u64().ok_or_else(|| eyre!("{ran}"))?;
        helper.push(Duration::from_millis(took));
    }
    let ([listed_p50, listed_p95], [bare_p50, bare_p95]) = (percentiles(listed), percentiles(bare));
    let [helper_p50, helper_p95] = percentiles(helper);
    eprintln!(
        "windows added {:?} at p50 and {:?} at p95 {load}: screenshots took {listed_p50:?} and \
         {listed_p95:?} with them, {bare_p50:?} and {bare_p95:?} without, {failed} of \
         {LATENCY_SAMPLES} missed them, and the helper alone ran {helper_p50:?} and \
         {helper_p95:?}",
        listed_p50.saturating_sub(bare_p50),
        listed_p95.saturating_sub(bare_p95),
    );
    Ok(())
}

fn percentiles(mut took: Vec<Duration>) -> [Duration; 2] {
    took.sort();
    let at = |share: usize| took[(took.len() - 1) * share / 100];
    [at(50), at(95)]
}

/// A screenshot of computer `name` and the desktop beside it.
struct Look {
    id: String,
    width: i64,
    height: i64,
    desktop: Value,
}

async fn screenshot(
    reach: &Arc<dyn ComputerReach>,
    name: &str,
    session: &str,
    max_dimension: Option<u32>,
    reask: bool,
) -> Result<Value> {
    let request = AgentRequest::Screenshot {
        name: name.to_owned(),
        max_dimension,
        fresh: false,
        reask,
    };
    session_call(reach, session, request).await
}

async fn look(
    reach: &Arc<dyn ComputerReach>,
    name: &str,
    session: &str,
    max_dimension: Option<u32>,
) -> Result<Look> {
    let started = Instant::now();
    let (mut shot, desktop) = loop {
        let mut shot = screenshot(reach, name, session, max_dimension, false).await?;
        let desktop = shot["desktop"].take();
        if desktop.is_object() {
            break (shot, desktop);
        }
        ensure!(
            shot.get("windows_error").is_some() && started.elapsed() < BOOT_WAIT,
            "no windows: {}",
            shot["windows_error"]
        );
        eprintln!("a look missed the windows: {}", shot["windows_error"]);
    };
    shot["png"].take();
    let pixels = |edge: &str| shot[edge].as_i64().ok_or_else(|| eyre!("{shot}"));
    Ok(Look {
        id: shot["screenshot_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        width: pixels("width")?,
        height: pixels("height")?,
        desktop,
    })
}

/// Looks at computer `name` as `session` until `wanted` holds for the newest look and every
/// change since `pressed`, the answer of the key call before, which advanced the session's last
/// look too.
async fn watch(
    reach: &Arc<dyn ComputerReach>,
    name: &str,
    session: &str,
    pressed: Vec<Value>,
    wanted: impl Fn(&Look, &[Value]) -> bool,
) -> Result<(Look, Vec<Value>)> {
    let started = Instant::now();
    let mut seen = pressed;
    loop {
        let look = look(reach, name, session, None).await?;
        seen.extend(changes(&look.desktop).iter().cloned());
        if wanted(&look, &seen) {
            return Ok((look, seen));
        }
        ensure!(
            started.elapsed() < BOOT_WAIT,
            "never came: {} after {seen:?}",
            look.desktop
        );
        smol::Timer::after(RETRY).await;
    }
}

/// Presses `keys` on computer `name` as `session`, answering the changes the short window list
/// of its screenshot shows.
async fn key(
    reach: &Arc<dyn ComputerReach>,
    name: &str,
    session: &str,
    keys: &str,
) -> Result<Vec<Value>> {
    let request = AgentRequest::Key {
        name: name.to_owned(),
        keys: keys.to_owned(),
        screenshot: true,
    };
    let pressed = session_call(reach, session, request).await?;
    let desktop = &pressed["screenshot"]["desktop"];
    ensure!(desktop.is_object(), "no windows: {pressed}");
    Ok(changes(desktop).to_vec())
}

/// What `script` printed on the display of computer `name`, trimmed, once it succeeded.
async fn printed(reach: &Arc<dyn ComputerReach>, name: &str, script: &str) -> Result<String> {
    let ran = desktop_exec(reach, name, script).await?;
    ensure!(ran["exit_code"] == 0, "{script}: {ran}");
    Ok(ran["stdout"]["text"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned())
}

fn windows(desktop: &Value) -> impl Iterator<Item = &Value> {
    desktop["windows"].as_array().into_iter().flatten()
}

fn window<'a>(desktop: &'a Value, id: &str) -> Option<&'a Value> {
    windows(desktop).find(|window| window["id"] == id)
}

fn active(desktop: &Value) -> Option<&Value> {
    windows(desktop).find(|window| window["active"] == true)
}

fn changes(desktop: &Value) -> &[Value] {
    desktop["changes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn id(window: Option<&Value>) -> &str {
    window
        .and_then(|window| window["id"].as_str())
        .unwrap_or_default()
}

fn is_app(window: &Value, app: &str) -> bool {
    window["app"]
        .as_str()
        .is_some_and(|named| named.eq_ignore_ascii_case(app))
}

fn is_change(change: &Value, kind: &str, id: &str) -> bool {
    change["change"] == kind && change["window"] == id
}

fn changed(changes: &[Value], kind: &str, window: &Value) -> bool {
    changes
        .iter()
        .any(|change| is_change(change, kind, id(Some(window))))
}

fn bounds(window: &Value) -> Result<[i64; 4]> {
    serde_json::from_value(window["bounds"].clone()).map_err(|error| eyre!("{error}: {window}"))
}

fn near(pointer: &Value, at: [i64; 2]) -> bool {
    serde_json::from_value::<[i64; 2]>(pointer.clone()).is_ok_and(|pointer| {
        pointer
            .iter()
            .zip(at)
            .all(|(pointer, at)| (pointer - at).abs() <= ROUNDING)
    })
}

/// Writes the engine's logged `computer` decisions, oldest first, where [`CALIBRATION_ENV`] says.
fn write_calibration(agent_state: &StateDir) -> Result<()> {
    let Some(path) = env::var_os(CALIBRATION_ENV) else {
        return Ok(());
    };
    let log = DecisionLog::open_read_only(agent_state)?
        .ok_or_else(|| eyre!("the run logged no decisions"))?;
    let filter = DecisionFilter {
        feature: Some(COMPUTER_FEATURE),
        ..DecisionFilter::default()
    };
    let mut rows = log.recent(&filter, LOGGED_DECISIONS)?;
    rows.reverse();
    let mut file = File::create(path)?;
    for row in rows {
        writeln!(file, "{}", serde_json::to_string(&row)?)?;
    }
    Ok(())
}

async fn drive_desktop(computers: &Arc<Computers>, name: &str, archive: &Path) -> Result<()> {
    let loaded = timed(
        "loaded the desktop image",
        computers.backend().load_image(archive, &[], &|_| {}),
    )
    .await?;
    let image = loaded
        .first()
        .ok_or_else(|| eyre!("{} holds no image", archive.display()))?;
    let booting = Instant::now();
    let request = CreateRequest {
        name: name.to_owned(),
        image: image.clone(),
        cpus: Some(DESKTOP_CPUS),
        memory_mib: Some(DESKTOP_MEMORY_MIB),
        disk_gib: Some(DESKTOP_DISK_GIB),
        created_by: USER_CREATOR.to_owned(),
        ..CreateRequest::default()
    };
    timed("created the desktop computer", computers.create(request)).await?;
    let target = ready_desktop(computers, name).await?;
    eprintln!("booted to a ready desktop in {:?}", booting.elapsed());

    let desktops = Desktops::rfb();
    let first = timed(
        "took a screenshot",
        desktops.screenshot(&target, SESSION, None, false),
    )
    .await?;
    ensure!(is_png(&first), "the screenshot is not a PNG");
    let blinking = desktop_command(computers, name, &target, BLINKING_CURSOR).await?;
    ensure!(blinking.code == 0, "{blinking:?}");
    let opened = desktop_command(computers, name, &target, OPEN_TERMINAL).await?;
    ensure!(opened.code == 0, "{opened:?}");
    let window = timed(
        "found the terminal window",
        terminal_window(computers, name, &target),
    )
    .await?;

    let shot = desktops.screenshot(&target, SESSION, None, false).await?;
    let (x, y) = window.centre();
    let point = desktops.aim(&target, SESSION, &shot.id)?.point(x, y)?;
    ensure!(
        point == (x as u16, y as u16),
        "a full-size screenshot moved the point to {point:?}"
    );
    let small = desktops
        .screenshot(&target, SESSION, Some(SMALL_DIMENSION), false)
        .await?;
    ensure!(
        small.width.max(small.height) == SMALL_DIMENSION,
        "a {SMALL_DIMENSION} screenshot is {}x{}",
        small.width,
        small.height
    );
    let aim = desktops.aim(&target, SESSION, &small.id)?;
    let point = aim.point(x * small.width / shot.width, y * small.height / shot.height)?;
    ensure!(
        window.contains(point),
        "a {SMALL_DIMENSION} screenshot moved the point out of the terminal to {point:?}"
    );
    let ticket = Some(aim.control());
    desktops
        .send(
            &target,
            SESSION,
            aimed_click(aim, point, Button::Left),
            ticket,
            None,
        )
        .await?;
    let session = &desktops.session(&target);
    let before = &session.frame().await?;
    let typing = Instant::now();
    desktops
        .send(
            &target,
            SESSION,
            Act::untargeted(keys::typed(TYPED)?),
            None,
            None,
        )
        .await?;
    let window = &window;
    let changed = until(|| async move {
        let after = session.frame().await?;
        Ok(window.differs(before, &after))
    })
    .await?;
    ensure!(changed, "the terminal looks the same after typing");
    click_beside_cursor(&desktops, &target, window).await?;
    desktops
        .send(
            &target,
            SESSION,
            Act::untargeted(keys::combos(SELECT_ALL_AND_COPY)?),
            None,
            None,
        )
        .await?;
    let copied = until(|| async move {
        let read = desktop_clipboard(Arc::clone(computers), name)
            .await
            .map_err(|error| eyre!(error))?;
        Ok(read.text.contains(ECHOED))
    })
    .await?;
    ensure!(copied, "the clipboard never held {ECHOED}");
    eprintln!("typed and read back {ECHOED} in {:?}", typing.elapsed());

    let menu = desktops
        .screenshot(&target, SESSION, Some(SMALL_DIMENSION), true)
        .await?;
    let aim = desktops.aim(&target, SESSION, &menu.id)?;
    let point = aim.point(x * menu.width / shot.width, y * menu.height / shot.height)?;
    let ticket = Some(aim.control());
    let opening = Instant::now();
    let opened = desktops
        .send(
            &target,
            SESSION,
            aimed_click(aim, point, Button::Right),
            ticket,
            None,
        )
        .await?;
    ensure!(
        opened.changed == Some(true) && opened.changed_near == Some(true),
        "a right click into the terminal changed nothing: {opened:?}"
    );
    eprintln!(
        "a right click opened the menu, settled in {:?}",
        opening.elapsed()
    );
    desktops
        .send(
            &target,
            SESSION,
            Act::untargeted(keys::combos(CLOSE_MENU)?),
            None,
            None,
        )
        .await?;
    act_on_the_editor(computers, &desktops, name, &target).await?;

    let restarting = Instant::now();
    timed("stopped the desktop computer", computers.stop(name, None)).await?;
    timed("started the desktop computer", computers.start(name, None)).await?;
    let target = ready_desktop(computers, name).await?;
    eprintln!("restarted to a ready desktop in {:?}", restarting.elapsed());
    let fresh = timed(
        "took a screenshot after the restart",
        desktops.screenshot(&target, SESSION, None, false),
    )
    .await?;
    desktops.aim(&target, SESSION, &fresh.id)?;
    let stale = desktops.aim(&target, SESSION, &shot.id).err();
    ensure!(
        matches!(stale, Some(DesktopError::Shot(ShotError::Unknown(_)))),
        "a screenshot from before the restart was not refused: {stale:?}"
    );

    let killing = Instant::now();
    let killed = run_as(computers, name, KILL_VNC_SERVER, ROOT).await?;
    ensure!(killed.code == 0, "{killed:?}");
    let port = target.port;
    let gone = until(|| async move { Ok(rfb::greets(port).await.is_err()) }).await?;
    ensure!(gone, "the VNC server still greets after it was killed");
    timed(
        "started the computer whose VNC server died",
        computers.start(name, None),
    )
    .await?;
    let target = ready_desktop(computers, name).await?;
    eprintln!("brought the VNC server back in {:?}", killing.elapsed());
    let revived = timed(
        "took a screenshot after the VNC server came back",
        desktops.screenshot(&target, SESSION, None, false),
    )
    .await?;
    ensure!(is_png(&revived), "the screenshot is not a PNG");
    Ok(())
}

/// Observes the terminal's text, then opens the editor, types into it as an observed element,
/// clicks its File menu and its Open item as observed elements, and waits for the file chooser.
/// An act on the menu from before the dialog opened must then send nothing. Last, checks that a
/// second editor window lists only its own elements.
async fn act_on_the_editor(
    computers: &Arc<Computers>,
    desktops: &Desktops,
    name: &str,
    target: &DesktopTarget,
) -> Result<()> {
    let observing = Instant::now();
    let terminal: ObserveReply = element_call(computers, desktops, observe(name)).await?;
    eprintln!("observed the terminal in {:?}", observing.elapsed());
    let text = element_of(&terminal, TERMINAL_ROLE, None)
        .and_then(|terminal| terminal.text.as_deref())
        .ok_or_else(|| eyre!("the terminal shows no text: {terminal:?}"))?;
    ensure!(
        text.contains(ECHOED),
        "the terminal's text misses {ECHOED}: {text:?}"
    );

    let opened = desktop_command(computers, name, target, OPEN_EDITOR).await?;
    ensure!(opened.code == 0, "{opened:?}");
    let shown = desktop_command(computers, name, target, EDITOR_WINDOW).await?;
    ensure!(shown.code == 0, "{shown:?}");
    let editor = observe_until(computers, desktops, name, |observed| {
        is_editor(observed) && element_of(observed, MENU_ROLE, Some(FILE_MENU)).is_some()
    })
    .await?;
    let typing = Instant::now();
    let typed: ActReply = element_call(
        computers,
        desktops,
        type_into(name, &editor, TEXT_ROLE, EDITOR_TYPED)?,
    )
    .await?;
    ensure!(typed.result == ActResult::Changed, "{typed:?}");
    eprintln!(
        "typed into the editor with act, focus checked, in {:?}",
        typing.elapsed()
    );
    desktops
        .send(
            target,
            SESSION,
            Act::untargeted(keys::combos(SELECT_ALL_AND_COPY_TEXT)?),
            None,
            None,
        )
        .await?;
    let copied = until(|| async move {
        let read = desktop_clipboard(Arc::clone(computers), name)
            .await
            .map_err(|error| eyre!(error))?;
        Ok(read.text.contains(EDITOR_TYPED))
    })
    .await?;
    ensure!(copied, "the editor never held {EDITOR_TYPED}");
    let editor = observe_until(computers, desktops, name, |observed| {
        is_editor(observed) && element_of(observed, MENU_ROLE, Some(FILE_MENU)).is_some()
    })
    .await?;

    let acting = Instant::now();
    let menu: ActReply = element_call(
        computers,
        desktops,
        click_on(name, &editor, MENU_ROLE, FILE_MENU)?,
    )
    .await?;
    ensure!(menu.result == ActResult::Changed, "{menu:?}");
    eprintln!("opened the File menu with act in {:?}", acting.elapsed());

    let menu_open = observe_until(computers, desktops, name, |observed| {
        element_of(observed, MENU_ITEM_ROLE, Some(OPEN_ITEM)).is_some()
    })
    .await?;
    let open: ActReply = element_call(
        computers,
        desktops,
        click_on(name, &menu_open, MENU_ITEM_ROLE, OPEN_ITEM)?,
    )
    .await?;
    ensure!(
        matches!(open.result, ActResult::Changed | ActResult::Unchanged),
        "{open:?}"
    );
    let waiting = Instant::now();
    let dialog: WaitForReply = element_call(
        computers,
        desktops,
        AgentRequest::WaitFor {
            name: name.to_owned(),
            role: FILE_CHOOSER_ROLE.to_owned(),
            label: FILE_CHOOSER.to_owned(),
            timeout_sec: Some(DIALOG_WAIT_SECS),
        },
    )
    .await?;
    ensure!(dialog.found.is_some(), "{dialog:?}");
    eprintln!(
        "waited {} ms for the file chooser, {:?} in all",
        dialog.waited_ms,
        waiting.elapsed()
    );

    let stale: ActReply = element_call(
        computers,
        desktops,
        click_on(name, &editor, MENU_ROLE, FILE_MENU)?,
    )
    .await?;
    ensure!(
        stale.result == ActResult::StaleBeforeInput && stale.input.is_none(),
        "an act on the menu behind the dialog was not refused: {stale:?}"
    );
    desktops
        .send(
            target,
            SESSION,
            Act::untargeted(keys::combos(CLOSE_MENU)?),
            None,
            None,
        )
        .await?;

    let second = desktop_command(computers, name, target, OPEN_SECOND_EDITOR).await?;
    ensure!(second.code == 0, "{second:?}");
    let second = String::from_utf8_lossy(&second.stdout).trim().to_owned();
    let observed = observe_until(computers, desktops, name, |observed| {
        observed.window.as_deref() == Some(second.as_str())
            && element_of(observed, MENU_ROLE, Some(FILE_MENU)).is_some()
    })
    .await?;
    ensure!(
        element_count(&observed, TEXT_ROLE) == 1
            && element_count(&observed, MENU_ROLE) == element_count(&editor, MENU_ROLE),
        "the second editor window lists the first one's elements too: {observed:?}"
    );
    Ok(())
}

/// Answers `request` as the agent's element calls do, read as `T`.
async fn element_call<T: DeserializeOwned>(
    computers: &Arc<Computers>,
    desktops: &Desktops,
    request: AgentRequest,
) -> Result<T> {
    let answered = desktop_element_call(Arc::clone(computers), desktops, SESSION, request)
        .await
        .map_err(|error| eyre!(error))?;
    Ok(serde_json::from_value(answered)?)
}

fn observe(name: &str) -> AgentRequest {
    AgentRequest::Observe {
        name: name.to_owned(),
        max_dimension: None,
        marks: false,
        run: None,
    }
}

/// The element of `observed` with `role`, and `label` when one is given.
fn element_of<'a>(
    observed: &'a ObserveReply,
    role: &str,
    label: Option<&str>,
) -> Option<&'a ElementReply> {
    observed
        .elements
        .iter()
        .find(|element| element.role == role && label.is_none_or(|label| element.label == label))
}

/// Observes the desktop of computer `name` until `wanted` holds for what it shows.
async fn observe_until(
    computers: &Arc<Computers>,
    desktops: &Desktops,
    name: &str,
    wanted: impl Fn(&ObserveReply) -> bool,
) -> Result<ObserveReply> {
    let started = Instant::now();
    loop {
        let observing = Instant::now();
        let observed: ObserveReply = element_call(computers, desktops, observe(name)).await?;
        if wanted(&observed) {
            eprintln!(
                "observed {} elements of {:?} in {:?}",
                observed.elements.len(),
                observed.window,
                observing.elapsed()
            );
            return Ok(observed);
        }
        ensure!(
            started.elapsed() < BOOT_WAIT,
            "the desktop never showed what the test waits for: {observed:?}"
        );
        tokio::time::sleep(RETRY).await;
    }
}

fn is_editor(observed: &ObserveReply) -> bool {
    observed
        .window
        .as_deref()
        .is_some_and(|title| title.ends_with(EDITOR_TITLE_END))
}

fn element_count(observed: &ObserveReply, role: &str) -> usize {
    observed
        .elements
        .iter()
        .filter(|element| element.role == role)
        .count()
}

/// Typing `text` into the element of `observed` with `role`.
fn type_into(name: &str, observed: &ObserveReply, role: &str, text: &str) -> Result<AgentRequest> {
    let element =
        element_of(observed, role, None).ok_or_else(|| eyre!("no {role} in {observed:?}"))?;
    Ok(AgentRequest::Act {
        name: name.to_owned(),
        observation: observed.observation.clone(),
        element: element.id.clone(),
        op: ElementOp::Type,
        text: Some(text.to_owned()),
        screenshot: false,
    })
}

/// A click on the element of `observed` with `role` and `label`.
fn click_on(name: &str, observed: &ObserveReply, role: &str, label: &str) -> Result<AgentRequest> {
    let element = element_of(observed, role, Some(label))
        .ok_or_else(|| eyre!("no {role} {label} in {observed:?}"))?;
    Ok(AgentRequest::Act {
        name: name.to_owned(),
        observation: observed.observation.clone(),
        element: element.id.clone(),
        op: ElementOp::Click,
        text: None,
        screenshot: false,
    })
}

/// Finds the terminal's blinking cursor in `window`, then clicks right of it a few times, each a
/// step further right through the screenshot the click before returned, so the cursor blinks
/// between a screenshot and the click that aims through it. Once a click beside it changed
/// nothing larger than the cursor, whatever the cursor's phase, a click on the same spot must be
/// refused as a repeat.
async fn click_beside_cursor(
    desktops: &Desktops,
    target: &DesktopTarget,
    window: &Window,
) -> Result<()> {
    let session = &desktops.session(target);
    let watching = Instant::now();
    let mut before = session.frame().await?;
    let cursor = loop {
        ensure!(
            watching.elapsed() < BLINK_WAIT,
            "the terminal's cursor never blinked"
        );
        tokio::time::sleep(RETRY).await;
        let after = session.frame().await?;
        if let Some(cursor) = window
            .changed(&before, &after)
            .filter(|cursor| cursor.width.max(cursor.height) <= MAX_CURSOR_EDGE)
        {
            break cursor;
        }
        before = after;
    };
    let desktop = (
        u32::from(before.geometry.width),
        u32::from(before.geometry.height),
    );
    let y = cursor.y + cursor.height / 2;
    let beside = |step: u32| {
        (
            cursor.x + cursor.width + BESIDE_CURSOR + step * CLICK_STEP,
            y,
        )
    };
    let clicking = Instant::now();
    let mut shot = desktops.screenshot(target, SESSION, None, true).await?;
    for step in 0..CLICKS_BESIDE_CURSOR {
        shot = clicked_beside(desktops, target, &shot, beside(step), desktop)
            .await?
            .1;
    }
    eprintln!(
        "clicked beside the blinking cursor at {cursor:?} {CLICKS_BESIDE_CURSOR} times in {:?}",
        clicking.elapsed()
    );

    let mut changes = Vec::new();
    for step in CLICKS_BESIDE_CURSOR..CLICKS_BESIDE_CURSOR + REPEAT_ATTEMPTS {
        let shot = desktops.screenshot(target, SESSION, None, true).await?;
        let (changed, after) =
            clicked_beside(desktops, target, &shot, beside(step), desktop).await?;
        changes.push(changed);
        if changed == Some(true) {
            continue;
        }
        let repeating = Instant::now();
        let again = click_through(desktops, target, &after, beside(step), desktop).await;
        ensure!(
            matches!(again, Err(DesktopError::Repeated)),
            "a repeat of a click that changed nothing larger than the cursor was not refused: {again:?}"
        );
        eprintln!("refused the repeated click in {:?}", repeating.elapsed());
        return Ok(());
    }
    Err(eyre!(
        "every click beside the blinking cursor changed more than the cursor, so none could be repeated: \
         {changes:?}"
    ))
}

/// Clicks through `shot` at desktop point `at` of a `desktop` sized screen, answering whether
/// the screen changed and the screenshot the click returned.
async fn clicked_beside(
    desktops: &Desktops,
    target: &DesktopTarget,
    shot: &Screenshot,
    at: (u32, u32),
    desktop: (u32, u32),
) -> Result<(Option<bool>, Screenshot)> {
    let effect = click_through(desktops, target, shot, at, desktop).await?;
    let after = effect.screenshot.ok_or_else(|| {
        eyre!(
            "a click that asked for a screenshot got none: {:?}",
            effect.screenshot_error
        )
    })?;
    ensure!(
        is_png(&after) || after.unchanged_since.is_some(),
        "the screenshot after a click is neither a PNG nor unchanged"
    );
    Ok((effect.changed, after))
}

/// A left click through `shot` at desktop point `(x, y)` of a `width` by `height` screen.
async fn click_through(
    desktops: &Desktops,
    target: &DesktopTarget,
    shot: &Screenshot,
    (x, y): (u32, u32),
    (width, height): (u32, u32),
) -> Result<Effect, DesktopError> {
    let aim = desktops.aim(target, SESSION, &shot.id)?;
    let point = aim.point(x * shot.width / width, y * shot.height / height)?;
    let ticket = Some(aim.control());
    desktops
        .send(
            target,
            SESSION,
            aimed_click(aim, point, Button::Left),
            ticket,
            Some(SMALL_DIMENSION),
        )
        .await
}

fn is_png(shot: &Screenshot) -> bool {
    shot.png
        .as_deref()
        .is_some_and(|png| png.starts_with(PNG_SIGNATURE))
}

/// A click at `point` through screenshot `aim`, which points the agent's cursor nowhere.
fn aimed_click(aim: Aim, point: Point, button: Button) -> Act {
    Act {
        inputs: input::click(point, button, 1),
        aim: Some(aim),
        targets: vec![point],
        cursor: None,
    }
}

/// The desktop of computer `name` once the registry saw its VNC server greet.
async fn ready_desktop(computers: &Computers, name: &str) -> Result<DesktopTarget> {
    let target = computers.desktop(name, None).await?;
    let settled = timed(
        "waited for the desktop",
        computers.settled_desktop(target.computer),
    )
    .await;
    ensure!(settled == Some(DesktopState::Ready), "{settled:?}");
    Ok(target)
}

/// The terminal's window once `xdotool` reports its place, which it can miss while the window
/// manager is still mapping the window.
async fn terminal_window(
    computers: &Computers,
    name: &str,
    target: &DesktopTarget,
) -> Result<Window> {
    let started = Instant::now();
    loop {
        let found = desktop_command(computers, name, target, TERMINAL_WINDOW).await?;
        match Window::parse(&String::from_utf8_lossy(&found.stdout)) {
            Ok(window) => return Ok(window),
            Err(error) if started.elapsed() >= BOOT_WAIT => {
                return Err(error.wrap_err(format!("{found:?}")));
            }
            Err(_) => tokio::time::sleep(RETRY).await,
        }
    }
}

/// Polls `check` until it holds or [`BOOT_WAIT`] passes.
async fn until<F, Fut>(check: F) -> Result<bool>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<bool>>,
{
    let started = Instant::now();
    while started.elapsed() < BOOT_WAIT {
        if check().await? {
            return Ok(true);
        }
        tokio::time::sleep(RETRY).await;
    }
    Ok(false)
}

/// Runs `script` as the image's user on the desktop's display.
async fn desktop_command(
    computers: &Computers,
    name: &str,
    target: &DesktopTarget,
    script: &str,
) -> Result<ExecOutput> {
    let home = target
        .home
        .as_deref()
        .ok_or_else(|| eyre!("the desktop names no home"))?;
    let spec = ExecSpec {
        command: Command::Shell(script.to_owned()),
        process: ProcessSpec {
            env: vec![
                ("DISPLAY".to_owned(), target.display()),
                ("XAUTHORITY".to_owned(), format!("{home}/{XAUTHORITY_FILE}")),
            ],
            ..ProcessSpec::default()
        },
        timeout: Some(DESKTOP_COMMAND_TIMEOUT),
    };
    let mut run = computers.exec(name, spec, None).await?;
    Ok(collect(run.as_mut()).await?)
}

/// A window's place on the screen.
#[derive(Debug)]
struct Window {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Window {
    /// Reads the lines `xdotool getwindowgeometry --shell` prints.
    fn parse(shell: &str) -> Result<Self> {
        let field = |key: &str| -> Result<u32> {
            shell
                .lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .ok_or_else(|| eyre!("no {key} in {shell:?}"))?
                .parse()
                .map_err(|error| eyre!("{key} in {shell:?}: {error}"))
        };
        Ok(Self {
            x: field("X")?,
            y: field("Y")?,
            width: field("WIDTH")?,
            height: field("HEIGHT")?,
        })
    }

    /// The smallest box holding every pixel inside the window that differs between two frames of
    /// the same size.
    fn changed(&self, before: &Frame, after: &Frame) -> Option<Window> {
        if before.geometry != after.geometry {
            return None;
        }
        let stride = usize::from(before.geometry.width) * BYTES_PER_PIXEL;
        let pixel = |x: u32, y: u32| {
            let at = y as usize * stride + x as usize * BYTES_PER_PIXEL;
            at..at + BYTES_PER_PIXEL
        };
        let mut changed: Option<(u32, u32, u32, u32)> = None;
        for y in self.y..self.y + self.height {
            for x in self.x..self.x + self.width {
                if before.pixels.get(pixel(x, y)) != after.pixels.get(pixel(x, y)) {
                    let (left, top, right, bottom) = changed.unwrap_or((x, y, x, y));
                    changed = Some((left.min(x), top.min(y), right.max(x), bottom.max(y)));
                }
            }
        }
        changed.map(|(left, top, right, bottom)| Window {
            x: left,
            y: top,
            width: right - left + 1,
            height: bottom - top + 1,
        })
    }

    fn centre(&self) -> (u32, u32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    fn contains(&self, (x, y): Point) -> bool {
        (self.x..self.x + self.width).contains(&u32::from(x))
            && (self.y..self.y + self.height).contains(&u32::from(y))
    }

    /// Whether any pixel inside the window differs between two frames of the same size.
    fn differs(&self, before: &Frame, after: &Frame) -> bool {
        let stride = usize::from(before.geometry.width) * BYTES_PER_PIXEL;
        let rows = self.y as usize..(self.y + self.height) as usize;
        let columns =
            self.x as usize * BYTES_PER_PIXEL..(self.x + self.width) as usize * BYTES_PER_PIXEL;
        before.geometry == after.geometry
            && rows.into_iter().any(|row| {
                let span = row * stride + columns.start..row * stride + columns.end;
                before.pixels.get(span.clone()) != after.pixels.get(span)
            })
    }
}

async fn run(
    home: &Path,
    state: &StateDir,
    prefix: &str,
    work: impl AsyncFnOnce(&Path, &StateDir, &str) -> Result<()>,
) {
    install_kernel(home).await.unwrap();
    let name = format!("{prefix}-{}", std::process::id());
    let worked = work(home, state, &name).await;
    let removed = match open(home, state).await {
        Ok(opened) => timed("removed", opened.computers.remove(&name, true, None))
            .await
            .map_err(Into::into),
        Err(error) => Err(error),
    };
    worked.unwrap();
    removed.unwrap();
}

async fn resized(home: &Path, state: &StateDir, name: &str) -> Result<()> {
    let Opened { computers, .. } = open(home, state).await?;
    timed("created", computers.create(request(name))).await?;
    let first_disk = guest_number(&computers, name, ROOT_DISK_MIB).await?;

    let live = Resize {
        cpus: Some(GROWN_CPUS),
        disk_gib: Some(LIVE_DISK_GIB),
        ..Resize::default()
    };
    let grown = timed(
        "resized while running",
        computers.resize(name, None, None, live, ResizePolicy::Now),
    )
    .await?;
    ensure!(
        grown.next_start().is_none(),
        "a live change left {:?} for the next start",
        grown.next_start()
    );
    let cpus = guest_number(&computers, name, COUNT_CPUS).await?;
    ensure!(cpus == u64::from(GROWN_CPUS), "the guest has {cpus} CPUs");
    let live_disk = guest_number(&computers, name, ROOT_DISK_MIB).await?;
    ensure!(
        live_disk >= first_disk + MIB_PER_GIB,
        "the disk went from {first_disk} MiB to {live_disk} MiB while running"
    );

    timed("stopped", computers.stop(name, None)).await?;
    let stopped = Resize {
        disk_gib: Some(STOPPED_DISK_GIB),
        ..Resize::default()
    };
    computers
        .resize(name, None, None, stopped, ResizePolicy::Now)
        .await?;
    timed("started", computers.start(name, None)).await?;
    let stopped_disk = guest_number(&computers, name, ROOT_DISK_MIB).await?;
    ensure!(
        stopped_disk >= live_disk + MIB_PER_GIB,
        "the disk went from {live_disk} MiB to {stopped_disk} MiB while stopped"
    );

    let unbootable = Resize {
        memory_mib: Some(UNBOOTABLE_MEMORY_MIB),
        ..Resize::default()
    };
    let restarted = timed(
        "restarted with too little memory to boot",
        computers.resize(name, None, None, unbootable, ResizePolicy::Restart),
    )
    .await;
    ensure!(
        matches!(&restarted, Err(RegistryError::RolledBack { size, .. }) if size.memory_mib == MEMORY_MIB),
        "{restarted:?}"
    );
    let back = computers.get(name).await?;
    ensure!(
        back.state == Some(ComputerState::Running),
        "{:?}",
        back.state
    );
    ensure!(back.size().memory_mib == MEMORY_MIB, "{:?}", back.size());
    let output = run_script(&computers, name, SUCCESS).await?;
    ensure!(output.code == 0, "{output:?}");
    Ok(())
}

/// The number `script` prints in computer `name`.
async fn guest_number(computers: &Computers, name: &str, script: &str) -> Result<u64> {
    let output = run_script(computers, name, script).await?;
    ensure!(output.code == 0, "{output:?}");
    Ok(String::from_utf8_lossy(&output.stdout).trim().parse()?)
}

/// Starts a command that would run for ten minutes and kills it.
async fn killed(computers: &Computers, name: &str) -> Result<()> {
    let mut run = computers
        .exec(
            name,
            ExecSpec {
                command: Command::Shell(HANGING_SCRIPT.to_owned()),
                process: ProcessSpec::default(),
                timeout: None,
            },
            None,
        )
        .await?;
    run.kill().await?;
    loop {
        match tokio::time::timeout(KILL_WAIT, run.next()).await {
            Ok(Ok(Some(ExecEvent::Exited(_)) | None)) => return Ok(()),
            Ok(Ok(Some(_))) => {}
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Err(eyre!("the killed command kept running")),
        }
    }
}

/// Checks with `ensure!` rather than asserts, so the VM is removed whatever fails.
async fn exercise(home: &Path, state: &StateDir, name: &str) -> Result<()> {
    let Opened { computers, .. } = open(home, state).await?;
    let created = timed("created", computers.create(request(name))).await?;
    ensure!(created.state == Some(ComputerState::Running));
    ensure!(
        home.join(SANDBOXES_DIR).join(name).is_dir(),
        "the VM lives outside the computers home"
    );

    let output = timed("ran a command", run_script(&computers, name, EXIT_SCRIPT)).await?;
    ensure!(output.code == EXIT_CODE, "{output:?}");
    ensure!(
        output.stdout == STDOUT && output.stderr == STDERR,
        "{output:?}"
    );

    timed("reattached a terminal", terminal(&computers, name)).await?;

    computers
        .backend()
        .write_file(name, KEPT_FILE, KEPT, None)
        .await?;
    timed("stopped", computers.stop(name, None)).await?;
    ensure!(computers.get(name).await?.state == Some(ComputerState::Stopped));
    timed("started", computers.start(name, None)).await?;
    let kept = computers
        .backend()
        .read_file(name, KEPT_FILE, WHOLE_FILE, None)
        .await?;
    ensure!(kept.bytes.as_ref() == KEPT, "the disk lost {KEPT_FILE}");
    let endless = computers
        .backend()
        .read_file(name, ENDLESS_FILE, WHOLE_FILE, None)
        .await;
    ensure!(
        matches!(endless, Err(BackendError::NotAFile(_))),
        "{endless:?}"
    );
    timed("killed a command", killed(&computers, name)).await?;
    drop(computers);

    let reopened = timed("reopened", open(home, state)).await?;
    ensure!(reopened.missing.is_empty(), "{:?}", reopened.missing);
    let listed = reopened.computers.list().await?;
    ensure!(
        listed.iter().any(|computer| computer.record.name == name
            && computer.state == Some(ComputerState::Running)),
        "the reopened registry lost the computer"
    );
    let output = run_script(&reopened.computers, name, SUCCESS).await?;
    ensure!(output.code == 0, "{output:?}");
    Ok(())
}

async fn terminal(computers: &Computers, name: &str) -> Result<()> {
    let spec = PtySpec {
        command: Command::Shell(PTY_SHELL.to_owned()),
        process: ProcessSpec::default(),
        size: PTY_SIZE,
    };
    let job = computers.start_pty(name, spec, None).await?;
    job.attachment.write(FIRST_INPUT).await?;
    read_until(job.attachment.as_ref(), FIRST_OUTPUT).await?;
    job.attachment.detach().await?;

    let again = computers
        .backend()
        .attach_pty(name, &job.id, REPLAY_BYTES)
        .await?;
    read_until(again.as_ref(), FIRST_OUTPUT).await?;
    again.write(SECOND_INPUT).await?;
    read_until(again.as_ref(), SECOND_OUTPUT).await?;
    again.write(EXIT_INPUT).await?;
    let exited = tokio::time::timeout(OUTPUT_WAIT, async {
        loop {
            match again.recv().await? {
                Some(PtyEvent::Exited(code)) => return Ok(code),
                Some(PtyEvent::Output(_)) => {}
                None => return Err(eyre!("the terminal closed without an exit")),
            }
        }
    })
    .await??;
    ensure!(exited == Some(0), "the shell exited with {exited:?}");
    Ok(())
}

/// Reads the terminal until `expected` shows up in its output.
async fn read_until(attachment: &dyn PtyAttachment, expected: &str) -> Result<()> {
    let mut seen = String::new();
    tokio::time::timeout(OUTPUT_WAIT, async {
        while let Some(event) = attachment.recv().await? {
            if let PtyEvent::Output(chunk) = event {
                seen.push_str(&String::from_utf8_lossy(&chunk));
                if seen.contains(expected) {
                    return Ok(());
                }
            }
        }
        Err(eyre!("the terminal ended before {expected}"))
    })
    .await
    .map_err(|_| eyre!("no {expected} in {seen:?}"))?
}

async fn run_script(computers: &Computers, name: &str, script: &str) -> Result<ExecOutput> {
    run_spec(computers, name, script, ProcessSpec::default()).await
}

async fn run_as(computers: &Computers, name: &str, script: &str, user: &str) -> Result<ExecOutput> {
    let process = ProcessSpec {
        user: Some(user.to_owned()),
        ..ProcessSpec::default()
    };
    run_spec(computers, name, script, process).await
}

async fn run_spec(
    computers: &Computers,
    name: &str,
    script: &str,
    process: ProcessSpec,
) -> Result<ExecOutput> {
    let spec = ExecSpec {
        command: Command::Shell(script.to_owned()),
        process,
        timeout: None,
    };
    let mut run = computers.exec(name, spec, None).await?;
    Ok(collect(run.as_mut()).await?)
}

async fn open(home: &Path, state: &StateDir) -> Result<Opened> {
    let backend = MicrosandboxBackend::open_in(home.to_owned())?;
    let store = ComputerStore::open(state)?;
    let config = ComputersConfig {
        cpus: CPUS,
        memory_mib: MEMORY_MIB,
        disk_gib: DISK_GIB,
        ..ComputersConfig::default()
    };
    Ok(Computers::open(store, Arc::new(backend), config).await?)
}

fn request(name: &str) -> CreateRequest {
    CreateRequest {
        name: name.to_owned(),
        image: IMAGE.to_owned(),
        created_by: USER_CREATOR.to_owned(),
        ..CreateRequest::default()
    }
}

async fn timed<T>(what: &str, work: impl Future<Output = T>) -> T {
    let started = Instant::now();
    let result = work.await;
    eprintln!("{what} in {:?}", started.elapsed());
    result
}
