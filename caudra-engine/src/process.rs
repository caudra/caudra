//! An engine's process, `caudra <command>`: it reads one request on standard input, sets its own
//! limits, answers on standard output, and exits. The process that asks feeds the request, reads
//! the answer that ends standard output, keeps no more than the end of standard error for its
//! debug log, and kills the engine at its deadline.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitCode, ExitStatus};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use caudra_terminal_host::bounded_process::{self, Fed, ProcessError};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::process::Signal;
#[cfg(unix)]
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use serde::{Deserialize, Serialize};
use tracing::debug;

#[cfg(any(target_os = "macos", all(debug_assertions, target_os = "linux")))]
use super::MEBIBYTE;
use super::frame::{self, FrameError};
use super::{EngineError, EngineProcess, Limits, Response, Spec};

/// How long past its time limit an engine whose asking process is gone ends itself.
const ORPHAN_GRACE: Duration = Duration::from_secs(5);
/// The CPU seconds past the time limit after which the kernel kills an engine: a backstop for an
/// engine whose asking process is gone, since that process kills it at the time limit first.
#[cfg(unix)]
const CPU_GRACE_SECONDS: u64 = 2;
pub(super) const ORPHANED_EXIT: i32 = 124;
/// How often a job waiting for a place checks whether it was stopped.
pub(super) const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(50);
#[cfg(target_os = "linux")]
const OWN_EXECUTABLE: &str = "/proc/self/exe";
/// Whether an engine starts from the path of this binary, which an upgrade can remove, rather than
/// from the running binary itself, as on Linux.
pub(super) const STARTS_FROM_PATH: bool = cfg!(not(target_os = "linux"));
/// mimalloc commits an arena of 1 GiB when it reserves one, unless told not to, and the memory
/// cap counts committed memory, so the engine has it commit only what it uses.
const ENGINE_ENVIRONMENT: &[(&str, &str)] = &[("MIMALLOC_ARENA_EAGER_COMMIT", "0")];
/// Has mimalloc take memory only from the arenas it reserved, so an allocation past them fails.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) const ARENA_ONLY: (&str, &str) = ("MIMALLOC_DISALLOW_OS_ALLOC", "1");
/// Has mimalloc reserve an arena of the size given as it starts, before the engine reads a
/// request. It commits the arena whole, which on macOS takes no memory until it is used.
#[cfg(any(target_os = "macos", all(debug_assertions, target_os = "linux")))]
pub(crate) const ARENA: &str = "MIMALLOC_RESERVE_OS_MEMORY";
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
pub const CALL_INPUT: &str = "the call's input";
#[cfg(not(target_os = "linux"))]
const NOT_ABSOLUTE: &str = "the path of the running Caudra binary is not absolute";

/// The limits this process runs an engine's job within, once it read the request.
static CONFINED: OnceLock<Limits> = OnceLock::new();

#[derive(Serialize, Deserialize)]
struct RequestHead<J> {
    limits: Limits,
    job: J,
}

/// The places for an engine's processes that run at once, some of them kept for jobs that take
/// any place.
pub struct Slots {
    max: usize,
    reserved: usize,
    running: Mutex<Running>,
    ended: Condvar,
}

/// How many places are taken, and how many of them by jobs that leave the reserved ones free.
struct Running {
    all: usize,
    unreserved: usize,
}

/// A place among [`Slots`], given back when dropped.
pub struct Slot<'a> {
    slots: &'a Slots,
    unreserved: bool,
}

impl Slots {
    pub const fn new(max: usize) -> Self {
        Self::reserving(max, 0)
    }

    /// `max` places, `reserved` of them only for jobs that take any place with [`Self::take`].
    pub const fn reserving(max: usize, reserved: usize) -> Self {
        Self {
            max,
            reserved,
            running: Mutex::new(Running {
                all: 0,
                unreserved: 0,
            }),
            ended: Condvar::new(),
        }
    }

    /// Any place once one is free, refused as [`EngineError::Busy`] when none is within `wait`, or
    /// as [`EngineError::Cancelled`] once `stop` answers true.
    pub fn take(&self, wait: Duration, stop: &dyn Fn() -> bool) -> Result<Slot<'_>, EngineError> {
        self.claim(false, wait, stop)
    }

    /// A place that leaves the reserved ones free, once one is, refused as [`Self::take`] refuses.
    pub fn take_unreserved(
        &self,
        wait: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Result<Slot<'_>, EngineError> {
        self.claim(true, wait, stop)
    }

    fn claim(
        &self,
        unreserved: bool,
        wait: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Result<Slot<'_>, EngineError> {
        let deadline = Instant::now() + wait;
        let unreserved_max = self.max.saturating_sub(self.reserved);
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        while running.all >= self.max || (unreserved && running.unreserved >= unreserved_max) {
            if stop() {
                return Err(EngineError::Cancelled);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(EngineError::Busy);
            }
            running = self
                .ended
                .wait_timeout(running, left.min(STOP_CHECK_INTERVAL))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        running.all += 1;
        running.unreserved += usize::from(unreserved);
        Ok(Slot {
            slots: self,
            unreserved,
        })
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut running = self
            .slots
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        running.all -= 1;
        running.unreserved -= usize::from(self.unreserved);
        // Waiters of a pool that reserves places wait for different places, so one woken
        // alone could be one that still cannot take the place that freed up.
        match self.slots.reserved {
            0 => self.slots.ended.notify_one(),
            _ => self.slots.ended.notify_all(),
        }
    }
}

/// Runs `E`'s engine to its end when this process was started as one, with its exit code: first
/// thing in `main`, before the process starts a thread.
pub fn run_if_asked<E: EngineProcess>() -> Option<ExitCode> {
    env::args_os()
        .nth(1)
        .is_some_and(|command| command == E::SPEC.command)
        .then(started::<E>)
}

/// The engine's process as this binary starts it: it closes every descriptor it inherited past
/// its standard streams, which a parent that opened one without close-on-exec would leave open in
/// it, then answers as [`main`] does.
fn started<E: EngineProcess>() -> ExitCode {
    #[cfg(unix)]
    if let Err(error) = bounded_process::close_inherited_descriptors() {
        return write_answer::<E>(Err(failed(error).into()));
    }
    main::<E>()
}

/// The engine's process: answers the request on standard input. What the engine's library
/// prints goes out before the answer, which the asking process skips.
pub fn main<E: EngineProcess>() -> ExitCode {
    write_answer::<E>(respond::<E>())
}

fn write_answer<E: EngineProcess>(response: Response<E>) -> ExitCode {
    let (head, parts) = match response {
        Ok((answer, parts)) => (Ok(answer), parts),
        Err(error) => (Err(error), Vec::new()),
    };
    let head: Result<E::Answer, E::Error> = head;
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    let written = serde_json::to_vec(&head)
        .map_err(io::Error::other)
        .and_then(|head| frame::write(&mut io::stdout().lock(), &E::SPEC.frame, &head, &parts));
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn respond<E: EngineProcess>() -> Response<E> {
    let spec = &E::SPEC;
    let watched = confine(&spec.limits, None)?;
    let request = frame::read(&mut io::stdin().lock(), &spec.frame).map_err(refusal)?;
    let RequestHead::<E::Job> { limits, job } =
        serde_json::from_slice(&request.head).map_err(failed)?;
    let limits = held_to::<E>(&limits, &job);
    confine(&limits, Some(watched))?;
    CONFINED.get_or_init(|| limits);
    let parts = request.parts;
    thread::Builder::new()
        .name(spec.thread.to_owned())
        .stack_size(spec.stack_bytes)
        .spawn(move || E::answer(job, parts))
        .map_err(failed)?
        .join()
        .map_err(|_| EngineError::Failed(spec.panicked.to_owned()))?
}

/// The limits this process runs an engine's job within, for a job that tells an allocation it
/// could not make apart from other failures; none in any other process.
pub fn confined_to() -> Option<&'static Limits> {
    CONFINED.get()
}

/// Holds this process to `limits` from now on: its memory on Linux and Windows, its CPU time on
/// Unix, and its time everywhere, so an engine whose asking process is gone never outlives its
/// deadline by much. On macOS the arena the asking process named holds its memory from the
/// start. Never raises a limit, and ends the process at its deadline unless `watched`, the
/// deadline already set, comes first. Gives the deadline that holds. An engine stopped at its
/// memory cap aborts, and writes no core file where it ran.
fn confine(limits: &Limits, watched: Option<Instant>) -> Result<Instant, EngineError> {
    cap_resources(limits.memory, limits.time)?;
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

/// Holds this process to `memory` bytes on Linux and Windows, and to `cpu` of CPU time and a
/// little more on Unix, never raising a limit already set, and has it write no core file.
pub(super) fn cap_resources(memory: u64, cpu: Duration) -> Result<(), EngineError> {
    #[cfg(target_os = "linux")]
    if !arena_caps() {
        cap(Resource::Data, memory)?;
    }
    #[cfg(windows)]
    bounded_process::cap_memory(memory).map_err(|error| failed(format!("{UNCAPPED}: {error}")))?;
    #[cfg(unix)]
    {
        cap(
            Resource::Cpu,
            cpu.as_secs().saturating_add(CPU_GRACE_SECONDS),
        )?;
        cap(Resource::Core, 0)?;
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = memory;
    #[cfg(not(unix))]
    let _ = cpu;
    Ok(())
}

/// Lowers the limit on `resource` to `limit`, or keeps a lower one already set.
#[cfg(unix)]
fn cap(resource: Resource, limit: u64) -> Result<(), EngineError> {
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

/// What has mimalloc hold an engine of `spec` to `limits` as the engine starts, its stack aside,
/// never past the spec's own limits: one arena it reserves, and no memory from anywhere else. An
/// arena never shrinks, so the cap is named when the engine starts rather than once it reads a
/// request.
#[cfg(any(target_os = "macos", all(debug_assertions, target_os = "linux")))]
pub fn arena(spec: &Spec, limits: &Limits) -> [(&'static str, String); 2] {
    let bytes = limits
        .memory
        .min(spec.limits.memory)
        .saturating_sub(spec.stack_bytes as u64);
    let (only, on) = ARENA_ONLY;
    [
        (only, on.to_owned()),
        (ARENA, format!("{}MiB", bytes / MEBIBYTE)),
    ]
}

/// The head of a request to run `job` held to `limits`, refused past the frame's head bound.
pub fn request<E: EngineProcess>(limits: &Limits, job: E::Job) -> Result<Vec<u8>, E::Error> {
    let head = serde_json::to_vec(&RequestHead {
        limits: limits.clone(),
        job,
    })
    .map_err(failed)?;
    let limit = E::SPEC.frame.max_head_bytes;
    match head.len() > limit {
        true => Err(EngineError::TooLarge {
            what: CALL_INPUT,
            size: head.len() as u64,
            limit: limit as u64,
        }
        .into()),
        false => Ok(head),
    }
}

/// Runs `job` on `parts` in this binary's engine, held to its spec's limits, once one of its
/// places is free, and ends it once `stop` answers true.
pub fn run_own<E: EngineProcess>(
    job: E::Job,
    parts: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response<E> {
    placed::<E>(E::SPEC.slots, own_command::<E>()?, job, parts, stop)
}

/// Runs `job` as [`run_own`] does, in the child process `command` starts, once one of the places
/// among `slots` is free.
pub fn placed<E: EngineProcess>(
    slots: &Slots,
    command: Command,
    job: E::Job,
    parts: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response<E> {
    let _slot = slots.take(E::SPEC.limits.time, stop)?;
    held::<E>(command, job, parts, stop)
}

/// A place among `E`'s own engines, once one is free, refused as [`Slots::take`] refuses, for a
/// caller that holds it through [`run_own_in`] while it gathers the job's parts.
pub fn take_own<E: EngineProcess>(stop: &dyn Fn() -> bool) -> Result<Slot<'static>, EngineError> {
    E::SPEC.slots.take(E::SPEC.limits.time, stop)
}

/// Runs `job` on `parts` in this binary's engine, held to its spec's limits, in a place the
/// caller took with [`take_own`] and holds, and ends it once `stop` answers true.
pub fn run_own_in<E: EngineProcess>(
    job: E::Job,
    parts: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response<E> {
    held::<E>(own_command::<E>()?, job, parts, stop)
}

/// Runs `job` in the child process `command` starts, in a place the caller holds.
fn held<E: EngineProcess>(
    command: Command,
    job: E::Job,
    parts: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response<E> {
    held_with::<E>(command, &E::SPEC.limits, job, parts, stop)
}

/// Runs `job` in the child process `command` starts, held to `limits` but never past what its
/// engine allows the job, in a place the caller holds, and ends it once `stop` answers true.
pub fn held_with<E: EngineProcess>(
    command: Command,
    limits: &Limits,
    job: E::Job,
    parts: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response<E> {
    if stop() {
        return Err(EngineError::Cancelled.into());
    }
    let limits = held_to::<E>(limits, &job);
    let head = request::<E>(&limits, job)?;
    exchange::<E>(command, &limits, &head, parts, stop)
}

/// `limits`, lowered to what `E` lets `job` take, so neither process holds a job to more than its
/// engine allows it whatever a request asks.
fn held_to<E: EngineProcess>(limits: &Limits, job: &E::Job) -> Limits {
    within(limits, &within(&E::limits(job), &E::SPEC.limits))
}

/// `limits`, each lowered to `ceiling`'s where it is past it.
fn within(limits: &Limits, ceiling: &Limits) -> Limits {
    Limits {
        time: limits.time.min(ceiling.time),
        memory: limits.memory.min(ceiling.memory),
    }
}

/// Runs `job` on `parts` in a child process that `command` starts, held to `limits`, for tests.
/// It takes none of the places [`run_own`] waits for, so tests that run at once in one binary
/// never spend a time limit waiting for one another. Debug builds only.
#[cfg(debug_assertions)]
pub fn run<E: EngineProcess>(
    command: Command,
    limits: &Limits,
    job: E::Job,
    parts: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response<E> {
    let head = request::<E>(limits, job)?;
    exchange::<E>(command, limits, &head, parts, stop)
}

/// Feeds the request `head` and `parts` to a child process that `command` starts, held to
/// `limits`, and reads its answer, unless `stop` answers true first, which ends the child.
fn exchange<E: EngineProcess>(
    mut command: Command,
    limits: &Limits,
    head: &[u8],
    parts: &[&[u8]],
    stop: &dyn Fn() -> bool,
) -> Response<E> {
    let spec = &E::SPEC;
    #[cfg(target_os = "macos")]
    command.envs(arena(spec, limits));
    let fed = bounded_process::run_fed(
        &mut command,
        limits.time,
        stop,
        |stdin| {
            if let Err(error) = frame::write(stdin, &spec.frame, head, parts) {
                debug!(engine = spec.name, %error, "the engine took no request");
            }
        },
        |stdout| frame::read(stdout, &spec.frame),
    );
    match fed {
        Ok(Fed {
            status,
            stdout,
            stderr_tail,
        }) => {
            if !stderr_tail.is_empty() {
                debug!(
                    engine = spec.name,
                    %status,
                    stderr = %String::from_utf8_lossy(&stderr_tail),
                    "the engine wrote to standard error"
                );
            }
            match stdout {
                Ok(frame) => {
                    let answer: Result<E::Answer, E::Error> =
                        serde_json::from_slice(&frame.head).map_err(failed)?;
                    Ok((answer?, frame.parts))
                }
                Err(error) => Err(stopped(error, status, &stderr_tail, limits).into()),
            }
        }
        Err(ProcessError::Timeout(_)) => Err(EngineError::TimeLimit(limits.time.as_secs()).into()),
        Err(ProcessError::Cancelled) => Err(EngineError::Cancelled.into()),
        Err(ProcessError::Spawn(error)) => Err(unstarted(
            error,
            STARTS_FROM_PATH.then(|| Path::new(command.get_program())),
        )
        .into()),
        Err(error) => Err(failed(error).into()),
    }
}

/// Why an engine did not start. `path` is the binary it starts from where an upgrade can remove
/// it, and only when no file is there does a restart mend it. A file there that still does not
/// start, such as a script whose interpreter is missing, answers as a failure.
pub(super) fn unstarted(error: io::Error, path: Option<&Path>) -> EngineError {
    match error.kind() == io::ErrorKind::NotFound && path.is_some_and(|path| !path.exists()) {
        true => EngineError::Restart,
        false => failed(ProcessError::Spawn(error)),
    }
}

/// Why an engine stopped without a readable answer.
pub(super) fn stopped(
    error: FrameError,
    status: ExitStatus,
    stderr: &[u8],
    limits: &Limits,
) -> EngineError {
    if out_of_memory(status, stderr) {
        return EngineError::MemoryLimit(limits.memory / super::MEBIBYTE);
    }
    if overflowed(&error, status, stderr) {
        return EngineError::StackOverflow;
    }
    match error {
        FrameError::Stamp(_) => EngineError::Restart,
        error => EngineError::Failed(format!("{error}, and it exited with {status}")),
    }
}

/// Whether an engine aborted on an allocation that failed, as one past the memory cap does.
fn out_of_memory(status: ExitStatus, stderr: &[u8]) -> bool {
    aborted(status)
        && stderr
            .windows(ALLOCATION_FAILED.len())
            .any(|window| window == ALLOCATION_FAILED)
}

/// Whether an engine ended on running out of stack, as a job its library recurses on too deep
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

pub(super) fn refusal(error: FrameError) -> EngineError {
    match error {
        FrameError::Stamp(_) => EngineError::Restart,
        error => failed(error),
    }
}

pub(super) fn failed(error: impl ToString) -> EngineError {
    EngineError::Failed(error.to_string())
}

/// The command that starts this binary's engine of `E`. On Linux it names the running binary
/// itself, which still works once the file on disk was replaced or deleted.
pub fn own_command<E: EngineProcess>() -> Result<Command, EngineError> {
    own_spec_command(&E::SPEC)
}

/// The command that starts this binary's engine that `spec` names, as [`own_command`] does.
pub(super) fn own_spec_command(spec: &Spec) -> Result<Command, EngineError> {
    Ok(spec_command(spec, executable()?))
}

/// The command that starts the engine of `E` in the `caudra` binary at `binary`, with the
/// variables of this process's environment that `E`'s spec keeps.
pub fn engine_command<E: EngineProcess>(binary: impl AsRef<OsStr>) -> Command {
    spec_command(&E::SPEC, binary)
}

/// The command that starts the engine `spec` names in the `caudra` binary at `binary`, with the
/// variables of this process's environment that the spec keeps.
pub(super) fn spec_command(spec: &Spec, binary: impl AsRef<OsStr>) -> Command {
    let mut command = command(binary);
    command.arg(spec.command).envs(kept_environment(spec));
    command
}

/// [`engine_command`] for an engine that mimalloc's arena holds to `limits`, as on macOS, in
/// place of Linux's data limit, for tests of the macOS cap. Debug builds only.
#[cfg(all(debug_assertions, target_os = "linux"))]
pub fn arena_command<E: EngineProcess>(binary: impl AsRef<OsStr>, limits: &Limits) -> Command {
    let mut command = engine_command::<E>(binary);
    command.envs(arena(&E::SPEC, limits));
    command
}

/// A command that starts `program` with no environment but what an engine needs.
pub fn command(program: impl AsRef<OsStr>) -> Command {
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

/// The variables of this process's environment that `spec` has its engine keep, those set.
fn kept_environment(spec: &Spec) -> impl Iterator<Item = (&'static str, OsString)> + use<> {
    spec.environment
        .iter()
        .filter_map(|name| Some((*name, env::var_os(name)?)))
}

#[cfg(target_os = "linux")]
fn executable() -> Result<PathBuf, EngineError> {
    Ok(PathBuf::from(OWN_EXECUTABLE))
}

#[cfg(not(target_os = "linux"))]
fn executable() -> Result<PathBuf, EngineError> {
    let path = env::current_exe().map_err(failed)?;
    match path.is_absolute() {
        true => Ok(path),
        false => Err(EngineError::Failed(NOT_ABSOLUTE.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::frame::{Layout, MAGIC_START};
    use crate::{MEBIBYTE, Spec};

    const BINARY: &str = "caudra";
    const MISSING_INTERPRETER: &str = "#!/nonexistent/interpreter\n";
    const MAX_ENGINES: usize = 2;
    const RESERVED: usize = 1;
    const CEILING: Limits = Limits {
        time: Duration::from_secs(30),
        memory: 1024 * MEBIBYTE,
    };
    const SHORTER: Duration = Duration::from_secs(1);
    const LONGER: Duration = Duration::from_secs(60);
    const SMALLER: u64 = 128 * MEBIBYTE;
    const LARGER: u64 = 2048 * MEBIBYTE;
    const STOP_AFTER: Duration = Duration::from_millis(100);
    const LONG_WAIT: Duration = Duration::from_secs(600);
    /// How long a job stopped while it waits may take to end: far less than [`LONG_WAIT`], even
    /// on a busy machine.
    const PROMPTLY: Duration = Duration::from_secs(10);
    const LIGHT: Limits = Limits {
        time: SHORTER,
        memory: SMALLER,
    };
    static TIERED_SLOTS: Slots = Slots::new(MAX_ENGINES);

    /// An engine whose light jobs may take less than its spec allows.
    struct Tiered;

    #[derive(Serialize, Deserialize)]
    struct Refused;

    impl From<EngineError> for Refused {
        fn from(_: EngineError) -> Self {
            Self
        }
    }

    impl EngineProcess for Tiered {
        /// Whether the job is light.
        type Job = bool;
        type Answer = ();
        type Error = Refused;

        const SPEC: Spec = Spec {
            command: "__tiered-engine",
            name: "the tiered engine",
            thread: "tiered-engine",
            limits: CEILING,
            stack_bytes: 0,
            environment: &[],
            slots: &TIERED_SLOTS,
            frame: Layout {
                magic: [MAGIC_START, b'T', b'I', b'R'],
                max_head_bytes: 0,
                max_frame_bytes: 0,
                max_parts: 0,
            },
            panicked: "the tiered engine panicked",
        };

        fn limits(light: &bool) -> Limits {
            match light {
                true => LIGHT,
                false => CEILING,
            }
        }

        fn answer(_: bool, _: Vec<Vec<u8>>) -> Response<Self> {
            Ok(((), Vec::new()))
        }
    }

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
            unstarted(io::Error::from(kind), path) == EngineError::Restart,
            restart
        );
    }

    fn never() -> bool {
        false
    }

    #[test]
    fn a_job_waits_for_a_free_engine_no_longer_than_it_may() {
        let slots = Slots::new(MAX_ENGINES);
        let taken: Vec<Slot> = (0..MAX_ENGINES)
            .map(|_| slots.take(Duration::ZERO, &never).unwrap())
            .collect();
        assert_eq!(
            slots.take(Duration::ZERO, &never).err(),
            Some(EngineError::Busy)
        );
        drop(taken);
        slots.take(Duration::ZERO, &never).unwrap();
    }

    /// Jobs that leave the reserved place free never take it, and one that takes any place finds
    /// it while they hold every other.
    #[test]
    fn a_reserved_place_stays_free_for_a_job_that_takes_any() {
        let slots = Slots::reserving(MAX_ENGINES, RESERVED);
        let unreserved: Vec<Slot> = (0..MAX_ENGINES - RESERVED)
            .map(|_| slots.take_unreserved(Duration::ZERO, &never).unwrap())
            .collect();
        assert_eq!(
            slots.take_unreserved(Duration::ZERO, &never).err(),
            Some(EngineError::Busy)
        );
        let any = slots.take(Duration::ZERO, &never).unwrap();
        assert_eq!(
            slots.take(Duration::ZERO, &never).err(),
            Some(EngineError::Busy)
        );
        drop(any);
        assert_eq!(
            slots.take_unreserved(Duration::ZERO, &never).err(),
            Some(EngineError::Busy)
        );
        drop(unreserved);
        slots.take_unreserved(Duration::ZERO, &never).unwrap();
    }

    #[test_case(SHORTER, SMALLER, SHORTER, SMALLER ; "within_its_spec")]
    #[test_case(LONGER, LARGER, CEILING.time, CEILING.memory ; "past_its_spec")]
    #[test_case(LONGER, SMALLER, CEILING.time, SMALLER ; "partly_past_its_spec")]
    fn a_job_is_held_to_no_more_than_its_spec_allows(
        time: Duration,
        memory: u64,
        held_time: Duration,
        held_memory: u64,
    ) {
        let held = within(&Limits { time, memory }, &CEILING);
        assert_eq!((held.time, held.memory), (held_time, held_memory));
    }

    #[test_case(true, LIGHT.time, LIGHT.memory ; "to_the_jobs_own_limits")]
    #[test_case(false, CEILING.time, CEILING.memory ; "to_its_specs_limits")]
    fn a_request_asking_for_more_is_held_to_what_its_engine_allows_the_job(
        light: bool,
        time: Duration,
        memory: u64,
    ) {
        let asked = Limits {
            time: LONGER,
            memory: LARGER,
        };
        let held = held_to::<Tiered>(&asked, &light);
        assert_eq!((held.time, held.memory), (time, memory));
    }

    /// A job stopped while every place is taken stops waiting at once, long before the time it
    /// may wait.
    #[test]
    fn a_job_stopped_while_it_waits_for_a_place_ends_promptly() {
        let slots = Slots::new(MAX_ENGINES);
        let _taken: Vec<Slot> = (0..MAX_ENGINES)
            .map(|_| slots.take(Duration::ZERO, &never).unwrap())
            .collect();
        let started = Instant::now();
        let stopped = || started.elapsed() >= STOP_AFTER;
        assert_eq!(
            slots.take(LONG_WAIT, &stopped).err(),
            Some(EngineError::Cancelled)
        );
        assert!(started.elapsed() < PROMPTLY, "{:?}", started.elapsed());
    }

    #[cfg(all(debug_assertions, any(target_os = "linux", target_os = "macos")))]
    mod arena_cap {
        use test_case::test_case;

        use super::*;
        use crate::frame::{Layout, MAGIC_START};

        const STACK_BYTES: usize = 64 * 1024 * 1024;
        static SLOTS: Slots = Slots::new(MAX_ENGINES);
        const SPEC: Spec = Spec {
            command: "__test-engine",
            name: "the test engine",
            thread: "test-engine",
            limits: Limits {
                time: Duration::from_secs(30),
                memory: 1024 * MEBIBYTE,
            },
            stack_bytes: STACK_BYTES,
            environment: &[],
            slots: &SLOTS,
            frame: Layout {
                magic: [MAGIC_START, b'T', b'S', b'T'],
                max_head_bytes: 1024,
                max_frame_bytes: 1024,
                max_parts: 0,
            },
            panicked: "the test engine panicked",
        };
        /// 256 MiB less the stack's 64.
        const SMALL_ARENA: &str = "192MiB";
        /// The spec's 1 GiB less the stack's 64 MiB.
        const LIMITS_ARENA: &str = "960MiB";
        const NO_ARENA: &str = "0MiB";

        #[test_case(256 * MEBIBYTE, SMALL_ARENA ; "what_the_cap_leaves_past_the_stack")]
        #[test_case(2 * SPEC.limits.memory, LIMITS_ARENA ; "never_past_the_limits")]
        #[test_case(STACK_BYTES as u64 / 2, NO_ARENA ; "none_for_a_cap_within_the_stack")]
        fn an_engine_starts_with_an_arena_of_what_its_cap_leaves_past_its_stack(
            memory: u64,
            reserved: &str,
        ) {
            let limits = Limits {
                memory,
                ..SPEC.limits
            };
            let [(only, on), (reserve, size)] = arena(&SPEC, &limits);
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
