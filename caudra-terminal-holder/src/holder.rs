//! The holder process: owns one terminal's pseudo terminal and shell, keeps
//! its output, and serves one client at a time over its socket.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::mem;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{self, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use libc::{c_int, pid_t};

use crate::dir::{log_path, secure_dir};
use crate::error::{Error, ProtocolError};
use crate::input::Inputs;
use crate::launch::{error_line, ready_line};
use crate::protocol::{Frame, Info, Size, VERSION, encode_output, split_frame};
use crate::ring::{RING_BYTES, Ring};
use crate::session::{SystemTable, signal_session};
use crate::spec::Spec;
#[cfg(target_os = "linux")]
use crate::sys::exited_unreaped;
use crate::sys::{
    Interest, become_terminal_session, effective_uid, executable, login_shell, open_pty, peer_uid,
    resize,
};

/// The environment variable that carries the client token to the holder.
pub(crate) const TOKEN_ENV: &str = "CAUDRA_TERMINAL_HOLDER_TOKEN";

/// Overrides [`EXIT_TTL`] in milliseconds, for tests.
#[cfg(debug_assertions)]
pub const EXIT_TTL_ENV: &str = "CAUDRA_TERMINAL_HOLDER_EXIT_TTL_MS";

/// How long a holder keeps a shell's exit that no client collected.
const EXIT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

const CHUNK_BYTES: usize = 64 * 1024;
/// Reads from the terminal per wait, so clients are served during a flood.
const MAX_CHUNKS_PER_WAIT: usize = 16;
/// Output owed to the client from which the holder stops reading the
/// terminal until the client caught up, so a flood waits in the terminal
/// rather than costing the client its connection.
const PAUSE_OUTBOUND: usize = 1024 * 1024;
/// Connections waiting to say hello, and connections being sent a last frame.
const MAX_WAITING: usize = 8;

const TICK: Duration = Duration::from_secs(1);
const EXIT_POLL: Duration = Duration::from_millis(20);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const FAREWELL_GRACE: Duration = Duration::from_secs(2);
/// How long a close waits for the session to end after the hangup, and
/// then how long it kills what is left.
const KILL_GRACE: Duration = Duration::from_millis(1_000);
const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

const SHELL_VARIABLE: &str = "SHELL";
const FALLBACK_SHELL: &str = "/bin/sh";
const LOGIN_PREFIX: &str = "-";
const LOGIN_SHELL: &str = "the login shell";

const SOCKET_MODE: u32 = 0o600;
const LOG_MODE: u32 = 0o600;
const MAX_LOG_BYTES: u64 = 64 * 1024;

const SIGNAL_EXIT_BASE: i32 = 128;
const UNKNOWN_EXIT: i32 = -1;

/// A holder to start: what it runs, and the environment its shell gets.
pub(crate) struct Launch {
    pub(crate) spec: Spec,
    environment: Vec<(OsString, OsString)>,
    exit_ttl: Duration,
}

impl Launch {
    /// Takes the token and the holder's own settings out of `environment`.
    pub(crate) fn parse(
        args: Vec<OsString>,
        mut environment: Vec<(OsString, OsString)>,
    ) -> Result<Self, Error> {
        let token = take_variable(&mut environment, TOKEN_ENV)
            .and_then(|token| token.into_string().ok())
            .unwrap_or_default();
        let exit_ttl = exit_ttl(&mut environment);
        Ok(Self {
            spec: Spec::from_args(args, token)?,
            environment,
            exit_ttl,
        })
    }
}

fn take_variable(environment: &mut Vec<(OsString, OsString)>, name: &str) -> Option<OsString> {
    let index = environment.iter().position(|(key, _)| key == name)?;
    Some(environment.swap_remove(index).1)
}

#[cfg(debug_assertions)]
fn exit_ttl(environment: &mut Vec<(OsString, OsString)>) -> Duration {
    take_variable(environment, EXIT_TTL_ENV)
        .and_then(|millis| millis.to_str()?.parse().ok())
        .map_or(EXIT_TTL, Duration::from_millis)
}

#[cfg(not(debug_assertions))]
fn exit_ttl(_: &mut Vec<(OsString, OsString)>) -> Duration {
    EXIT_TTL
}

/// Runs a holder in this process, which must be single-threaded, in a
/// session of its own and with stdio on /dev/null. Writes `ready <pid>` or
/// `error: ...` to `ready` once it listens. Returns the code to exit with.
pub(crate) fn run(launch: Launch, mut ready: impl Write) -> c_int {
    match Holder::start(launch) {
        Ok(mut holder) => {
            let answer = ready_line(holder.shell.id());
            if ready.write_all(answer.as_bytes()).is_err() {
                holder.log.line(format_args!("could not report ready"));
            }
            drop(ready);
            holder.run();
            libc::EXIT_SUCCESS
        }
        Err(error) => {
            ready.write_all(error_line(&error).as_bytes()).ok();
            libc::EXIT_FAILURE
        }
    }
}

/// Lifecycle lines in `<dir>/<id>.log`, best effort, emptied once they
/// would pass [`MAX_LOG_BYTES`].
struct Log {
    file: Option<File>,
    bytes: u64,
    id: u64,
    path: PathBuf,
}

impl Log {
    fn open(path: PathBuf, id: u64) -> Self {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(LOG_MODE)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .ok();
        let bytes = file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map_or(0, |metadata| metadata.len());
        let mut log = Self {
            file,
            bytes,
            id,
            path,
        };
        log.make_room(0);
        log
    }

    /// Empties the log when `more` bytes would take it past its bound.
    fn make_room(&mut self, more: u64) {
        if self.bytes + more > MAX_LOG_BYTES
            && let Some(file) = &self.file
            && file.set_len(0).is_ok()
        {
            self.bytes = 0;
        }
    }

    /// Removes the log of a holder that ended as it should, which has
    /// nothing left to diagnose.
    fn remove(&mut self) {
        self.file = None;
        fs::remove_file(&self.path).ok();
    }

    fn line(&mut self, message: fmt::Arguments) {
        if self.file.is_none() {
            return;
        }
        let line = format!("{} terminal {}: {message}\n", Timestamp::now(), self.id);
        self.make_room(line.len() as u64);
        if let Some(file) = &mut self.file
            && file.write_all(line.as_bytes()).is_ok()
        {
            self.bytes += line.len() as u64;
        }
    }
}

/// A connection with what it sent that is not handled yet and what it is
/// still owed.
struct Connection {
    stream: UnixStream,
    inbound: Vec<u8>,
    outbound: Vec<u8>,
}

impl Connection {
    fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            inbound: Vec::new(),
            outbound: Vec::new(),
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        while !self.outbound.is_empty() {
            match (&self.stream).write(&self.outbound) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(written) => drop(self.outbound.drain(..written)),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Reads what arrived. `false` at the end of the stream.
    fn fill(&mut self) -> io::Result<bool> {
        let mut buffer = [0; CHUNK_BYTES];
        match (&self.stream).read(&mut buffer) {
            Ok(0) => Ok(false),
            Ok(read) => {
                self.inbound.extend_from_slice(&buffer[..read]);
                Ok(true)
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }

    /// Writes what is owed, blocking up to [`FLUSH_TIMEOUT`].
    fn flush_blocking(mut self) -> io::Result<()> {
        self.stream.set_nonblocking(false)?;
        self.stream.set_write_timeout(Some(FLUSH_TIMEOUT))?;
        self.stream.write_all(&mem::take(&mut self.outbound))
    }
}

struct Client {
    connection: Connection,
    instance: String,
    exit_sent: bool,
}

/// A connection that must finish something before `deadline`: say hello,
/// or take its last frame.
struct Waiting {
    connection: Connection,
    deadline: Instant,
}

enum End {
    Delivered,
    Closed,
    Expired,
    Failed(io::Error),
}

struct Holder {
    spec: Spec,
    log: Log,
    listener: UnixListener,
    master: File,
    shell: Child,
    ring: Ring,
    size: Size,
    started_unix_ms: u64,
    exit_ttl: Duration,
    status: Option<ExitStatus>,
    master_open: bool,
    finished_at: Option<Instant>,
    input: Inputs,
    client: Option<Client>,
    /// The instance that attached last, which alone may resume.
    owner: Option<String>,
    greeting: Vec<Waiting>,
    leaving: Vec<Waiting>,
}

impl Holder {
    fn start(launch: Launch) -> Result<Self, Error> {
        let Launch {
            mut spec,
            environment,
            exit_ttl,
        } = launch;
        spec.socket = path::absolute(&spec.socket)?;
        let dir = spec
            .socket
            .parent()
            .unwrap_or(Path::new(path::MAIN_SEPARATOR_STR));
        secure_dir(dir)?;
        let mut log = Log::open(log_path(dir, spec.id), spec.id);
        let size = Size {
            cols: spec.cols,
            rows: spec.rows,
            pixel_width: 0,
            pixel_height: 0,
        };
        let (listener, master, shell) = match open_terminal(&spec, &size, environment) {
            Ok(parts) => parts,
            Err(error) => {
                log.line(format_args!("could not start: {error}"));
                return Err(error);
            }
        };
        let program = if spec.argv.is_empty() {
            LOGIN_SHELL.to_owned()
        } else {
            format!("{:?}", spec.argv)
        };
        log.line(format_args!(
            "started {program} as {} in {}",
            shell.id(),
            spec.cwd.display()
        ));
        // The shell has the working directory; the holder must not pin it.
        env::set_current_dir(path::MAIN_SEPARATOR_STR).ok();
        let started_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        Ok(Self {
            spec,
            log,
            listener,
            master,
            shell,
            ring: Ring::new(RING_BYTES),
            size,
            started_unix_ms,
            exit_ttl,
            status: None,
            master_open: true,
            finished_at: None,
            input: Inputs::default(),
            client: None,
            owner: None,
            greeting: Vec::new(),
            leaving: Vec::new(),
        })
    }

    fn run(&mut self) {
        let end = loop {
            self.reap();
            self.offer_exit();
            if self.expired() {
                break End::Expired;
            }
            match self.step() {
                Ok(None) => {}
                Ok(Some(end)) => break end,
                Err(error) => break End::Failed(error),
            }
        };
        match end {
            End::Delivered | End::Closed => self.log.remove(),
            End::Expired => self.log.line(format_args!(
                "no client collected the exit in {:?}, ending",
                self.exit_ttl
            )),
            End::Failed(error) => self.log.line(format_args!("failed: {error}")),
        }
        fs::remove_file(&self.spec.socket).ok();
    }

    /// The shell's exit code, once it exited and the terminal has no output
    /// left to give.
    fn exit_code(&self) -> Option<i32> {
        self.status.filter(|_| !self.master_open).map(exit_code)
    }

    fn reap(&mut self) {
        if self.status.is_none()
            && let Ok(Some(status)) = exited(&mut self.shell)
        {
            self.log
                .line(format_args!("shell exited with code {}", exit_code(status)));
            self.status = Some(status);
        }
        if self.finished_at.is_none() && self.exit_code().is_some() {
            self.finished_at = Some(Instant::now());
        }
    }

    fn offer_exit(&mut self) {
        let Some(code) = self.exit_code() else {
            return;
        };
        if let Some(client) = &mut self.client
            && !client.exit_sent
        {
            Frame::Exited(code).encode_into(&mut client.connection.outbound);
            client.exit_sent = true;
        }
    }

    fn expired(&self) -> bool {
        self.client.is_none()
            && self
                .finished_at
                .is_some_and(|at| at.elapsed() >= self.exit_ttl)
    }

    /// Waits once on every descriptor and serves what is ready.
    fn step(&mut self) -> io::Result<Option<End>> {
        let mut interest = Interest::default();
        if self.master_open {
            if !self.paused() {
                interest.read(&self.master);
            }
            if self.input.waiting() {
                interest.write(&self.master);
            }
        }
        interest.read(&self.listener);
        if let Some(client) = &self.client {
            interest.read(&client.connection.stream);
            if !client.connection.outbound.is_empty() {
                interest.write(&client.connection.stream);
            }
        }
        for waiting in self.greeting.iter().chain(&self.leaving) {
            interest.read(&waiting.connection.stream);
            if !waiting.connection.outbound.is_empty() {
                interest.write(&waiting.connection.stream);
            }
        }
        let timeout = if !self.master_open && self.status.is_none() {
            EXIT_POLL
        } else {
            TICK
        };
        interest.wait(timeout)?;

        if self.master_open && interest.readable(&self.master) {
            self.read_master();
        }
        if self.master_open && interest.writable(&self.master) {
            self.write_master();
        }
        if interest.readable(&self.listener) {
            self.accept();
        }
        self.serve_leaving(&interest);
        if let Some(end) = self.serve_greeting(&interest) {
            return Ok(Some(end));
        }
        Ok(self.serve_client(&interest))
    }

    /// Whether the client is owed so much output that the terminal waits.
    fn paused(&self) -> bool {
        self.client
            .as_ref()
            .is_some_and(|client| client.connection.outbound.len() >= PAUSE_OUTBOUND)
    }

    fn read_master(&mut self) {
        let mut buffer = [0; CHUNK_BYTES];
        for _ in 0..MAX_CHUNKS_PER_WAIT {
            if self.paused() {
                return;
            }
            match (&self.master).read(&mut buffer) {
                Ok(0) => {
                    self.master_open = false;
                    return;
                }
                Ok(read) => {
                    let offset = self.ring.end();
                    self.ring.push(&buffer[..read]);
                    if let Some(client) = &mut self.client {
                        encode_output(&mut client.connection.outbound, offset, &buffer[..read]);
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    self.master_open = false;
                    return;
                }
            }
        }
    }

    /// Writes the input that waits, and tells the client of each input
    /// written.
    fn write_master(&mut self) {
        let client = &mut self.client;
        let written = self.input.write(&self.master, |source, seq| {
            if let Some(client) = client {
                Frame::Written {
                    source: source.to_owned(),
                    seq,
                }
                .encode_into(&mut client.connection.outbound);
            }
        });
        if let Err(error) = written {
            self.log
                .line(format_args!("dropped input the terminal refused: {error}"));
            self.input.clear();
        }
    }

    fn accept(&mut self) {
        loop {
            let stream = match self.listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.log.line(format_args!("accept failed: {error}"));
                    return;
                }
            };
            match peer_uid(&stream) {
                Ok(uid) if uid == effective_uid() => {}
                Ok(uid) => {
                    self.log
                        .line(format_args!("refused a connection from uid {uid}"));
                    continue;
                }
                Err(error) => {
                    self.log.line(format_args!(
                        "refused a connection without credentials: {error}"
                    ));
                    continue;
                }
            }
            let Ok(connection) = Connection::new(stream) else {
                continue;
            };
            push_bounded(&mut self.greeting, connection, HELLO_TIMEOUT);
        }
    }

    /// Attaches the connections that said hello, and closes the terminal
    /// for one that asked to.
    fn serve_greeting(&mut self, interest: &Interest) -> Option<End> {
        for mut waiting in mem::take(&mut self.greeting) {
            let connection = &mut waiting.connection;
            if interest.readable(&connection.stream) && !connection.fill().unwrap_or(false) {
                continue;
            }
            match split_frame(&mut connection.inbound) {
                Ok(None) if Instant::now() < waiting.deadline => self.greeting.push(waiting),
                Ok(None) => self
                    .log
                    .line(format_args!("dropped a connection that never said hello")),
                Ok(Some(Frame::Hello {
                    instance,
                    resumes: true,
                    ..
                })) if self.owner.as_ref().is_some_and(|owner| *owner != instance) => {
                    self.refuse_stale(waiting.connection, instance)
                }
                Ok(Some(Frame::Hello {
                    instance, cursor, ..
                })) => self.attach(waiting.connection, instance, cursor),
                Ok(Some(Frame::Close)) => {
                    self.close(Some(waiting.connection));
                    return Some(End::Closed);
                }
                Ok(Some(Frame::Query)) => {
                    let mut connection = waiting.connection;
                    Frame::Info(self.info()).encode_into(&mut connection.outbound);
                    push_bounded(&mut self.leaving, connection, FAREWELL_GRACE);
                }
                Err(ProtocolError::OtherVersion(version)) => {
                    self.refuse(waiting.connection, version)
                }
                Ok(Some(_)) => self.log.line(format_args!(
                    "dropped a connection that did not start with hello"
                )),
                Err(error) => self.log.line(format_args!("dropped a connection: {error}")),
            }
        }
        None
    }

    fn attach(&mut self, mut connection: Connection, instance: String, cursor: u64) {
        self.owner = Some(instance.clone());
        match self.client.take() {
            Some(mut old) => {
                self.log.line(format_args!(
                    "client {} replaced by {instance}",
                    old.instance
                ));
                Frame::Replaced {
                    instance: instance.clone(),
                }
                .encode_into(&mut old.connection.outbound);
                push_bounded(&mut self.leaving, old.connection, FAREWELL_GRACE);
            }
            None => self.log.line(format_args!("client {instance} attached")),
        }
        Frame::Info(self.info()).encode_into(&mut connection.outbound);
        let (mut offset, parts) = self.ring.since(cursor);
        for chunk in parts.flat_map(|part| part.chunks(CHUNK_BYTES)) {
            encode_output(&mut connection.outbound, offset, chunk);
            offset += chunk.len() as u64;
        }
        self.client = Some(Client {
            connection,
            instance,
            exit_sent: false,
        });
    }

    /// Tells a client that resumes that another attached since it did.
    fn refuse_stale(&mut self, mut connection: Connection, instance: String) {
        let owner = self.owner.clone().unwrap_or_default();
        self.log.line(format_args!(
            "refused {instance} resuming, as {owner} attached since"
        ));
        Frame::Replaced { instance: owner }.encode_into(&mut connection.outbound);
        push_bounded(&mut self.leaving, connection, FAREWELL_GRACE);
    }

    fn refuse(&mut self, mut connection: Connection, version: u32) {
        self.log.line(format_args!(
            "refused a client speaking protocol version {version}"
        ));
        Frame::Refused {
            version: VERSION,
            reason: format!(
                "this terminal holder speaks protocol version {VERSION}, the client {version}"
            ),
        }
        .encode_into(&mut connection.outbound);
        push_bounded(&mut self.leaving, connection, FAREWELL_GRACE);
    }

    /// Sends leaving connections their last frames, discarding what they
    /// send, and drops each once it has them or its grace ran out.
    fn serve_leaving(&mut self, interest: &Interest) {
        let now = Instant::now();
        self.leaving.retain_mut(|waiting| {
            let connection = &mut waiting.connection;
            if interest.writable(&connection.stream) && connection.flush().is_err() {
                return false;
            }
            if interest.readable(&connection.stream) {
                let open = connection.fill().unwrap_or(false);
                connection.inbound.clear();
                if !open {
                    return false;
                }
            }
            !connection.outbound.is_empty() && now < waiting.deadline
        });
    }

    fn serve_client(&mut self, interest: &Interest) -> Option<End> {
        let client = self.client.as_mut()?;
        let connection = &mut client.connection;
        if interest.writable(&connection.stream)
            && let Err(error) = connection.flush()
        {
            return self.drop_client(format_args!("lost: {error}"));
        }
        if interest.readable(&connection.stream) {
            match connection.fill() {
                Ok(true) => {}
                Ok(false) => {
                    let delivered = client.exit_sent && connection.outbound.is_empty();
                    self.drop_client(format_args!("detached"));
                    return delivered.then_some(End::Delivered);
                }
                Err(error) => return self.drop_client(format_args!("lost: {error}")),
            }
        }
        while let Some(client) = &mut self.client {
            match split_frame(&mut client.connection.inbound) {
                Ok(None) => break,
                Ok(Some(frame)) => {
                    if let Some(end) = self.handle(frame) {
                        return Some(end);
                    }
                }
                Err(error) => {
                    return self.drop_client(format_args!("sent a malformed frame: {error}"));
                }
            }
        }
        if self.master_open {
            self.write_master();
        }
        None
    }

    fn drop_client(&mut self, reason: fmt::Arguments) -> Option<End> {
        if let Some(client) = self.client.take() {
            self.log
                .line(format_args!("client {} {reason}", client.instance));
        }
        None
    }

    fn handle(&mut self, frame: Frame) -> Option<End> {
        match frame {
            Frame::Input { source, seq, bytes } => {
                if self.master_open && self.input.take(source, seq, bytes).is_err() {
                    return self.drop_client(format_args!(
                        "sent more input than may wait for the terminal"
                    ));
                }
            }
            Frame::Resize(size) => match resize(&self.master, &size) {
                Ok(()) => self.size = size,
                Err(error) => self.log.line(format_args!("resize failed: {error}")),
            },
            Frame::Close => {
                self.close(None);
                return Some(End::Closed);
            }
            _ => return self.drop_client(format_args!("sent a frame out of turn")),
        }
        None
    }

    /// Ends every process in the shell's session, and reports the exit to
    /// the client and to `asking`, a connection that asked without
    /// attaching.
    fn close(&mut self, asking: Option<Connection>) {
        let session = self.shell.id() as pid_t;
        self.log.line(format_args!("closing session {session}"));
        let Ended { survived, unlisted } = end_session(session);
        if let Some(error) = unlisted {
            self.log.line(format_args!(
                "could not list processes, so only the shell was signalled: {error}"
            ));
        }
        if survived > 0 {
            self.log
                .line(format_args!("{survived} processes outlived their kill"));
        }
        if self.status.is_none() {
            self.status = exited(&mut self.shell).ok().flatten();
        }
        let code = self.status.map_or(UNKNOWN_EXIT, exit_code);
        let client = self.client.take().map(|client| client.connection);
        for mut connection in client.into_iter().chain(asking) {
            Frame::Exited(code).encode_into(&mut connection.outbound);
            if let Err(error) = connection.flush_blocking() {
                self.log
                    .line(format_args!("could not report the exit: {error}"));
            }
        }
    }

    fn info(&self) -> Info {
        Info {
            version: VERSION,
            id: self.spec.id,
            cwd: self.spec.cwd.clone(),
            command: self.spec.command.clone(),
            token: self.spec.token.clone(),
            cols: self.size.cols,
            rows: self.size.rows,
            pid: self.shell.id(),
            start: self.ring.start(),
            end: self.ring.end(),
            restore: self.ring.restore(),
            exit: self.exit_code(),
            started_unix_ms: self.started_unix_ms,
            inputs: self.input.marks(),
        }
    }
}

/// How [`end_session`] left a session.
struct Ended {
    survived: usize,
    /// Why the processes could not be listed, when they could not.
    unlisted: Option<io::Error>,
}

/// Hangs up on every process in `session`, kills those still running after
/// [`KILL_GRACE`] and again on every poll for as long again, as a process
/// may start another between two kills. The session is listed afresh for
/// every signal, so none reaches a process that left it.
fn end_session(session: pid_t) -> Ended {
    let mut unlisted = None;
    let mut signal = |signal| {
        let signalled = signal_session(&SystemTable, session, signal);
        unlisted = unlisted.take().or(signalled.unlisted);
        signalled.found
    };
    let mut running = signal(Some(libc::SIGHUP));
    for repeated in [None, Some(libc::SIGKILL)] {
        let deadline = Instant::now() + KILL_GRACE;
        while running > 0 && Instant::now() < deadline {
            thread::sleep(EXIT_POLL);
            running = signal(repeated);
        }
    }
    if running > 0 {
        thread::sleep(EXIT_POLL);
        running = signal(None);
    }
    Ended {
        survived: running,
        unlisted,
    }
}

/// The shell's status once it exited. Linux leaves it unreaped for as long
/// as the holder runs, so its process id, which names its session, is no
/// other process's while a close may signal the session.
#[cfg(target_os = "linux")]
fn exited(shell: &mut Child) -> io::Result<Option<ExitStatus>> {
    exited_unreaped(shell.id() as pid_t)
}

#[cfg(not(target_os = "linux"))]
fn exited(shell: &mut Child) -> io::Result<Option<ExitStatus>> {
    shell.try_wait()
}

fn push_bounded(waiting: &mut Vec<Waiting>, connection: Connection, grace: Duration) {
    if waiting.len() >= MAX_WAITING {
        waiting.remove(0);
    }
    waiting.push(Waiting {
        connection,
        deadline: Instant::now() + grace,
    });
}

fn open_terminal(
    spec: &Spec,
    size: &Size,
    environment: Vec<(OsString, OsString)>,
) -> Result<(UnixListener, File, Child), Error> {
    let listener = listen(&spec.socket)?;
    let started = open_pty(size)
        .and_then(|(master, slave)| Ok((master, spawn_shell(spec, environment, slave)?)));
    match started {
        Ok((master, shell)) => Ok((listener, master, shell)),
        Err(error) => {
            fs::remove_file(&spec.socket).ok();
            Err(error.into())
        }
    }
}

/// Binds `socket` for this user only, replacing a socket nothing listens on.
fn listen(socket: &Path) -> Result<UnixListener, Error> {
    match fs::symlink_metadata(socket) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            if UnixStream::connect(socket).is_ok() {
                return Err(Error::SocketInUse(socket.to_owned()));
            }
            fs::remove_file(socket)?;
        }
        Ok(_) => return Err(Error::NotASocket(socket.to_owned())),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, Permissions::from_mode(SOCKET_MODE))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn spawn_shell(
    spec: &Spec,
    environment: Vec<(OsString, OsString)>,
    slave: OwnedFd,
) -> io::Result<Child> {
    let mut command = match spec.argv.split_first() {
        Some((program, args)) => {
            let mut command = Command::new(program);
            command.args(args);
            command
        }
        None => {
            let shell = default_shell(&environment);
            let mut login = OsString::from(LOGIN_PREFIX);
            login.push(
                Path::new(&shell)
                    .file_name()
                    .unwrap_or(OsStr::new(FALLBACK_SHELL)),
            );
            let mut command = Command::new(&shell);
            command.arg0(login);
            command
        }
    };
    command
        .env_clear()
        .envs(environment)
        .current_dir(&spec.cwd)
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: `become_terminal_session` makes only async-signal-safe calls.
    unsafe { command.pre_exec(become_terminal_session) };
    command.spawn()
}

/// `$SHELL` when it names a program the user may run, else the user's
/// login shell, else [`FALLBACK_SHELL`], as `portable_pty` picks one.
fn default_shell(environment: &[(OsString, OsString)]) -> OsString {
    let runnable = |shell: &OsString| !shell.is_empty() && executable(Path::new(shell));
    environment
        .iter()
        .find(|(name, _)| name == SHELL_VARIABLE)
        .map(|(_, value)| value.clone())
        .filter(runnable)
        .or_else(|| login_shell().filter(runnable))
        .unwrap_or_else(|| FALLBACK_SHELL.into())
}

fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| SIGNAL_EXIT_BASE + signal))
        .unwrap_or(UNKNOWN_EXIT)
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        EXIT_TTL, EXIT_TTL_ENV, Launch, Log, MAX_LOG_BYTES, SHELL_VARIABLE, TOKEN_ENV,
        default_shell,
    };
    use crate::sys::executable;

    const TOKEN: &str = "secret";
    const LOG_ID: u64 = 3;
    const LOG_LINE: &str = "a line long enough to fill the log in a few thousand writes";
    const KEPT: (&str, &str) = ("TERM", "xterm-256color");
    const RUNNABLE_SHELL: &str = "/bin/sh";
    const MISSING_SHELL: &str = "/nonexistent/shell";

    fn launch(environment: &[(&str, &str)]) -> Launch {
        let args = [
            "--socket",
            "/tmp/1.sock",
            "--id",
            "1",
            "--cwd",
            "/",
            "--cols",
            "80",
            "--rows",
            "24",
        ];
        let environment = environment
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value)));
        Launch::parse(
            args.iter().map(OsString::from).collect(),
            environment.collect(),
        )
        .unwrap()
    }

    #[test]
    fn the_log_stays_within_its_bound_while_it_is_written() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("3.log");
        let mut log = Log::open(path.clone(), LOG_ID);
        let lines = 2 * MAX_LOG_BYTES as usize / LOG_LINE.len();

        for _ in 0..lines {
            log.line(format_args!("{LOG_LINE}"));
        }

        let bytes = fs::metadata(&path).unwrap().len();
        assert!(bytes > 0 && bytes <= MAX_LOG_BYTES, "{bytes}");
    }

    #[test_case(Some(RUNNABLE_SHELL), Some(RUNNABLE_SHELL) ; "runnable_shell_variable")]
    #[test_case(Some(MISSING_SHELL), None ; "missing_shell_variable")]
    #[test_case(Some(""), None ; "empty_shell_variable")]
    #[test_case(None, None ; "no_shell_variable")]
    fn default_shell_is_one_the_user_may_run(variable: Option<&str>, expected: Option<&str>) {
        let environment: Vec<(OsString, OsString)> = variable
            .map(|shell| (SHELL_VARIABLE.into(), shell.into()))
            .into_iter()
            .collect();

        let shell = default_shell(&environment);

        if let Some(expected) = expected {
            assert_eq!(shell, expected);
        }
        assert!(executable(Path::new(&shell)), "{shell:?}");
    }

    #[test_case(&[(TOKEN_ENV, TOKEN), KEPT], EXIT_TTL ; "default_ttl")]
    #[test_case(&[KEPT, (EXIT_TTL_ENV, "250"), (TOKEN_ENV, TOKEN)], Duration::from_millis(250) ; "overridden_ttl")]
    fn launch_takes_its_settings_out_of_the_shell_environment(
        environment: &[(&str, &str)],
        ttl: Duration,
    ) {
        let launch = launch(environment);
        assert_eq!(launch.spec.token, TOKEN);
        assert_eq!(launch.exit_ttl, ttl);
        assert_eq!(
            launch.environment,
            [(OsString::from(KEPT.0), OsString::from(KEPT.1))]
        );
    }
}
