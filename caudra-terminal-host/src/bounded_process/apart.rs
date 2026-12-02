//! Commands run apart: each in a process group of its own, a job on
//! Windows, that a [`ProcessGroups`] tracks, so a stop can kill what still
//! runs and a terminal's Ctrl-C or hangup never reaches it.
//!
//! Whatever outlives a call is the reaper's: one thread per command, started
//! before the command, owns its leader, its job and its registration. It
//! keeps the registration until the leader has exited, then lets it go and
//! reaps the leader last. The caller reads the output itself, with no thread
//! of its own, so giving up on it ends the reading at once.

use std::io::{self, Read};
#[cfg(unix)]
use std::mem::MaybeUninit;
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus};
#[cfg(windows)]
use std::ptr;
#[cfg(unix)]
use std::sync::OnceLock;
#[cfg(all(test, unix))]
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use tracing::warn;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, HANDLE};
#[cfg(windows)]
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
#[cfg(windows)]
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, GetCurrentProcess, TerminateProcess,
};

use super::{Finished, ProcessError, piped};

/// The bytes kept of each output stream; the rest is read and dropped.
pub const OUTPUT_LIMIT: usize = 16 << 20;
/// The bytes kept of the end of standard error, past [`OUTPUT_LIMIT`] too,
/// where a command says why it failed.
pub const STDERR_TAIL: usize = 8 << 10;
/// The most commands one [`ProcessGroups`] lets start or run at once: each
/// holds a reaper thread, which a spawn that hangs keeps for good.
pub const MAX_IN_FLIGHT: usize = 64;
/// How long output may stay open once the leader has exited: a process it
/// left running can hold it for good.
const EXITED_OUTPUT_GRACE: Duration = Duration::from_secs(1);
/// The longest the caller waits for output before it looks for the
/// leader's exit and its deadline again.
const TICK: Duration = Duration::from_millis(20);
pub(super) const CHUNK: usize = 64 << 10;
/// Reads one stream gets before the other stream and the deadlines are
/// looked at again.
const READS_PER_PASS: usize = 16;
const REAPER: &str = "process-reaper";
const REAPER_GONE: &str = "the thread that waits for it ended";
/// How long the reaper waits to look again for a leader's end it could
/// not see, doubling each time up to [`OBSERVED_AGAIN_WITHIN`].
const OBSERVED_AGAIN_AFTER: Duration = Duration::from_millis(50);
const OBSERVED_AGAIN_WITHIN: Duration = Duration::from_secs(1);
/// The `si_code`s that report a child's end, rather than a stop or a
/// continue, which `waitid` on macOS can report with `WEXITED` alone.
#[cfg(unix)]
const ENDED: [libc::c_int; 3] = [libc::CLD_EXITED, libc::CLD_KILLED, libc::CLD_DUMPED];
#[cfg(windows)]
const KILLED_EXIT_CODE: u32 = 1;

/// What names a tracked group to kill: on Unix its ID, its leader's process
/// ID; on Windows the handle of its job.
#[cfg(unix)]
pub type GroupHandle = libc::pid_t;
#[cfg(windows)]
pub type GroupHandle = usize;
/// What names a tracked leader to kill: its process ID, or on Windows its
/// process handle.
#[cfg(unix)]
type LeaderHandle = libc::pid_t;
#[cfg(windows)]
type LeaderHandle = usize;

/// The commands [`run_apart`] runs, from the moment each may start until
/// its leader has exited. Clones share them.
#[derive(Clone, Debug, Default)]
pub struct ProcessGroups {
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    running: Mutex<Running>,
    changed: Condvar,
    /// Whether the last leader untracked had exited and was still unreaped.
    #[cfg(all(test, unix))]
    untracked_unreaped: Mutex<Option<bool>>,
    /// Holds the next spawn until a test lets it go.
    #[cfg(all(test, unix))]
    spawn_gate: Mutex<Option<Receiver<()>>>,
    /// Holds the next command tracked, once its lock is let go, until a test
    /// lets it go.
    #[cfg(all(test, unix))]
    track_gate: Mutex<Option<Receiver<()>>>,
    /// How many looks for a leader's end fail before one is made.
    #[cfg(all(test, unix))]
    failing_observations: AtomicUsize,
    /// Hears each leader reaped, with its status.
    #[cfg(all(test, unix))]
    reaps: Mutex<Option<Sender<ExitStatus>>>,
    /// Has the next reaper panic as it starts to wait, once a test lets it.
    #[cfg(all(test, unix))]
    panic_gate: Mutex<Option<Receiver<()>>>,
}

#[derive(Debug, Default)]
struct Running {
    /// Each command by the token it was tracked under, which no other
    /// shares, though a reaped leader's ID can come back.
    groups: Vec<(u64, Target)>,
    next_token: u64,
    /// Commands let start and not tracked yet, which a stop waits for too.
    starting: usize,
    /// Commands whose reaper panicked: killed and let go, but never seen to
    /// end, so a stop never says all ended.
    abandoned: usize,
    /// No command starts once [`ProcessGroups::stop_within`] ran.
    stopped: bool,
    #[cfg(debug_assertions)]
    ignores_kills: bool,
}

/// What kills a tracked command. The reaper keeps each handle valid while
/// the command is tracked, and each is used only under the lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    /// `None` for a command that could not be put in a job of its own.
    group: Option<GroupHandle>,
    leader: LeaderHandle,
}

impl Running {
    fn track(&mut self, target: Target) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        self.groups.push((token, target));
        token
    }

    fn untrack(&mut self, token: u64) -> Option<Target> {
        let index = self
            .groups
            .iter()
            .position(|&(tracked, _)| tracked == token)?;
        Some(self.groups.remove(index).1)
    }

    fn target(&self, token: u64) -> Option<Target> {
        self.groups
            .iter()
            .find_map(|&(tracked, target)| (tracked == token).then_some(target))
    }

    fn settled(&self) -> bool {
        self.groups.is_empty() && self.starting == 0 && self.abandoned == 0
    }

    /// Kills every command tracked, and lets none start from now on.
    fn stop(&mut self) {
        self.stopped = true;
        for &(_, target) in &self.groups {
            self.kill(target);
        }
    }

    /// Kills the group, then the leader on its own should that have failed.
    /// The lock this is called under keeps the reaper from reaping it first.
    fn kill(&self, target: Target) {
        #[cfg(debug_assertions)]
        if self.ignores_kills {
            return;
        }
        if let Some(group) = target.group {
            kill_group(group);
        }
        kill_leader(target.leader);
    }
}

impl ProcessGroups {
    /// Kills every command still tracked, with all its group started, and
    /// starts none from now on; then waits until `within` has passed since
    /// the call for those and those still starting to end, and says whether
    /// they all did. A command whose leader will not die stays tracked, so
    /// this says it still runs.
    pub fn stop_within(&self, within: Duration) -> bool {
        let called = Instant::now();
        let mut running = self.shared.running();
        running.stop();
        let (running, _) = self
            .shared
            .changed
            .wait_timeout_while(running, left(called, within), |running| !running.settled())
            .unwrap_or_else(PoisonError::into_inner);
        running.settled()
    }

    /// Waits up to `within` for a group to run, and returns those running.
    #[cfg(debug_assertions)]
    pub fn running_within(&self, within: Duration) -> Vec<GroupHandle> {
        let (running, _) = self
            .shared
            .changed
            .wait_timeout_while(self.shared.running(), within, |running| {
                running.groups.is_empty()
            })
            .unwrap_or_else(PoisonError::into_inner);
        running
            .groups
            .iter()
            .filter_map(|(_, target)| target.group)
            .collect()
    }

    /// Groups whose kills do nothing, so a test can keep a leader running
    /// past its timeout and a stop, until the guard returned with them is
    /// dropped. Take the guard before running anything.
    #[cfg(debug_assertions)]
    pub fn ignoring_kills() -> (Self, KillsIgnored) {
        let groups = Self::default();
        groups.shared.running().ignores_kills = true;
        (
            groups.clone(),
            KillsIgnored {
                shared: groups.shared,
            },
        )
    }

    /// Lets one command start, unless the groups were stopped, already let
    /// [`MAX_IN_FLIGHT`] start, run, or be abandoned, or this process cannot
    /// tell when a command has exited.
    fn reserve(&self) -> Result<Starting, ProcessError> {
        observable().map_err(ProcessError::Spawn)?;
        let mut running = self.shared.running();
        if running.stopped {
            return Err(ProcessError::Stopped);
        }
        let (starting, tracked, abandoned) =
            (running.starting, running.groups.len(), running.abandoned);
        if starting + tracked + abandoned >= MAX_IN_FLIGHT {
            drop(running);
            warn!(
                starting,
                running = tracked,
                abandoned,
                limit = MAX_IN_FLIGHT,
                "refused to start a command run apart: too many are still starting, running or left behind"
            );
            return Err(ProcessError::Busy);
        }
        running.starting += 1;
        Ok(Starting {
            shared: Some(Arc::clone(&self.shared)),
        })
    }

    /// Tracks a command that started in place of its reservation, under one
    /// lock, so it counts once throughout, killing it at once when a stop
    /// began while it started.
    fn track(&self, mut starting: Starting, target: Target) -> Tracked {
        debug_assert!(
            starting
                .shared
                .as_ref()
                .is_some_and(|shared| Arc::ptr_eq(shared, &self.shared)),
            "a command tracked in place of a reservation these groups did not make"
        );
        let mut running = self.shared.running();
        let token = running.track(target);
        starting.shared = None;
        running.starting -= 1;
        if running.stopped {
            running.kill(target);
        }
        drop(running);
        self.shared.changed.notify_all();
        #[cfg(all(test, unix))]
        tests::gated(&self.shared.track_gate);
        Tracked {
            shared: Arc::clone(&self.shared),
            token,
        }
    }

    /// Kills the command tracked under `token`, unless its leader has
    /// exited and it is no longer tracked.
    fn kill(&self, token: u64) {
        self.shared.kill_tracked(token);
    }
}

impl Shared {
    fn running(&self) -> MutexGuard<'_, Running> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Kills the command tracked under `token`, under the lock, so never
    /// once it is untracked.
    fn kill_tracked(&self, token: u64) {
        let running = self.running();
        if let Some(target) = running.target(token) {
            running.kill(target);
        }
    }
}

/// Has the kills of [`ProcessGroups::ignoring_kills`] work again once
/// dropped: it stops the groups, killing every command tracked, and so
/// every command tracked later.
#[cfg(debug_assertions)]
#[must_use]
pub struct KillsIgnored {
    shared: Arc<Shared>,
}

#[cfg(debug_assertions)]
impl Drop for KillsIgnored {
    fn drop(&mut self) {
        let mut running = self.shared.running();
        running.ignores_kills = false;
        running.stop();
    }
}

/// A command let start, which a stop waits for until it is tracked, when
/// [`ProcessGroups::track`] takes its reservation.
struct Starting {
    shared: Option<Arc<Shared>>,
}

impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(shared) = &self.shared {
            shared.running().starting -= 1;
            shared.changed.notify_all();
        }
    }
}

/// A command tracked under its token, until its leader has exited.
struct Tracked {
    shared: Arc<Shared>,
    token: u64,
}

/// A reaper that panics has not seen the leader end, so its command is
/// killed and counted as abandoned: a stop never says it ended. Its handles
/// close as the reaper unwinds, so it is untracked, and nothing kills them
/// again.
impl Drop for Tracked {
    fn drop(&mut self) {
        let mut running = self.shared.running();
        if thread::panicking() {
            if let Some(target) = running.untrack(self.token) {
                running.kill(target);
                running.abandoned += 1;
                warn!(
                    token = self.token,
                    "the thread that waits for a command run apart panicked, so it was killed and never counts as ended"
                );
            }
            return;
        }
        #[cfg(all(test, unix))]
        if let Some(target) = running.untrack(self.token) {
            tests::untracked(&self.shared, target.leader);
        }
        #[cfg(not(all(test, unix)))]
        running.untrack(self.token);
        drop(running);
        self.shared.changed.notify_all();
    }
}

/// Kills the command of a caller that unwinds, so a panic leaves nothing
/// running that nothing waits for.
struct KillOnUnwind<'a> {
    groups: &'a ProcessGroups,
    token: u64,
}

impl Drop for KillOnUnwind<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.groups.kill(self.token);
        }
    }
}

/// What the reaper hands the caller once the command is tracked.
struct Started {
    output: Output,
    token: u64,
}

/// What the reaper owns of a command: its leader, the job it is in on
/// Windows, and its registration.
struct Owned {
    child: Child,
    group: Option<Group>,
    tracked: Tracked,
}

impl Owned {
    /// Keeps the command tracked until its leader has exited, then untracks
    /// it and reaps the leader last. While its end cannot be seen, it kills
    /// the command and looks again, later each time, keeping it tracked, so
    /// a stop never reports it ended.
    ///
    /// Unix kills no group once its leader has exited: the group's ID is
    /// free for reuse once the leader is reaped, so what the group left
    /// running keeps running. On Windows closing the job kills it.
    fn reap(self) -> io::Result<ExitStatus> {
        let Self {
            mut child,
            group: _job,
            tracked,
        } = self;
        let mut retry_in = OBSERVED_AGAIN_AFTER;
        for attempt in 1.. {
            #[cfg(all(test, unix))]
            let observed = tests::observation(&tracked.shared).and_then(|()| exited(&mut child));
            #[cfg(not(all(test, unix)))]
            let observed = exited(&mut child);
            let Err(error) = observed else {
                break;
            };
            warn!(
                %error,
                pid = child.id(),
                token = tracked.token,
                attempt,
                ?retry_in,
                "could not tell whether a command run apart ended, so it is killed and stays tracked"
            );
            tracked.shared.kill_tracked(tracked.token);
            thread::sleep(retry_in);
            retry_in = (retry_in * 2).min(OBSERVED_AGAIN_WITHIN);
        }
        #[cfg(all(test, unix))]
        let shared = Arc::clone(&tracked.shared);
        drop(tracked);
        let status = child.wait();
        #[cfg(all(test, unix))]
        tests::reaped(&shared, &status);
        status
    }
}

/// Starts the thread that owns `command`: it spawns it, tracks it, hands
/// the caller its output through `started`, keeps it tracked until its
/// leader has exited, sends its status to `exits` and reaps it. A command
/// whose caller gave up before it was tracked is the reaper's alone to
/// kill. A thread that cannot start leaves nothing running.
fn reaper(
    command: Command,
    starting: Starting,
    groups: ProcessGroups,
    started: SyncSender<Result<Started, ProcessError>>,
    exits: Sender<io::Result<ExitStatus>>,
) -> io::Result<()> {
    thread::Builder::new()
        .name(REAPER.to_owned())
        .spawn(move || {
            if let Some(owned) = spawn(command, starting, &groups, &started) {
                exits.send(owned.reap()).ok();
            }
        })?;
    Ok(())
}

/// Spawns `command` and tracks it, then hands it over through `started`,
/// killing it should no caller take it.
fn spawn(
    mut command: Command,
    starting: Starting,
    groups: &ProcessGroups,
    started: &SyncSender<Result<Started, ProcessError>>,
) -> Option<Owned> {
    #[cfg(all(test, unix))]
    tests::gated(&groups.shared.spawn_gate);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            started.send(Err(ProcessError::Spawn(error))).ok();
            return None;
        }
    };
    let output = Output::of(&mut child);
    let (group, unconfined) = match Group::confine(&child) {
        Ok(group) => (Some(group), None),
        Err(error) => (None, Some(error)),
    };
    let tracked = groups.track(
        starting,
        Target {
            group: group.as_ref().map(Group::handle),
            leader: leader(&child),
        },
    );
    let token = tracked.token;
    let handed = match unconfined {
        Some(error) => {
            groups.kill(token);
            Err(ProcessError::Unconfined(error))
        }
        None => Ok(Started { output, token }),
    };
    if started.send(handed).is_err() {
        groups.kill(token);
    }
    Some(Owned {
        child,
        group,
        tracked,
    })
}

/// Runs `command` with stdin closed, in a process group of its own that
/// `groups` tracks, so the Ctrl-C or hangup a terminal sends this process's
/// group never reaches it or what it starts. Past `timeout` the call
/// returns, killing what started, while the reaper keeps it tracked until
/// it has exited, and kills a command that only starts later. Once its
/// leader has exited, output still open after [`EXITED_OUTPUT_GRACE`] is
/// cut off, and each stream keeps at most [`OUTPUT_LIMIT`] bytes. On
/// Windows the group is a job, which what the command starts before it is
/// assigned stays out of.
///
/// On Unix this process must not ignore `SIGCHLD` or set `SA_NOCLDWAIT`,
/// which have the kernel reap the leader before it is untracked, so a kill
/// could reach a group whose ID came back; `caudra serve` resets both as
/// it starts.
pub fn run_apart(
    command: Command,
    timeout: Duration,
    groups: &ProcessGroups,
) -> Result<Finished, ProcessError> {
    run_in(command, timeout, groups, Session::Shared)
}

/// [`run_apart`], in a session of its own on Unix as well, with no
/// controlling terminal: nothing it starts, such as `ssh`, can open the
/// terminal to ask for a password or a passphrase, or to confirm a host key.
/// Windows has no sessions, so there it is [`run_apart`].
pub fn run_detached(
    command: Command,
    timeout: Duration,
    groups: &ProcessGroups,
) -> Result<Finished, ProcessError> {
    run_in(command, timeout, groups, Session::Own)
}

/// Whether a command run apart stays in this process's session.
#[derive(Clone, Copy)]
enum Session {
    Shared,
    Own,
}

fn run_in(
    mut command: Command,
    timeout: Duration,
    groups: &ProcessGroups,
    session: Session,
) -> Result<Finished, ProcessError> {
    let started = Instant::now();
    own_group(piped(&mut command), session);
    let starting = groups.reserve()?;
    let (handing, handed) = mpsc::sync_channel(0);
    let (exits, exit) = mpsc::channel();
    reaper(command, starting, groups.clone(), handing, exits).map_err(ProcessError::Spawn)?;
    let Started { output, token } = match handed.recv_timeout(left(started, timeout)) {
        Ok(handed) => handed?,
        Err(RecvTimeoutError::Timeout) => return Err(ProcessError::Timeout(timeout)),
        Err(RecvTimeoutError::Disconnected) => {
            return Err(ProcessError::Spawn(io::Error::other(REAPER_GONE)));
        }
    };
    let _unwinding = KillOnUnwind { groups, token };
    let output = output.nonblocking().map_err(|error| {
        groups.kill(token);
        ProcessError::Wait(error)
    })?;
    settle(output, &exit, || groups.kill(token), started, timeout)
}

/// Reads the output until the leader has exited and the output closed, or
/// [`EXITED_OUTPUT_GRACE`] has passed since it exited. Kills the command
/// and gives up once `timeout` has passed since `started` with the leader
/// still running, and kills it before any error.
fn settle(
    mut output: Output,
    exit: &Receiver<io::Result<ExitStatus>>,
    kill: impl Fn(),
    started: Instant,
    timeout: Duration,
) -> Result<Finished, ProcessError> {
    let mut chunk = vec![0; CHUNK];
    let mut exited = None;
    let status = loop {
        output.read_ready(&mut chunk);
        if exited.is_none() {
            exited = exit_heard(exit);
        }
        let within = match exited.take() {
            Some((status, at)) => {
                let grace = left(at, EXITED_OUTPUT_GRACE);
                if !output.open() || grace.is_zero() {
                    break status;
                }
                exited = Some((status, at));
                grace
            }
            None => {
                let left = left(started, timeout);
                if left.is_zero() {
                    kill();
                    exited = exit_heard(exit);
                    if exited.is_none() {
                        return Err(ProcessError::Timeout(timeout));
                    }
                    continue;
                }
                left
            }
        };
        output.wait(within.min(TICK));
    };
    let status = status.map_err(|error| {
        kill();
        ProcessError::Wait(error)
    })?;
    Ok(output.finished(status))
}

/// The status the reaper sent, if it has, with when it was heard.
fn exit_heard(
    exit: &Receiver<io::Result<ExitStatus>>,
) -> Option<(io::Result<ExitStatus>, Instant)> {
    match exit.try_recv() {
        Ok(status) => Some((status, Instant::now())),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => {
            Some((Err(io::Error::other(REAPER_GONE)), Instant::now()))
        }
    }
}

fn left(since: Instant, within: Duration) -> Duration {
    within.saturating_sub(since.elapsed())
}

/// The output streams of a command run apart, as read so far.
struct Output {
    stdout: Stream<ChildStdout>,
    stderr: Stream<ChildStderr>,
}

/// One output stream: its pipe while open, and what is kept of it.
struct Stream<R> {
    pipe: Option<R>,
    kept: Vec<u8>,
    truncated: bool,
    /// The last [`STDERR_TAIL`] bytes read, past [`OUTPUT_LIMIT`] too, for
    /// a stream that keeps them.
    tail: Option<Vec<u8>>,
}

#[cfg(unix)]
trait Pipe: Read + AsRawFd {}
#[cfg(unix)]
impl<T: Read + AsRawFd> Pipe for T {}
#[cfg(windows)]
trait Pipe: Read + AsRawHandle {}
#[cfg(windows)]
impl<T: Read + AsRawHandle> Pipe for T {}

impl Output {
    fn of(child: &mut Child) -> Self {
        Self {
            stdout: Stream::new(child.stdout.take(), None),
            stderr: Stream::new(child.stderr.take(), Some(Vec::with_capacity(STDERR_TAIL))),
        }
    }

    /// Has each read return at once, with what is there.
    #[cfg(unix)]
    fn nonblocking(self) -> io::Result<Self> {
        for fd in [self.stdout.fd(), self.stderr.fd()].into_iter().flatten() {
            nonblocking(fd)?;
        }
        Ok(self)
    }

    /// Reads on Windows wait only for the bytes a peek saw.
    #[cfg(windows)]
    fn nonblocking(self) -> io::Result<Self> {
        Ok(self)
    }

    fn read_ready(&mut self, chunk: &mut [u8]) {
        self.stdout.read_ready(chunk);
        self.stderr.read_ready(chunk);
    }

    fn open(&self) -> bool {
        self.stdout.pipe.is_some() || self.stderr.pipe.is_some()
    }

    /// Waits up to `within` for output to read.
    #[cfg(unix)]
    fn wait(&self, within: Duration) {
        let mut ready: Vec<libc::pollfd> = [self.stdout.fd(), self.stderr.fd()]
            .into_iter()
            .flatten()
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        if ready.is_empty() {
            thread::sleep(within);
            return;
        }
        let milliseconds =
            libc::c_int::try_from(within.as_micros().div_ceil(1000)).unwrap_or(libc::c_int::MAX);
        // SAFETY: poll only writes the events of the open descriptors in
        // `ready`, whose length it is given.
        unsafe {
            libc::poll(
                ready.as_mut_ptr(),
                ready.len() as libc::nfds_t,
                milliseconds,
            )
        };
    }

    /// Windows cannot wait on these pipes, so it looks again `within`.
    #[cfg(windows)]
    fn wait(&self, within: Duration) {
        thread::sleep(within);
    }

    /// What was kept, once the leader has exited, and whether a stream was
    /// still open.
    fn finished(self, status: ExitStatus) -> Finished {
        Finished {
            status,
            output_held_open: self.open(),
            stdout_truncated: self.stdout.truncated,
            stderr_truncated: self.stderr.truncated,
            stdout: self.stdout.kept,
            stderr: self.stderr.kept,
            stderr_tail: self.stderr.tail.unwrap_or_default(),
        }
    }
}

impl<R: Pipe> Stream<R> {
    fn new(pipe: Option<R>, tail: Option<Vec<u8>>) -> Self {
        Self {
            pipe,
            kept: Vec::new(),
            truncated: false,
            tail,
        }
    }

    #[cfg(unix)]
    fn fd(&self) -> Option<RawFd> {
        self.pipe.as_ref().map(AsRawFd::as_raw_fd)
    }

    /// Reads what the pipe holds now, keeping up to [`OUTPUT_LIMIT`] and,
    /// for a stream that keeps one, its tail, and lets the pipe go once it
    /// has closed or failed.
    fn read_ready(&mut self, chunk: &mut [u8]) {
        let Some(pipe) = &mut self.pipe else {
            return;
        };
        for _ in 0..READS_PER_PASS {
            match read_ready(pipe, chunk) {
                Ok(None) => return,
                Ok(Some(0)) => {}
                Ok(Some(read)) => {
                    let read = &chunk[..read];
                    let room = OUTPUT_LIMIT.saturating_sub(self.kept.len());
                    self.kept.extend_from_slice(&read[..read.len().min(room)]);
                    self.truncated |= read.len() > room;
                    if let Some(tail) = &mut self.tail {
                        keep_end(tail, read);
                    }
                    continue;
                }
                Err(error) => warn!(%error, "failed to read child output"),
            }
            self.pipe = None;
            return;
        }
    }
}

/// Has `tail` end with `read`, keeping no more than [`STDERR_TAIL`] bytes,
/// with whitespace cut short, or the whitespace `tail` ends in given way to
/// a line break, rather than push out the last line said.
pub(super) fn keep_end(tail: &mut Vec<u8>, read: &[u8]) {
    let read = if tail.len() + read.len() > STDERR_TAIL && read.trim_ascii().is_empty() {
        whitespace_kept(tail, read)
    } else {
        read
    };
    let read = &read[read.len().saturating_sub(STDERR_TAIL)..];
    tail.drain(..(tail.len() + read.len()).saturating_sub(STDERR_TAIL));
    tail.extend_from_slice(read);
}

/// What of `read`, only whitespace, `tail` keeps, once it says something.
/// With a line break in `read`, the whitespace `tail` ends in gives way to
/// that one line break, so a line said next starts a line of its own; this
/// pushes out at most one byte, the tail's first, and only when the tail is
/// full and its last line unended. Without one, no more is kept than leaves
/// the last non-empty line whole.
fn whitespace_kept<'a>(tail: &mut Vec<u8>, read: &'a [u8]) -> &'a [u8] {
    let said = tail.trim_ascii_end().len();
    if said == 0 {
        return read;
    }
    if let Some(at) = read.iter().position(|&byte| byte == b'\n') {
        tail.truncate(said);
        return &read[at..=at];
    }
    let last_line = tail[..said]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |at| at + 1);
    &read[..read.len().min(STDERR_TAIL - (tail.len() - last_line))]
}

/// The tail [`run_apart`] keeps of standard error written as `reads`, one
/// read each, for tests of what reads it.
#[cfg(debug_assertions)]
pub fn stderr_tail_of(reads: &[&[u8]]) -> Vec<u8> {
    let mut tail = Vec::with_capacity(STDERR_TAIL);
    for read in reads {
        keep_end(&mut tail, read);
    }
    tail
}

/// What `pipe` holds now: `None` when nothing yet, `Some(0)` once closed.
#[cfg(unix)]
fn read_ready(pipe: &mut impl Read, chunk: &mut [u8]) -> io::Result<Option<usize>> {
    match pipe.read(chunk) {
        Ok(read) => Ok(Some(read)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// What `pipe` holds now: `None` when nothing yet, `Some(0)` once closed.
#[cfg(windows)]
fn read_ready(pipe: &mut impl Pipe, chunk: &mut [u8]) -> io::Result<Option<usize>> {
    let mut available = 0;
    // SAFETY: the pipe is open, and PeekNamedPipe only writes the count of
    // bytes it holds to `available`.
    let peeked = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            &mut available,
            ptr::null_mut(),
        )
    };
    if peeked == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == i32::try_from(ERROR_BROKEN_PIPE).ok() {
            Ok(Some(0))
        } else {
            Err(error)
        };
    }
    if available == 0 {
        return Ok(None);
    }
    let wanted = chunk
        .len()
        .min(usize::try_from(available).unwrap_or(usize::MAX));
    pipe.read(&mut chunk[..wanted]).map(Some)
}

#[cfg(unix)]
fn nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl only reads and sets the flags of a descriptor this
    // process holds open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The group a command run apart leads.
#[cfg(unix)]
struct Group(GroupHandle);

#[cfg(unix)]
impl Group {
    fn confine(child: &Child) -> io::Result<Self> {
        Ok(Self(leader(child)))
    }

    fn handle(&self) -> GroupHandle {
        self.0
    }
}

/// The job a command run apart is assigned to, which kills what it still
/// holds once closed.
#[cfg(windows)]
struct Group(OwnedHandle);

#[cfg(windows)]
impl Group {
    fn confine(child: &Child) -> io::Result<Self> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let job = limited_job(&limits)?;
        // SAFETY: both handles are open.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(job))
    }

    fn handle(&self) -> GroupHandle {
        self.0.as_raw_handle() as GroupHandle
    }
}

/// A job holding `child` that kills it once the handle given back closes,
/// as it does when this process ends.
#[cfg(windows)]
pub fn killed_on_close(child: &Child) -> io::Result<OwnedHandle> {
    Group::confine(child).map(|group| group.0)
}

/// Holds this process to `bytes` of committed memory from now on, through a
/// job it joins on the first call, so a commit past the cap fails. A later
/// call lowers the cap and never raises it.
#[cfg(windows)]
pub fn cap_memory(bytes: u64) -> io::Result<()> {
    static JOB: Mutex<Option<(OwnedHandle, u64)>> = Mutex::new(None);
    let mut joined = JOB.lock().unwrap_or_else(PoisonError::into_inner);
    let cap = joined.as_ref().map_or(bytes, |(_, cap)| bytes.min(*cap));
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.ProcessMemoryLimit = usize::try_from(cap).unwrap_or(usize::MAX);
    if let Some((job, held)) = joined.as_mut() {
        limit(job, &limits)?;
        *held = cap;
        return Ok(());
    }
    let job = limited_job(&limits)?;
    // SAFETY: the job is open, and the pseudo handle names this process.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    *joined = Some((job, cap));
    Ok(())
}

/// A new job held to `limits`.
#[cfg(windows)]
fn limited_job(limits: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION) -> io::Result<OwnedHandle> {
    // SAFETY: creates an unnamed job with the default security.
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the job was just created, and only the handle returned closes it.
    let job = unsafe { OwnedHandle::from_raw_handle(job) };
    limit(&job, limits)?;
    Ok(job)
}

#[cfg(windows)]
fn limit(job: &OwnedHandle, limits: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION) -> io::Result<()> {
    // SAFETY: the job is open, and `limits` is the class it names, at its own
    // size.
    let limited = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            ptr::from_ref(limits).cast(),
            size_of_val(limits) as u32,
        )
    };
    match limited {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// A new session makes the command the leader of a new process group too,
/// and `setsid` fails for a process that leads one already, so it takes
/// the place of `process_group`.
#[cfg(unix)]
fn own_group(command: &mut Command, session: Session) {
    match session {
        Session::Shared => {
            command.process_group(0);
        }
        Session::Own => {
            // SAFETY: the closure runs in the forked child before exec, and
            // only calls `setsid`, which is async-signal-safe.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
}

#[cfg(windows)]
fn own_group(command: &mut Command, _: Session) {
    command.creation_flags(CREATE_NEW_PROCESS_GROUP);
}

#[cfg(unix)]
fn leader(child: &Child) -> LeaderHandle {
    child.id() as LeaderHandle
}

#[cfg(windows)]
fn leader(child: &Child) -> LeaderHandle {
    child.as_raw_handle() as LeaderHandle
}

/// Waits for the leader to end, leaving it unreaped, so its ID and its
/// group's stay reserved. A leader this process no longer has as a child,
/// as when `SIGCHLD` is ignored and the kernel reaped it, counts as ended.
#[cfg(unix)]
fn exited(child: &mut Child) -> io::Result<()> {
    let mut state = MaybeUninit::<libc::siginfo_t>::zeroed();
    loop {
        // SAFETY: waitid only writes the leader's state to `state`, and
        // WNOWAIT leaves the leader unreaped.
        let waited = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                state.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if waited == 0 {
            // SAFETY: waitid succeeded, so it filled `state`.
            if ENDED.contains(&unsafe { state.assume_init_ref() }.si_code) {
                return Ok(());
            }
            thread::sleep(TICK);
            continue;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::ECHILD) => return Ok(()),
            _ => return Err(error),
        }
    }
}

/// Whether [`exited`] can see a leader end here, probed once with a
/// `waitid` for this process itself, which, being no child of its own,
/// gets only `ECHILD` where `waitid` works.
#[cfg(unix)]
fn observable() -> io::Result<()> {
    static UNSUPPORTED: OnceLock<Option<i32>> = OnceLock::new();
    let unsupported = UNSUPPORTED.get_or_init(|| {
        let mut state = MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: waitid only writes to `state`, and with WNOHANG and
        // WNOWAIT waits for and reaps nothing.
        let waited = unsafe {
            libc::waitid(
                libc::P_PID,
                libc::getpid() as libc::id_t,
                state.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        let error = io::Error::last_os_error().raw_os_error();
        (waited != 0)
            .then_some(error)
            .flatten()
            .filter(|&error| error != libc::ECHILD)
    });
    unsupported.map_or(Ok(()), |error| Err(io::Error::from_raw_os_error(error)))
}

#[cfg(windows)]
fn observable() -> io::Result<()> {
    Ok(())
}

/// Waits for the leader to end; the handle the reaper owns keeps its ID
/// reserved.
#[cfg(windows)]
fn exited(child: &mut Child) -> io::Result<()> {
    child.wait().map(drop)
}

#[cfg(unix)]
fn kill_group(group: GroupHandle) {
    // SAFETY: killpg only sends a signal, to a group this process tracks.
    if unsafe { libc::killpg(group, libc::SIGKILL) } != 0 {
        warn!(error = %io::Error::last_os_error(), group, "failed to stop a process group");
    }
}

#[cfg(windows)]
fn kill_group(job: GroupHandle) {
    // SAFETY: the reaper keeps the job open while it is tracked.
    if unsafe { TerminateJobObject(job as HANDLE, KILLED_EXIT_CODE) } == 0 {
        warn!(error = %io::Error::last_os_error(), "failed to stop a job");
    }
}

#[cfg(unix)]
fn kill_leader(leader: LeaderHandle) {
    // SAFETY: kill only sends a signal, to a leader this process tracks and
    // has not reaped.
    if unsafe { libc::kill(leader, libc::SIGKILL) } != 0 {
        warn!(error = %io::Error::last_os_error(), leader, "failed to stop a process");
    }
}

#[cfg(windows)]
fn kill_leader(leader: LeaderHandle) {
    // SAFETY: the reaper keeps the leader's handle open while it is tracked.
    if unsafe { TerminateProcess(leader as HANDLE, KILLED_EXIT_CODE) } == 0 {
        warn!(error = %io::Error::last_os_error(), "failed to stop a process");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::env;
    use std::ffi::CString;
    use std::fs::{File, OpenOptions};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::run;
    use super::*;

    const SLEEP: &str = "sleep";
    #[cfg(target_os = "linux")]
    const CAT: &str = "cat";
    #[cfg(target_os = "linux")]
    const SELF_STAT: &str = "/proc/self/stat";
    #[cfg(target_os = "linux")]
    const STAT_PID: usize = 0;
    #[cfg(target_os = "linux")]
    const STAT_SESSION: usize = 5;
    const SHELL: &str = "sh";
    const SHELL_COMMAND: &str = "-c";
    const SUCCEEDS: &str = "true";
    const LONGER_THAN_THE_TEST: &str = "3600";
    const HELD_FOR: Duration = Duration::from_secs(3600);
    const HEARD_WITHIN: Duration = Duration::from_secs(30);
    /// Ends a test whose call does not return in time, rather than hang.
    const WATCHDOG: Duration = Duration::from_secs(20);
    const SHORT_TIMEOUT: Duration = Duration::from_millis(200);
    const STARTED: &str = "the command never started";
    /// Names the test a process of its own runs, as `runs_alone` starts it.
    const ALONE_VAR: &str = "CAUDRA_TEST_RUN_APART_ALONE";
    const RAN_ALONE: &str = "test result: ok. 1 passed";
    const CTRL_C_TEST: &str = "bounded_process::apart::tests::a_command_run_apart_outlives_a_ctrl_c_to_this_group_until_stopped";
    const REAPED_ELSEWHERE_TEST: &str =
        "bounded_process::apart::tests::a_leader_reaped_elsewhere_counts_as_ended";
    const LEFT_RUNNING_FOR: Duration = Duration::from_secs(30);
    /// Writes its process ID to descriptor 3, a named pipe it is the only
    /// writer of, then runs its arguments in its place, so the pipe stays
    /// open while that lives.
    const SAYS_WHICH: &str = "echo $$ >&3; exec \"$@\"";
    const PIPE: &str = "left-running";
    const PIPE_MODE: libc::mode_t = 0o600;
    const FAILED_OBSERVATIONS: usize = 2;
    const OBSERVATION_FAILED: &str = "a test failed to look";
    const REAPED_FIRST: &str = "the leader was reaped while its command was tracked";
    const UNTRACKED_EARLY: &str = "the leader was untracked before it had exited";
    const NEVER_REAPED: &str = "the late command was never reaped";
    const REAPER_PANICKED: &str = "a test had the reaper panic";
    const NEVER_KILLED: &str = "the command of the reaper that panicked was never killed";
    const NOT_REFUSED: &str = "a command past the limit was let start";
    const LAST_REFUSED: &str = "the last command the limit lets in was refused";
    const TRAILING_WHITESPACE: &[u8] = b" \n";
    /// Chatter past the output limit, longer than the tail kept of it.
    const PAST_THE_LIMIT: usize = OUTPUT_LIMIT + 2 * STDERR_TAIL;
    const WHY_IT_FAILED: &str = "fatal: why it failed";
    const BRANCH_EXISTS: &str = "fatal: a branch named 'b' already exists";
    const RECYCLED: Target = Target {
        group: Some(4242),
        leader: 4242,
    };

    pub(super) fn untracked(shared: &Shared, leader: libc::pid_t) {
        let mut state = MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: WNOHANG and WNOWAIT only read whether the leader is an
        // unreaped zombie, reaping nothing.
        let unreaped = unsafe {
            libc::waitid(
                libc::P_PID,
                leader as libc::id_t,
                state.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
                && state.assume_init().si_pid() == leader
        };
        *shared.untracked_unreaped.lock().unwrap() = Some(unreaped);
    }

    pub(super) fn gated(gate: &Mutex<Option<Receiver<()>>>) {
        let gate = gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.recv().ok();
        }
    }

    pub(super) fn observation(shared: &Shared) -> io::Result<()> {
        let panics = shared.panic_gate.lock().unwrap().take();
        if let Some(panics) = panics {
            panics.recv().ok();
            panic!("{REAPER_PANICKED}");
        }
        let failing = &shared.failing_observations;
        match failing.try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
            left.checked_sub(1)
        }) {
            Ok(_) => Err(io::Error::other(OBSERVATION_FAILED)),
            Err(_) => Ok(()),
        }
    }

    pub(super) fn reaped(shared: &Shared, status: &io::Result<ExitStatus>) {
        if let (Some(reaps), Ok(status)) = (&*shared.reaps.lock().unwrap(), status) {
            reaps.send(*status).ok();
        }
    }

    impl ProcessGroups {
        /// Hears the status of each leader reaped from now on.
        fn hearing_reaps(&self) -> Receiver<ExitStatus> {
            let (reaps, reaped) = mpsc::channel();
            *self.shared.reaps.lock().unwrap() = Some(reaps);
            reaped
        }
    }

    fn sleeping() -> Command {
        let mut sleep = Command::new(SLEEP);
        sleep.arg(LONGER_THAN_THE_TEST);
        sleep
    }

    fn shell(script: &str) -> Command {
        let mut shell = Command::new(SHELL);
        shell.args([SHELL_COMMAND, script]);
        shell
    }

    /// A process a command leaves running, which holds a named pipe open as
    /// its only writer once it has written its process ID there, so the
    /// pipe says whether it still lives. Killed when dropped while it does.
    struct LeftRunning {
        pipe: File,
        said: Vec<u8>,
        path: PathBuf,
        _dir: TempDir,
    }

    impl LeftRunning {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join(PIPE);
            let named = CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: mkfifo only creates the named pipe at a path this test owns.
            assert_eq!(unsafe { libc::mkfifo(named.as_ptr(), PIPE_MODE) }, 0);
            let pipe = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
                .unwrap();
            Self {
                pipe,
                said: Vec::new(),
                path,
                _dir: dir,
            }
        }

        /// What runs `program` as the process left running: a shell that
        /// says which it is through the pipe, then runs it in its place.
        fn running(&self, program: &str) -> String {
            format!(
                "{SHELL} {SHELL_COMMAND} '{SAYS_WHICH}' {SHELL} {program} 3>'{}'",
                self.path.display()
            )
        }

        /// The script of a leader that is the process left running, sleeping
        /// `seconds`.
        fn leading(&self, seconds: &str) -> String {
            format!("exec {}", self.running(&format!("{SLEEP} {seconds}")))
        }

        /// Its process ID, while the pipe shows it holds it open.
        fn alive(&mut self) -> Option<libc::pid_t> {
            let mut chunk = [0; 32];
            loop {
                match (&self.pipe).read(&mut chunk) {
                    Ok(0) => return None,
                    Ok(read) => self.said.extend_from_slice(&chunk[..read]),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) => panic!("{error}"),
                }
            }
            String::from_utf8_lossy(&self.said).trim().parse().ok()
        }

        /// Its process ID once it has said it and while it lives, waiting
        /// up to `within` for it to.
        fn said_within(&mut self, within: Duration) -> Option<libc::pid_t> {
            let called = Instant::now();
            loop {
                let pid = self.alive();
                if pid.is_some()
                    || left(called, within).is_zero()
                    || self.wait(left(called, within))
                {
                    return pid.or_else(|| self.alive());
                }
            }
        }

        /// Whether it ended, once it said which it is, within `within`.
        fn ended_within(&mut self, within: Duration) -> bool {
            let called = Instant::now();
            while self.alive().is_some() {
                if left(called, within).is_zero() {
                    return false;
                }
                self.wait(left(called, within));
            }
            true
        }

        /// Waits up to `within` for the pipe to say more or to close, and
        /// says whether it closed.
        fn wait(&self, within: Duration) -> bool {
            let mut ready = libc::pollfd {
                fd: self.pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let milliseconds =
                libc::c_int::try_from(within.as_millis()).unwrap_or(libc::c_int::MAX);
            // SAFETY: poll only writes the events of the one open pipe it is
            // given.
            unsafe { libc::poll(&raw mut ready, 1, milliseconds) };
            ready.revents & libc::POLLHUP != 0
        }
    }

    impl Drop for LeftRunning {
        fn drop(&mut self) {
            if let Some(pid) = self.alive() {
                // SAFETY: the process is this test's, and its pipe shows it
                // still lives.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }

    /// Whether this is the process of its own the test `name` runs in;
    /// otherwise starts that process and checks the test passed there.
    fn runs_alone(name: &str) -> bool {
        if env::var_os(ALONE_VAR).is_some() {
            return true;
        }
        let child = run(
            Command::new(env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(ALONE_VAR, name),
            HEARD_WITHIN,
        )
        .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && said.contains(RAN_ALONE),
            "{said}{}",
            String::from_utf8_lossy(&child.stderr)
        );
        false
    }

    /// Drops `left` once the test says it is done, or past [`WATCHDOG`],
    /// so a call it holds up ends rather than hangs.
    #[cfg(target_os = "linux")]
    fn watchdog(left: LeftRunning) -> Sender<()> {
        let (done, waiting) = mpsc::channel::<()>();
        thread::spawn(move || {
            waiting.recv_timeout(WATCHDOG).ok();
            drop(left);
        });
        done
    }

    extern "C" fn heard(_: libc::c_int) {}

    /// A command run apart leads a group of its own, outlives a Ctrl-C sent
    /// to this process's group, and ends only once its groups are stopped,
    /// after which none starts. It runs in a process of its own, whose
    /// group and signal handler it changes.
    #[test]
    fn a_command_run_apart_outlives_a_ctrl_c_to_this_group_until_stopped() {
        if !runs_alone(CTRL_C_TEST) {
            return;
        }
        // SAFETY: this process leads a group of its own, and hears SIGINT
        // through a handler that does nothing; children reset it.
        unsafe {
            assert_eq!(libc::setpgid(0, 0), 0);
            libc::signal(
                libc::SIGINT,
                heard as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
        let groups = ProcessGroups::default();

        let (finished, pid, group, own) = thread::scope(|scope| {
            let running = scope.spawn(|| run_apart(sleeping(), HELD_FOR, &groups));
            let pid = *groups.running_within(HEARD_WITHIN).first().expect(STARTED);
            // SAFETY: both only read or signal process groups.
            let (group, own) = unsafe {
                let group = libc::getpgid(pid);
                assert_eq!(libc::killpg(0, libc::SIGINT), 0);
                (group, libc::getpgrp())
            };
            groups.stop_within(HEARD_WITHIN);
            (running.join().unwrap(), pid, group, own)
        });

        assert_eq!(group, pid);
        assert_ne!(group, own);
        assert_eq!(finished.unwrap().status.signal(), Some(libc::SIGKILL));
        assert!(matches!(
            run_apart(sleeping(), HELD_FOR, &groups),
            Err(ProcessError::Stopped)
        ));
    }

    /// A command is no longer tracked before its leader is reaped, so a stop
    /// never kills a group whose ID came back for another.
    #[test]
    fn a_command_run_apart_is_untracked_before_its_leader_is_reaped() {
        let groups = ProcessGroups::default();

        let finished = run_apart(Command::new(SUCCEEDS), HELD_FOR, &groups).unwrap();

        assert!(finished.status.success());
        assert_eq!(
            *groups.shared.untracked_unreaped.lock().unwrap(),
            Some(true),
            "{REAPED_FIRST}"
        );
        assert!(groups.shared.running().settled());
    }

    #[test]
    fn untracking_a_command_keeps_another_under_the_same_id() {
        let mut running = Running::default();
        let first = running.track(RECYCLED);
        let second = running.track(RECYCLED);

        running.untrack(first);

        assert_eq!(running.groups, [(second, RECYCLED)]);
    }

    #[test]
    fn a_stop_waits_for_a_command_still_starting_and_lets_none_start_after() {
        let groups = ProcessGroups::default();
        let starting = groups.reserve().unwrap();

        let stopped_while_starting = groups.stop_within(Duration::ZERO);
        drop(starting);

        assert!(!stopped_while_starting);
        assert!(groups.stop_within(Duration::ZERO));
        assert!(matches!(groups.reserve(), Err(ProcessError::Stopped)));
    }

    /// A spawn that outlasts the deadline: the call returns at it, the
    /// command counts as starting meanwhile, and once it has started the
    /// reaper alone kills and reaps it.
    #[test]
    fn a_spawn_past_the_deadline_is_left_to_the_reaper_to_kill() {
        let left = LeftRunning::new();
        let groups = ProcessGroups::default();
        let (release, gate) = mpsc::channel();
        *groups.shared.spawn_gate.lock().unwrap() = Some(gate);
        let reaped = groups.hearing_reaps();
        let (done, waiting) = mpsc::channel::<()>();
        let releasing = thread::spawn(move || {
            waiting.recv_timeout(WATCHDOG).ok();
            release.send(()).ok();
        });
        let called = Instant::now();

        let result = run_apart(
            shell(&left.leading(LONGER_THAN_THE_TEST)),
            SHORT_TIMEOUT,
            &groups,
        );

        let took = called.elapsed();
        let starting = groups.shared.running().starting;
        drop(done);
        releasing.join().unwrap();
        let status = reaped.recv_timeout(HEARD_WITHIN).expect(NEVER_REAPED);
        assert!(
            matches!(result, Err(ProcessError::Timeout(SHORT_TIMEOUT))),
            "{:?}",
            result.err()
        );
        assert!(took < WATCHDOG, "{took:?}");
        assert_eq!(starting, 1);
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(groups.stop_within(Duration::ZERO));
    }

    /// With [`MAX_IN_FLIGHT`] commands starting or running, a spawn that
    /// hangs among them, one more is refused at once, and is let start again
    /// once the hung one has started and ended.
    #[test]
    fn a_command_past_the_in_flight_limit_is_refused_until_one_ends() {
        let groups = ProcessGroups::default();
        let (release, gate) = mpsc::channel();
        *groups.shared.spawn_gate.lock().unwrap() = Some(gate);
        let reaped = groups.hearing_reaps();
        let hung = run_apart(sleeping(), SHORT_TIMEOUT, &groups);
        let reserved: Vec<Starting> = (1..MAX_IN_FLIGHT)
            .map(|_| groups.reserve().unwrap())
            .collect();

        let refused = run_apart(Command::new(SUCCEEDS), HELD_FOR, &groups);
        release.send(()).unwrap();
        let status = reaped.recv_timeout(HEARD_WITHIN).expect(NEVER_REAPED);
        let admitted = run_apart(Command::new(SUCCEEDS), HELD_FOR, &groups);
        drop(reserved);

        assert!(
            matches!(hung, Err(ProcessError::Timeout(SHORT_TIMEOUT))),
            "{:?}",
            hung.err()
        );
        assert!(
            matches!(refused, Err(ProcessError::Busy)),
            "{NOT_REFUSED}: {:?}",
            refused.err()
        );
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(admitted.unwrap().status.success());
        assert!(groups.stop_within(Duration::ZERO));
    }

    /// A command held just past the moment it is tracked counts once, so
    /// with it and the rest one short of [`MAX_IN_FLIGHT`], the last command
    /// the limit lets in is admitted and the one past it refused.
    #[test]
    fn a_command_tracked_counts_once_at_the_limit() {
        let groups = ProcessGroups::default();
        let (release, gate) = mpsc::channel();
        *groups.shared.track_gate.lock().unwrap() = Some(gate);
        let reserved: Vec<Starting> = (2..MAX_IN_FLIGHT)
            .map(|_| groups.reserve().unwrap())
            .collect();

        let (tracked, last_admitted, past) = thread::scope(|scope| {
            let running = scope.spawn(|| run_apart(sleeping(), WATCHDOG, &groups));
            let tracked = groups.running_within(HEARD_WITHIN).len();
            let last = groups.reserve();
            let past = groups.reserve();
            release.send(()).unwrap();
            let last_admitted = last.is_ok();
            drop((last, reserved));
            groups.stop_within(HEARD_WITHIN);
            running.join().unwrap().ok();
            (tracked, last_admitted, past)
        });

        assert_eq!(tracked, 1, "{STARTED}");
        assert!(last_admitted, "{LAST_REFUSED}");
        assert!(
            matches!(past, Err(ProcessError::Busy)),
            "{NOT_REFUSED}: {:?}",
            past.err()
        );
    }

    /// A reaper that panics before it sees its leader end kills it, and
    /// counts it, so a stop never says it ended.
    #[test]
    fn a_reaper_that_panics_kills_its_command_and_a_stop_never_says_it_ended() {
        let mut left = LeftRunning::new();
        let leading = shell(&left.leading(LONGER_THAN_THE_TEST));
        let groups = ProcessGroups::default();
        let (panic, gate) = mpsc::channel();
        *groups.shared.panic_gate.lock().unwrap() = Some(gate);

        let (said, result, ended) = thread::scope(|scope| {
            let running = scope.spawn(|| run_apart(leading, WATCHDOG, &groups));
            let said = left.said_within(HEARD_WITHIN);
            panic.send(()).unwrap();
            let result = running.join().unwrap();
            (said, result, left.ended_within(HEARD_WITHIN))
        });

        assert!(said.is_some(), "{STARTED}");
        assert!(
            matches!(result, Err(ProcessError::Wait(_))),
            "{:?}",
            result.err()
        );
        assert!(ended, "{NEVER_KILLED}");
        assert_eq!(groups.shared.running().abandoned, 1);
        let reserved: Vec<Starting> = (1..MAX_IN_FLIGHT)
            .map(|_| groups.reserve().unwrap())
            .collect();
        assert!(
            matches!(groups.reserve(), Err(ProcessError::Busy)),
            "{NOT_REFUSED}"
        );
        drop(reserved);
        assert!(!groups.stop_within(Duration::ZERO));
    }

    /// Whitespace after the line a command failed with, however much, never
    /// pushes that line out of the tail, while more said after it does.
    #[test]
    fn whitespace_after_the_last_line_keeps_it_in_the_tail() {
        let said = format!("{WHY_IT_FAILED}\n");
        let mut tail = Vec::new();
        keep_end(&mut tail, said.as_bytes());

        for _ in 0..STDERR_TAIL {
            keep_end(&mut tail, TRAILING_WHITESPACE);
        }
        let kept = tail.clone();
        keep_end(&mut tail, &[b'x'; STDERR_TAIL]);

        assert!(kept.starts_with(said.as_bytes()), "{kept:?}");
        assert_eq!(tail, [b'x'; STDERR_TAIL]);
    }

    /// Whitespace written on its own after chatter that fills the tail, the
    /// last line of it unended, still ends that line, so the line said next
    /// starts one of its own.
    #[test_case(b"chatter\n", b"chatter" ; "after_lines")]
    #[test_case(b"", b"x" ; "after_one_line")]
    #[test_case(b"50%\r", b"60%\r" ; "after_progress")]
    fn whitespace_after_a_full_tail_still_ends_its_line(lines: &[u8], last: &[u8]) {
        let mut chatter = lines.repeat(STDERR_TAIL / 2 / lines.len().max(1));
        while chatter.len() < STDERR_TAIL {
            chatter.extend_from_slice(last);
        }
        let said = format!("{WHY_IT_FAILED}\n");

        let tail = stderr_tail_of(&[&chatter, b"\n", said.as_bytes()]);

        let tail = String::from_utf8_lossy(&tail);
        assert_eq!(tail.lines().last(), Some(WHY_IT_FAILED), "{tail:?}");
        assert!(tail.len() <= STDERR_TAIL);
    }

    /// Whitespace with a line break in it, written on its own once the tail
    /// is full and already ends in whitespace that holds one, still has the
    /// line said next start a line of its own, with nothing before it.
    #[test_case(b"\n", b'y', STDERR_TAIL - 3, b"\r\n", b"\r\n" ; "after_crlf")]
    #[test_case(b"", b'x', STDERR_TAIL - 2, b"\n\r", b"\n" ; "after_a_break_and_a_return")]
    #[test_case(b"\n", b'y', STDERR_TAIL - 2, b"\n", b" \n" ; "space_then_a_break")]
    fn whitespace_with_a_break_after_a_full_tail_starts_the_next_line(
        before: &[u8],
        chatter: u8,
        chattered: usize,
        ended: &[u8],
        read: &[u8],
    ) {
        let filled = [before, &vec![chatter; chattered], ended].concat();
        let said = format!("{BRANCH_EXISTS}\n");

        let tail = stderr_tail_of(&[&filled, read, said.as_bytes()]);

        let tail = String::from_utf8_lossy(&tail);
        assert_eq!(
            tail.split('\n').nth_back(1),
            Some(BRANCH_EXISTS),
            "{tail:?}"
        );
        assert!(tail.len() <= STDERR_TAIL);
    }

    /// `/proc/self/stat` of a process: its ID is the first field, its
    /// session's the sixth.
    #[cfg(target_os = "linux")]
    #[test_case(run_apart, false ; "apart")]
    #[test_case(run_detached, true ; "detached")]
    fn only_a_detached_command_leads_a_session_of_its_own(
        run: fn(Command, Duration, &ProcessGroups) -> Result<Finished, ProcessError>,
        leads: bool,
    ) {
        let mut stat = Command::new(CAT);
        stat.arg(SELF_STAT);

        let finished = run(stat, HELD_FOR, &ProcessGroups::default()).unwrap();

        let stat = String::from_utf8(finished.stdout).unwrap();
        let fields: Vec<&str> = stat.split_whitespace().collect();
        assert_eq!(fields[STAT_PID] == fields[STAT_SESSION], leads, "{stat}");
    }

    /// Standard error past the limit keeps its head, and its last
    /// [`STDERR_TAIL`] bytes, where the command says why it failed.
    #[test]
    fn stderr_past_the_limit_keeps_its_tail() {
        let script = format!("head -c {PAST_THE_LIMIT} /dev/zero >&2; echo '{WHY_IT_FAILED}' >&2");

        let finished = run_apart(shell(&script), HELD_FOR, &ProcessGroups::default()).unwrap();

        let said = format!("{WHY_IT_FAILED}\n");
        let (chatter, end) = finished.stderr_tail.split_at(STDERR_TAIL - said.len());
        assert_eq!(finished.stderr.len(), OUTPUT_LIMIT);
        assert!(finished.stderr_truncated);
        assert_eq!(finished.stderr_tail.len(), STDERR_TAIL);
        assert_eq!(end, said.as_bytes());
        assert!(chatter.iter().all(|&byte| byte == 0));
    }

    /// A reaper that cannot see the leader end kills it and looks again,
    /// keeping it tracked until it sees it has exited.
    #[test]
    fn a_reaper_that_cannot_see_the_exit_kills_and_keeps_it_tracked_until_it_can() {
        let left = LeftRunning::new();
        let groups = ProcessGroups::default();
        groups
            .shared
            .failing_observations
            .store(FAILED_OBSERVATIONS, Ordering::SeqCst);

        let finished = run_apart(
            shell(&left.leading(LONGER_THAN_THE_TEST)),
            WATCHDOG,
            &groups,
        )
        .unwrap();

        assert_eq!(finished.status.signal(), Some(libc::SIGKILL));
        assert_eq!(groups.shared.failing_observations.load(Ordering::SeqCst), 0);
        assert_eq!(
            *groups.shared.untracked_unreaped.lock().unwrap(),
            Some(true),
            "{UNTRACKED_EARLY}"
        );
    }

    /// Past its timeout the call returns at once, while a leader the kill
    /// did not end stays tracked, so a stop says it still runs, until it
    /// has exited.
    #[test]
    fn a_leader_the_kill_leaves_running_stays_tracked_past_the_timeout() {
        let (groups, ignoring) = ProcessGroups::ignoring_kills();
        let (sent, returned) = mpsc::channel();

        let (returned, leader, tracked, stopped, ended) = thread::scope(|scope| {
            let groups = &groups;
            scope.spawn(move || {
                let called = Instant::now();
                let result = run_apart(sleeping(), SHORT_TIMEOUT, groups);
                sent.send((result.err(), called.elapsed())).unwrap();
            });
            let leader = *groups.running_within(HEARD_WITHIN).first().expect(STARTED);
            let returned = returned.recv_timeout(WATCHDOG);
            let tracked = groups.running_within(Duration::ZERO);
            let stopped = groups.stop_within(Duration::ZERO);
            drop(ignoring);
            let ended = groups.stop_within(HEARD_WITHIN);
            (returned, leader, tracked, stopped, ended)
        });

        let (error, took) = returned.unwrap();
        assert!(
            matches!(error, Some(ProcessError::Timeout(SHORT_TIMEOUT))),
            "{error:?}"
        );
        assert!(took < WATCHDOG, "{took:?}");
        assert_eq!(tracked, [leader]);
        assert!(!stopped);
        assert!(ended);
    }

    /// A process the leader left running holds the output: once the leader
    /// has exited, the call returns its status within the grace, saying the
    /// output was held open, and kills nothing.
    #[test]
    fn output_held_past_the_leaders_exit_is_cut_off_within_the_grace() {
        let mut left = LeftRunning::new();
        let sleep = format!("{SLEEP} {}", LEFT_RUNNING_FOR.as_secs());
        let groups = ProcessGroups::default();
        let called = Instant::now();

        let finished = run_apart(
            shell(&format!("{} &", left.running(&sleep))),
            HELD_FOR,
            &groups,
        )
        .unwrap();

        let took = called.elapsed();
        assert!(finished.status.success());
        assert!(finished.output_held_open);
        assert!(!finished.stdout_truncated && !finished.stderr_truncated);
        assert!(took < LEFT_RUNNING_FOR, "{took:?}");
        assert!(left.alive().is_some());
    }

    /// A writer in a session of its own keeps writing to the output once
    /// the leader has written past the limit and exited: the call returns,
    /// keeping no more than the limit, and reads no more once it has.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_detached_writer_is_cut_off_at_the_limit() {
        let left = LeftRunning::new();
        let script = format!(
            "setsid {} & head -c {} /dev/zero",
            left.running("yes"),
            OUTPUT_LIMIT + 1
        );
        let _watching = watchdog(left);
        let groups = ProcessGroups::default();
        let called = Instant::now();

        let finished = run_apart(shell(&script), HELD_FOR, &groups).unwrap();

        let took = called.elapsed();
        assert!(finished.status.success());
        assert_eq!(finished.stdout.len(), OUTPUT_LIMIT);
        assert!(finished.stdout_truncated);
        assert!(took < WATCHDOG, "{took:?}");
    }

    /// With `SIGCHLD` ignored the kernel reaps the leader: the call ends,
    /// saying it could not wait, and the command is no longer tracked. It
    /// runs in a process of its own, whose `SIGCHLD` it changes.
    #[test]
    fn a_leader_reaped_elsewhere_counts_as_ended() {
        if !runs_alone(REAPED_ELSEWHERE_TEST) {
            return;
        }
        // SAFETY: this process is the test's own, so ignoring SIGCHLD only
        // has the kernel reap its children.
        unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
        let groups = ProcessGroups::default();

        let result = run_apart(Command::new(SUCCEEDS), HELD_FOR, &groups);

        assert!(
            matches!(result, Err(ProcessError::Wait(_))),
            "{:?}",
            result.err()
        );
        assert!(groups.stop_within(Duration::ZERO));
    }
}
