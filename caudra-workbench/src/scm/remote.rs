//! Fetch, pull and push, run off the UI thread one at a time. Each hands git
//! to [`ops`] on a thread of its own, and what git said lands for the next
//! tick to report.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use caudra_files::scm::ops::{
    self, FetchRequest, GitOutput, OpsError, PullRequest, PushRequest, Ran, Runner,
};
use caudra_terminal_host::bounded_process::{ProcessGroups, run_apart};
use smol::channel::{self, Receiver, TryRecvError};
use tracing::info;

use super::repo::Repo;

const THREAD_NAME: &str = "workbench-git";
pub(crate) const STILL_RUNNING: &str = " is still running";
/// Between an operation's name and why it failed.
const FAILED: &str = " failed: ";
/// Between what an operation did and the last line git wrote about it.
const SAID: &str = ": ";
const WORKER_GONE: &str = "the worker stopped before git answered";
/// How many more commits Fetch More brings in behind a shallow clone's edge.
const FETCH_MORE_COMMITS: NonZeroU32 = NonZeroU32::new(100).unwrap();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteOp {
    Fetch,
    /// Fetches older history past a shallow clone's edge.
    FetchMore,
    Pull,
    Push,
}

impl RemoteOp {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fetch => "Fetch",
            Self::FetchMore => "Fetch More",
            Self::Pull => "Pull",
            Self::Push => "Push",
        }
    }

    /// What the graph header says while it runs.
    pub const fn running(self) -> &'static str {
        match self {
            Self::Fetch => "Fetching\u{2026}",
            Self::FetchMore => "Fetching older history\u{2026}",
            Self::Pull => "Pulling\u{2026}",
            Self::Push => "Pushing\u{2026}",
        }
    }

    const fn done(self) -> &'static str {
        match self {
            Self::Fetch => "Fetched",
            Self::FetchMore => "Fetched older history",
            Self::Pull => "Pulled",
            Self::Push => "Pushed",
        }
    }

    /// Pulls fast-forward only, and pushes a branch that has no upstream, or
    /// whose upstream is gone, by publishing it.
    fn run(self, repo: &Repo, runner: &dyn Runner) -> Result<GitOutput, OpsError> {
        match self {
            Self::Fetch => ops::fetch(repo, runner, FetchRequest::default()),
            Self::FetchMore => ops::fetch(
                repo,
                runner,
                FetchRequest {
                    deepen: Some(FETCH_MORE_COMMITS),
                    ..FetchRequest::default()
                },
            ),
            Self::Pull => ops::pull(
                repo,
                runner,
                PullRequest {
                    remote: None,
                    rebase: false,
                },
            ),
            Self::Push => {
                let published = repo
                    .upstream()?
                    .is_some_and(|upstream| upstream.tip.is_some());
                ops::push(
                    repo,
                    runner,
                    PushRequest {
                        remote: None,
                        set_upstream: !published,
                        force: false,
                    },
                )
            }
        }
    }

    /// What the status row says once it lands: the last line git wrote, which
    /// is where it sums up what it did or says why it could not.
    fn report(self, result: &Result<GitOutput, OpsError>) -> String {
        let label = self.label();
        match result {
            Ok(output) => match last_line(&output.stdout).or_else(|| last_line(&output.stderr)) {
                Some(line) => format!("{}{SAID}{line}", self.done()),
                None => self.done().to_owned(),
            },
            Err(OpsError::Failed {
                status,
                stdout,
                stderr,
            }) => match last_line(stderr).or_else(|| last_line(stdout)) {
                Some(line) => format!("{label}{FAILED}{line}"),
                None => format!("{label}{FAILED}{status}"),
            },
            Err(error) => format!("{label}{FAILED}{error}"),
        }
    }
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|line| !line.is_empty())
}

/// Runs git apart from this process, in a group of its own, so the keys the
/// terminal turns into signals never reach it.
struct Apart(ProcessGroups);

impl Runner for Apart {
    fn run(&self, command: Command, timeout: Duration) -> Result<Ran, String> {
        let finished = run_apart(command, timeout, &self.0).map_err(|error| error.to_string())?;
        Ok(Ran {
            status: finished.status,
            stdout: finished.stdout,
            stderr: finished.stderr,
            stderr_tail: finished.stderr_tail,
            truncated: finished.stdout_truncated
                || finished.stderr_truncated
                || finished.output_held_open,
        })
    }
}

/// The one remote operation that may be running, and where its report lands.
pub(crate) struct RemoteOps {
    runner: Arc<dyn Runner + Send + Sync>,
    running: Option<(RemoteOp, Receiver<String>)>,
}

impl Default for RemoteOps {
    fn default() -> Self {
        Self::with_runner(Arc::new(Apart(ProcessGroups::default())))
    }
}

impl RemoteOps {
    pub(crate) fn with_runner(runner: Arc<dyn Runner + Send + Sync>) -> Self {
        Self {
            runner,
            running: None,
        }
    }

    pub(crate) fn running(&self) -> Option<RemoteOp> {
        self.running.as_ref().map(|(op, _)| *op)
    }

    /// Starts `op` in the repository at `workdir`. Refused while another one
    /// runs, with what the status row should say about it.
    pub(crate) fn start(&mut self, op: RemoteOp, workdir: PathBuf) -> Result<(), String> {
        if let Some(running) = self.running() {
            return Err(format!("{}{STILL_RUNNING}", running.label()));
        }
        let (landed, landing) = channel::bounded(1);
        let runner = Arc::clone(&self.runner);
        thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || {
                let result = Repo::discover(&workdir)
                    .map_err(OpsError::from)
                    .and_then(|repo| op.run(&repo, runner.as_ref()));
                info!(
                    operation = op.label(),
                    workdir = %workdir.display(),
                    succeeded = result.is_ok(),
                    "remote git operation finished"
                );
                drop(landed.try_send(op.report(&result)));
            })
            .map_err(|error| format!("{}{FAILED}{error}", op.label()))?;
        self.running = Some((op, landing));
        Ok(())
    }

    /// What the running operation reported, once it has finished.
    pub(crate) fn landed(&mut self) -> Option<String> {
        let (op, landing) = self.running.as_ref()?;
        let report = match landing.try_recv() {
            Ok(report) => report,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Closed) => format!("{}{FAILED}{WORKER_GONE}", op.label()),
        };
        self.running = None;
        Some(report)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    use std::process::ExitStatus;

    use caudra_files::scm::ops::{GitOutput, NO_REMOTE, OpsError};
    use test_case::test_case;

    use super::{FAILED, RemoteOp, SAID};

    const PROGRESS: &str = "remote: Counting objects";
    const SUMMED_UP: &str = "Already up to date.";
    const REFUSED: &str = "fatal: refusing to merge unrelated histories";
    #[cfg(unix)]
    const EXIT_ONE: i32 = 1 << 8;
    #[cfg(windows)]
    const EXIT_ONE: u32 = 1;

    fn output(stdout: &str, stderr: &str) -> Result<GitOutput, OpsError> {
        Ok(GitOutput {
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
            truncated: false,
        })
    }

    fn failed(op: RemoteOp, why: impl ToString) -> String {
        format!("{}{FAILED}{}", op.label(), why.to_string())
    }

    #[test_case(RemoteOp::Pull, output(&format!("{SUMMED_UP}\n\n"), PROGRESS) => format!("{}{SAID}{SUMMED_UP}", RemoteOp::Pull.done()) ; "the last line of its output")]
    #[test_case(RemoteOp::Push, output("", &format!("{PROGRESS}\n{SUMMED_UP}\n")) => format!("{}{SAID}{SUMMED_UP}", RemoteOp::Push.done()) ; "else the last line of its errors")]
    #[test_case(RemoteOp::Fetch, output("", "") => RemoteOp::Fetch.done().to_owned() ; "nothing at all")]
    #[test_case(RemoteOp::Pull, Err(OpsError::Failed { status: ExitStatus::from_raw(EXIT_ONE), stdout: String::new(), stderr: format!("{PROGRESS}\n{REFUSED}") }) => failed(RemoteOp::Pull, REFUSED) ; "why git failed")]
    #[test_case(RemoteOp::Push, Err(OpsError::NoRemote) => failed(RemoteOp::Push, NO_REMOTE) ; "why it never ran")]
    fn a_report_says_what_git_said_last(
        op: RemoteOp,
        result: Result<GitOutput, OpsError>,
    ) -> String {
        op.report(&result)
    }
}
