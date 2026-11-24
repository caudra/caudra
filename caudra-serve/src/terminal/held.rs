//! Terminals that outlive the server: each runs in a holder process, which
//! a zygote forks, that keeps its pseudo terminal and the output it wrote.
//! The server attaches to the holder over its socket, and the next server on
//! the same state directory adopts it under the same id.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::iter;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_storage::StateDir;
use caudra_terminal_holder::{
    Error as HolderError, Event, HOLD_COMMAND, Info, Reader, Scope, Size, Spec, Writer,
    ZYGOTE_COMMAND, Zygote, connect, remove_stale_logs, socket_path, sockets,
    spawn as spawn_holder,
};
use portable_pty::{CommandBuilder, PtySize};
use tokio::sync::mpsc;

use super::{
    Backend, INPUT_THREAD, InputSources, JOIN_GRACE, OUTPUT_THREAD, Opens, QUEUED_ASKS,
    QUEUED_INPUT, START_SIZE, Scanner, Shared, Terminal, TerminalId, TerminalRefusal, Worker,
    for_a_page, lock, spawn, write_input,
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
const PRIVATE_DIR: u32 = 0o700;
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
/// hangup grace and kill, and room for the report.
const CLOSE_WAIT: Duration = Duration::from_secs(3);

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
}

/// The holders a server's terminals start in, and the zygote that forks
/// them, started with the first.
pub(super) struct Holding {
    dir: PathBuf,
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
    /// `None`, with a warning, when the holders' directory cannot be made.
    pub(super) fn new(holders: TerminalHolders) -> Option<Self> {
        let made = DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_DIR)
            .create(&holders.dir);
        let instance = made
            .map_err(|error| error.to_string())
            .and_then(|()| random_token().map_err(|error| error.to_string()));
        match instance {
            Ok(instance) => {
                let scope = Scope::detect();
                if let Some(scope) = &scope {
                    tracing::info!(
                        manager = ?scope.manager(),
                        "this server runs in a systemd service, so terminals start in systemd scopes of their own"
                    );
                }
                Some(Self {
                    dir: holders.dir,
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
        let environment: Vec<(OsString, OsString)> = program
            .iter_full_env_as_str()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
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
        let attached = connect(&spec.socket, &self.instance, 0)?;
        self.attach(id, attached, 0, node, left_running)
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
        let link = Arc::new(HeldLink {
            id,
            socket: socket_path(&self.dir, id.0),
            instance: Arc::clone(&self.instance),
            shutdown: Mutex::new(Some(writer.try_clone()?)),
            writer: Mutex::new(Some(writer)),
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
        shared.restart_at(info.start);
        if scan_from <= info.start {
            shared
                .output
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .scanner = scanner.take().map(|(_, scanner)| scanner);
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
            sources: InputSources::default(),
            opens: Arc::new(Opens::new()),
            asks: Mutex::new(Some(asked)),
            closed: AtomicBool::new(false),
        };
        let reading = Arc::clone(&link);
        let output = spawn(OUTPUT_THREAD, left_running, move || {
            read_held(&reading, reader, &shared, scanner);
        })?;
        let input = spawn(INPUT_THREAD, left_running, move || {
            write_input(HeldInput(link), || Ok(true), inputs);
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
    /// the zygote, and answers the others.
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

fn write_last_id(dir: &Path, id: u64) -> io::Result<()> {
    let partial = dir.join(LAST_ID_PARTIAL);
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(PRIVATE_FILE)
        .open(&partial)?
        .write_all(id.to_string().as_bytes())?;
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
    pub(super) fn writer(&self) -> MutexGuard<'_, Option<Writer>> {
        lock(&self.link.writer)
    }

    /// Whether another server attached to the holder in this one's place.
    pub(super) fn replaced(&self) -> bool {
        self.link.replaced.load(Ordering::Acquire)
    }

    /// Asks the holder to end the terminal's processes, and says whether
    /// it was asked.
    fn close(&self) -> bool {
        let Some(writer) = self.writer().as_mut().map(Writer::close) else {
            return false;
        };
        writer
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
    let asked = terminals
        .iter()
        .filter_map(|terminal| terminal.held())
        .filter(|held| held.close())
        .count();
    (asked, Instant::now() + CLOSE_WAIT)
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

/// This server's connection to a holder.
struct HeldLink {
    id: TerminalId,
    socket: PathBuf,
    instance: Arc<str>,
    /// `None` while the server attaches again, and once it let go.
    writer: Mutex<Option<Writer>>,
    /// The same connection, to end it while a write holds the writer.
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
        drop(lock(&self.writer).take());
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
    /// holder may still run, backing off between tries. `None` once the
    /// holder is gone, the tries ran out, or the server lets go.
    fn reattach(&self, cursor: u64) -> Option<Reader> {
        drop(lock(&self.writer).take());
        for (attempt, delay) in reattach_delays().enumerate() {
            if self.let_go_within(delay) {
                return None;
            }
            match connect(&self.socket, &self.instance, cursor) {
                Ok((reader, writer, info)) => {
                    let ending = lock(&self.ending);
                    if *ending {
                        writer.detach();
                        return None;
                    }
                    *lock(&self.shutdown) = writer.try_clone().ok();
                    *lock(&self.writer) = Some(writer);
                    drop(ending);
                    tracing::info!(
                        terminal = self.id.0,
                        attempt,
                        cursor,
                        start = info.start,
                        end = info.end,
                        "attached to a held terminal again"
                    );
                    return Some(reader);
                }
                Err(HolderError::Io(error)) if gone(&error) => {
                    tracing::debug!(terminal = self.id.0, %error, "a terminal holder is gone");
                    return None;
                }
                Err(error) => {
                    tracing::debug!(terminal = self.id.0, attempt, %error, "a terminal holder was not attached to again");
                }
            }
        }
        None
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
            Ok(Some(Event::Exited(code))) => break Ended::Exited(code),
            Ok(Some(Event::Replaced { instance })) => break Ended::Replaced(instance),
            hung_up => {
                if let Err(error) = hung_up {
                    tracing::debug!(terminal = link.id.0, %error, "a held terminal's connection failed");
                }
                if *lock(&link.ending) {
                    break Ended::LetGo;
                }
                match link.reattach(shared.end_offset()) {
                    Some(attached) => reader = attached,
                    None if *lock(&link.ending) => break Ended::LetGo,
                    None => break Ended::Lost,
                }
            }
        }
    };
    link.ended(&ended);
    shared.finish();
}

/// The holder's side of a terminal's input. Input the holder cannot take,
/// as while the server attaches again, is dropped, so the thread that
/// writes it never stops before the terminal closes.
struct HeldInput(Arc<HeldLink>);

impl Write for HeldInput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = match lock(&self.0.writer).as_mut() {
            Some(writer) => writer.input(bytes).map_err(|error| error.to_string()),
            None => Err(String::from("not attached")),
        };
        if let Err(error) = written {
            tracing::debug!(terminal = self.0.id.0, %error, "dropped input for a held terminal");
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, SystemTime};

    use caudra_terminal_holder::{
        Error as HolderError, Manager, Scope, Spec, log_path, socket_path,
    };
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Holding, LAST_ID_FILE, MAX_REATTACH, PRIVATE_FILE, REATTACH_ATTEMPTS, read_last_id,
        reattach_delays, write_last_id,
    };
    use crate::node::NodeChanges;
    use crate::terminal::Shared;

    const PERMISSION_BITS: u32 = 0o777;
    const KEPT_FROM: u64 = 1_000;
    const MORE: &[u8] = b"more";
    const SCRIPT_MODE: u32 = 0o700;
    const NO_LAUNCHER: &str = "/nonexistent/caudra";
    const REFUSAL: &str = "refused";
    const SYSTEMD_RUN_FAILS: &str = "#!/bin/sh\nexit 1\n";
    const HOLDER_REFUSES: &str = "#!/bin/sh\necho 'error: refused'\n";
    /// Past the week a holder's log stays after it ended abnormally.
    const LONG_AGO: Duration = Duration::from_secs(8 * 24 * 60 * 60);
    const ENDED_ALONE: u64 = 5;
    const ENDED_UNADOPTED: u64 = 6;
    static LEFT_RUNNING: AtomicUsize = AtomicUsize::new(0);

    /// Holders in `dir` whose scopes the script `systemd_run` starts.
    fn scoped(dir: &Path, systemd_run: &str) -> Holding {
        let script = dir.join("systemd-run");
        fs::write(&script, systemd_run).unwrap();
        fs::set_permissions(&script, Permissions::from_mode(SCRIPT_MODE)).unwrap();
        Holding {
            dir: dir.to_owned(),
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
        shared.restart_at(KEPT_FROM);
        shared.push_at(KEPT_FROM, before);

        shared.push_at(offset, MORE);

        assert_eq!(kept(&shared), expected);
    }

    #[test]
    fn output_wholly_in_the_ring_is_left_out() {
        let shared = Shared::new();
        shared.restart_at(KEPT_FROM);
        shared.push_at(KEPT_FROM, MORE);

        shared.push_at(KEPT_FROM, MORE);

        assert_eq!(kept(&shared), (KEPT_FROM, KEPT_FROM + MORE.len() as u64));
    }
}
