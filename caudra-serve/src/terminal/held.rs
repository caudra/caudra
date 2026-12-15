//! Terminals that outlive the server: each runs in a holder process, which
//! a zygote forks, that keeps its pseudo terminal and the output it wrote.
//! The server attaches to the holder over its socket, and the next server on
//! the same state directory adopts it under the same id.

use std::collections::VecDeque;
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::iter;
use std::mem;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_storage::StateDir;
use caudra_terminal_holder::{
    DirLock, Error as HolderError, Event, HOLD_COMMAND, Info, InputMark, Reader, Scope, Size, Spec,
    Writer, ZYGOTE_COMMAND, Zygote, close as close_holder, connect, lock_dir, reconnect,
    remove_stale_logs, socket_path, sockets, spawn as spawn_holder,
};
use portable_pty::{CommandBuilder, PtySize};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Bytes;

use super::acks::InputSource;
use super::{
    Backend, INPUT_THREAD, Input, InputSources, JOIN_GRACE, OUTPUT_THREAD, Opens, QUEUED_ASKS,
    QUEUED_INPUT, START_SIZE, Scanner, Shared, Terminal, TerminalId, TerminalRefusal, Worker,
    for_a_page, lock, spawn,
};
use crate::auth::random_token;
use crate::instance::SERVE_DIRECTORY;
use crate::node::NodeChanges;

/// Where `caudra serve` keeps its terminals' holders, in its own directory.
const SERVER_HOLDERS: &str = "terminals";
/// Where a node keeps its terminals' holders, apart from the server's.
const NODE_HOLDERS: &str = "node-terminals";
/// The last terminal id the holders' server handed out, so no id repeats
/// across restarts.
const LAST_ID_FILE: &str = "last-id";
const LAST_ID_PARTIAL: &str = "last-id.partial";
const PRIVATE_FILE: u32 = 0o600;
/// Where a holder and the zygote run, so neither pins a directory.
const ROOT_DIR: &str = "/";
/// Starts of a zygote one terminal tries before the holder is started on
/// its own: one that ended is started again once.
const ZYGOTE_STARTS: usize = 2;
const THROUGH_ZYGOTE: &str = "zygote";
const THROUGH_LAUNCHER: &str = "launcher";
/// Random characters that tell apart the scopes one server starts.
const SCOPE_TAG_CHARS: usize = 8;
const FIRST_REATTACH: Duration = Duration::from_millis(50);
const MAX_REATTACH: Duration = Duration::from_secs(2);
/// About ten seconds of tries to attach again to a holder the connection
/// to was lost, while the holder still listens.
const REATTACH_ATTEMPTS: usize = 10;
/// How long a close waits for holders to report their shell's exit: their
/// hangup grace, their kills for as long again, and room for the report.
const CLOSE_WAIT: Duration = Duration::from_secs(4);
/// Input sent to a holder that it did not say it wrote yet, past which no
/// more is sent: well below what a holder lets wait, so it never drops a
/// server for sending too much.
const MAX_UNCONFIRMED_INPUT: usize = 256 * 1024;
const ANOTHER_USES_IT: &str = "another server or node uses the directory";

/// Where a server's terminals run in holder processes that outlive it, so
/// the next server on the same state directory adopts them.
#[derive(Clone, Debug)]
pub struct TerminalHolders {
    dir: PathBuf,
}

impl TerminalHolders {
    /// `caudra serve`'s, `None` on an ephemeral state directory, whose
    /// terminals end with the server.
    pub fn of_server(state_dir: &StateDir) -> Option<Self> {
        Self::in_state(state_dir, SERVER_HOLDERS)
    }

    /// A node's, `None` on an ephemeral state directory.
    pub fn of_node(state_dir: &StateDir) -> Option<Self> {
        Self::in_state(state_dir, NODE_HOLDERS)
    }

    fn in_state(state_dir: &StateDir, name: &str) -> Option<Self> {
        (!state_dir.is_ephemeral()).then(|| Self {
            dir: state_dir.persistent_path().join(SERVE_DIRECTORY).join(name),
        })
    }

    /// Where the holders listen, which `caudra_terminal_holder::close_all`
    /// closes them in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum HeldError {
    #[error("the server cannot name the executable that starts terminal holders")]
    NoLauncher,
    #[error(transparent)]
    Holder(#[from] HolderError),
    #[error(transparent)]
    Refused(#[from] TerminalRefusal),
    #[error(
        "the terminal's holder started but the server could not attach to it, so it was closed: {0}"
    )]
    Unattached(Box<HeldError>),
}

/// The holders a server's terminals start in, and the zygote that forks
/// them, started with the first.
pub(super) struct Holding {
    dir: PathBuf,
    /// Keeps every other server and node out of the directory until this
    /// one leaves its terminals running.
    lock: Mutex<Option<DirLock>>,
    /// Names this server to its holders, which drop it once another server
    /// attaches.
    instance: Arc<str>,
    zygote: Mutex<Option<Zygote>>,
    /// The systemd scope holders start in while this server runs in a
    /// service, which kills them otherwise as it stops. `None` once
    /// `systemd-run` failed.
    scope: Mutex<Option<Scope>>,
}

/// What [`Holding::adopt`] found in the holders' directory.
pub(super) struct Adoption {
    pub terminals: Vec<Terminal>,
    pub found: usize,
    /// Sockets no holder listened on any more.
    pub removed: usize,
    /// Holders that refused this server, which run on.
    pub refused: usize,
    /// Old logs of holders that ended abnormally.
    pub stale_logs: usize,
    /// The highest id any server handed out.
    pub last_id: u64,
}

impl Holding {
    /// `None`, with a warning, when the holders' directory cannot be made
    /// private to this user, or another server or node uses it.
    pub(super) fn new(holders: TerminalHolders) -> Option<Self> {
        let locked = match lock_dir(&holders.dir) {
            Ok(Some(lock)) => Ok(lock),
            Ok(None) => Err(ANOTHER_USES_IT.to_owned()),
            Err(error) => Err(error.to_string()),
        };
        let instance = locked.and_then(|lock| {
            random_token()
                .map(|instance| (lock, instance))
                .map_err(|error| error.to_string())
        });
        match instance {
            Ok((lock, instance)) => {
                let scope = Scope::detect();
                if let Some(scope) = &scope {
                    tracing::info!(
                        manager = ?scope.manager(),
                        "this server runs in a systemd service, so terminals start in systemd scopes of their own"
                    );
                }
                Some(Self {
                    dir: holders.dir,
                    lock: Mutex::new(Some(lock)),
                    instance: instance.into(),
                    zygote: Mutex::default(),
                    scope: Mutex::new(scope),
                })
            }
            Err(error) => {
                tracing::warn!(
                    dir = %holders.dir.display(),
                    %error,
                    "terminals run in the server and end with it"
                );
                None
            }
        }
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Attaches to every holder in the directory, replaying all the output
    /// each kept, and removes the sockets no holder listens on and the old
    /// logs of holders that ended abnormally.
    pub(super) fn adopt(&self, node: NodeChanges, left_running: &'static AtomicUsize) -> Adoption {
        let found = sockets(&self.dir);
        let mut adoption = Adoption {
            terminals: Vec::new(),
            found: found.len(),
            removed: 0,
            refused: 0,
            stale_logs: 0,
            last_id: read_last_id(&self.dir),
        };
        for (id, socket) in found {
            adoption.last_id = adoption.last_id.max(id);
            let attached = connect(&socket, &self.instance, 0)
                .map_err(HeldError::from)
                .and_then(|attached| {
                    let scan_from = attached.2.end;
                    self.attach(
                        TerminalId(id),
                        attached,
                        scan_from,
                        node.clone(),
                        left_running,
                    )
                });
            match attached {
                Ok(terminal) => adoption.terminals.push(terminal),
                Err(HeldError::Holder(HolderError::Io(error))) if gone(&error) => {
                    if let Err(error) = fs::remove_file(&socket) {
                        tracing::debug!(terminal = id, %error, "a dead holder's socket stays");
                    }
                    adoption.removed += 1;
                }
                Err(error) => {
                    tracing::warn!(terminal = id, %error, "a terminal holder was not adopted and runs on");
                    adoption.refused += 1;
                }
            }
        }
        adoption.stale_logs = remove_stale_logs(&self.dir);
        adoption
    }

    /// Starts `program` in a holder for terminal `id` and attaches to it.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is one part of the terminal, as for an in-process start"
    )]
    pub(super) fn start(
        &self,
        launcher: Option<&Path>,
        id: TerminalId,
        cwd: &Path,
        command: Option<String>,
        mut program: CommandBuilder,
        node: NodeChanges,
        left_running: &'static AtomicUsize,
    ) -> Result<Terminal, HeldError> {
        let launcher = launcher
            .filter(|launcher| launcher.is_file())
            .ok_or(HeldError::NoLauncher)?;
        let token = for_a_page(&mut program)?;
        let spec = Spec {
            id: id.0,
            socket: socket_path(&self.dir, id.0),
            cwd: cwd.to_path_buf(),
            command,
            token,
            cols: START_SIZE.cols,
            rows: START_SIZE.rows,
            argv: program.get_argv().clone(),
        };
        let environment = environment_of(&program);
        let started = Instant::now();
        let (pid, through) = self.spawn(launcher, &spec, &environment)?;
        tracing::info!(
            terminal = id.0,
            pid,
            through,
            cwd = %cwd.display(),
            spawn_ms = started.elapsed().as_millis(),
            "held terminal started"
        );
        connect(&spec.socket, &self.instance, 0)
            .map_err(HeldError::from)
            .and_then(|attached| self.attach(id, attached, 0, node, left_running))
            .map_err(|error| {
                let closed = close_holder(&spec.socket);
                tracing::warn!(
                    terminal = id.0,
                    pid,
                    %error,
                    closed = closed.is_ok(),
                    "a held terminal started but was not attached to, so it was closed"
                );
                HeldError::Unattached(Box::new(error))
            })
    }

    /// Starts a holder through the zygote, starting it first when it is not
    /// running, once more when it ended, and on its own through the
    /// launcher when no zygote starts it. Says the shell's pid and how.
    fn spawn(
        &self,
        launcher: &Path,
        spec: &Spec,
        environment: &[(OsString, OsString)],
    ) -> Result<(u32, &'static str), HolderError> {
        {
            let mut zygote = lock(&self.zygote);
            for _ in 0..ZYGOTE_STARTS {
                if !zygote.as_mut().is_some_and(Zygote::alive) {
                    match self.start_zygote(launcher) {
                        Ok(started) => *zygote = Some(started),
                        Err(error) => {
                            tracing::warn!(%error, launcher = %launcher.display(), "no terminal zygote started");
                            *zygote = None;
                            break;
                        }
                    }
                }
                let Some(running) = zygote.as_mut() else {
                    break;
                };
                match running.spawn(spec, environment.iter().map(|(name, value)| (name, value))) {
                    Ok(pid) => return Ok((pid, THROUGH_ZYGOTE)),
                    Err(error) => {
                        tracing::warn!(zygote = running.pid(), %error, "the terminal zygote did not start a holder");
                        if !matches!(error, HolderError::NotStarted(_)) {
                            *zygote = None;
                        }
                        if matches!(error, HolderError::NoAnswerInTime) {
                            return Err(error);
                        }
                        if !matches!(error, HolderError::ZygoteEnded) {
                            break;
                        }
                    }
                }
            }
        }
        let pid = self.spawn_alone(launcher, spec, environment)?;
        Ok((pid, THROUGH_LAUNCHER))
    }

    /// Starts a zygote in a scope, or without one once that failed.
    fn start_zygote(&self, launcher: &Path) -> Result<Zygote, HolderError> {
        if let Some(scope) = self.scope() {
            match Zygote::start(zygote_command(launch_command(launcher, Some(&scope)))) {
                Ok(zygote) => return Ok(zygote),
                Err(error) => self.unscope(&error),
            }
        }
        Zygote::start(zygote_command(launch_command(launcher, None)))
    }

    /// Starts a holder on its own, in a scope unless `systemd-run` failed
    /// before or fails now.
    fn spawn_alone(
        &self,
        launcher: &Path,
        spec: &Spec,
        environment: &[(OsString, OsString)],
    ) -> Result<u32, HolderError> {
        if let Some(scope) = self.scope() {
            let command = hold_command(launch_command(launcher, Some(&scope)), environment);
            match spawn_holder(command, spec) {
                Err(error @ (HolderError::NoAnswer(_) | HolderError::Io(_))) => {
                    self.unscope(&error);
                }
                answered => return answered,
            }
        }
        spawn_holder(
            hold_command(launch_command(launcher, None), environment),
            spec,
        )
    }

    fn scope(&self) -> Option<Scope> {
        lock(&self.scope).clone()
    }

    /// Starts holders without a scope from now on, as `systemd-run` failed.
    fn unscope(&self, error: &HolderError) {
        if lock(&self.scope).take().is_some() {
            tracing::warn!(
                %error,
                "systemd-run did not start a scope for terminals, so they end when the service stops or restarts"
            );
        }
    }

    /// A terminal of the holder `attached` to, which reads requests to open
    /// a file from output at `scan_from` on.
    fn attach(
        &self,
        id: TerminalId,
        (reader, writer, info): (Reader, Writer, Info),
        scan_from: u64,
        node: NodeChanges,
        left_running: &'static AtomicUsize,
    ) -> Result<Terminal, HeldError> {
        tracing::info!(
            terminal = id.0,
            pid = info.pid,
            start = info.start,
            end = info.end,
            exit = info.exit,
            cols = info.cols,
            rows = info.rows,
            "attached to a held terminal"
        );
        let sources = Arc::new(InputSources::default());
        for mark in &info.inputs {
            sources.seed(&mark.source, mark.accepted, mark.written);
        }
        let link = Arc::new(HeldLink {
            id,
            socket: socket_path(&self.dir, id.0),
            instance: Arc::clone(&self.instance),
            shutdown: Mutex::new(Some(writer.try_clone()?)),
            sending: Mutex::new(Sending {
                writer: Some(writer),
                unconfirmed: VecDeque::new(),
                unconfirmed_bytes: 0,
                closed: false,
            }),
            room: Condvar::new(),
            sources: Arc::clone(&sources),
            ending: Mutex::new(false),
            ending_changed: Condvar::new(),
            replaced: AtomicBool::new(false),
        });
        let (asks, asked) = mpsc::channel(QUEUED_ASKS);
        let mut scanner = Some((scan_from, Scanner::new(info.token, asks)));
        let mut shared = Shared {
            node,
            ..Shared::new()
        };
        shared
            .screen
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .size = PtySize {
            cols: info.cols,
            rows: info.rows,
            ..START_SIZE
        };
        shared.restart_at(info.start, &info.restore);
        let output = shared
            .output
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        output.unseen_from(scan_from);
        if scan_from <= info.start {
            output.scanner = scanner.take().map(|(_, scanner)| scanner);
        }
        let shared = Arc::new(shared);
        let backend = Arc::new(Backend::Held(Held {
            link: Arc::clone(&link),
            threads: Mutex::default(),
        }));
        shared.attach(&backend);
        let (input, inputs) = mpsc::channel(QUEUED_INPUT);
        let terminal = Terminal {
            id,
            cwd: info.cwd,
            command: info.command,
            shared: Arc::clone(&shared),
            backend,
            input: Mutex::new(Some(input)),
            sources,
            opens: Arc::new(Opens::new()),
            asks: Mutex::new(Some(asked)),
            closed: AtomicBool::new(false),
            computer: None,
        };
        let reading = Arc::clone(&link);
        let output = spawn(OUTPUT_THREAD, left_running, move || {
            read_held(&reading, reader, &shared, scanner);
        })?;
        let input = spawn(INPUT_THREAD, left_running, move || {
            write_held(&link, inputs);
        })?;
        if let Some(held) = terminal.held() {
            *lock(&held.threads) = Some([output, input]);
        }
        Ok(terminal)
    }

    /// Writes `id` down as the last id handed out.
    pub(super) fn remember(&self, id: TerminalId) {
        if let Err(error) = write_last_id(&self.dir, id.0) {
            tracing::warn!(terminal = id.0, %error, "the last terminal id was not written down");
        }
    }

    /// Lets go of the held terminals among `terminals`, which run on, ends
    /// the zygote and lets go of the directory, and answers the others.
    pub(super) fn leave_running(&self, terminals: Vec<Arc<Terminal>>) -> Vec<Arc<Terminal>> {
        let (held, others): (Vec<_>, Vec<_>) = terminals
            .into_iter()
            .partition(|terminal| terminal.held().is_some());
        if !held.is_empty() {
            let left_running = detach_all(&held.iter().map(Arc::as_ref).collect::<Vec<_>>());
            tracing::info!(
                dir = %self.dir.display(),
                held = held.len(),
                left_running,
                "left held terminals running"
            );
        }
        drop(lock(&self.zygote).take());
        drop(lock(&self.lock).take());
        others
    }
}

/// A command that runs `launcher`, in a new `scope` when given one, with
/// only what `systemd-run` needs in its environment.
fn launch_command(launcher: &Path, scope: Option<&Scope>) -> Command {
    match scope {
        Some(scope) => scope.command(launcher, &scope_tag()),
        None => {
            let mut command = Command::new(launcher);
            command.env_clear();
            command
        }
    }
}

/// Random characters, so no scope's name repeats one a server before with
/// the same pid left running.
fn scope_tag() -> String {
    let mut random = random_token().unwrap_or_default();
    random.truncate(SCOPE_TAG_CHARS);
    random
}

fn zygote_command(mut launch: Command) -> Command {
    launch.arg(ZYGOTE_COMMAND).current_dir(ROOT_DIR);
    launch
}

fn hold_command(mut launch: Command, environment: &[(OsString, OsString)]) -> Command {
    launch
        .arg(HOLD_COMMAND)
        .envs(environment.iter().map(|(name, value)| (name, value)))
        .current_dir(ROOT_DIR);
    launch
}

/// The environment `program` runs with, every value as the OS holds it:
/// the server's own, less what `program` removes, and what it adds.
fn environment_of(program: &CommandBuilder) -> Vec<(OsString, OsString)> {
    let mut names: Vec<OsString> = env::vars_os().map(|(name, _)| name).collect();
    names.extend(
        program
            .iter_extra_env_as_str()
            .map(|(name, _)| OsString::from(name)),
    );
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter_map(|name| {
            let value = program.get_env(&name)?.to_owned();
            Some((name, value))
        })
        .collect()
}

/// Whether a connection failed as no holder listens at the socket.
fn gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    )
}

pub(super) fn holder_size(size: PtySize) -> Size {
    Size {
        cols: size.cols,
        rows: size.rows,
        pixel_width: size.pixel_width,
        pixel_height: size.pixel_height,
    }
}

fn read_last_id(dir: &Path) -> u64 {
    fs::read_to_string(dir.join(LAST_ID_FILE))
        .ok()
        .and_then(|written| written.trim().parse().ok())
        .unwrap_or_default()
}

/// Writes `id` to a file of its own, which a link put in its place cannot
/// redirect, and renames it over the last once on disk.
fn write_last_id(dir: &Path, id: u64) -> io::Result<()> {
    let partial = dir.join(LAST_ID_PARTIAL);
    match fs::remove_file(&partial) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE_FILE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&partial)?;
    file.write_all(id.to_string().as_bytes())?;
    file.sync_all()?;
    fs::rename(partial, dir.join(LAST_ID_FILE))
}

/// How long to wait before each try to attach again: doubling, up to
/// [`MAX_REATTACH`].
fn reattach_delays() -> impl Iterator<Item = Duration> {
    iter::successors(Some(FIRST_REATTACH), |delay| {
        Some(delay.saturating_mul(2).min(MAX_REATTACH))
    })
    .take(REATTACH_ATTEMPTS)
}

/// A terminal a holder keeps, and the threads that carry its output and
/// input.
pub(super) struct Held {
    link: Arc<HeldLink>,
    threads: Mutex<Option<[Worker; 2]>>,
}

impl Held {
    pub(super) fn sending(&self) -> MutexGuard<'_, Sending> {
        lock(&self.link.sending)
    }

    /// Whether another server attached to the holder in this one's place.
    pub(super) fn replaced(&self) -> bool {
        self.link.replaced.load(Ordering::Acquire)
    }

    /// Asks the holder to end the terminal's processes over a connection
    /// of its own, so no input waiting holds it up, and says whether it was
    /// asked.
    fn close(&self) -> bool {
        close_holder(&self.link.socket)
            .inspect_err(|error| {
                tracing::debug!(terminal = self.link.id.0, %error, "a terminal holder was not asked to close");
            })
            .is_ok()
    }

    /// Waits until the holder reported the exit or `closing` passed, then
    /// lets go of the holder and joins the threads, and says how many it
    /// left running.
    pub(super) fn end(&self, closing: Option<Instant>) -> usize {
        let Some([output, input]) = lock(&self.threads).take() else {
            self.link.let_go();
            return 0;
        };
        if let Some(closing) = closing {
            output.wait_by(closing);
        }
        self.link.let_go();
        let deadline = Instant::now() + JOIN_GRACE;
        [output, input]
            .into_iter()
            .map(|thread| usize::from(!thread.join_by(deadline)))
            .sum()
    }
}

/// Asks the holders of the held terminals among `terminals` to end their
/// processes. Says how many it asked, and until when to wait for them.
pub(super) fn close_held(terminals: &[&Terminal]) -> (usize, Instant) {
    let deadline = Instant::now() + CLOSE_WAIT;
    let asked = terminals
        .iter()
        .filter_map(|terminal| terminal.held())
        .filter(|held| held.close())
        .count();
    (asked, deadline)
}

/// Lets go of held terminals, which run on, and says how many threads it
/// left running.
pub(super) fn detach_all(terminals: &[&Terminal]) -> usize {
    terminals
        .iter()
        .map(|terminal| {
            terminal.closed.store(true, Ordering::Relaxed);
            drop(lock(&terminal.input).take());
            terminal.held().map_or(0, |held| held.end(None))
        })
        .sum()
}

/// What the server sends a holder: the connection while attached, and the
/// inputs sent that the holder did not say it wrote yet, which the next
/// connection sends again unless the holder took them.
pub(super) struct Sending {
    /// `None` while the server attaches again, and once it let go.
    writer: Option<Writer>,
    unconfirmed: VecDeque<Sent>,
    unconfirmed_bytes: usize,
    /// Set as the server lets go, after which nothing is sent.
    closed: bool,
}

/// An input sent to a holder.
struct Sent {
    source: Arc<InputSource>,
    seq: u64,
    bytes: Bytes,
}

impl Sending {
    pub(super) fn attached(&self) -> bool {
        self.writer.is_some()
    }

    pub(super) fn resize(&mut self, size: Size) -> Result<(), HolderError> {
        match &mut self.writer {
            Some(writer) => writer.resize(size).inspect_err(|_| self.lose()),
            None => Ok(()),
        }
    }

    /// Whether an input of `len` bytes may be sent now.
    fn has_room(&self, len: usize) -> bool {
        self.unconfirmed.is_empty() || self.unconfirmed_bytes + len <= MAX_UNCONFIRMED_INPUT
    }

    /// Sends `sent` while attached. A write that failed may have sent part
    /// of a frame, so the connection ends, and the reader attaches again.
    fn send(&mut self, sent: &Sent, terminal: TerminalId) {
        let Some(writer) = &mut self.writer else {
            return;
        };
        if let Err(error) = writer.input(sent.source.client(), sent.seq, &sent.bytes) {
            tracing::debug!(terminal = terminal.0, seq = sent.seq, %error, "an input did not reach a terminal holder; it is sent again once attached again");
            self.lose();
        }
    }

    fn lose(&mut self) {
        if let Some(writer) = self.writer.take() {
            writer.detach();
        }
    }

    /// Goes on over a new connection to the holder, which says what it
    /// took and wrote in `marks`: answers each input it wrote, and sends
    /// again each it never took.
    fn resume(&mut self, marks: &[InputMark], terminal: TerminalId) {
        let mark = |sent: &Sent| {
            marks
                .iter()
                .find(|mark| mark.source == sent.source.client())
        };
        for sent in mem::take(&mut self.unconfirmed) {
            let mark = mark(&sent);
            if mark.is_some_and(|mark| mark.written >= sent.seq) {
                self.unconfirmed_bytes -= sent.bytes.len();
                sent.source.wrote(sent.seq);
                continue;
            }
            if !mark.is_some_and(|mark| mark.accepted >= sent.seq) {
                self.send(&sent, terminal);
            }
            self.unconfirmed.push_back(sent);
        }
    }

    /// Answers input `seq` of `source`, which the holder wrote, and says
    /// whether this server sent it.
    fn written(&mut self, source: &str, seq: u64) -> bool {
        let Some(index) = self
            .unconfirmed
            .iter()
            .position(|sent| sent.seq == seq && sent.source.client() == source)
        else {
            return false;
        };
        for sent in self.unconfirmed.drain(..=index) {
            self.unconfirmed_bytes -= sent.bytes.len();
            if sent.seq == seq && sent.source.client() == source {
                sent.source.wrote(seq);
            }
        }
        true
    }
}

/// This server's connection to a holder.
struct HeldLink {
    id: TerminalId,
    socket: PathBuf,
    instance: Arc<str>,
    sending: Mutex<Sending>,
    /// Told as unconfirmed input is answered, and as the server lets go.
    room: Condvar,
    /// The pages that typed into the terminal, for inputs a server before
    /// sent that the holder answers now.
    sources: Arc<InputSources>,
    /// The same connection, to end it while a write holds the sender.
    shutdown: Mutex<Option<Writer>>,
    /// Set as the server lets go, after which it never attaches again.
    ending: Mutex<bool>,
    ending_changed: Condvar,
    replaced: AtomicBool,
}

/// How a server's hold on a terminal ended.
enum Ended {
    Exited(i32),
    Replaced(String),
    /// The holder hung up and could not be attached to again.
    Lost,
    LetGo,
}

impl HeldLink {
    /// Ends the connection, and with it the reader, and attaches no more.
    fn let_go(&self) {
        {
            let mut ending = lock(&self.ending);
            *ending = true;
            if let Some(shutdown) = lock(&self.shutdown).take() {
                shutdown.detach();
            }
        }
        self.ending_changed.notify_all();
        {
            let mut sending = lock(&self.sending);
            sending.closed = true;
            sending.writer = None;
            sending.unconfirmed.clear();
            sending.unconfirmed_bytes = 0;
        }
        self.room.notify_all();
    }

    /// Sends `input` once fewer inputs wait for the holder to write them
    /// than [`MAX_UNCONFIRMED_INPUT`], and keeps it until the holder says
    /// it wrote it. Says whether the server still holds the terminal.
    fn send(&self, input: Input) -> bool {
        let mut sending = lock(&self.sending);
        while !sending.closed && !sending.has_room(input.bytes.len()) {
            sending = self
                .room
                .wait(sending)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if sending.closed {
            return false;
        }
        let sent = Sent {
            source: input.source,
            seq: input.seq,
            bytes: input.bytes,
        };
        sending.send(&sent, self.id);
        sending.unconfirmed_bytes += sent.bytes.len();
        sending.unconfirmed.push_back(sent);
        true
    }

    /// Answers input `seq` of `source` the holder wrote: one this server
    /// sent, or one a server before it sent.
    fn written(&self, source: &str, seq: u64) {
        if lock(&self.sending).written(source, seq) {
            self.room.notify_all();
        } else if let Some(page) = self.sources.get(source) {
            page.wrote(seq);
        }
    }

    /// Waits `delay`, or less once the server lets go, and says whether it
    /// did.
    fn let_go_within(&self, delay: Duration) -> bool {
        let ending = lock(&self.ending);
        let (ending, _) = self
            .ending_changed
            .wait_timeout_while(ending, delay, |ending| !*ending)
            .unwrap_or_else(PoisonError::into_inner);
        *ending
    }

    /// Attaches again from `cursor` once the connection ended while the
    /// holder may still run, backing off between tries, then sends the
    /// input the holder never took and the terminal's `size`, which may
    /// have changed meanwhile. How the hold ended once the holder is gone,
    /// the tries ran out, another server attached meanwhile, or the server
    /// lets go.
    fn reattach(&self, cursor: u64, size: Size) -> Result<(Reader, Info), Ended> {
        lock(&self.sending).lose();
        for (attempt, delay) in reattach_delays().enumerate() {
            if self.let_go_within(delay) {
                return Err(Ended::LetGo);
            }
            match reconnect(&self.socket, &self.instance, cursor) {
                Ok((reader, writer, info)) => {
                    let ending = lock(&self.ending);
                    if *ending {
                        writer.detach();
                        return Err(Ended::LetGo);
                    }
                    *lock(&self.shutdown) = writer.try_clone().ok();
                    {
                        let mut sending = lock(&self.sending);
                        sending.writer = Some(writer);
                        sending.resume(&info.inputs, self.id);
                        if let Err(error) = sending.resize(size) {
                            tracing::debug!(terminal = self.id.0, %error, "a held terminal's size was not sent again");
                        }
                    }
                    self.room.notify_all();
                    drop(ending);
                    tracing::info!(
                        terminal = self.id.0,
                        attempt,
                        cursor,
                        start = info.start,
                        end = info.end,
                        "attached to a held terminal again"
                    );
                    return Ok((reader, info));
                }
                Err(HolderError::Replaced(instance)) => return Err(Ended::Replaced(instance)),
                Err(HolderError::Io(error)) if gone(&error) => {
                    tracing::debug!(terminal = self.id.0, %error, "a terminal holder is gone");
                    return Err(Ended::Lost);
                }
                Err(error) => {
                    tracing::debug!(terminal = self.id.0, attempt, %error, "a terminal holder was not attached to again");
                }
            }
        }
        Err(Ended::Lost)
    }

    fn ended(&self, ended: &Ended) {
        let terminal = self.id.0;
        match ended {
            Ended::Exited(code) => tracing::info!(terminal, code, "a held terminal exited"),
            Ended::Replaced(instance) => {
                self.replaced.store(true, Ordering::Release);
                tracing::warn!(
                    terminal,
                    by = instance,
                    "another server attached to a held terminal, so this one lets go of it"
                );
            }
            Ended::Lost => tracing::warn!(terminal, "lost a held terminal's holder"),
            Ended::LetGo => tracing::debug!(terminal, "let go of a held terminal"),
        }
        self.let_go();
    }
}

/// Copies the holder's output into the ring, attaching again when the
/// connection ends without an exit, then marks the terminal exited. Reads
/// requests to open a file once the output reaches the scanner's offset, so
/// those printed before this server attached are not asked again.
fn read_held(
    link: &HeldLink,
    mut reader: Reader,
    shared: &Shared,
    mut scanner: Option<(u64, Scanner)>,
) {
    let ended = loop {
        match reader.next_event() {
            Ok(Some(Event::Output { offset, bytes })) => {
                if scanner.as_ref().is_some_and(|(from, _)| offset >= *from) {
                    shared.output().scanner = scanner.take().map(|(_, scanner)| scanner);
                }
                shared.push_at(offset, &bytes);
            }
            Ok(Some(Event::Written { source, seq })) => link.written(&source, seq),
            Ok(Some(Event::Exited(code))) => break Ended::Exited(code),
            Ok(Some(Event::Replaced { instance })) => break Ended::Replaced(instance),
            hung_up => {
                if let Err(error) = hung_up {
                    tracing::debug!(terminal = link.id.0, %error, "a held terminal's connection failed");
                }
                if *lock(&link.ending) {
                    break Ended::LetGo;
                }
                let size = holder_size(shared.screen().size);
                match link.reattach(shared.end_offset(), size) {
                    Ok((attached, info)) => {
                        if info.start > shared.end_offset() {
                            shared.restart_at(info.start, &info.restore);
                        }
                        reader = attached;
                    }
                    Err(_) if *lock(&link.ending) => break Ended::LetGo,
                    Err(ended) => break ended,
                }
            }
        }
    };
    link.ended(&ended);
    shared.finish();
}

/// Sends each input to the holder until the server lets go. The page hears
/// of an input once the holder wrote it, and one sent while the server
/// attaches again is sent once attached.
fn write_held(link: &HeldLink, mut inputs: mpsc::Receiver<Input>) {
    while let Some(input) = inputs.blocking_recv() {
        if !link.send(input) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, SystemTime};

    use std::collections::VecDeque;
    use std::sync::Arc;

    use caudra_terminal_holder::{
        Error as HolderError, InputMark, Manager, Scope, Spec, log_path, socket_path,
    };
    use portable_pty::CommandBuilder;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio_tungstenite::tungstenite::Bytes;

    use super::{
        Holding, LAST_ID_FILE, LAST_ID_PARTIAL, MAX_REATTACH, PRIVATE_FILE, REATTACH_ATTEMPTS,
        Sending, Sent, TerminalHolders, environment_of, read_last_id, reattach_delays,
        write_last_id,
    };
    use crate::node::NodeChanges;
    use crate::terminal::acks::InputSources;
    use crate::terminal::{Attended, Shared, TerminalId};

    const PERMISSION_BITS: u32 = 0o777;
    const PATH_VARIABLE: &str = "PATH";
    const ADDED: (&str, &str) = ("CAUDRA_TEST_ADDED", "added");
    const KEPT_FROM: u64 = 1_000;
    const MORE: &[u8] = b"more";
    const ALTERNATE_SET: &[u8] = b"\x1b[?1049h";
    const SCRIPT_MODE: u32 = 0o700;
    const NO_LAUNCHER: &str = "/nonexistent/caudra";
    const REFUSAL: &str = "refused";
    const SYSTEMD_RUN_FAILS: &str = "#!/bin/sh\nexit 1\n";
    const HOLDER_REFUSES: &str = "#!/bin/sh\necho 'error: refused'\n";
    /// Past the week a holder's log stays after it ended abnormally.
    const LONG_AGO: Duration = Duration::from_secs(8 * 24 * 60 * 60);
    const PAGE: &str = "page";
    const TYPED: &[u8] = b"ls\n";
    const TERMINAL: TerminalId = TerminalId(1);
    const ENDED_ALONE: u64 = 5;
    const ENDED_UNADOPTED: u64 = 6;
    const LAST_ID: u64 = 42;
    const LINKED_TO: &str = "elsewhere";
    const UNTOUCHED: &str = "untouched";
    static LEFT_RUNNING: AtomicUsize = AtomicUsize::new(0);

    /// Holders in `dir` whose scopes the script `systemd_run` starts.
    fn scoped(dir: &Path, systemd_run: &str) -> Holding {
        let script = dir.join("systemd-run");
        fs::write(&script, systemd_run).unwrap();
        fs::set_permissions(&script, Permissions::from_mode(SCRIPT_MODE)).unwrap();
        Holding {
            dir: dir.to_owned(),
            lock: Mutex::default(),
            instance: "test".into(),
            zygote: Mutex::default(),
            scope: Mutex::new(Some(Scope::new(Manager::User, script))),
        }
    }

    fn spec(dir: &Path) -> Spec {
        Spec {
            id: 1,
            socket: socket_path(dir, 1),
            cwd: PathBuf::from("/"),
            command: None,
            token: String::new(),
            cols: 80,
            rows: 24,
            argv: Vec::new(),
        }
    }

    /// Inputs 1 to 3 of one page sent to a holder that is not attached.
    fn sent_three(sources: &InputSources) -> Sending {
        let source = sources.source(PAGE);
        let unconfirmed: VecDeque<Sent> = (1..=3)
            .map(|seq| Sent {
                source: Arc::clone(&source),
                seq,
                bytes: Bytes::from_static(TYPED),
            })
            .collect();
        Sending {
            writer: None,
            unconfirmed_bytes: unconfirmed.len() * TYPED.len(),
            unconfirmed,
            closed: false,
        }
    }

    fn unconfirmed(sending: &Sending) -> Vec<u64> {
        sending.unconfirmed.iter().map(|sent| sent.seq).collect()
    }

    #[test]
    fn a_holders_shell_gets_the_programs_environment() {
        let mut program = CommandBuilder::new_default_prog();
        program.env_remove(PATH_VARIABLE);
        program.env(ADDED.0, ADDED.1);

        let environment = environment_of(&program);

        assert!(environment.iter().all(|(name, _)| name != PATH_VARIABLE));
        assert!(
            environment
                .iter()
                .any(|(name, value)| name == ADDED.0 && value == ADDED.1)
        );
    }

    #[test]
    fn a_new_connection_answers_inputs_the_holder_wrote_and_keeps_the_rest() {
        let sources = InputSources::default();
        let mut sending = sent_three(&sources);

        sending.resume(
            &[InputMark {
                source: PAGE.into(),
                accepted: 2,
                written: 1,
            }],
            TERMINAL,
        );

        assert_eq!(unconfirmed(&sending), [2, 3]);
        assert_eq!(sending.unconfirmed_bytes, 2 * TYPED.len());
        assert_eq!(sources.source(PAGE).written(), 1);
    }

    #[test]
    fn an_input_written_answers_it_and_frees_its_room() {
        let sources = InputSources::default();
        let mut sending = sent_three(&sources);

        let ours = sending.written(PAGE, 2);
        let other = sending.written("another page", 3);

        assert!(ours && !other);
        assert_eq!(unconfirmed(&sending), [3]);
        assert_eq!(sending.unconfirmed_bytes, TYPED.len());
        assert_eq!(sources.source(PAGE).written(), 2);
    }

    #[test]
    fn adoption_removes_old_logs_of_holders_that_ended() {
        let dir = TempDir::new().unwrap();
        let holding = scoped(dir.path(), SYSTEMD_RUN_FAILS);
        drop(UnixListener::bind(socket_path(dir.path(), ENDED_UNADOPTED)).unwrap());
        for id in [ENDED_ALONE, ENDED_UNADOPTED] {
            File::create(log_path(dir.path(), id))
                .unwrap()
                .set_modified(SystemTime::now() - LONG_AGO)
                .unwrap();
        }

        let adoption = holding.adopt(NodeChanges::default(), &LEFT_RUNNING);

        assert_eq!((adoption.removed, adoption.stale_logs), (1, 2));
        for id in [ENDED_ALONE, ENDED_UNADOPTED] {
            assert!(!log_path(dir.path(), id).exists());
            assert!(!socket_path(dir.path(), id).exists());
        }
    }

    #[test]
    fn a_zygote_systemd_run_does_not_start_starts_without_a_scope() {
        let dir = TempDir::new().unwrap();
        let holding = scoped(dir.path(), SYSTEMD_RUN_FAILS);

        let started = holding.start_zygote(Path::new(NO_LAUNCHER));

        assert!(matches!(started, Err(HolderError::Io(_))));
        assert!(holding.scope().is_none());
    }

    #[test_case(SYSTEMD_RUN_FAILS, false ; "systemd_run_fails")]
    #[test_case(HOLDER_REFUSES, true ; "holder_refuses")]
    fn only_systemd_run_failing_drops_the_scope(systemd_run: &str, kept: bool) {
        let dir = TempDir::new().unwrap();
        let holding = scoped(dir.path(), systemd_run);

        let started = holding.spawn_alone(Path::new(NO_LAUNCHER), &spec(dir.path()), &[]);

        assert_eq!(holding.scope().is_some(), kept);
        if kept {
            assert!(matches!(started, Err(HolderError::NotStarted(reason)) if reason == REFUSAL));
        }
    }

    #[test]
    fn the_last_id_written_is_read_back_owner_only() {
        let dir = TempDir::new().unwrap();
        write_last_id(dir.path(), 41).unwrap();
        write_last_id(dir.path(), 42).unwrap();

        assert_eq!(read_last_id(dir.path()), 42);
        let mode = fs::metadata(dir.path().join(LAST_ID_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & PERMISSION_BITS, PRIVATE_FILE);
    }

    #[test]
    fn the_last_id_is_not_written_through_a_link_in_its_place() {
        let dir = TempDir::new().unwrap();
        let elsewhere = dir.path().join(LINKED_TO);
        fs::write(&elsewhere, UNTOUCHED).unwrap();
        symlink(&elsewhere, dir.path().join(LAST_ID_PARTIAL)).unwrap();

        write_last_id(dir.path(), LAST_ID).unwrap();

        assert_eq!(read_last_id(dir.path()), LAST_ID);
        assert_eq!(fs::read_to_string(elsewhere).unwrap(), UNTOUCHED);
    }

    /// One server or node holds the directory until it leaves its terminals
    /// running; another meanwhile runs its terminals itself.
    #[test]
    fn one_holding_uses_a_directory_at_a_time() {
        let dir = TempDir::new().unwrap();
        let holders = TerminalHolders {
            dir: dir.path().to_owned(),
        };

        let first = Holding::new(holders.clone()).unwrap();
        let second = Holding::new(holders.clone());
        first.leave_running(Vec::new());
        let third = Holding::new(holders);

        assert!(second.is_none());
        assert!(third.is_some());
    }

    #[test_case(None ; "missing")]
    #[test_case(Some("seven") ; "garbled")]
    fn an_unreadable_last_id_starts_from_none(written: Option<&str>) {
        let dir = TempDir::new().unwrap();
        if let Some(written) = written {
            fs::write(dir.path().join(LAST_ID_FILE), written).unwrap();
        }

        assert_eq!(read_last_id(dir.path()), 0);
    }

    #[test]
    fn reattaching_backs_off_to_a_bound() {
        let delays: Vec<_> = reattach_delays().collect();

        assert_eq!(delays.len(), REATTACH_ATTEMPTS);
        assert!(delays.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(delays.last(), Some(&MAX_REATTACH));
    }

    /// A page that reads a terminal adopted after its holder's output
    /// wrapped gets the modes the holder said, and redraws on the alternate
    /// screen they switch to.
    #[test]
    fn a_page_on_an_adopted_terminal_gets_the_modes_its_holder_said() {
        let shared = Shared::new();
        shared.restart_at(KEPT_FROM, ALTERNATE_SET);
        shared.push_at(KEPT_FROM, MORE);

        let (resume, _) = shared.resume(Some(0));

        assert_eq!(resume.from, KEPT_FROM);
        assert_eq!(resume.restore, ALTERNATE_SET);
        assert!(resume.redraw);
    }

    /// The holder's backlog went to the pages of the server before.
    #[test]
    fn only_output_after_an_adopted_holders_backlog_is_answered() {
        let shared = Arc::new(Shared::new());
        let backlog_end = KEPT_FROM + MORE.len() as u64;
        shared.restart_at(KEPT_FROM, &[]);
        shared.output().unseen_from(backlog_end);
        shared.push_at(KEPT_FROM, MORE);

        let (backlog, left) = shared.resume(Some(KEPT_FROM));
        drop(Attended::new(&shared, left));
        shared.push_at(backlog_end, MORE);
        let (after, _) = shared.resume(Some(KEPT_FROM));

        assert_eq!(backlog.unanswered, 0);
        assert_eq!(after.unanswered, MORE.len() as u64);
    }

    fn kept(shared: &Shared) -> (u64, u64) {
        let output = shared.output();
        (output.ring.start_offset(), output.ring.end_offset())
    }

    #[test_case(KEPT_FROM, &[], (KEPT_FROM, KEPT_FROM + 4) ; "replay_from_the_start_kept")]
    #[test_case(KEPT_FROM - 2, &[], (KEPT_FROM, KEPT_FROM + 2) ; "overlap_left_out")]
    #[test_case(KEPT_FROM + 10, &[], (KEPT_FROM + 10, KEPT_FROM + 14) ; "gap_restarts_the_ring")]
    #[test_case(KEPT_FROM + 4, MORE, (KEPT_FROM, KEPT_FROM + 8) ; "continues_after_earlier_output")]
    fn output_lands_at_its_offset(offset: u64, before: &[u8], expected: (u64, u64)) {
        let shared = Shared::new();
        shared.restart_at(KEPT_FROM, &[]);
        shared.push_at(KEPT_FROM, before);

        shared.push_at(offset, MORE);

        assert_eq!(kept(&shared), expected);
    }

    #[test]
    fn output_wholly_in_the_ring_is_left_out() {
        let shared = Shared::new();
        shared.restart_at(KEPT_FROM, &[]);
        shared.push_at(KEPT_FROM, MORE);

        shared.push_at(KEPT_FROM, MORE);

        assert_eq!(kept(&shared), (KEPT_FROM, KEPT_FROM + MORE.len() as u64));
    }
}
