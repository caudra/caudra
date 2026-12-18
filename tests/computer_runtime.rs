//! The built `caudra` binary as microsandbox's runtime, driven through Caudra's own backend and
//! registry: boot, commands, a terminal that outlives its viewer, a stop and start that keep the
//! disk, and a reopened registry that finds the computer again. Needs `/dev/kvm`, access to Docker
//! Hub and GitHub, and `CAUDRA_COMPUTER_KVM=1`; skipped otherwise. The desktop test also needs
//! `CAUDRA_COMPUTER_DESKTOP_IMAGE` naming a `docker save` archive of the `desktop-ubuntu` image.
//! Debug builds only, since it waits on the registry's and the server's test hooks.

#![cfg(all(target_os = "linux", debug_assertions))]

use std::env;
use std::fs::{DirBuilder, File};
use std::future::Future;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_agent::code::js::JsRunner;
use caudra_agent::code::runner as script_runner;
use caudra_agent::decisions::Decisions;
use caudra_agent::permissions::PermissionManager;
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
    FileRead, ProcessSpec, PtyAttachment, PtyEvent, PtySize, PtySpec, collect,
};
use caudra_computer::desktop::a11y::TERMINAL_ROLE;
use caudra_computer::desktop::input::{self, Button, Point};
use caudra_computer::desktop::screen::Frame;
use caudra_computer::desktop::shots::{Aim, ShotError};
use caudra_computer::desktop::{
    Act, DesktopError, DesktopTarget, Desktops, Effect, Screenshot, keys, rfb,
};
use caudra_computer::microsandbox::MicrosandboxBackend;
use caudra_computer::registry::{Computers, CreateRequest, DesktopState, Opened, USER_CREATOR};
use caudra_computer::runtime::home::MAX_HOME_BYTES;
use caudra_computer::runtime::kernel::{self, KernelStatus};
use caudra_config::decisions::{
    DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig, FeatureMode,
};
use caudra_config::{ComputersConfig, PermissionsConfig};
use caudra_serve::{desktop_clipboard, desktop_element_call};
use caudra_storage::StateDir;
use caudra_storage::computers::ComputerStore;
use caudra_storage::decision_log::{DecisionFilter, DecisionLog};
use caudra_storage::id::SessionRef;
use caudra_storage::tool_outputs::ToolOutputStore;
use color_eyre::Result;
use color_eyre::eyre::{ensure, eyre};
use microsandbox::config::set_sdk_msb_path;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const GATE_ENV: &str = "CAUDRA_COMPUTER_KVM";
const GATE_ON: &str = "1";
const KVM_DEVICE: &str = "/dev/kvm";
/// The temp directory nextest picks is too deep for the sockets a home holds.
const SHORT_TEMP_ROOT: &str = "/tmp";
const HOME_PREFIX: &str = "caudra-msb";
/// Where microsandbox keeps each VM inside its home.
const SANDBOXES_DIR: &str = "sandboxes";
const NAME_PREFIX: &str = "kvm-it";
const IMAGE: &str = "ubuntu:24.04";
const CPUS: u32 = 1;
const MEMORY_MIB: u32 = 512;
const DISK_GIB: u32 = 2;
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
const LIVE_PREFIX: &str = "caudra-live";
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

#[test]
fn caudra_runs_computers_as_its_own_runtime() {
    if env::var(GATE_ENV).as_deref() != Ok(GATE_ON) || !Path::new(KVM_DEVICE).exists() {
        eprintln!("skipped: needs {KVM_DEVICE} and {GATE_ENV}={GATE_ON}");
        return;
    }
    let home = tempfile::Builder::new()
        .prefix(HOME_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    assert!(home.path().as_os_str().as_bytes().len() <= MAX_HOME_BYTES);
    let state_dir = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(state_dir.path().to_owned());
    set_sdk_msb_path(BINARY);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run(home.path(), &state));
}

/// Boots `desktop-ubuntu`, clicks into a terminal on its desktop through a scaled screenshot, types
/// a command over VNC, and reads its output back through the clipboard call the server answers.
/// Then restarts the computer and checks that the desktop comes back and refuses the old screenshot.
/// It reads the terminal's text over AT-SPI, opens the editor's Open dialog through its menus
/// with `act`, and waits for the dialog with `wait_for`.
/// Last, kills the VNC server in the guest and checks that a start brings the desktop back.
#[test]
fn caudra_drives_a_desktop_computer() {
    let archive = env::var_os(DESKTOP_IMAGE_ENV).map(PathBuf::from);
    let (Some(archive), Ok(GATE_ON), true) = (
        archive,
        env::var(GATE_ENV).as_deref(),
        Path::new(KVM_DEVICE).exists(),
    ) else {
        eprintln!("skipped: needs {KVM_DEVICE}, {GATE_ENV}={GATE_ON} and {DESKTOP_IMAGE_ENV}");
        return;
    };
    let home = tempfile::Builder::new()
        .prefix(HOME_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(state_dir.path().to_owned());
    set_sdk_msb_path(BINARY);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            if let KernelStatus::Missing(offer) = kernel::status(home.path()).unwrap() {
                timed("downloaded the kernel", offer.accept())
                    .await
                    .unwrap();
            }
            let name = format!("{DESKTOP_NAME_PREFIX}-{}", std::process::id());
            let Opened { computers, .. } = open(home.path(), &state).await.unwrap();
            let computers = Arc::new(computers);
            let driven = drive_desktop(&computers, &name, &archive).await;
            let removed = timed("removed", computers.remove(&name, true, None)).await;
            driven.unwrap();
            removed.unwrap();
        });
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
    let gated = (
        env::var_os(DESKTOP_IMAGE_ENV).map(PathBuf::from),
        env::var(ENGINE_URL_ENV),
        env::var(ENGINE_MODEL_ENV),
        env::var(GATE_ENV).as_deref() == Ok(GATE_ON) && Path::new(KVM_DEVICE).exists(),
    );
    let (Some(archive), Ok(url), Ok(model), true) = gated else {
        eprintln!(
            "skipped: needs {KVM_DEVICE}, {GATE_ENV}={GATE_ON}, {DESKTOP_IMAGE_ENV}, {ENGINE_URL_ENV} and {ENGINE_MODEL_ENV}"
        );
        return;
    };
    let root = tempfile::Builder::new()
        .prefix(LIVE_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    let xdg: Vec<(&str, PathBuf)> = XDG_DIRS
        .iter()
        .map(|(variable, dir)| (*variable, private_dir(&root.path().join(dir))))
        .collect();
    let app_dir = |home: &str| root.path().join(home).join(DEBUG_APP_DIR);
    let home = private_dir(&app_dir(DATA_HOME).join(MSB_HOME));
    let state = StateDir::from_path(app_dir(STATE_HOME));
    set_sdk_msb_path(BINARY);
    let image = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(loaded_image(&home, &archive))
        .unwrap();
    let serve_log = File::create(root.path().join(SERVE_LOG)).unwrap();
    let _served = Served(
        Process::new(BINARY)
            .args(SERVE_ARGS)
            .envs(xdg.iter().map(|(variable, dir)| (*variable, dir)))
            .stdin(Stdio::null())
            .stdout(serve_log.try_clone().unwrap())
            .stderr(serve_log)
            .spawn()
            .unwrap(),
    );
    let reach = caudra_serve::computer_reach(state);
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

/// A `caudra serve` the live run started, stopped when dropped.
struct Served(Child);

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

/// Downloads the kernel when missing and loads the desktop image into `home`, answering its
/// reference.
async fn loaded_image(home: &Path, archive: &Path) -> Result<String> {
    if let KernelStatus::Missing(offer) = kernel::status(home)? {
        timed("downloaded the kernel", offer.accept()).await?;
    }
    let backend = MicrosandboxBackend::open_in(home.to_owned())?;
    let loaded = timed("loaded the desktop image", backend.load_image(archive)).await?;
    loaded
        .into_iter()
        .next()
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
    let started = Instant::now();
    while reach.unavailable().is_some() {
        ensure!(started.elapsed() < BOOT_WAIT, "{:?}", reach.unavailable());
        smol::Timer::after(RETRY).await;
    }
    let booting = Instant::now();
    agent_call(
        reach,
        AgentRequest::Create {
            name: LIVE_COMPUTER.to_owned(),
            image: image.to_owned(),
            cpus: Some(DESKTOP_CPUS),
            memory_mib: Some(DESKTOP_MEMORY_MIB),
            disk_gib: Some(DESKTOP_DISK_GIB),
            network: None,
        },
    )
    .await?;
    while desktop_exec(reach, PANEL_UP).await?["exit_code"] != 0 {
        ensure!(
            booting.elapsed() < BOOT_WAIT,
            "the desktop's panel never showed"
        );
        smol::Timer::after(RETRY).await;
    }
    eprintln!("booted to a ready desktop in {:?}", booting.elapsed());

    script_runner::install(Arc::new(JsRunner::default()));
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
    ctx.permissions
        .set_decisions(Some(Decisions::new(config, agent_state)?));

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

    let opened = desktop_exec(reach, OPEN_BARE_EDITOR).await?;
    ensure!(opened["exit_code"] == 0, "{opened}");
    let up = desktop_exec(reach, BARE_EDITOR_UP).await?;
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

    let closed = desktop_exec(reach, CLOSE_EDITOR).await?;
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

async fn agent_call(reach: &Arc<dyn ComputerReach>, request: AgentRequest) -> Result<Value> {
    let call = AgentCall {
        version: PROTOCOL_VERSION,
        session: Some(SESSION.to_owned()),
        user: false,
        computer: None,
        control: None,
        lease: None,
        node: None,
        apps: None,
        request,
    };
    Result::<Value, String>::from(reach.call(call).await).map_err(|error| eyre!(error))
}

/// Runs `script` on the desktop's display, as [`desktop_command`] does.
async fn desktop_exec(reach: &Arc<dyn ComputerReach>, script: &str) -> Result<Value> {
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
            name: LIVE_COMPUTER.to_owned(),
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
        computers.backend().load_image(archive),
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

async fn run(home: &Path, state: &StateDir) {
    if let KernelStatus::Missing(offer) = kernel::status(home).unwrap() {
        timed("downloaded the kernel", offer.accept())
            .await
            .unwrap();
    }
    let name = format!("{NAME_PREFIX}-{}", std::process::id());
    let exercised = exercise(home, state, &name).await;
    let removed = match open(home, state).await {
        Ok(opened) => timed("removed", opened.computers.remove(&name, true, None))
            .await
            .map_err(Into::into),
        Err(error) => Err(error),
    };
    exercised.unwrap();
    removed.unwrap();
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
        .write_file(name, KEPT_FILE, KEPT)
        .await?;
    timed("stopped", computers.stop(name, None)).await?;
    ensure!(computers.get(name).await?.state == Some(ComputerState::Stopped));
    timed("started", computers.start(name, None)).await?;
    let kept = computers
        .backend()
        .read_file(name, KEPT_FILE, WHOLE_FILE)
        .await?;
    ensure!(kept.bytes.as_ref() == KEPT, "the disk lost {KEPT_FILE}");
    let endless = computers
        .backend()
        .read_file(name, ENDLESS_FILE, WHOLE_FILE)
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
