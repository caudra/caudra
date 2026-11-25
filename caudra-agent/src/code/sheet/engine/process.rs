//! The engine's process, `caudra __sheet-engine`: it reads one request on standard input, sets
//! its own limits, answers on standard output, and exits. The process that asks feeds the
//! request, reads the answer that ends standard output, keeps no more than the end of standard
//! error for its debug log, and kills the engine at its deadline.

use std::env;
use std::ffi::OsStr;
use std::io;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{self, Command, ExitCode, ExitStatus};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use caudra_terminal_host::bounded_process::{self, Fed, ProcessError};
#[cfg(unix)]
use rustix::process::{Resource, Rlimit, Signal, getrlimit, setrlimit};
use serde::{Deserialize, Serialize};
use tracing::debug;

use super::frame::{self, FrameError, MAX_HEAD_BYTES};
use super::{Answer, Job, answer};
use crate::code::sheet::SheetError;

/// The hidden subcommand that runs the engine.
pub const ENGINE_COMMAND: &str = "__sheet-engine";
/// The limits every job runs within. The costliest call measured at the bounds, a merge into a
/// workbook of 200,000 cells, 140,000 of them formulas, took a release build 21 s and 220 MiB on
/// a busy machine. The largest workbooks measured at the bounds peaked under 500 MiB.
pub const LIMITS: Limits = Limits {
    time: Duration::from_secs(30),
    memory: 1024 * 1024 * 1024,
};
pub(super) const MEBIBYTE: u64 = 1024 * 1024;
/// The engines one process runs at once; a job past them waits for one to end.
const MAX_ENGINES: usize = 2;
/// The stack a job runs on. IronCalc recurses through a formula's tree, and the deepest trees
/// Excel's limits allow needed up to 16 MiB in debug and release builds, so a job gets four times
/// that. It counts toward the memory cap.
const STACK_BYTES: usize = 64 * 1024 * 1024;
/// How long past its time limit an engine whose asking process is gone ends itself.
const ORPHAN_GRACE: Duration = Duration::from_secs(5);
/// The CPU seconds past the time limit after which the kernel ends an engine.
#[cfg(unix)]
const CPU_GRACE_SECONDS: u64 = 2;
const ORPHANED_EXIT: i32 = 124;
#[cfg(target_os = "linux")]
const OWN_EXECUTABLE: &str = "/proc/self/exe";
/// mimalloc commits an arena of 1 GiB when it reserves one, unless told not to, and the memory
/// cap counts committed memory, so the engine has it commit only what it uses.
const ENGINE_ENVIRONMENT: &[(&str, &str)] = &[("MIMALLOC_ARENA_EAGER_COMMIT", "0")];
/// What an engine keeps of this process's environment: Windows finds its system libraries
/// through it.
#[cfg(windows)]
const KEPT_VARIABLES: &[&str] = &["SystemRoot"];
/// What Rust's allocator writes to standard error before it aborts on a failed allocation, as
/// one past the memory cap fails.
const ALLOCATION_FAILED: &[u8] = b"memory allocation of ";
const JOB_THREAD: &str = "sheet-engine";
const CALL_INPUT: &str = "the call's input";
const PANICKED: &str = "the spreadsheet engine failed on this workbook";
#[cfg(not(target_os = "linux"))]
const NOT_ABSOLUTE: &str = "the path of the running Caudra binary is not absolute";

/// The time and memory a job may take. The time limit holds everywhere, the memory cap on
/// Linux only.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Limits {
    pub time: Duration,
    /// Bytes of memory the engine's process may commit, its stack included.
    pub memory: u64,
}

#[derive(Serialize, Deserialize)]
struct RequestHead {
    limits: Limits,
    job: Job,
}

type Response = Result<(Answer, Option<Vec<u8>>), SheetError>;

static RUNNING: Mutex<usize> = Mutex::new(0);
static ENDED: Condvar = Condvar::new();

/// A place among the [`MAX_ENGINES`] that run at once, given back when dropped.
struct Slot;

impl Slot {
    fn take() -> Self {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        while *running >= MAX_ENGINES {
            running = ENDED.wait(running).unwrap_or_else(PoisonError::into_inner);
        }
        *running += 1;
        Self
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        ENDED.notify_one();
    }
}

/// Runs the engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked() -> Option<ExitCode> {
    env::args_os()
        .nth(1)
        .is_some_and(|command| command == ENGINE_COMMAND)
        .then(main)
}

/// The engine's process: answers the request on standard input. What IronCalc prints goes out
/// before the answer, which the asking process skips.
pub(super) fn main() -> ExitCode {
    let (head, workbook) = match respond() {
        Ok((answer, workbook)) => (Ok(answer), workbook),
        Err(error) => (Err(error), None),
    };
    let head: Result<Answer, SheetError> = head;
    let written = serde_json::to_vec(&head)
        .map_err(io::Error::other)
        .and_then(|head| {
            frame::write(
                &mut io::stdout().lock(),
                &head,
                workbook.as_deref().as_slice(),
            )
        });
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn respond() -> Response {
    let request = frame::read(&mut io::stdin().lock()).map_err(refusal)?;
    let RequestHead { limits, job } = serde_json::from_slice(&request.head).map_err(failed)?;
    confine(&limits)?;
    let workbooks = request.workbooks;
    thread::Builder::new()
        .name(JOB_THREAD.to_owned())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let workbooks: Vec<&[u8]> = workbooks.iter().map(Vec::as_slice).collect();
            answer(job, &workbooks)
        })
        .map_err(failed)?
        .join()
        .map_err(|_| SheetError::EngineFailed(PANICKED.to_owned()))?
}

/// Holds this process to `limits`: its memory on Linux, its CPU time on Unix, and its time
/// everywhere, so an engine whose asking process is gone never outlives its deadline by much.
/// An engine stopped at its memory cap aborts, and writes no core file where it ran.
fn confine(limits: &Limits) -> Result<(), SheetError> {
    #[cfg(target_os = "linux")]
    cap(Resource::Data, limits.memory)?;
    #[cfg(unix)]
    {
        cap(
            Resource::Cpu,
            limits.time.as_secs().saturating_add(CPU_GRACE_SECONDS),
        )?;
        cap(Resource::Core, 0)?;
    }
    let deadline = limits.time.saturating_add(ORPHAN_GRACE);
    thread::Builder::new()
        .spawn(move || {
            thread::sleep(deadline);
            process::exit(ORPHANED_EXIT);
        })
        .map(drop)
        .map_err(failed)
}

/// Lowers the limit on `resource` to `limit`, or keeps a lower one already set.
#[cfg(unix)]
fn cap(resource: Resource, limit: u64) -> Result<(), SheetError> {
    let held = getrlimit(resource)
        .maximum
        .map_or(limit, |maximum| maximum.min(limit));
    setrlimit(
        resource,
        Rlimit {
            current: Some(held),
            maximum: Some(held),
        },
    )
    .map_err(|error| failed(io::Error::from(error)))
}

/// The head of a request to run `job` held to `limits`, refused past [`MAX_HEAD_BYTES`].
pub(super) fn request(limits: &Limits, job: Job) -> Result<Vec<u8>, SheetError> {
    let head = serde_json::to_vec(&RequestHead {
        limits: limits.clone(),
        job,
    })
    .map_err(failed)?;
    match head.len() > MAX_HEAD_BYTES {
        true => Err(SheetError::TooLarge {
            what: CALL_INPUT.into(),
            size: head.len() as u64,
            limit: MAX_HEAD_BYTES as u64,
        }),
        false => Ok(head),
    }
}

/// Runs `job` on `workbooks` in a child process that `command` starts, held to `limits`.
pub(super) fn run(
    mut command: Command,
    limits: &Limits,
    job: Job,
    workbooks: &[&[u8]],
) -> Response {
    let head = request(limits, job)?;
    let _slot = Slot::take();
    let fed = bounded_process::run_fed(
        &mut command,
        limits.time,
        |stdin| {
            if let Err(error) = frame::write(stdin, &head, workbooks) {
                debug!(%error, "the spreadsheet engine took no request");
            }
        },
        frame::read,
    );
    match fed {
        Ok(Fed {
            status,
            stdout,
            stderr_tail,
        }) => {
            if !stderr_tail.is_empty() {
                debug!(
                    %status,
                    stderr = %String::from_utf8_lossy(&stderr_tail),
                    "the spreadsheet engine wrote to standard error"
                );
            }
            match stdout {
                Ok(frame) => {
                    let answer: Result<Answer, SheetError> =
                        serde_json::from_slice(&frame.head).map_err(failed)?;
                    Ok((answer?, frame.workbooks.into_iter().next()))
                }
                Err(error) => Err(stopped(error, status, &stderr_tail, limits)),
            }
        }
        Err(ProcessError::Timeout(_)) => Err(SheetError::TimeLimit(limits.time.as_secs())),
        Err(error) => Err(failed(error)),
    }
}

/// Why an engine stopped without a readable answer.
fn stopped(error: FrameError, status: ExitStatus, stderr: &[u8], limits: &Limits) -> SheetError {
    if stderr
        .windows(ALLOCATION_FAILED.len())
        .any(|window| window == ALLOCATION_FAILED)
    {
        return SheetError::MemoryLimit(limits.memory / MEBIBYTE);
    }
    #[cfg(unix)]
    if status.signal() == Some(Signal::XCPU.as_raw()) {
        return SheetError::TimeLimit(limits.time.as_secs());
    }
    match error {
        FrameError::Stamp(_) => SheetError::Restart,
        error => SheetError::EngineFailed(format!("{error}, and it exited with {status}")),
    }
}

fn refusal(error: FrameError) -> SheetError {
    match error {
        FrameError::Stamp(_) => SheetError::Restart,
        error => failed(error),
    }
}

fn failed(error: impl ToString) -> SheetError {
    SheetError::EngineFailed(error.to_string())
}

/// The command that starts this binary's engine. On Linux it names the running binary itself,
/// which still works once the file on disk was replaced or deleted.
pub(super) fn own_command() -> Result<Command, SheetError> {
    let mut command = command(executable()?);
    command.arg(ENGINE_COMMAND);
    Ok(command)
}

/// A command that starts `program` with no environment but what an engine needs.
pub(super) fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.env_clear().envs(ENGINE_ENVIRONMENT.iter().copied());
    #[cfg(windows)]
    command.envs(
        KEPT_VARIABLES
            .iter()
            .filter_map(|name| Some((name, env::var_os(name)?))),
    );
    command
}

#[cfg(target_os = "linux")]
fn executable() -> Result<PathBuf, SheetError> {
    Ok(PathBuf::from(OWN_EXECUTABLE))
}

#[cfg(not(target_os = "linux"))]
fn executable() -> Result<PathBuf, SheetError> {
    let path = env::current_exe()?;
    match path.is_absolute() {
        true => Ok(path),
        false => Err(SheetError::EngineFailed(NOT_ABSOLUTE.to_owned())),
    }
}
