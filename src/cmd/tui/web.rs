//! `/web`: opens the web UI of this state directory's server, starting `caudra serve` where
//! none runs.

use std::env;
use std::io;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use caudra_serve::{Instance, ServeError, VERSION};
use caudra_storage::{StateDir, StorageError};
use caudra_ui::WebOpener;
use thiserror::Error;
use tracing::{info, warn};

use crate::cmd::browser_open;
use crate::cmd::service::NO_STARTUP_LINK;

const SERVE: &str = "serve";
const NO_OPEN: &str = "--no-open";
const PROBE_BUDGET: Duration = Duration::from_secs(5);
const START_BUDGET: Duration = Duration::from_secs(20);
const START_POLL: Duration = Duration::from_millis(200);
const URL_SCHEME_END: &str = "://";
const FRAGMENT: char = '#';
const LOOPBACK: &str = "127.0.0.1";
const STARTED: &str = "Started caudra serve.";
const OPENED: &str = "Opened the web UI in your browser:";
const SIGN_IN: &str = "Open this one-time sign-in link in a browser on this machine:";
const LOG_HINT: &str = "Run caudra logs to see why.";
const OTHER_VERSION: &str = "Run caudra serve --replace to serve this one instead.";

/// Why `/web` reached no server.
#[derive(Debug, Error)]
enum Failure {
    #[error("Could not find Caudra's state directory: {0}")]
    State(#[from] StorageError),
    #[error("Could not start caudra serve: {0}")]
    Spawn(io::Error),
    #[error("caudra serve exited ({0}). {LOG_HINT}")]
    Exited(ExitStatus),
    #[error("caudra serve did not answer within {} seconds. {LOG_HINT}", START_BUDGET.as_secs())]
    TimedOut,
    #[error("caudra serve stopped before it answered. {LOG_HINT}")]
    Stopped,
    #[error("Could not reach caudra serve: {0}. {LOG_HINT}")]
    Serve(#[from] ServeError),
}

/// The server `/web` reached.
struct Reached {
    login_url: String,
    version: String,
    /// `/web` started it.
    started: bool,
}

/// Where the sign-in link went.
enum Browser {
    Opened,
    Failed(io::Error),
    /// No desktop here shows a browser, so the link is for one elsewhere.
    Elsewhere,
}

/// Opens the web UI with `binary`, the program this process was started as, starting the
/// server where none runs.
pub(super) fn opener(binary: Option<PathBuf>) -> WebOpener {
    Arc::new(move || {
        let reached = reach(binary.as_deref()).map_err(|failure| {
            warn!(error = %failure, "the web UI did not open");
            failure.to_string()
        })?;
        let browser = if browser_open::desktop(|name| env::var_os(name)) {
            browser_open::open(&reached.login_url)
                .map_or_else(Browser::Failed, |()| Browser::Opened)
        } else {
            Browser::Elsewhere
        };
        Ok(notice(&reached, &browser))
    })
}

fn reach(binary: Option<&Path>) -> Result<Reached, Failure> {
    let storage = StateDir::resolve()?;
    let started = Instance::probe(&storage, PROBE_BUDGET)?.is_none();
    if started {
        let child = start(binary)?;
        wait(&storage, child)?;
    }
    let running = Instance::pairing(&storage, PROBE_BUDGET)?.ok_or(Failure::Stopped)?;
    Ok(Reached {
        login_url: running.login_url,
        version: running.record.version,
        started,
    })
}

/// Starts `caudra serve` detached from this terminal, quiet and without a browser of its own.
fn start(binary: Option<&Path>) -> Result<Child, Failure> {
    let program = match binary {
        Some(binary) => binary.to_owned(),
        None => env::current_exe().map_err(Failure::Spawn)?,
    };
    let mut command = Command::new(&program);
    #[cfg(unix)]
    command.process_group(0);
    let child = command
        .args([SERVE, NO_STARTUP_LINK, NO_OPEN])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(Failure::Spawn)?;
    info!(pid = child.id(), program = %program.display(), "started caudra serve for the web UI");
    Ok(child)
}

/// Waits until the server `child` runs answers, and leaves a thread to reap it once it exits.
fn wait(storage: &StateDir, mut child: Child) -> Result<(), Failure> {
    let answered = answer(storage, &mut child);
    thread::spawn(move || child.wait());
    answered
}

fn answer(storage: &StateDir, child: &mut Child) -> Result<(), Failure> {
    let started = Instant::now();
    while Instance::probe(storage, PROBE_BUDGET)?.is_none() {
        if let Some(status) = child.try_wait().map_err(Failure::Spawn)? {
            return Err(Failure::Exited(status));
        }
        if started.elapsed() >= START_BUDGET {
            return Err(Failure::TimedOut);
        }
        thread::sleep(START_POLL);
    }
    Ok(())
}

/// What the transcript says once `/web` reached the server and handed its link to `browser`.
fn notice(reached: &Reached, browser: &Browser) -> String {
    let login_url = &reached.login_url;
    let mut lines = Vec::new();
    if reached.started {
        lines.push(STARTED.to_owned());
    }
    match browser {
        Browser::Opened => lines.push(format!("{OPENED} {}", address(login_url))),
        Browser::Failed(error) => {
            lines.push(browser_open::not_opened(error));
            lines.push(login_url.clone());
        }
        Browser::Elsewhere => {
            lines.push(SIGN_IN.to_owned());
            lines.push(login_url.clone());
            if let Some(port) = port(login_url) {
                lines.push(forward_hint(port));
            }
        }
    }
    if reached.version != VERSION {
        lines.push(format!(
            "The server runs Caudra {}, and this is Caudra {VERSION}. {OTHER_VERSION}",
            reached.version
        ));
    }
    lines.join("\n")
}

fn forward_hint(port: u16) -> String {
    format!("From another machine, forward the port first: ssh -L {port}:{LOOPBACK}:{port} <host>")
}

/// `login_url` without the one-time code its fragment carries.
fn address(login_url: &str) -> &str {
    login_url
        .split_once(FRAGMENT)
        .map_or(login_url, |(address, _)| address)
}

fn port(login_url: &str) -> Option<u16> {
    let (_, rest) = login_url.split_once(URL_SCHEME_END)?;
    let authority = rest.split(['/', FRAGMENT]).next()?;
    authority.rsplit_once(':')?.1.parse().ok()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const PORT: u16 = 4173;
    const ADDRESS: &str = "http://127.0.0.1:4173/";
    const LOGIN_URL: &str = "http://127.0.0.1:4173/#code=one-time";
    const OLD_VERSION: &str = "0.0.1";
    const NO_BROWSER: &str = "no browser";

    fn reached(started: bool, version: &str) -> Reached {
        Reached {
            login_url: LOGIN_URL.to_owned(),
            version: version.to_owned(),
            started,
        }
    }

    fn opened() -> String {
        format!("{OPENED} {ADDRESS}")
    }

    fn sign_in() -> String {
        format!("{SIGN_IN}\n{LOGIN_URL}\n{}", forward_hint(PORT))
    }

    fn other_version() -> String {
        format!(
            "The server runs Caudra {OLD_VERSION}, and this is Caudra {VERSION}. {OTHER_VERSION}"
        )
    }

    #[test_case(true, VERSION, Browser::Opened, format!("{STARTED}\n{}", opened()) ; "started_opened")]
    #[test_case(false, VERSION, Browser::Opened, opened() ; "running_opened")]
    #[test_case(true, VERSION, Browser::Elsewhere, format!("{STARTED}\n{}", sign_in()) ; "started_no_desktop")]
    #[test_case(false, VERSION, Browser::Elsewhere, sign_in() ; "running_no_desktop")]
    #[test_case(false, OLD_VERSION, Browser::Opened, format!("{}\n{}", opened(), other_version()) ; "other_version_still_opens")]
    #[test_case(false, OLD_VERSION, Browser::Elsewhere, format!("{}\n{}", sign_in(), other_version()) ; "other_version_no_desktop")]
    fn notice_says_what_web_did(started: bool, version: &str, browser: Browser, expected: String) {
        assert_eq!(notice(&reached(started, version), &browser), expected);
    }

    #[test]
    fn a_browser_that_failed_leaves_the_link() {
        let error = io::Error::other(NO_BROWSER);
        let expected = format!("{}\n{LOGIN_URL}", browser_open::not_opened(&error));

        assert_eq!(
            notice(&reached(false, VERSION), &Browser::Failed(error)),
            expected
        );
    }

    #[test_case(Failure::TimedOut, LOG_HINT ; "timed_out")]
    #[test_case(Failure::Stopped, LOG_HINT ; "stopped")]
    #[test_case(Failure::Spawn(io::Error::other(NO_BROWSER)), NO_BROWSER ; "spawn_failed")]
    fn a_failure_says_where_to_look(failure: Failure, expected: &str) {
        assert!(failure.to_string().contains(expected), "{failure}");
    }

    #[test_case(LOGIN_URL, Some(PORT) ; "loopback")]
    #[test_case("http://[::1]:8080/#code=x", Some(8080) ; "ipv6")]
    #[test_case("http://localhost/#code=x", None ; "default_port")]
    fn port_comes_from_the_authority(login_url: &str, expected: Option<u16>) {
        assert_eq!(port(login_url), expected);
    }
}
