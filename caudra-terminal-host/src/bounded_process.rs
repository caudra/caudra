//! Runs a child process to completion within a deadline. Output is read on
//! the side, so a reply larger than a pipe buffer cannot stall the child until
//! the deadline passes.

mod apart;

#[cfg(unix)]
use std::fs;
use std::io::{self, Read, Write};
use std::panic;
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;
use tracing::warn;
use wait_timeout::ChildExt;

use apart::{CHUNK, keep_end};
pub use apart::{
    GroupHandle, MAX_IN_FLIGHT, OUTPUT_LIMIT, ProcessGroups, STDERR_TAIL, run_apart, run_detached,
};
#[cfg(debug_assertions)]
pub use apart::{KillsIgnored, stderr_tail_of};
#[cfg(windows)]
pub use apart::{cap_memory, killed_on_close};

/// How often [`run_fed`] asks whether to stop the process it waits for.
const STOP_CHECK: Duration = Duration::from_millis(50);
/// The directory that lists this process's open file descriptors.
#[cfg(target_os = "linux")]
const OWN_DESCRIPTORS: &str = "/proc/self/fd";
#[cfg(all(unix, not(target_os = "linux")))]
const OWN_DESCRIPTORS: &str = "/dev/fd";
/// The first file descriptor past the standard streams.
#[cfg(unix)]
const FIRST_INHERITED: i32 = 3;

#[derive(Debug, Error)]
pub enum ProcessError {
    #[error("could not start: {0}")]
    Spawn(#[source] io::Error),
    #[error("no answer within {0:?}")]
    Timeout(Duration),
    #[error("waiting failed: {0}")]
    Wait(#[source] io::Error),
    #[error("not started: its process groups were stopped")]
    Stopped,
    #[error("stopped before it ended, as its caller asked")]
    Cancelled,
    #[error("started, then stopped: it could not be put in a job of its own: {0}")]
    Unconfined(#[source] io::Error),
    #[error("started, then stopped: a thread to feed or read it could not start: {0}")]
    Unfed(#[source] io::Error),
    #[error(
        "not started: {} commands run apart are still starting, running or left behind",
        MAX_IN_FLIGHT
    )]
    Busy,
}

pub struct Finished {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Whether [`run_apart`] dropped standard output past [`OUTPUT_LIMIT`].
    pub stdout_truncated: bool,
    /// The same for standard error.
    pub stderr_truncated: bool,
    /// The last [`STDERR_TAIL`] bytes standard error wrote, past
    /// [`OUTPUT_LIMIT`] too, where a command says why it failed.
    pub stderr_tail: Vec<u8>,
    /// Whether [`run_apart`] stopped reading output that a process the
    /// command left running still held open once the command had exited:
    /// what the command wrote itself was read whole, but not what that
    /// process wrote later.
    pub output_held_open: bool,
}

/// What [`run_fed`] made of a process that exited.
pub struct Fed<T> {
    pub status: ExitStatus,
    /// What the reader made of standard output.
    pub stdout: T,
    /// The last [`STDERR_TAIL`] bytes standard error wrote.
    pub stderr_tail: Vec<u8>,
}

/// Runs `command` with stdin closed, stopping it at `timeout`.
pub fn run(command: &mut Command, timeout: Duration) -> Result<Finished, ProcessError> {
    let child = piped(command).spawn().map_err(ProcessError::Spawn)?;
    finish(child, timeout)
}

/// Runs `command` while `feed` writes its standard input and `read` reads its standard output,
/// each on a thread of its own, keeping only the end of standard error, and stops it at
/// `timeout`, or as [`ProcessError::Cancelled`] once `stop`, asked every [`STOP_CHECK`], answers
/// true. Standard input closes once `feed` returns, and standard output once `read` does, so a
/// process still writing then fails with a broken pipe.
pub fn run_fed<T: Send>(
    command: &mut Command,
    timeout: Duration,
    stop: impl Fn() -> bool,
    feed: impl FnOnce(&mut dyn Write) + Send,
    read: impl FnOnce(&mut dyn Read) -> T + Send,
) -> Result<Fed<T>, ProcessError> {
    let mut child = Reaping::new(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(ProcessError::Spawn)?,
    );
    let stdin = child.child.stdin.take();
    let stdout = child.child.stdout.take();
    let stderr = child.child.stderr.take();
    let (status, stdout, stderr_tail) = thread::scope(|scope| {
        let mut child = child;
        thread::Builder::new()
            .spawn_scoped(scope, move || match stdin {
                Some(mut stdin) => feed(&mut stdin),
                None => feed(&mut io::sink()),
            })
            .map_err(ProcessError::Unfed)?;
        let stdout = thread::Builder::new()
            .spawn_scoped(scope, move || match stdout {
                Some(mut stdout) => read(&mut stdout),
                None => read(&mut io::empty()),
            })
            .map_err(ProcessError::Unfed)?;
        let stderr = thread::Builder::new()
            .spawn_scoped(scope, move || tail(stderr))
            .map_err(ProcessError::Unfed)?;
        let status = child.wait_unless(timeout, stop);
        Ok::<_, ProcessError>((
            status,
            stdout
                .join()
                .unwrap_or_else(|panic| panic::resume_unwind(panic)),
            stderr.join().unwrap_or_default(),
        ))
    })?;
    Ok(Fed {
        status: status?,
        stdout,
        stderr_tail,
    })
}

/// A child that is killed and waited for once dropped unless it was waited for, so a failure or
/// a panic between its start and its end never leaves it running or unreaped. Dropped inside the
/// scope of the threads that feed and read it, it ends before the scope waits for them.
struct Reaping {
    child: Child,
    reaped: bool,
}

impl Reaping {
    fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    /// [`wait_unless`], after which the child is reaped whatever it answers.
    fn wait_unless(
        &mut self,
        timeout: Duration,
        stop: impl Fn() -> bool,
    ) -> Result<ExitStatus, ProcessError> {
        let status = wait_unless(&mut self.child, timeout, stop);
        self.reaped = true;
        status
    }
}

impl Drop for Reaping {
    fn drop(&mut self) {
        if !self.reaped {
            end(&mut self.child);
        }
    }
}

/// Closes every file descriptor of this process past its standard streams: a parent that opened
/// one without close-on-exec leaves it open in its children. Call it first thing in `main`,
/// before the process starts a thread or opens a file.
#[cfg(unix)]
pub fn close_inherited_descriptors() -> io::Result<()> {
    let inherited: Vec<i32> = fs::read_dir(OWN_DESCRIPTORS)?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|descriptor| *descriptor >= FIRST_INHERITED)
        .collect();
    for descriptor in inherited {
        // SAFETY: as the caller promises, nothing in this process owns a descriptor past its
        // standard streams yet, so none closed here is still in use. The listing's own was
        // closed once it was read, and closing its number again fails harmlessly.
        unsafe { libc::close(descriptor) };
    }
    Ok(())
}

/// The status of `child` once it exits within `within`, or once it is killed after.
pub fn reap_within(child: &mut Child, within: Duration) -> io::Result<ExitStatus> {
    if let Some(status) = child.wait_timeout(within)? {
        return Ok(status);
    }
    if let Err(error) = child.kill() {
        warn!(%error, "failed to stop child");
    }
    child.wait()
}

/// The last [`STDERR_TAIL`] bytes `pipe` carries, read to its end.
pub fn tail(pipe: Option<ChildStderr>) -> Vec<u8> {
    let mut tail = Vec::new();
    let Some(mut pipe) = pipe else {
        return tail;
    };
    let mut chunk = vec![0; CHUNK];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => return tail,
            Ok(read) => keep_end(&mut tail, &chunk[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                warn!(%error, "failed to read child output");
                return tail;
            }
        }
    }
}

fn piped(command: &mut Command) -> &mut Command {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
}

fn finish(mut child: Child, timeout: Duration) -> Result<Finished, ProcessError> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (status, stdout, stderr) = thread::scope(|scope| {
        let stdout = scope.spawn(move || drain(stdout));
        let stderr = scope.spawn(move || drain(stderr));
        let status = wait(&mut child, timeout);
        (
            status,
            stdout.join().unwrap_or_default(),
            stderr.join().unwrap_or_default(),
        )
    });
    Ok(Finished {
        status: status?,
        stdout,
        stderr_tail: stderr[stderr.len().saturating_sub(STDERR_TAIL)..].to_vec(),
        stderr,
        stdout_truncated: false,
        stderr_truncated: false,
        output_held_open: false,
    })
}

fn drain(pipe: Option<impl Read>) -> Vec<u8> {
    let mut output = Vec::new();
    if let Some(mut pipe) = pipe
        && let Err(error) = pipe.read_to_end(&mut output)
    {
        warn!(%error, "failed to read child output");
    }
    output
}

fn wait(child: &mut Child, timeout: Duration) -> Result<ExitStatus, ProcessError> {
    let error = match child.wait_timeout(timeout) {
        Ok(Some(status)) => return Ok(status),
        Ok(None) => ProcessError::Timeout(timeout),
        Err(error) => ProcessError::Wait(error),
    };
    end(child);
    Err(error)
}

/// [`wait`], asking `stop` every [`STOP_CHECK`] whether to end `child` before `timeout`.
fn wait_unless(
    child: &mut Child,
    timeout: Duration,
    stop: impl Fn() -> bool,
) -> Result<ExitStatus, ProcessError> {
    let deadline = Instant::now() + timeout;
    let error = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match child.wait_timeout(left.min(STOP_CHECK)) {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if left <= STOP_CHECK => break ProcessError::Timeout(timeout),
            Ok(None) if stop() => break ProcessError::Cancelled,
            Ok(None) => {}
            Err(error) => break ProcessError::Wait(error),
        }
    };
    end(child);
    Err(error)
}

fn end(child: &mut Child) {
    if let Err(error) = child.kill() {
        warn!(%error, "failed to stop child");
    }
    if let Err(error) = child.wait() {
        warn!(%error, "failed to reap child");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::panic::AssertUnwindSafe;

    use super::*;

    const SLEEP: &str = "sleep";
    const SLEEP_SECONDS: &str = "60";
    const TIMEOUT: Duration = Duration::from_secs(120);
    /// How long a child its caller gave up on may take to end: far less than it sleeps.
    const PROMPTLY: Duration = Duration::from_secs(10);
    const CALLER_PANICKED: &str = "the caller panicked";

    /// The children of this process, those ended but not yet waited for included.
    fn children() -> usize {
        fs::read_dir("/proc/self/task")
            .unwrap()
            .map(|task| {
                fs::read_to_string(task.unwrap().path().join("children")).unwrap_or_default()
            })
            .map(|children| children.split_whitespace().count())
            .sum()
    }

    /// A caller that panics while its child runs ends the child at once and waits for it.
    #[test]
    fn a_child_is_ended_and_reaped_when_its_caller_panics() {
        let started = Instant::now();
        let ran = panic::catch_unwind(AssertUnwindSafe(|| {
            run_fed(
                Command::new(SLEEP).arg(SLEEP_SECONDS),
                TIMEOUT,
                || panic!("{CALLER_PANICKED}"),
                |_| {},
                |_| (),
            )
        }));
        assert!(ran.is_err());
        assert!(started.elapsed() < PROMPTLY, "{:?}", started.elapsed());
        assert_eq!(children(), 0);
    }
}
