//! Session engines: a child process of this binary that loads a document once and then answers
//! one request about it at a time, each within a deadline of its own, until the process that
//! asks retires it.
//!
//! A [`SessionEngine`] loads its [`SessionEngine::State`] from a load request and answers each
//! request against it. [`Session`] runs it: it starts the engine's process, sends the load the
//! caller gives, and sends each request after it over the same pipes, framed as [`frame`] frames
//! them. Whatever ends a request without a sound answer (a panic, the memory cap, the deadline, a
//! cancellation, a reply it cannot read) ends that process too, and the next request starts a new
//! one from a fresh load. A request is never sent twice.
//!
//! The process that asks kills the engine at a request's deadline and answers at once. A thread
//! of its own reaps the engine, holding the engine's place among its spec's slots until it
//! has. The engine reports the CPU time it has spent with each answer, and once that passes the
//! session's lifetime budget, the next request starts a new process. The kernel ends an engine
//! that runs past that budget by much.
//!
//! An engine ends itself once the process that asked is gone: when its standard input ends,
//! everywhere; at once on Linux, where the kernel kills it as the thread that started it ends; on
//! macOS, where it checks its parent every second; and on Windows, where the
//! job it runs in kills it once the process that asked no longer holds that job.

#[cfg(debug_assertions)]
pub mod testing;

use std::env;
#[cfg(unix)]
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};
use std::marker::PhantomData;
#[cfg(unix)]
use std::os::fd::AsFd;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::process::{
    self as std_process, ChildStdin, ChildStdout, Command, ExitCode, ExitStatus, Stdio,
};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use caudra_terminal_host::bounded_process;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::process::{Pid, getppid};
#[cfg(target_os = "linux")]
use rustix::process::{Signal, set_parent_process_death_signal};
#[cfg(unix)]
use rustix::stdio::dup2_stdout;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::time::{ClockId, clock_gettime};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use super::frame::{self, Frame, FrameError, Layout};
use super::process::{
    self, ORPHANED_EXIT, STARTS_FROM_PATH, STOP_CHECK_INTERVAL, Slot, failed, refusal,
};
use super::{EngineError, Limits, Spec};

/// The variable that tells an engine the process ID of the process that asked.
const PARENT_VARIABLE: &str = "CAUDRA_ENGINE_PARENT";
/// How often a macOS engine checks that the process that asked is still its parent.
#[cfg(target_os = "macos")]
const PARENT_CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// How long a process whose output ended may take to exit before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(2);
const SUPERVISOR_THREAD: &str = "engine-supervisor";
const WRITER_THREAD: &str = "engine-writer";
const READER_THREAD: &str = "engine-reader";
const STDERR_THREAD: &str = "engine-stderr";
#[cfg(target_os = "macos")]
const PARENT_THREAD: &str = "engine-parent";
const REQUEST: &str = "the request";
const NOT_LOADED: &str = "the engine was asked before it loaded";
const UNREADABLE_REQUEST: &str = "the engine could not read its request";
const UNANSWERED: &str = "the engine stopped before it answered";
const MISMATCHED: &str = "the engine answered another request than the one asked";
const UNPIPED: &str = "the engine's process started without its pipes";

/// An engine that keeps what it loaded across requests.
pub trait SessionEngine: 'static {
    /// What the engine loads its state from, beside the parts that come with it.
    type Load: Serialize + DeserializeOwned + Send + 'static;
    type Request: Serialize + DeserializeOwned + Send + 'static;
    type Answer: Serialize + DeserializeOwned + Send + 'static;
    /// Why a load or a request was refused, as it crosses from the engine's process.
    type Error: Serialize + DeserializeOwned + From<EngineError> + Send + 'static;
    type State: Send + 'static;

    /// What the engine is. Its limits bound every session's: `time` each request's deadline, and
    /// `memory` the cap.
    const SPEC: Spec;

    /// The state `load` and its `parts` give: what the engine's process does first.
    fn load(load: Self::Load, parts: Vec<Vec<u8>>) -> Result<Self::State, Self::Error>;

    /// Answers `request` on `parts` against `state`, within `time`, which the engine's process is
    /// killed past.
    fn handle(
        state: &mut Self::State,
        request: Self::Request,
        parts: Vec<Vec<u8>>,
        time: Duration,
    ) -> Answered<Self>;
}

/// An answer and the parts it gives, or why the request was refused.
pub type Answered<E> =
    Result<(<E as SessionEngine>::Answer, Vec<Vec<u8>>), <E as SessionEngine>::Error>;

/// What a session loads a new process from: the load and its parts.
pub type Loading<E> = (<E as SessionEngine>::Load, Vec<Vec<u8>>);

/// What one session's processes may take, within its engine's spec.
#[derive(Clone, Debug)]
pub struct SessionLimits {
    /// How long a load may take.
    pub load: Duration,
    /// Bytes of memory the engine's process may commit, its stack included.
    pub memory: u64,
    /// The CPU time a process may spend, its load included, before the next request starts
    /// another.
    pub lifetime_cpu: Duration,
}

/// Where a session's engine runs.
#[derive(Clone, Debug)]
pub enum Launch {
    /// A process of this binary, or this process when [`super::in_process`] says so.
    Own,
    /// This process, with no deadline, for tests. Debug builds only.
    #[cfg(debug_assertions)]
    InProcess,
    /// A process of the `caudra` binary at the path given, for tests. Debug builds only.
    #[cfg(debug_assertions)]
    Binary(PathBuf),
    /// A process the command given starts, for tests of engines that misbehave. Debug builds
    /// only.
    #[cfg(debug_assertions)]
    Program(fn() -> Command),
}

#[derive(Serialize, Deserialize)]
struct Envelope<B> {
    id: u64,
    time: Duration,
    body: B,
}

#[derive(Serialize, Deserialize)]
enum Body<L, R> {
    /// Loads the state, after holding the process to `memory` and to `cpu` of CPU time.
    Load {
        memory: u64,
        cpu: Duration,
        load: L,
    },
    Request(R),
}

#[derive(Serialize, Deserialize)]
struct Reply<T, E> {
    id: u64,
    /// The CPU time the engine's process has spent, where the system tells.
    cpu: Option<Duration>,
    outcome: Result<T, E>,
    /// Whether the engine's process ends after this reply.
    ended: bool,
}

/// Runs `E`'s session engine to its end when this process was started as one, with its exit
/// code: first thing in `main`, before the process starts a thread.
pub fn run_if_asked<E: SessionEngine>() -> Option<ExitCode> {
    env::args_os()
        .nth(1)
        .is_some_and(|command| command == E::SPEC.command)
        .then(started::<E>)
}

/// The engine's process as this binary starts it: it closes every descriptor it inherited past
/// its standard streams, as a one-shot engine does, then serves as [`main`] does.
fn started<E: SessionEngine>() -> ExitCode {
    #[cfg(unix)]
    if let Err(error) = bounded_process::close_inherited_descriptors() {
        let refused = Err::<(), E::Error>(failed(error).into());
        let _ = reply(&mut io::stdout().lock(), &E::SPEC, 0, refused, true, &[]);
        return ExitCode::FAILURE;
    }
    main::<E>()
}

/// The engine's process: answers requests on standard input until it ends.
pub fn main<E: SessionEngine>() -> ExitCode {
    let spec = &E::SPEC;
    if !matches!(watch_parent(), Ok(true)) {
        return ExitCode::from(ORPHANED_EXIT as u8);
    }
    let Ok(output) = frame_output() else {
        return ExitCode::FAILURE;
    };
    thread::Builder::new()
        .name(spec.thread.to_owned())
        .stack_size(spec.stack_bytes)
        .spawn(move || serve::<E>(output))
        .ok()
        .and_then(|worker| worker.join().ok())
        .unwrap_or(ExitCode::FAILURE)
}

fn serve<E: SessionEngine>(output: impl Write) -> ExitCode {
    let spec = &E::SPEC;
    let mut output = BufWriter::new(output);
    let mut input = io::stdin().lock();
    let mut state = None;
    let mut next_id = 0;
    loop {
        let frame = match frame::read_next(&mut input, &spec.frame) {
            Ok(Some(frame)) => frame,
            Ok(None) => return ExitCode::SUCCESS,
            Err(error) => {
                let refused = Err::<(), E::Error>(refusal(error).into());
                let _ = reply(&mut output, spec, next_id, refused, true, &[]);
                return ExitCode::FAILURE;
            }
        };
        let Ok(Envelope { id, time, body }) = serde_json::from_slice(&frame.head) else {
            let refused = Err::<(), E::Error>(failed(UNREADABLE_REQUEST).into());
            let _ = reply(&mut output, spec, next_id, refused, true, &[]);
            return ExitCode::FAILURE;
        };
        next_id = id.wrapping_add(1);
        let parts = frame.parts;
        let (written, ended) = match body {
            Body::Load { memory, cpu, load } => {
                state = None;
                let (loaded, ended) = caught(spec, || {
                    process::cap_resources(memory.min(spec.limits.memory), cpu)?;
                    E::load(load, parts)
                });
                let outcome = loaded.map(|loaded| state = Some(loaded));
                (reply(&mut output, spec, id, outcome, ended, &[]), ended)
            }
            Body::Request(request) => {
                let (answered, ended) = match state.as_mut() {
                    Some(state) => caught(spec, || E::handle(state, request, parts, time)),
                    None => (Err(failed(NOT_LOADED).into()), false),
                };
                let (outcome, parts) = match answered {
                    Ok((answer, parts)) => (Ok(answer), parts),
                    Err(error) => (Err(error), Vec::new()),
                };
                (reply(&mut output, spec, id, outcome, ended, &parts), ended)
            }
        };
        if written.is_err() || ended {
            return ExitCode::FAILURE;
        }
    }
}

/// What `run` gives, or the spec's failure once it panicked, and whether it did.
fn caught<T, Er: From<EngineError>>(
    spec: &Spec,
    run: impl FnOnce() -> Result<T, Er>,
) -> (Result<T, Er>, bool) {
    match panic::catch_unwind(AssertUnwindSafe(run)) {
        Ok(outcome) => (outcome, false),
        Err(_) => (Err(failed(spec.panicked).into()), true),
    }
}

fn reply<T: Serialize, Er: Serialize>(
    output: &mut impl Write,
    spec: &Spec,
    id: u64,
    outcome: Result<T, Er>,
    ended: bool,
    parts: &[Vec<u8>],
) -> io::Result<()> {
    let head = serde_json::to_vec(&Reply {
        id,
        cpu: cpu_spent(),
        outcome,
        ended,
    })
    .map_err(io::Error::other)?;
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    frame::write(output, &spec.frame, &head, &parts)
}

/// Where the engine writes its frames: standard output as it started. On Unix, standard output
/// then joins standard error, so what the engine's library prints never comes between frames.
#[cfg(unix)]
fn frame_output() -> io::Result<File> {
    let output = io::stdout().as_fd().try_clone_to_owned()?;
    dup2_stdout(io::stderr())?;
    Ok(File::from(output))
}

#[cfg(not(unix))]
fn frame_output() -> io::Result<io::Stdout> {
    Ok(io::stdout())
}

/// The CPU time this process has spent.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cpu_spent() -> Option<Duration> {
    let spent = clock_gettime(ClockId::ProcessCPUTime);
    Some(Duration::new(
        u64::try_from(spent.tv_sec).ok()?,
        u32::try_from(spent.tv_nsec).ok()?,
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn cpu_spent() -> Option<Duration> {
    None
}

/// Has the kernel kill this process once the thread that started it ends, and tells whether
/// the process that asked is still its parent, as it may have ended already.
#[cfg(target_os = "linux")]
fn watch_parent() -> io::Result<bool> {
    set_parent_process_death_signal(Some(Signal::KILL))?;
    Ok(parent_expected())
}

/// Ends this process once the process that asked is no longer its parent, checked every
/// [`PARENT_CHECK_INTERVAL`], and tells whether it still is.
#[cfg(target_os = "macos")]
fn watch_parent() -> io::Result<bool> {
    if !parent_expected() {
        return Ok(false);
    }
    thread::Builder::new()
        .name(PARENT_THREAD.to_owned())
        .spawn(|| {
            while parent_expected() {
                thread::sleep(PARENT_CHECK_INTERVAL);
            }
            std_process::exit(ORPHANED_EXIT);
        })?;
    Ok(true)
}

/// Windows ends this process through the job the process that asked holds it in.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn watch_parent() -> io::Result<bool> {
    Ok(true)
}

/// Whether this process's parent is the process that asked, when that process said which.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn parent_expected() -> bool {
    let Some(expected) = env::var_os(PARENT_VARIABLE) else {
        return true;
    };
    let parent = getppid().map(Pid::as_raw_pid);
    expected
        .to_str()
        .and_then(|pid| pid.parse().ok())
        .is_some_and(|expected| Some(expected) == parent)
}

/// A session: at most one process of `E` at a time, loaded, and the requests sent to it.
pub struct Session<E: SessionEngine> {
    launch: Launch,
    limits: SessionLimits,
    running: Option<Running<E>>,
    /// How many processes the session has started, which names each in the debug log.
    generation: u64,
}

/// A loaded engine. A release build has no in-process engine, so the marker keeps `E` named.
enum Running<E: SessionEngine> {
    #[cfg(debug_assertions)]
    Here(E::State),
    Process(Process, PhantomData<fn() -> E>),
}

/// The parent's ends of a running engine's process.
struct Process {
    pid: u32,
    /// The memory cap it was given.
    memory: u64,
    next_id: u64,
    /// The CPU time it reported last.
    cpu: Option<Duration>,
    /// Frames for its writer thread to send.
    requests: Sender<(Vec<u8>, Vec<Vec<u8>>)>,
    /// What its reader thread read, ending with why it stopped.
    replies: Receiver<Result<Frame, FrameError>>,
    /// Its supervisor, which kills and reaps it once this ends.
    supervisor: Sender<Collect>,
}

/// Asks a supervisor for how its process ended, which it waits `within` for before it kills it.
struct Collect {
    within: Duration,
    answer: Sender<Ended>,
}

struct Ended {
    status: io::Result<ExitStatus>,
    stderr: Vec<u8>,
}

struct Pipes {
    stdin: ChildStdin,
    stdout: ChildStdout,
    pid: u32,
}

/// What a process made of a request: its outcome and the parts it gave, and whether the process
/// ends after.
struct Exchanged<T, Er> {
    outcome: Result<T, Er>,
    parts: Vec<Vec<u8>>,
    ended: bool,
}

impl<E: SessionEngine> Session<E> {
    pub fn new(launch: Launch, limits: SessionLimits) -> Self {
        Self {
            launch,
            limits,
            running: None,
            generation: 0,
        }
    }

    /// Whether a loaded engine stands ready for the next request.
    pub fn loaded(&self) -> bool {
        self.running.is_some()
    }

    /// Ends the engine's process, if one runs, without waiting for it.
    pub fn retire(&mut self) {
        self.running = None;
    }

    /// Starts and loads an engine from what `load` gives, unless a loaded one stands ready with
    /// CPU time left, once a place among the spec's slots is free, unless `stop` answers true
    /// first.
    pub fn ready(
        &mut self,
        load: impl FnOnce() -> Result<Loading<E>, E::Error>,
        stop: &dyn Fn() -> bool,
    ) -> Result<(), E::Error> {
        if self.spent() {
            info!(
                engine = E::SPEC.name,
                generation = self.generation,
                lifetime_cpu = ?self.limits.lifetime_cpu,
                "the engine spent its CPU time, so a new one starts"
            );
            self.retire();
        }
        if self.running.is_some() {
            return Ok(());
        }
        let (load, parts) = load()?;
        self.generation += 1;
        self.running = Some(self.start(load, parts, stop)?);
        Ok(())
    }

    /// Answers `request` on `parts` within `time`, no longer than the spec's limit, loading an
    /// engine first from what `load` gives when none stands ready. A request that ends the
    /// engine's process is not sent again.
    pub fn call(
        &mut self,
        load: impl FnOnce() -> Result<Loading<E>, E::Error>,
        request: E::Request,
        parts: Vec<Vec<u8>>,
        time: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Answered<E> {
        self.ready(load, stop)?;
        let time = time.min(E::SPEC.limits.time);
        let (answered, lost) = match self.running.as_mut() {
            None => (Err(failed(NOT_LOADED).into()), false),
            #[cfg(debug_assertions)]
            Some(Running::Here(state)) => {
                caught(&E::SPEC, || E::handle(state, request, parts, time))
            }
            Some(Running::Process(process, _)) => {
                match process.exchange::<E, E::Answer>(Body::Request(request), parts, time, stop) {
                    Ok(exchanged) => (
                        exchanged.outcome.map(|answer| (answer, exchanged.parts)),
                        exchanged.ended,
                    ),
                    Err(error) => (Err(error.into()), true),
                }
            }
        };
        if lost {
            self.retire();
        }
        answered
    }

    /// Whether the running process spent its lifetime CPU time.
    fn spent(&self) -> bool {
        matches!(
            &self.running,
            Some(Running::Process(Process { cpu: Some(cpu), .. }, _)) if *cpu >= self.limits.lifetime_cpu
        )
    }

    fn start(
        &self,
        load: E::Load,
        parts: Vec<Vec<u8>>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Running<E>, E::Error> {
        let spec = &E::SPEC;
        let Some(mut command) = self.command()? else {
            #[cfg(debug_assertions)]
            return match caught(spec, || E::load(load, parts)) {
                (Ok(state), _) => Ok(Running::Here(state)),
                (Err(error), _) => Err(error),
            };
            #[cfg(not(debug_assertions))]
            return Err(failed(NOT_LOADED).into());
        };
        let memory = self.limits.memory.min(spec.limits.memory);
        command.env(PARENT_VARIABLE, std_process::id().to_string());
        #[cfg(target_os = "macos")]
        command.envs(process::arena(
            spec,
            &Limits {
                time: spec.limits.time,
                memory,
            },
        ));
        let slot = spec.slots.take(spec.limits.time, stop)?;
        let mut process = Process::spawn(spec, command, memory, slot)?;
        debug!(
            engine = spec.name,
            generation = self.generation,
            pid = process.pid,
            memory,
            "the engine started"
        );
        let cpu = self
            .limits
            .lifetime_cpu
            .saturating_add(self.limits.load)
            .saturating_add(spec.limits.time);
        let body = Body::Load { memory, cpu, load };
        match process.exchange::<E, ()>(body, parts, self.limits.load, stop) {
            Ok(Exchanged {
                outcome: Err(error),
                ..
            }) => Err(error),
            Ok(Exchanged { ended: true, .. }) => Err(failed(UNANSWERED).into()),
            Ok(_) => Ok(Running::Process(process, PhantomData)),
            Err(error) => Err(error.into()),
        }
    }

    /// The command that starts the engine's process, or none when it runs in this one.
    fn command(&self) -> Result<Option<Command>, EngineError> {
        Ok(match &self.launch {
            Launch::Own if super::in_process() => None,
            Launch::Own => Some(process::own_spec_command(&E::SPEC)?),
            #[cfg(debug_assertions)]
            Launch::InProcess => None,
            #[cfg(debug_assertions)]
            Launch::Binary(binary) => Some(process::spec_command(&E::SPEC, binary)),
            #[cfg(debug_assertions)]
            Launch::Program(program) => Some(program()),
        })
    }
}

impl Process {
    /// Starts `command` from a supervisor thread that holds `slot` until it has reaped the
    /// process: on Linux the kernel kills the process once that thread ends.
    fn spawn(
        spec: &Spec,
        command: Command,
        memory: u64,
        slot: Slot<'static>,
    ) -> Result<Self, EngineError> {
        let engine = spec.name;
        let program = PathBuf::from(command.get_program());
        let (started_sender, started) = mpsc::channel();
        let (supervisor, control) = mpsc::channel();
        thread::Builder::new()
            .name(SUPERVISOR_THREAD.to_owned())
            .spawn(move || supervise(command, engine, slot, started_sender, control))
            .map_err(failed)?;
        let Pipes { stdin, stdout, pid } = started.recv().map_err(failed)?.map_err(|error| {
            process::unstarted(error, STARTS_FROM_PATH.then_some(program.as_path()))
        })?;
        let (requests, outgoing) = mpsc::channel::<(Vec<u8>, Vec<Vec<u8>>)>();
        let layout = spec.frame.clone();
        thread::Builder::new()
            .name(WRITER_THREAD.to_owned())
            .spawn(move || {
                let mut stdin = BufWriter::new(stdin);
                for (head, parts) in outgoing {
                    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
                    if let Err(error) = frame::write(&mut stdin, &layout, &head, &parts) {
                        debug!(engine, pid, %error, "the engine took no request");
                        return;
                    }
                }
            })
            .map_err(failed)?;
        let (replied, replies) = mpsc::channel();
        let layout = spec.frame.clone();
        thread::Builder::new()
            .name(READER_THREAD.to_owned())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    let read = frame::read_next(&mut stdout, &layout)
                        .and_then(|frame| frame.ok_or(FrameError::Missing));
                    let last = read.is_err();
                    if replied.send(read).is_err() || last {
                        return;
                    }
                }
            })
            .map_err(failed)?;
        Ok(Self {
            pid,
            memory,
            next_id: 0,
            cpu: None,
            requests,
            replies,
            supervisor,
        })
    }

    /// Sends `body` with `parts` and reads the reply within `time`, unless `stop` answers true
    /// first. An error is why the process is lost.
    fn exchange<E: SessionEngine, T: DeserializeOwned>(
        &mut self,
        body: Body<E::Load, E::Request>,
        parts: Vec<Vec<u8>>,
        time: Duration,
        stop: &dyn Fn() -> bool,
    ) -> Result<Exchanged<T, E::Error>, EngineError> {
        let spec = &E::SPEC;
        let id = self.next_id;
        let head = serde_json::to_vec(&Envelope { id, time, body }).map_err(failed)?;
        if let Some(refused) = oversize(&spec.frame, &head, &parts) {
            return Ok(Exchanged {
                outcome: Err(refused.into()),
                parts: Vec::new(),
                ended: false,
            });
        }
        self.next_id += 1;
        self.requests
            .send((head, parts))
            .map_err(|_| failed(UNANSWERED))?;
        let deadline = Instant::now() + time;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.replies.recv_timeout(left.min(STOP_CHECK_INTERVAL)) {
                Ok(Ok(frame)) => return self.answer(id, frame),
                Ok(Err(error)) => {
                    let error = self.ended(error, deadline, spec);
                    debug!(engine = spec.name, pid = self.pid, id, %error, "the engine stopped");
                    return Err(error);
                }
                Err(RecvTimeoutError::Timeout) if left.is_zero() => {
                    debug!(
                        engine = spec.name,
                        pid = self.pid,
                        id,
                        ?time,
                        "the engine passed its deadline"
                    );
                    return Err(EngineError::TimeLimit(whole_seconds(time)));
                }
                Err(RecvTimeoutError::Timeout) if stop() => return Err(EngineError::Cancelled),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(failed(UNANSWERED)),
            }
        }
    }

    fn answer<T: DeserializeOwned, Er: DeserializeOwned>(
        &mut self,
        id: u64,
        frame: Frame,
    ) -> Result<Exchanged<T, Er>, EngineError> {
        let reply: Reply<T, Er> = serde_json::from_slice(&frame.head).map_err(failed)?;
        if reply.id != id {
            return Err(failed(MISMATCHED));
        }
        self.cpu = reply.cpu;
        Ok(Exchanged {
            outcome: reply.outcome,
            parts: frame.parts,
            ended: reply.ended,
        })
    }

    /// Why the process stopped without a reply that `error` tells of: from how it ended, when
    /// it ended within [`EXIT_GRACE`] and before `deadline`, as one whose output ended does.
    fn ended(&self, error: FrameError, deadline: Instant, spec: &Spec) -> EngineError {
        if !matches!(error, FrameError::Missing | FrameError::Truncated) {
            return refusal(error);
        }
        let within = deadline
            .saturating_duration_since(Instant::now())
            .min(EXIT_GRACE);
        let (answer, ended) = mpsc::channel();
        if self.supervisor.send(Collect { within, answer }).is_err() {
            return refusal(error);
        }
        match ended.recv_timeout(within) {
            Ok(Ended {
                status: Ok(status),
                stderr,
            }) => {
                let limits = Limits {
                    time: spec.limits.time,
                    memory: self.memory,
                };
                process::stopped(error, status, &stderr, &limits)
            }
            _ => refusal(error),
        }
    }
}

/// Why a request of `head` and `parts` is past the bounds of `layout`, if it is.
fn oversize(layout: &Layout, head: &[u8], parts: &[Vec<u8>]) -> Option<EngineError> {
    let (size, limit) = match head.len() > layout.max_head_bytes {
        true => (head.len(), layout.max_head_bytes),
        false => (
            head.len() + parts.iter().map(Vec::len).sum::<usize>(),
            layout.max_frame_bytes,
        ),
    };
    (size > limit).then_some(EngineError::TooLarge {
        what: REQUEST,
        size: size as u64,
        limit: limit as u64,
    })
}

/// `time` in seconds, rounded up, as [`EngineError::TimeLimit`] names it.
fn whole_seconds(time: Duration) -> u64 {
    time.as_secs() + u64::from(time.subsec_nanos() > 0)
}

/// Starts `command`, hands its pipes back on `started`, and waits on `control`: a [`Collect`]
/// has it wait for the process to end and tell how, and the session letting go of `control`
/// has it kill the process. Either way it reaps the process before it lets go of `slot`.
fn supervise(
    mut command: Command,
    engine: &'static str,
    slot: Slot<'static>,
    started: Sender<io::Result<Pipes>>,
    control: Receiver<Collect>,
) {
    let spawned = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            let _ = started.send(Err(error));
            return;
        }
    };
    #[cfg(windows)]
    let _job = match bounded_process::killed_on_close(&child) {
        Ok(job) => job,
        Err(error) => {
            let _ = bounded_process::reap_within(&mut child, Duration::ZERO);
            let _ = started.send(Err(error));
            return;
        }
    };
    let pid = child.id();
    let stderr = child.stderr.take();
    let drained = thread::Builder::new()
        .name(STDERR_THREAD.to_owned())
        .spawn(move || bounded_process::tail(stderr));
    let pipes = child
        .stdin
        .take()
        .zip(child.stdout.take())
        .map(|(stdin, stdout)| Pipes { stdin, stdout, pid })
        .ok_or_else(|| io::Error::other(UNPIPED));
    let collect = match started.send(pipes) {
        Ok(()) => control.recv().ok(),
        Err(_) => None,
    };
    let within = collect
        .as_ref()
        .map_or(Duration::ZERO, |collect| collect.within);
    let status = bounded_process::reap_within(&mut child, within);
    let stderr = drained
        .ok()
        .and_then(|drained| drained.join().ok())
        .unwrap_or_default();
    debug!(
        engine,
        pid,
        status = ?status,
        stderr = %String::from_utf8_lossy(&stderr),
        "the engine's process was reaped"
    );
    if let Some(Collect { answer, .. }) = collect {
        let _ = answer.send(Ended { status, stderr });
    }
    drop(slot);
}

#[cfg(test)]
mod tests;
