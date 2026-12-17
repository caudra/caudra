//! What a deliberate stop does with the terminals that outlive the server
//! in holder processes: on a terminal it asks whether to keep them, and
//! otherwise closes them. Every other stop keeps them for the next server.
//!
//! The server lets go of the holders' directory lock before its serve
//! claim, so the next server may take both while this one still asks. The
//! terminals asked about are the ones running when the question is put, and
//! only those close, under the directory lock, so none a later server
//! adopted or started is closed under it. A server that holds the lock by
//! then keeps every terminal.

use std::path::Path;
use std::time::Duration;

use caudra_serve::{Instance, StopCause, StopSignal, TerminalHolders};
use caudra_storage::{StateDir, node_lock_held};
use caudra_terminal_holder::{Identity, close_these, holders as listed, lock_dir};
use color_eyre::Result;
use futures_lite::future;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};

use super::prompt::{self, interactive, says_no};
use super::service::Program;

const PROBE_BUDGET: Duration = Duration::from_secs(5);
const TERMINAL: &str = "terminal";
const TERMINALS: &str = "terminals";

/// How the server or node stopped.
#[derive(Clone, Copy, Debug)]
pub(super) enum Stop {
    /// By this signal, `None` for a stop asked for another way, such as
    /// `--replace`.
    Signal(Option<StopSignal>),
    /// `caudra serve uninstall` or `caudra node uninstall`, which stopped
    /// the login service.
    Uninstall,
    /// A stop for a restart in place, whose server adopts the terminals.
    Restart,
}

impl Stop {
    /// How a server or node stopped, as `cause` tells once it did.
    pub(super) fn of(cause: &StopCause) -> Self {
        if cause.restarts() {
            Self::Restart
        } else {
            Self::Signal(cause.signal())
        }
    }

    /// Ctrl+C and uninstalling stop on purpose. A service manager restarts
    /// with SIGTERM or SIGHUP, and `--replace` and a restart in place
    /// restart too, so the next server adopts the terminals.
    pub(super) fn deliberate(self) -> bool {
        match self {
            Self::Signal(signal) => signal == Some(StopSignal::Interrupt),
            Self::Uninstall => true,
            Self::Restart => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Fate {
    Keep,
    Close,
}

/// Keeps or closes the terminals left running in `holders` once a server
/// or node stopped as `stop` says.
pub(super) fn settle(holders: &Path, stop: Stop) {
    if !stop.deliberate() {
        return;
    }
    let Some(running) = running(holders) else {
        return;
    };
    if running.is_empty() {
        return;
    }
    let count = running.len();
    let noun = if count == 1 { TERMINAL } else { TERMINALS };
    if keep(&format!("Keep {count} {noun} running? [Y/n] ")) {
        return;
    }
    match lock_dir(holders) {
        Ok(Some(_lock)) => {
            let closed = close_these(holders, |info| running.contains(&info.identity()));
            tracing::info!(
                ?stop,
                count,
                closed,
                holders = %holders.display(),
                "closed the terminals at a deliberate stop"
            );
        }
        Ok(None) => tracing::info!(
            ?stop,
            count,
            holders = %holders.display(),
            "another server took the terminals while this one asked, so they run on"
        ),
        Err(error) => tracing::warn!(
            ?stop,
            %error,
            holders = %holders.display(),
            "the terminals run on, as their directory could not be locked"
        ),
    }
}

/// The terminals whose shells run in `holders`, `None` while another
/// server or node uses the directory.
fn running(holders: &Path) -> Option<Vec<Identity>> {
    match lock_dir(holders) {
        Ok(Some(_lock)) => Some(
            listed(holders)
                .iter()
                .filter(|info| info.exit.is_none())
                .map(|info| info.identity())
                .collect(),
        ),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(%error, holders = %holders.display(), "the terminals left running were not looked at");
            None
        }
    }
}

/// [`settle`] for the server or node of this state directory, as `program`
/// says, once its login service was uninstalled, unless another one runs on
/// it and still uses the terminals.
pub(super) fn settle_uninstalled(program: Program) -> Result<()> {
    let storage = StateDir::resolve()?;
    let (running, holders) = match program {
        Program::Serve => (
            Instance::probe(&storage, PROBE_BUDGET)?.is_some(),
            TerminalHolders::of_server(&storage),
        ),
        Program::Node => (
            node_lock_held(&storage)?,
            TerminalHolders::of_node(&storage),
        ),
    };
    if running {
        return Ok(());
    }
    if matches!(program, Program::Serve) {
        super::session_holder::settle(&storage, Stop::Uninstall);
    }
    if let Some(holders) = holders {
        settle(holders.dir(), Stop::Uninstall);
    }
    Ok(())
}

/// Closes without a terminal to ask on. The answer defaults to keep.
fn fate(interactive: bool, answer: impl FnOnce() -> Option<String>) -> Fate {
    if !interactive {
        return Fate::Close;
    }
    match answer() {
        Some(answer) if says_no(&answer) => Fate::Close,
        _ => Fate::Keep,
    }
}

/// The line typed, `None` at the end of input or once Ctrl+C interrupts
/// the question. The stopped server's signal handler stays installed and
/// would swallow Ctrl+C otherwise, so this listens for it before it asks.
pub(super) fn keep(question: &str) -> bool {
    fate(interactive(), || ask(question)) == Fate::Keep
}

fn ask(question: &str) -> Option<String> {
    let runtime = Builder::new_current_thread().enable_io().build().ok()?;
    let interrupt = {
        let _context = runtime.enter();
        signal(SignalKind::interrupt())
    }
    .inspect_err(|error| tracing::warn!(%error, "Ctrl+C cannot interrupt the question"))
    .ok();
    runtime.block_on(future::or(prompt::ask(question), async {
        match interrupt {
            Some(mut interrupt) => {
                interrupt.recv().await;
                eprintln!();
            }
            None => future::pending().await,
        }
        None
    }))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Fate, Stop, StopSignal, fate};

    #[test_case(Stop::Signal(Some(StopSignal::Interrupt)), true ; "interrupt")]
    #[test_case(Stop::Uninstall, true ; "uninstall")]
    #[test_case(Stop::Signal(Some(StopSignal::Terminate)), false ; "terminate")]
    #[test_case(Stop::Signal(Some(StopSignal::Hangup)), false ; "hangup")]
    #[test_case(Stop::Signal(None), false ; "replace_or_shutdown_request")]
    #[test_case(Stop::Restart, false ; "restart")]
    fn only_ctrl_c_and_uninstall_stop_on_purpose(stop: Stop, deliberate: bool) {
        assert_eq!(stop.deliberate(), deliberate);
    }

    #[test_case(false, None, Fate::Close ; "without_a_terminal")]
    #[test_case(true, Some("\n"), Fate::Keep ; "enter")]
    #[test_case(true, Some("y\n"), Fate::Keep ; "yes")]
    #[test_case(true, Some("n\n"), Fate::Close ; "short_no")]
    #[test_case(true, Some(" NO \n"), Fate::Close ; "no_in_capitals")]
    #[test_case(true, Some("maybe\n"), Fate::Keep ; "anything_else")]
    #[test_case(true, None, Fate::Keep ; "end_of_input_or_ctrl_c")]
    fn a_deliberate_stop_asks_on_a_terminal_and_keeps_by_default(
        interactive: bool,
        answer: Option<&str>,
        expected: Fate,
    ) {
        let asked = fate(interactive, || answer.map(str::to_owned));

        assert_eq!(asked, expected);
    }
}
