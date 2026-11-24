//! What a deliberate stop does with the terminals that outlive the server
//! in holder processes: on a terminal it asks whether to keep them, and
//! otherwise closes them. Every other stop keeps them for the next server.

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

use caudra_serve::{Instance, StopSignal, TerminalHolders};
use caudra_storage::StateDir;
use caudra_terminal_holder::{close_all, running};
use color_eyre::Result;
use futures_lite::future;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

const PROBE_BUDGET: Duration = Duration::from_secs(5);
const NO: &str = "no";
const SHORT_NO: &str = "n";
const TERMINAL: &str = "terminal";
const TERMINALS: &str = "terminals";

/// How the server or node stopped.
#[derive(Clone, Copy, Debug)]
pub(super) enum Stop {
    /// By this signal, `None` for a stop asked for another way, such as
    /// `--replace`.
    Signal(Option<StopSignal>),
    /// `caudra serve uninstall`, which stopped the login service.
    Uninstall,
}

impl Stop {
    /// Ctrl+C and uninstalling stop on purpose. A service manager restarts
    /// with SIGTERM or SIGHUP, and `--replace` restarts too, so the next
    /// server adopts the terminals.
    fn deliberate(self) -> bool {
        match self {
            Self::Signal(signal) => signal == Some(StopSignal::Interrupt),
            Self::Uninstall => true,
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
    let count = running(holders);
    if count == 0 {
        return;
    }
    let interactive = io::stdin().is_terminal() && io::stderr().is_terminal();
    if fate(interactive, || ask(count)) == Fate::Close {
        let closed = close_all(holders);
        tracing::info!(
            ?stop,
            count,
            closed,
            holders = %holders.display(),
            "closed the terminals at a deliberate stop"
        );
    }
}

/// [`settle`] for the server of this state directory once its login
/// service was uninstalled, unless another server runs on it and still
/// uses the terminals.
pub(super) fn settle_uninstalled() -> Result<()> {
    let storage = StateDir::resolve()?;
    if Instance::probe(&storage, PROBE_BUDGET)?.is_some() {
        return Ok(());
    }
    if let Some(holders) = TerminalHolders::of_server(&storage) {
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
        Some(answer) if matches!(answer.trim().to_ascii_lowercase().as_str(), SHORT_NO | NO) => {
            Fate::Close
        }
        _ => Fate::Keep,
    }
}

/// The line typed, `None` at the end of input or once Ctrl+C interrupts
/// the question. The stopped server's signal handler stays installed and
/// would swallow Ctrl+C otherwise, so this listens for it before it asks.
fn ask(count: usize) -> Option<String> {
    let runtime = Builder::new_current_thread().enable_io().build().ok()?;
    let interrupt = {
        let _context = runtime.enter();
        signal(SignalKind::interrupt())
    }
    .inspect_err(|error| tracing::warn!(%error, "Ctrl+C cannot interrupt the question"))
    .ok();
    let noun = if count == 1 { TERMINAL } else { TERMINALS };
    eprint!("Keep {count} {noun} running? [Y/n] ");
    io::stderr().flush().ok()?;
    let (typed, line) = oneshot::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let read = io::stdin().read_line(&mut line);
        typed
            .send(read.ok().filter(|&bytes| bytes > 0).map(|_| line))
            .ok();
    });
    runtime.block_on(future::or(async { line.await.ok().flatten() }, async {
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
