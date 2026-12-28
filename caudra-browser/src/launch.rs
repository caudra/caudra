//! Starts Chromium headless on a profile of its own. On Unix it speaks CDP over a pipe, so the
//! browser opens no port at all.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use caudra_config::WebUserAgent;
use caudra_config::browser::BrowserWebgl;
use caudra_storage::{StorageError, atomic_write_permissions};
use serde_json::{Map, Value, json};
use tokio::process::{Child, Command};
use tokio::time;

use crate::BrowserError;
use crate::cdp::{Cdp, CdpError};
use crate::discover::{Flavor, Found};
use crate::sandbox::{Sandbox, SandboxBlocker};
use crate::{extensions, identity};

const NO_SANDBOX: &str = "--no-sandbox";
const FLAGS: &[&str] = &[
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-networking",
    "--disable-sync",
    "--disable-component-update",
    "--disable-features=Translate,MediaRouter,OptimizationHints",
    "--mute-audio",
    "--password-store=basic",
    "--use-mock-keychain",
    "--hide-scrollbars",
    "--window-size=1280,800",
    // A tab nobody watches sits in a minimized window, whose timers Chromium would otherwise hold
    // to once a second, which keeps a page the agent drives from showing suggestions in time.
    "--disable-background-timer-throttling",
];
/// Headless Chromium on Linux renders in software unless a flag names a backend. Without a driver
/// this one leaves pages without WebGL, and the browser still starts.
const GPU_WEBGL: &[&str] = &["--use-angle=gl-egl"];
const SOFTWARE_WEBGL: &[&str] = &["--enable-unsafe-swiftshader"];
/// Before version 159, `--disable-gpu` alone still renders WebGL with SwiftShader.
const NO_WEBGL: &[&str] = &["--disable-gpu", "--disable-software-rasterizer"];
const FIRST_PAGE: &str = "about:blank";
/// Where Chromium keeps the settings it reads as it starts, below the profile's directory.
const SETTINGS_DIR: &str = "Default";
const SETTINGS_FILE: &str = "Preferences";
const SETTINGS_MODE: u32 = 0o600;
const UNREADABLE_EXTENSION: &str = "bad";
/// "Preload pages" among the network settings of Chromium, and the value that turns it off.
const NETWORK: &str = "net";
const PRELOAD_PAGES: &str = "network_prediction_options";
const PRELOAD_NOTHING: u8 = 2;
/// How long a browser whose pipe closed gets to exit, so its status can say how it ended.
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// What the dynamic loader prints before the library it could not find.
const MISSING_LIBRARY: &str = "error while loading shared libraries: ";
const INSTALL_LIBRARIES: &str = "Install the shared libraries Chromium needs with the system's package manager, then open the browser again";
const OUTPUT_CHARS: usize = 300;

pub(crate) struct Launched {
    pub child: Child,
    pub cdp: Arc<Cdp>,
    /// What every page is told the browser is, as `Emulation.setUserAgentOverride` takes it.
    pub user_agent: Value,
}

/// Starts `executable` on `profile`, ready to load `extensions` and introducing itself as
/// `user_agent` says, rendering WebGL as `webgl` says and writing its stderr to `log`, unless
/// `sandbox` refuses.
pub(crate) async fn launch(
    executable: &Found,
    profile: &Path,
    log: &Path,
    sandbox: &Sandbox,
    extensions: &[PathBuf],
    user_agent: &WebUserAgent,
    webgl: BrowserWebgl,
) -> Result<Launched, BrowserError> {
    let failed = |error: io::Error| BrowserError::Launch(error.to_string());
    let flag = identity::launch_flag(user_agent, &executable.path).await;
    let mut command = command(
        executable,
        profile,
        sandbox,
        extensions,
        flag.as_deref(),
        webgl,
    )?;
    let settings = profile.join(SETTINGS_DIR);
    fs::create_dir_all(&settings).map_err(failed)?;
    preload_nothing(&settings.join(SETTINGS_FILE))?;
    command.stderr(File::create(log).map_err(failed)?);
    let (mut child, cdp) = transport::start(command, profile).await?;
    let version = match cdp.call("Browser.getVersion", json!({}), None).await {
        Err(CdpError::Closed) => return Err(exited(&mut child, &executable.path, log).await),
        version => version?,
    };
    Ok(Launched {
        child,
        cdp,
        user_agent: identity::page_override(user_agent, &version),
    })
}

/// Turns off "Preload pages" in the settings file `path`, since request interception sees neither
/// what Chromium loads ahead of a visit nor the connections it opens ahead. A file it cannot read
/// is set aside under the name Chromium itself would give it, so no settings are lost.
fn preload_nothing(path: &Path) -> Result<(), BrowserError> {
    let failed = |error: StorageError| BrowserError::Launch(format!("{}: {error}", path.display()));
    let mut settings: Map<String, Value> = match fs::read(path) {
        Ok(saved) => match serde_json::from_slice(&saved) {
            Ok(settings) => settings,
            Err(error) => {
                let aside = path.with_extension(UNREADABLE_EXTENSION);
                fs::rename(path, &aside).map_err(|error| failed(error.into()))?;
                tracing::warn!(%error, path = %aside.display(), "the browser's settings are unreadable, so it starts with fresh ones");
                Map::new()
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(failed(error.into())),
    };
    let network = settings.entry(NETWORK).or_insert_with(|| json!({}));
    if !network.is_object() {
        *network = json!({});
    }
    if network[PRELOAD_PAGES] == PRELOAD_NOTHING {
        return Ok(());
    }
    network[PRELOAD_PAGES] = json!(PRELOAD_NOTHING);
    let settings = serde_json::to_vec(&settings).map_err(|error| failed(error.into()))?;
    atomic_write_permissions(path, &settings, SETTINGS_MODE).map_err(failed)
}

/// Why Chromium closed its pipe before it answered: it exited, and its stderr in `log` says why.
async fn exited(child: &mut Child, executable: &Path, log: &Path) -> BrowserError {
    let status = time::timeout(EXIT_WAIT, child.wait())
        .await
        .ok()
        .and_then(Result::ok);
    let output = fs::read_to_string(log).unwrap_or_default();
    BrowserError::Launch(early_exit(executable, status, &output, log))
}

fn early_exit(executable: &Path, status: Option<ExitStatus>, output: &str, log: &Path) -> String {
    let executable = executable.display();
    let missing = output
        .lines()
        .find_map(|line| line.split_once(MISSING_LIBRARY))
        .and_then(|(_, rest)| rest.split(':').next());
    if let Some(library) = missing {
        return format!(
            "{executable} needs {library}, which this system lacks. {INSTALL_LIBRARIES}"
        );
    }
    let status = status
        .map(|status| format!(" ({status})"))
        .unwrap_or_default();
    match output.lines().map(str::trim).rfind(|line| !line.is_empty()) {
        Some(line) => format!(
            "{executable} exited during startup{status}. Its last line of output: \"{}\". The full output is in {}",
            line.chars().take(OUTPUT_CHARS).collect::<String>(),
            log.display()
        ),
        None => format!("{executable} exited during startup{status} and printed nothing"),
    }
}

fn webgl_flags(webgl: BrowserWebgl) -> &'static [&'static str] {
    match webgl {
        BrowserWebgl::Auto if cfg!(target_os = "linux") => GPU_WEBGL,
        BrowserWebgl::Auto => &[],
        BrowserWebgl::Software => SOFTWARE_WEBGL,
        BrowserWebgl::Off => NO_WEBGL,
    }
}

fn command(
    executable: &Found,
    profile: &Path,
    sandbox: &Sandbox,
    extensions: &[PathBuf],
    user_agent_flag: Option<&str>,
    webgl: BrowserWebgl,
) -> Result<Command, SandboxBlocker> {
    let unsandboxed = sandbox.unsandboxed()?;
    let mut command = Command::new(&executable.path);
    if executable.flavor == Flavor::Full {
        command.arg("--headless=new");
    }
    if let Some(blocker) = unsandboxed {
        tracing::warn!(
            cause = blocker.cause(),
            executable = %executable.path.display(),
            "starting the browser without Chromium's sandbox, as [browser] allow_unsandboxed permits"
        );
        command.arg(NO_SANDBOX);
    }
    command
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(FLAGS)
        .args(probes::flags())
        .args(webgl_flags(webgl))
        .args(extensions::flags(extensions))
        .args(user_agent_flag)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    Ok(command)
}

#[cfg(unix)]
mod transport {
    use std::env;
    use std::io;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::path::Path;
    use std::sync::Arc;

    use tokio::process::{Child, Command};

    use super::FIRST_PAGE;
    use crate::BrowserError;
    use crate::cdp::Cdp;

    /// The descriptors `--remote-debugging-pipe` reads from and writes to.
    const BROWSER_READS: i32 = 3;
    const BROWSER_WRITES: i32 = 4;
    /// Above both pipe descriptors, so moving one never overwrites the other.
    const SPARE_FLOOR: i32 = 10;
    const TEMP_DIR_VAR: &str = "TMPDIR";
    const SHORT_TEMP_DIR: &str = "/tmp";
    /// Where Chromium binds its singleton socket, under the temporary directory.
    const SINGLETON_SOCKET: &str = "/org.chromium.Chromium.XXXXXX/SingletonSocket";
    /// The longest path a Unix socket address holds on macOS; Linux allows 107.
    const SOCKET_PATH_MAX: usize = 103;

    /// The temporary directory Chromium gets in place of `inherited`, whose singleton socket path
    /// would be too long to bind: Chromium aborts then. Caudra's scratch directory nests deep
    /// enough for that on macOS.
    pub(super) fn short_temp_dir(inherited: &Path) -> Option<&'static str> {
        (inherited.as_os_str().len() + SINGLETON_SOCKET.len() > SOCKET_PATH_MAX)
            .then_some(SHORT_TEMP_DIR)
    }

    pub(super) async fn start(
        mut command: Command,
        _profile: &Path,
    ) -> Result<(Child, Arc<Cdp>), BrowserError> {
        let failed = |error: io::Error| BrowserError::Launch(error.to_string());
        if let Some(short) = short_temp_dir(&env::temp_dir()) {
            command.env(TEMP_DIR_VAR, short);
        }
        let (browser_reads, we_write) = io::pipe().map_err(failed)?;
        let (we_read, browser_writes) = io::pipe().map_err(failed)?;
        let browser_reads = OwnedFd::from(browser_reads);
        let browser_writes = OwnedFd::from(browser_writes);
        let (reads, writes) = (browser_reads.as_raw_fd(), browser_writes.as_raw_fd());
        command.arg("--remote-debugging-pipe").arg(FIRST_PAGE);
        // SAFETY: between fork and exec this calls only fcntl, dup2 and close, which are
        // async-signal-safe, and touches no memory the parent shares.
        unsafe {
            command.pre_exec(move || {
                let reads = libc::fcntl(reads, libc::F_DUPFD, SPARE_FLOOR);
                let writes = libc::fcntl(writes, libc::F_DUPFD, SPARE_FLOOR);
                if reads < 0
                    || writes < 0
                    || libc::dup2(reads, BROWSER_READS) < 0
                    || libc::dup2(writes, BROWSER_WRITES) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                libc::close(reads);
                libc::close(writes);
                Ok(())
            });
        }
        let child = command.spawn().map_err(failed)?;
        drop((browser_reads, browser_writes));
        Ok((child, Cdp::over_pipe(we_write, we_read)))
    }
}

/// Windows cannot hand a child descriptors 3 and 4, so Chromium listens on a port it picks on
/// loopback and names it in `DevToolsActivePort`. Any local process can reach that port while the
/// browser runs.
#[cfg(windows)]
mod transport {
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::process::{Child, Command};
    use tokio::time::{self, Instant};

    use super::FIRST_PAGE;
    use crate::BrowserError;
    use crate::cdp::Cdp;

    const ACTIVE_PORT_FILE: &str = "DevToolsActivePort";
    const ACTIVE_PORT_WAIT: Duration = Duration::from_secs(10);
    const ACTIVE_PORT_POLL: Duration = Duration::from_millis(100);

    pub(super) async fn start(
        mut command: Command,
        profile: &Path,
    ) -> Result<(Child, Arc<Cdp>), BrowserError> {
        let active = profile.join(ACTIVE_PORT_FILE);
        let _ = fs::remove_file(&active);
        command
            .args([
                "--remote-debugging-address=127.0.0.1",
                "--remote-debugging-port=0",
            ])
            .arg(FIRST_PAGE);
        let child = command
            .spawn()
            .map_err(|error| BrowserError::Launch(error.to_string()))?;
        let deadline = Instant::now() + ACTIVE_PORT_WAIT;
        let (port, path) = loop {
            if let Ok(text) = fs::read_to_string(&active)
                && let Some((port, path)) = text.split_once('\n')
                && !path.trim().is_empty()
            {
                break (port.trim().to_owned(), path.trim().to_owned());
            }
            if Instant::now() >= deadline {
                return Err(BrowserError::Launch(format!(
                    "the browser never wrote {ACTIVE_PORT_FILE}"
                )));
            }
            time::sleep(ACTIVE_PORT_POLL).await;
        };
        let cdp = Cdp::over_websocket(&format!("ws://127.0.0.1:{port}{path}")).await?;
        Ok((child, cdp))
    }
}

/// Flags only some machines need, each decided by a probe of this one.
mod probes {
    #[cfg(target_os = "linux")]
    pub(super) fn flags() -> Option<&'static str> {
        shm_too_small().then_some("--disable-dev-shm-usage")
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn flags() -> Option<&'static str> {
        None
    }

    /// Containers default to a 64 MB `/dev/shm`. Every visible headless window keeps compositor
    /// buffers there, and Chromium aborts with SIGTRAP when an allocation fails, around the fifth
    /// window.
    #[cfg(target_os = "linux")]
    #[allow(
        clippy::useless_conversion,
        reason = "both fields are u32 on 32-bit Linux"
    )]
    fn shm_too_small() -> bool {
        const MIN_SHM_BYTES: u64 = 512 << 20;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: statvfs fills `stat` when it returns 0, and it is read only then.
        let stat = unsafe {
            match libc::statvfs(c"/dev/shm".as_ptr(), stat.as_mut_ptr()) {
                0 => stat.assume_init(),
                _ => return false,
            }
        };
        u64::from(stat.f_bavail).saturating_mul(u64::from(stat.f_frsize)) < MIN_SHM_BYTES
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use caudra_config::browser::BrowserWebgl;
    use test_case::test_case;

    use super::{GPU_WEBGL, NO_SANDBOX, NO_WEBGL, SOFTWARE_WEBGL, command};
    use crate::discover::{Flavor, Found, Source};
    use crate::sandbox::{Sandbox, SandboxBlocker};

    const EXECUTABLE: &str = "/opt/chrome/chrome";
    const PROFILE: &str = "/tmp/profile";

    const WORKING_SANDBOX: Sandbox = Sandbox {
        blocker: None,
        allow_unsandboxed: false,
    };

    fn args(sandbox: &Sandbox, webgl: BrowserWebgl) -> Result<Vec<String>, SandboxBlocker> {
        let found = Found {
            path: PathBuf::from(EXECUTABLE),
            source: Source::Config,
            flavor: Flavor::Full,
        };
        let built = command(&found, Path::new(PROFILE), sandbox, &[], None, webgl)?;
        Ok(built
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect())
    }

    #[test]
    fn a_blocked_sandbox_without_opt_in_builds_no_command() {
        let sandbox = Sandbox {
            blocker: Some(SandboxBlocker::AppArmor),
            allow_unsandboxed: false,
        };
        assert_eq!(
            args(&sandbox, BrowserWebgl::Auto),
            Err(SandboxBlocker::AppArmor)
        );
    }

    #[test_case(Some(SandboxBlocker::Root), true, true ; "blocked_with_opt_in")]
    #[test_case(None, true, false ; "opt_in_with_a_working_sandbox")]
    #[test_case(None, false, false ; "a_working_sandbox")]
    fn no_sandbox_is_passed_only_when_blocked_and_allowed(
        blocker: Option<SandboxBlocker>,
        allow_unsandboxed: bool,
        expected: bool,
    ) {
        let sandbox = Sandbox {
            blocker,
            allow_unsandboxed,
        };
        let args = args(&sandbox, BrowserWebgl::Auto).unwrap();
        assert_eq!(
            args.iter().any(|arg| arg == NO_SANDBOX),
            expected,
            "{args:?}"
        );
    }

    #[cfg_attr(target_os = "linux", test_case(BrowserWebgl::Auto, GPU_WEBGL ; "auto"))]
    #[test_case(BrowserWebgl::Software, SOFTWARE_WEBGL ; "software")]
    #[test_case(BrowserWebgl::Off, NO_WEBGL ; "off")]
    fn webgl_picks_what_chromium_renders_with(webgl: BrowserWebgl, expected: &[&str]) {
        let all: Vec<&str> = [GPU_WEBGL, SOFTWARE_WEBGL, NO_WEBGL].concat();
        let mut args = args(&WORKING_SANDBOX, webgl).unwrap();
        args.retain(|arg| all.contains(&arg.as_str()));
        assert_eq!(args, expected);
    }
}

#[cfg(test)]
mod settings_tests {
    use std::fs;

    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{SETTINGS_FILE, UNREADABLE_EXTENSION, preload_nothing};

    const USED: &str =
        r#"{"net":{"network_prediction_options":3,"other":1},"homepage":"about:blank"}"#;
    const NO_NETWORK: &str = r#"{"net":null,"homepage":"about:blank"}"#;
    const CUT_OFF: &str = r#"{"net":"#;

    #[test_case(None, json!({ "net": { "network_prediction_options": 2 } }), None ; "in_a_new_profile")]
    #[test_case(Some(USED), json!({ "net": { "network_prediction_options": 2, "other": 1 }, "homepage": "about:blank" }), None ; "beside_the_others")]
    #[test_case(Some(NO_NETWORK), json!({ "net": { "network_prediction_options": 2 }, "homepage": "about:blank" }), None ; "beside_the_others_without_network_settings")]
    #[test_case(Some(CUT_OFF), json!({ "net": { "network_prediction_options": 2 } }), Some(CUT_OFF) ; "with_unreadable_ones_set_aside")]
    fn the_settings_say_to_preload_nothing(
        saved: Option<&str>,
        expected: Value,
        set_aside: Option<&str>,
    ) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(SETTINGS_FILE);
        if let Some(saved) = saved {
            fs::write(&path, saved).unwrap();
        }

        preload_nothing(&path).unwrap();

        let settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(settings, expected);
        let aside = fs::read_to_string(path.with_extension(UNREADABLE_EXTENSION));
        assert_eq!(aside.ok().as_deref(), set_aside);
    }
}

#[cfg(test)]
mod early_exit_tests {
    use std::path::Path;

    use test_case::test_case;

    use super::{INSTALL_LIBRARIES, early_exit};

    const EXECUTABLE: &str = "/opt/chrome/chrome";
    const LOG: &str = "/state/browser/default/caudra-browser.log";
    const MISSING: &str = "/opt/chrome/chrome: error while loading shared libraries: libnss3.so: cannot open shared object file: No such file or directory\n";
    const CRASHED: &str = "[1:1:ERROR:gpu_init.cc] noise\n[1:1:FATAL:zygote_host_impl_linux.cc] No usable sandbox!\n\n";

    #[test_case(MISSING, &format!("{EXECUTABLE} needs libnss3.so, which this system lacks. {INSTALL_LIBRARIES}") ; "a_missing_library_is_named")]
    #[test_case(CRASHED, &format!("{EXECUTABLE} exited during startup. Its last line of output: \"[1:1:FATAL:zygote_host_impl_linux.cc] No usable sandbox!\". The full output is in {LOG}") ; "the_last_line_of_output_is_quoted")]
    #[test_case("", &format!("{EXECUTABLE} exited during startup and printed nothing") ; "silence_is_said")]
    fn an_early_exit_says_why(output: &str, expected: &str) {
        assert_eq!(
            early_exit(Path::new(EXECUTABLE), None, output, Path::new(LOG)),
            expected
        );
    }
}

#[cfg(all(test, unix))]
mod exit_tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use caudra_config::WebUserAgent;
    use caudra_config::browser::BrowserWebgl;
    use tempfile::TempDir;

    use super::{INSTALL_LIBRARIES, launch};
    use crate::discover::{Flavor, Found, Source};
    use crate::sandbox::Sandbox;

    const FAKE_BROWSER: &str = "#!/bin/sh\necho \"$0: error while loading shared libraries: libgbm.so.1: cannot open shared object file: No such file or directory\" >&2\nexit 127\n";

    #[tokio::test]
    async fn a_browser_that_cannot_load_says_which_library_it_lacks() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("chrome");
        fs::write(&path, FAKE_BROWSER).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let found = Found {
            path: path.clone(),
            source: Source::Config,
            flavor: Flavor::Full,
        };
        let sandbox = Sandbox {
            blocker: None,
            allow_unsandboxed: false,
        };
        let error = launch(
            &found,
            &dir.path().join("profile"),
            &dir.path().join("browser.log"),
            &sandbox,
            &[],
            &WebUserAgent::default(),
            BrowserWebgl::default(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            error.to_string(),
            format!(
                "could not start the browser: {} needs libgbm.so.1, which this system lacks. {INSTALL_LIBRARIES}",
                path.display()
            )
        );
    }
}

#[cfg(all(test, unix))]
mod temp_dir_tests {
    use std::path::Path;

    use test_case::test_case;

    use super::transport::short_temp_dir;

    const SHORT: &str = "/tmp";
    const SCRATCH: &str = "/tmp/caudra/orca-included-lasting-boa";
    const NESTED_SCRATCH: &str =
        "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T/caudra/orca-included-lasting-boa";

    #[test_case(SHORT, None ; "the_default_stays")]
    #[test_case(SCRATCH, None ; "a_scratch_directory_under_tmp_stays")]
    #[test_case(NESTED_SCRATCH, Some(SHORT) ; "a_scratch_directory_too_deep_for_the_socket_gives_way")]
    fn chromium_gets_a_temp_dir_its_socket_fits_in(inherited: &str, expected: Option<&str>) {
        assert_eq!(short_temp_dir(Path::new(inherited)), expected);
    }
}
