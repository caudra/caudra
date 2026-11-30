//! The engine's process, `caudra __sheet-engine`: it reads one request on standard input, sets
//! its own limits, answers on standard output, and exits. The process that asks feeds the
//! request, reads the answer that ends standard output, keeps no more than the end of standard
//! error for its debug log, and kills the engine at its deadline.

use std::env;
use std::ffi::OsStr;
use std::io;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitCode, ExitStatus};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use caudra_terminal_host::bounded_process::{self, Fed, ProcessError};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::process::Signal;
#[cfg(unix)]
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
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
/// The engines [`run_own`] runs at once in one process; a job past them waits for one to end.
const MAX_ENGINES: usize = 2;
/// The stack a job runs on. IronCalc recurses through a formula's tree, and the deepest trees
/// Excel's limits allow needed up to 16 MiB in debug and release builds, so a job gets four times
/// that. It counts toward the memory cap.
pub(super) const STACK_BYTES: usize = 64 * 1024 * 1024;
/// How long past its time limit an engine whose asking process is gone ends itself.
const ORPHAN_GRACE: Duration = Duration::from_secs(5);
/// The CPU seconds past the time limit after which the kernel kills an engine: a backstop for an
/// engine whose asking process is gone, since that process kills it at the time limit first.
#[cfg(unix)]
const CPU_GRACE_SECONDS: u64 = 2;
const ORPHANED_EXIT: i32 = 124;
#[cfg(target_os = "linux")]
const OWN_EXECUTABLE: &str = "/proc/self/exe";
/// Whether an engine starts from the path of this binary, which an upgrade can remove, rather than
/// from the running binary itself, as on Linux.
const STARTS_FROM_PATH: bool = cfg!(not(target_os = "linux"));
/// mimalloc commits an arena of 1 GiB when it reserves one, unless told not to, and the memory
/// cap counts committed memory, so the engine has it commit only what it uses.
const ENGINE_ENVIRONMENT: &[(&str, &str)] = &[("MIMALLOC_ARENA_EAGER_COMMIT", "0")];
/// Has mimalloc take memory only from the arenas it reserved, so an allocation past them fails.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ARENA_ONLY: (&str, &str) = ("MIMALLOC_DISALLOW_OS_ALLOC", "1");
/// Has mimalloc reserve an arena of the size given as it starts, before the engine reads a
/// request. It commits the arena whole, which on macOS takes no memory until it is used.
#[cfg(any(target_os = "macos", all(debug_assertions, target_os = "linux")))]
const ARENA: &str = "MIMALLOC_RESERVE_OS_MEMORY";
/// What an engine keeps of this process's environment: Windows finds its system libraries
/// through it.
#[cfg(windows)]
const KEPT_VARIABLES: &[&str] = &["SystemRoot"];
/// Why a Windows engine stops before it computes when it cannot hold itself to its memory cap.
#[cfg(windows)]
const UNCAPPED: &str = "it could not cap its memory through a job of its own";
/// What Rust's allocator writes to standard error before it aborts on a failed allocation, as
/// one past the memory cap fails.
const ALLOCATION_FAILED: &[u8] = b"memory allocation of ";
/// What Rust writes to standard error before it ends a process whose thread ran out of stack.
const STACK_OVERFLOWED: &[u8] = b"has overflowed its stack";
/// The status a Windows process ends with when Rust's abort ends it, as every fail-fast exit
/// does: `STATUS_STACK_BUFFER_OVERRUN`.
#[cfg(windows)]
const FAST_FAILED: u32 = 0xC000_0409;
/// The status a Windows process ends with when its stack overflows.
#[cfg(windows)]
const STACK_OVERFLOW: u32 = 0xC000_00FD;
const JOB_THREAD: &str = "sheet-engine";
const CALL_INPUT: &str = "the call's input";
const PANICKED: &str = "the spreadsheet engine failed on this workbook";
#[cfg(not(target_os = "linux"))]
const NOT_ABSOLUTE: &str = "the path of the running Caudra binary is not absolute";

/// The time and memory a job may take. Each system holds the engine to the memory cap its own
/// way: Linux limits its data segment, macOS has mimalloc reserve the cap when the engine starts
/// and take no more, and Windows limits the memory its job commits. Past the cap an allocation
/// fails, and the engine aborts.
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

static SLOTS: Slots = Slots::new();

/// The [`MAX_ENGINES`] places for engines that run at once.
struct Slots {
    running: Mutex<usize>,
    ended: Condvar,
}

/// A place among [`Slots`], given back when dropped.
struct Slot<'a>(&'a Slots);

impl Slots {
    const fn new() -> Self {
        Self {
            running: Mutex::new(0),
            ended: Condvar::new(),
        }
    }

    /// A place once one is free, refused as [`SheetError::Busy`] when none is within `wait`.
    fn take(&self, wait: Duration) -> Result<Slot<'_>, SheetError> {
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut running, _) = self
            .ended
            .wait_timeout_while(running, wait, |running| *running >= MAX_ENGINES)
            .unwrap_or_else(PoisonError::into_inner);
        if *running >= MAX_ENGINES {
            return Err(SheetError::Busy);
        }
        *running += 1;
        Ok(Slot(self))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *self
            .0
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.ended.notify_one();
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
    let watched = confine(&LIMITS, None)?;
    let request = frame::read(&mut io::stdin().lock()).map_err(refusal)?;
    let RequestHead { limits, job } = serde_json::from_slice(&request.head).map_err(failed)?;
    confine(&limits, Some(watched))?;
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

/// Holds this process to `limits` from now on: its memory on Linux and Windows, its CPU time on
/// Unix, and its time everywhere, so an engine whose asking process is gone never outlives its
/// deadline by much. On macOS the arena the asking process named holds its memory from the
/// start. Never raises a limit, and ends the process at its deadline unless `watched`, the
/// deadline already set, comes first. Gives the deadline that holds. An engine stopped at its
/// memory cap aborts, and writes no core file where it ran.
fn confine(limits: &Limits, watched: Option<Instant>) -> Result<Instant, SheetError> {
    #[cfg(target_os = "linux")]
    if !arena_caps() {
        cap(Resource::Data, limits.memory)?;
    }
    #[cfg(windows)]
    bounded_process::cap_memory(limits.memory)
        .map_err(|error| failed(format!("{UNCAPPED}: {error}")))?;
    #[cfg(unix)]
    {
        cap(
            Resource::Cpu,
            limits.time.as_secs().saturating_add(CPU_GRACE_SECONDS),
        )?;
        cap(Resource::Core, 0)?;
    }
    let deadline = Instant::now() + limits.time.saturating_add(ORPHAN_GRACE);
    if let Some(watched) = watched.filter(|watched| *watched <= deadline) {
        return Ok(watched);
    }
    thread::Builder::new()
        .spawn(move || {
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
            process::exit(ORPHANED_EXIT);
        })
        .map_err(failed)?;
    Ok(deadline)
}

/// Lowers the limit on `resource` to `limit`, or keeps a lower one already set.
#[cfg(unix)]
fn cap(resource: Resource, limit: u64) -> Result<(), SheetError> {
    setrlimit(resource, lowered(getrlimit(resource), limit))
        .map_err(|error| failed(io::Error::from(error)))
}

/// `held` with its soft and its hard limit each lowered to `limit`, and neither raised.
#[cfg(unix)]
fn lowered(held: Rlimit, limit: u64) -> Rlimit {
    let lower = |value: Option<u64>| Some(value.map_or(limit, |value| value.min(limit)));
    Rlimit {
        current: lower(held.current),
        maximum: lower(held.maximum),
    }
}

/// Whether mimalloc's arena caps this engine's memory, as it does on macOS, in place of the
/// data limit, which would count the whole arena as used. Only tests of the macOS cap name an
/// arena on Linux, and only debug builds heed one there.
#[cfg(target_os = "linux")]
fn arena_caps() -> bool {
    cfg!(debug_assertions) && env::var_os(ARENA_ONLY.0).is_some()
}

/// What has mimalloc hold an engine to `limits` as the engine starts, its stack aside, never
/// past [`LIMITS`]: one arena it reserves, and no memory from anywhere else. An arena never
/// shrinks, so the cap is named when the engine starts rather than once it reads a request.
#[cfg(any(target_os = "macos", all(debug_assertions, target_os = "linux")))]
pub(super) fn arena(limits: &Limits) -> [(&'static str, String); 2] {
    let bytes = limits
        .memory
        .min(LIMITS.memory)
        .saturating_sub(STACK_BYTES as u64);
    let (only, on) = ARENA_ONLY;
    [
        (only, on.to_owned()),
        (ARENA, format!("{}MiB", bytes / MEBIBYTE)),
    ]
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

/// Runs `job` on `workbooks` in this binary's engine, held to [`LIMITS`], once one of the
/// [`MAX_ENGINES`] places is free, and ends it once `stop` answers true.
pub(super) fn run_own(job: Job, workbooks: &[&[u8]], stop: &dyn Fn() -> bool) -> Response {
    placed(&SLOTS, own_command()?, job, workbooks, stop)
}

/// Runs `job` as [`run_own`] does, in the child process `command` starts, once one of the places
/// among `slots` is free.
fn placed(
    slots: &Slots,
    command: Command,
    job: Job,
    workbooks: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response {
    let head = request(&LIMITS, job)?;
    let _slot = slots.take(LIMITS.time)?;
    exchange(command, &LIMITS, &head, workbooks, stop)
}

/// Runs `job` on `workbooks` in a child process that `command` starts, held to `limits`, for
/// tests. It takes none of the places [`run_own`] waits for, so tests that run at once in one
/// binary never spend a time limit waiting for one another. Debug builds only.
#[cfg(debug_assertions)]
pub(super) fn run(
    command: Command,
    limits: &Limits,
    job: Job,
    workbooks: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response {
    let head = request(limits, job)?;
    exchange(command, limits, &head, workbooks, stop)
}

/// Feeds the request `head` and `workbooks` to a child process that `command` starts, held to
/// `limits`, and reads its answer, unless `stop` answers true first, which ends the child.
fn exchange(
    mut command: Command,
    limits: &Limits,
    head: &[u8],
    workbooks: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response {
    #[cfg(target_os = "macos")]
    command.envs(arena(limits));
    let fed = bounded_process::run_fed(
        &mut command,
        limits.time,
        stop,
        |stdin| {
            if let Err(error) = frame::write(stdin, head, workbooks) {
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
        Err(ProcessError::Cancelled) => Err(SheetError::Cancelled),
        Err(ProcessError::Spawn(error)) => Err(unstarted(
            error,
            STARTS_FROM_PATH.then(|| Path::new(command.get_program())),
        )),
        Err(error) => Err(failed(error)),
    }
}

/// Why an engine did not start. `path` is the binary it starts from where an upgrade can remove
/// it, and only when no file is there does a restart mend it. A file there that still does not
/// start, such as a script whose interpreter is missing, answers as a failure.
fn unstarted(error: io::Error, path: Option<&Path>) -> SheetError {
    match error.kind() == io::ErrorKind::NotFound && path.is_some_and(|path| !path.exists()) {
        true => SheetError::Restart,
        false => failed(ProcessError::Spawn(error)),
    }
}

/// Why an engine stopped without a readable answer.
fn stopped(error: FrameError, status: ExitStatus, stderr: &[u8], limits: &Limits) -> SheetError {
    if out_of_memory(status, stderr) {
        return SheetError::MemoryLimit(limits.memory / MEBIBYTE);
    }
    if overflowed(&error, status, stderr) {
        return SheetError::StackOverflow;
    }
    match error {
        FrameError::Stamp(_) => SheetError::Restart,
        error => SheetError::EngineFailed(format!("{error}, and it exited with {status}")),
    }
}

/// Whether an engine aborted on an allocation that failed, as one past the memory cap does.
fn out_of_memory(status: ExitStatus, stderr: &[u8]) -> bool {
    aborted(status)
        && stderr
            .windows(ALLOCATION_FAILED.len())
            .any(|window| window == ALLOCATION_FAILED)
}

/// Whether an engine ended on running out of stack, as a formula IronCalc recurses on too deep
/// ends it: Rust's handler reports it on standard error and ends the process as
/// [`ended_on_overflow`] tells, before the engine writes any frame.
fn overflowed(error: &FrameError, status: ExitStatus, stderr: &[u8]) -> bool {
    matches!(error, FrameError::Missing)
        && ended_on_overflow(status)
        && stderr
            .windows(STACK_OVERFLOWED.len())
            .any(|window| window == STACK_OVERFLOWED)
}

/// Whether a process ended as Rust's stack overflow handler ends it: an abort on Linux and macOS.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ended_on_overflow(status: ExitStatus) -> bool {
    aborted(status)
}

/// Whether a process ended as Rust's stack overflow handler ends it: on Windows, with the stack
/// overflow exception's status.
#[cfg(windows)]
fn ended_on_overflow(status: ExitStatus) -> bool {
    status.code() == Some(STACK_OVERFLOW as i32)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn ended_on_overflow(_: ExitStatus) -> bool {
    false
}

/// Whether Rust's abort ended an engine, which it does with `SIGABRT` on Linux and macOS.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn aborted(status: ExitStatus) -> bool {
    status.signal() == Some(Signal::ABORT.as_raw())
}

#[cfg(windows)]
fn aborted(status: ExitStatus) -> bool {
    status.code() == Some(FAST_FAILED as i32)
}

/// Only Linux, macOS and Windows cap an engine's memory, so elsewhere a failed allocation names
/// no limit.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn aborted(_: ExitStatus) -> bool {
    false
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
fn own_command() -> Result<Command, SheetError> {
    Ok(engine_command(executable()?))
}

/// The command that starts the engine of the `caudra` binary at `binary`.
pub(super) fn engine_command(binary: impl AsRef<OsStr>) -> Command {
    let mut command = command(binary);
    command.arg(ENGINE_COMMAND);
    command
}

/// [`engine_command`] for an engine that mimalloc's arena holds to `limits`, as on macOS, in
/// place of Linux's data limit, for tests of the macOS cap. Debug builds only.
#[cfg(all(debug_assertions, target_os = "linux"))]
pub(super) fn arena_command(binary: impl AsRef<OsStr>, limits: &Limits) -> Command {
    let mut command = engine_command(binary);
    command.envs(arena(limits));
    command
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

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::code::sheet::engine::Engine;
    use crate::code::sheet::engine::testing::{PROMPTLY, SHORT, created, endless, slow};
    use crate::code::sheet::engine::tests::entry_command;

    const BINARY: &str = "caudra";
    const MISSING_INTERPRETER: &str = "#!/nonexistent/interpreter\n";

    /// A start that finds nothing at the engine's path asks for a restart. A file there that
    /// fails to start answers `NotFound` too, as execve(2) does for a missing script or ELF
    /// interpreter, and is a failure no restart mends.
    #[test_case(io::ErrorKind::NotFound, Some(false), true ; "a_binary_gone_from_its_path")]
    #[test_case(io::ErrorKind::NotFound, Some(true), false ; "a_binary_whose_interpreter_is_gone")]
    #[test_case(io::ErrorKind::NotFound, None, false ; "the_running_binary_out_of_reach")]
    #[test_case(io::ErrorKind::PermissionDenied, Some(false), false ; "a_binary_it_may_not_run")]
    fn an_engine_asks_for_a_restart_only_when_its_binary_is_gone(
        kind: io::ErrorKind,
        there: Option<bool>,
        restart: bool,
    ) {
        let directory = TempDir::new().unwrap();
        let binary = directory.path().join(BINARY);
        if there == Some(true) {
            fs::write(&binary, MISSING_INTERPRETER).unwrap();
        }
        let path = there.map(|_| binary.as_path());
        assert_eq!(
            unstarted(io::Error::from(kind), path) == SheetError::Restart,
            restart
        );
    }

    #[test]
    fn a_job_waits_for_a_free_engine_no_longer_than_it_may() {
        let slots = Slots::new();
        let taken: Vec<Slot> = (0..MAX_ENGINES)
            .map(|_| slots.take(Duration::ZERO).unwrap())
            .collect();
        assert_eq!(slots.take(Duration::ZERO).err(), Some(SheetError::Busy));
        drop(taken);
        slots.take(Duration::ZERO).unwrap();
    }

    /// A job stopped while it computes a workbook that would take its whole time limit ends at
    /// once and gives its place back, so the next job takes one without waiting.
    #[test]
    fn a_stopped_job_ends_at_once_and_frees_its_place() {
        let slots = Slots::new();
        let _others: Vec<Slot> = (1..MAX_ENGINES)
            .map(|_| slots.take(Duration::ZERO).unwrap())
            .collect();
        let endless = endless(&created());
        let started = Instant::now();
        assert_eq!(
            placed(
                &slots,
                entry_command(),
                Job::Open { numbers: false },
                &[&endless],
                &|| true
            )
            .err(),
            Some(SheetError::Cancelled)
        );
        assert!(started.elapsed() < PROMPTLY, "{:?}", started.elapsed());
        slots.take(Duration::ZERO).unwrap();
    }

    /// With every place this binary's engines wait for taken, an engine for tests still spends
    /// its whole time limit on its job, as the time-limit tests need.
    #[test]
    fn an_engine_for_tests_takes_no_place() {
        let _taken: Vec<Slot> = (0..MAX_ENGINES)
            .map(|_| SLOTS.take(Duration::ZERO).unwrap())
            .collect();
        assert_eq!(
            Engine::Entry(SHORT).open(&slow(&created()), false).err(),
            Some(SheetError::TimeLimit(SHORT.time.as_secs()))
        );
    }

    #[cfg(all(debug_assertions, any(target_os = "linux", target_os = "macos")))]
    mod arena_cap {
        use test_case::test_case;

        use super::*;
        use crate::code::sheet::engine::testing::SMALL;

        /// [`SMALL`]'s 256 MiB less the stack's 64.
        const SMALL_ARENA: &str = "192MiB";
        /// [`LIMITS`]' 1 GiB less the stack's 64 MiB.
        const LIMITS_ARENA: &str = "960MiB";
        const NO_ARENA: &str = "0MiB";

        #[test_case(SMALL, SMALL_ARENA ; "what_the_cap_leaves_past_the_stack")]
        #[test_case(Limits { memory: 2 * LIMITS.memory, ..LIMITS }, LIMITS_ARENA ; "never_past_the_limits")]
        #[test_case(Limits { memory: STACK_BYTES as u64 / 2, ..LIMITS }, NO_ARENA ; "none_for_a_cap_within_the_stack")]
        fn an_engine_starts_with_an_arena_of_what_its_cap_leaves_past_its_stack(
            limits: Limits,
            reserved: &str,
        ) {
            let [(only, on), (reserve, size)] = arena(&limits);
            assert_eq!((only, on.as_str()), ARENA_ONLY);
            assert_eq!((reserve, size.as_str()), (ARENA, reserved));
        }
    }

    #[cfg(unix)]
    mod unix {
        use test_case::test_case;

        use super::*;

        const LIMIT: u64 = 30;
        const LOWER: u64 = 10;
        const HIGHER: u64 = 60;
        /// Where a wait status holds an exit code.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        const EXIT_CODE_SHIFT: i32 = 8;

        #[test_case(None, None, Some(LIMIT), Some(LIMIT) ; "unlimited")]
        #[test_case(Some(LOWER), None, Some(LOWER), Some(LIMIT) ; "a_lower_soft_limit")]
        #[test_case(Some(LOWER), Some(LOWER), Some(LOWER), Some(LOWER) ; "lower_limits")]
        #[test_case(Some(LIMIT), Some(HIGHER), Some(LIMIT), Some(LIMIT) ; "a_higher_hard_limit")]
        #[test_case(Some(HIGHER), Some(HIGHER), Some(LIMIT), Some(LIMIT) ; "higher_limits")]
        fn a_limit_only_ever_comes_down(
            current: Option<u64>,
            maximum: Option<u64>,
            lowered_current: Option<u64>,
            lowered_maximum: Option<u64>,
        ) {
            assert_eq!(
                lowered(Rlimit { current, maximum }, LIMIT),
                Rlimit {
                    current: lowered_current,
                    maximum: lowered_maximum,
                }
            );
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        #[test_case(Signal::ABORT.as_raw(), ALLOCATION_FAILED, true ; "an_abort_on_a_failed_allocation")]
        #[test_case(Signal::ABORT.as_raw(), b"thread panicked", false ; "another_abort")]
        #[test_case(Signal::KILL.as_raw(), ALLOCATION_FAILED, false ; "killed")]
        #[test_case(Signal::SEGV.as_raw(), ALLOCATION_FAILED, false ; "a_segmentation_fault")]
        #[test_case(1 << EXIT_CODE_SHIFT, ALLOCATION_FAILED, false ; "an_exit")]
        fn only_an_abort_on_a_failed_allocation_is_past_the_memory_cap(
            status: i32,
            stderr: &[u8],
            expected: bool,
        ) {
            assert_eq!(
                out_of_memory(ExitStatus::from_raw(status), stderr),
                expected
            );
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        #[test_case(FrameError::Missing, Signal::ABORT.as_raw(), STACK_OVERFLOWED, true ; "an_abort_on_a_stack_overflow")]
        #[test_case(FrameError::Missing, Signal::ABORT.as_raw(), ALLOCATION_FAILED, false ; "an_abort_on_a_failed_allocation")]
        #[test_case(FrameError::Missing, 0, STACK_OVERFLOWED, false ; "a_success_that_printed_it")]
        #[test_case(FrameError::Missing, 1 << EXIT_CODE_SHIFT, STACK_OVERFLOWED, false ; "an_exit_that_printed_it")]
        #[test_case(FrameError::Missing, Signal::SEGV.as_raw(), STACK_OVERFLOWED, false ; "a_segmentation_fault_that_printed_it")]
        #[test_case(FrameError::Truncated, Signal::ABORT.as_raw(), STACK_OVERFLOWED, false ; "an_abort_after_part_of_a_frame")]
        fn only_an_engine_that_ended_on_a_stack_overflow_overflowed(
            error: FrameError,
            status: i32,
            stderr: &[u8],
            expected: bool,
        ) {
            assert_eq!(
                overflowed(&error, ExitStatus::from_raw(status), stderr),
                expected
            );
        }
    }

    #[cfg(windows)]
    mod windows {
        use std::os::windows::process::ExitStatusExt;

        use test_case::test_case;

        use super::*;

        /// The status a process that [`bounded_process`] ended at its deadline exits with.
        const KILLED: u32 = 1;

        #[test_case(FAST_FAILED, ALLOCATION_FAILED, true ; "an_abort_on_a_failed_allocation")]
        #[test_case(FAST_FAILED, b"thread panicked", false ; "another_abort")]
        #[test_case(KILLED, ALLOCATION_FAILED, false ; "killed")]
        #[test_case(STACK_OVERFLOW, ALLOCATION_FAILED, false ; "a_stack_overflow")]
        fn only_an_abort_on_a_failed_allocation_is_past_the_memory_cap(
            status: u32,
            stderr: &[u8],
            expected: bool,
        ) {
            assert_eq!(
                out_of_memory(ExitStatus::from_raw(status), stderr),
                expected
            );
        }
    }
}
