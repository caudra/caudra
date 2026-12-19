//! Browser terminals: a shell on a pseudo terminal per terminal, run as the
//! server's user, or inside a computer, whose output a ring keeps for pages
//! to replay from any offset it still holds, over a WebSocket of its own.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::env;
use std::error::Error;
use std::ffi::OsString;
#[cfg(unix)]
use std::fs::File;
use std::future;
use std::io::{self, Read, Write};
#[cfg(all(unix, not(target_os = "macos")))]
use std::io::{PipeReader, PipeWriter};
use std::mem;
#[cfg(unix)]
use std::os::fd::{AsRawFd, BorrowedFd};
#[cfg(target_os = "macos")]
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path as FsPath, PathBuf};
#[cfg(unix)]
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::atomic::{AtomicU8, AtomicUsize};
#[cfg(unix)]
use std::sync::mpsc::{Receiver, channel};
#[cfg(unix)]
use std::sync::mpsc::{RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread;
#[cfg(unix)]
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
#[cfg(target_os = "linux")]
use caudra_computer::backend::{PtyJob, PtySpec as ComputerPtySpec};
use caudra_config::LinkService;
use caudra_files::fs::watch::Reach;
#[cfg(target_os = "linux")]
use caudra_storage::id::ComputerId;
use caudra_storage::id::SessionId;
use caudra_storage::paths::{NAMESPACE_ENV, active_app_dir_name};
#[cfg(unix)]
use caudra_terminal_holder::session::{SystemTable, signal_session};
use caudra_terminal_host::host_pane_variables;
use caudra_terminal_host::open_file::{OpenFile, TOKEN_VARIABLE};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead as SocketRead, AsyncWrite as SocketWrite};
use tokio::sync::{mpsc, watch};
use tokio::task::{self, JoinError};
use tokio::time;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Message};
use tokio_util::sync::CancellationToken;

use crate::acp_socket::{
    Handshake, SocketLimits, TOO_MANY_SOCKETS, accept_held, close_with, refusal_code, send,
    unless_stopped,
};
use crate::auth::{Principal, random_token};
use crate::link::{ChannelPolicy, PolicyAdmission, spawn_blocking};
use crate::node::{NodeChanges, NodeState};
use crate::removals::{Working, judged};
use crate::roots::Roots;

mod acks;
#[cfg(target_os = "linux")]
mod agent;
#[cfg(target_os = "linux")]
pub(crate) use agent::Printed;
mod boundary;
#[cfg(target_os = "linux")]
mod computer;
#[cfg(unix)]
mod held;
mod open;
mod screen;

use acks::{
    Hello, InputSource, InputSources, MAX_CLIENT_ID, Mode, PageControl, PageLink, QUEUED_PONGS,
};
use boundary::Boundaries;
#[cfg(target_os = "linux")]
use computer::InComputer;
#[cfg(unix)]
pub use held::TerminalHolders;
#[cfg(unix)]
use held::{Held, HeldError, Holding};
use open::{Opens, QUEUED_ASKS, Scanner};
pub(crate) use open::{TERMINALS_OFF, open_clicked};
use screen::{Pixels, Poll, Screen, Syncing};

pub(crate) const TERMINALS_PATH: &str = "/terminals";
pub(crate) const TERMINAL_PATH: &str = "/terminals/{id}";
pub(crate) const TERMINAL_TICKET_PATH: &str = "/terminals/{id}/ticket";
pub(crate) const TERMINAL_CONNECT_PATH: &str = "/terminals/{id}/connect";
pub(crate) const TERMINAL_OPEN_PATH: &str = "/terminals/{id}/open";
pub(crate) const TERMINAL_PROTOCOL: &str = "caudra.terminal";
const NO_TERMINAL_PROTOCOL: &str = "Ask for the caudra.terminal subprotocol\n";
const TERMINAL_TICKET_REFUSED: &str = "Open the socket with a fresh ticket from POST /api/n/<node>/terminals/<id>/ticket for this terminal, offered as a caudra.ticket.<ticket> subprotocol\n";
/// The cursor a page sends for output from now on.
const END_CURSOR: i64 = -1;
/// The output the server keeps of each terminal for pages to replay.
pub(crate) const RING_BYTES: usize = 2 * 1024 * 1024;
/// The most output one read off the terminal and one frame to a page take.
const CHUNK_BYTES: usize = 64 * 1024;
/// The largest message the server sends a page: a frame of output, or a
/// part of a frame of the screen.
const MAX_MESSAGE_BYTES: usize = size_of::<u8>() + CHUNK_BYTES;
/// Far more than one person keeps open, and each holds a process, a pseudo
/// terminal, its threads and a ring.
pub(crate) const MAX_TERMINALS: usize = 32;
/// The largest input frame a page may send. A page splits a paste into
/// frames of at most this.
pub(crate) const MAX_INPUT_BYTES: usize = 64 * 1024;
/// Input frames queued for a shell that does not read them yet, before the
/// socket stops reading the page.
const QUEUED_INPUT: usize = 64;
/// How long a hung-up shell and what it started get to exit before they are
/// killed, and how long a kill gets to land.
const KILL_GRACE: Duration = Duration::from_millis(1_000);
const EXIT_POLL: Duration = Duration::from_millis(20);
/// How long a close waits for a terminal's threads, and the server's stop for
/// the shells the reaper still waits on, before it leaves them running.
#[cfg(unix)]
const JOIN_GRACE: Duration = Duration::from_millis(2_000);
/// Threads of closed terminals still running from which no terminal starts
/// until some end. It refuses new terminals rather than caps the threads: a
/// close leaves at most two, and closes already under way still add theirs.
#[cfg(unix)]
const REFUSE_FROM_LEFT_RUNNING: usize = 8;
/// How often the reaper asks each shell it holds whether it exited.
#[cfg(unix)]
const REAP_POLL: Duration = Duration::from_millis(100);
/// How often a terminal asks its program to draw its screen again for pages
/// that lost theirs, at most.
const REDRAW_INTERVAL: Duration = Duration::from_secs(2);
/// How long a program gets to take the row a redraw takes away before it
/// gets it back, and how long the redraw then waits for the program to
/// write, at most.
const REDRAW_SETTLE: Duration = Duration::from_millis(100);
const REDRAW_WAIT: Duration = Duration::from_millis(500);
const START_SIZE: PtySize = PtySize {
    rows: 24,
    cols: 80,
    pixel_width: 0,
    pixel_height: 0,
};
const MAX_DIMENSION: u16 = 1_000;
/// How long after its first byte the page that comes first answers the
/// queries in output no page received: as long as fish waits for them.
const UNSEEN_ANSWER_WINDOW: Duration = Duration::from_secs(10);
const TERM_VARIABLE: &str = "TERM";
const TERM_VALUE: &str = "xterm-256color";
const COLORTERM_VARIABLE: &str = "COLORTERM";
const COLORTERM_VALUE: &str = "truecolor";
/// Tells Caudra's TUI it runs in a page, which draws iTerm2 inline images.
const WEB_TERMINAL_VARIABLE: &str = "CAUDRA_WEB_TERMINAL";
const WEB_TERMINAL_ON: &str = "1";
/// What systemd tells the processes of the service the server runs in,
/// which a terminal's programs are not.
const SERVICE_VARIABLES: [&str; 10] = [
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "SYSTEMD_EXEC_PID",
    "MANAGERPID",
    "NOTIFY_SOCKET",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
];
#[cfg(unix)]
const SHELL_VARIABLE: &str = "SHELL";
#[cfg(unix)]
const FALLBACK_SHELL: &str = "/bin/sh";
#[cfg(unix)]
const COMMAND_FLAG: &str = "-c";
#[cfg(windows)]
const SHELL_VARIABLE: &str = "COMSPEC";
#[cfg(windows)]
const FALLBACK_SHELL: &str = "cmd.exe";
#[cfg(windows)]
const COMMAND_FLAG: &str = "/C";
const SESSION_FLAG: &str = "--session";
/// What a terminal that resumes a session shows it runs.
const CAUDRA: &str = "caudra";
const NO_EXECUTABLE: &str =
    "the server cannot name the executable it runs, so no terminal opens a session";
/// What Linux appends to the executable's path once the file it ran from is
/// gone.
const DELETED_SUFFIX: &str = " (deleted)";
const OUTPUT_THREAD: &str = "caudra-terminal-output";
/// Lets go of terminals another server took, whose threads it joins.
const REPLACED_THREAD: &str = "caudra-terminal-replaced";
const INPUT_THREAD: &str = "caudra-terminal-input";
#[cfg(unix)]
const REAPER_THREAD: &str = "caudra-terminal-reaper";
#[cfg(unix)]
const NO_MASTER_FD: &str = "the pseudo terminal has no file descriptor";
/// Names the user event on a worker's kqueue that says the terminal closed.
#[cfg(target_os = "macos")]
const CANCEL_IDENT: libc::uintptr_t = 0;
#[cfg(windows)]
const WAIT_THREAD: &str = "caudra-terminal-wait";
/// The first byte of each binary frame to a page says what the rest is.
pub(crate) const CONTROL_TAG: u8 = 0x00;
pub(crate) const OUTPUT_TAG: u8 = 0x01;
/// The terminal exited and the page has all of its output.
pub(crate) const EXITED_CLOSE: u16 = 4404;
/// The page read so slowly that the ring dropped output it had not read.
/// It reconnects with its cursor.
pub(crate) const FELL_BEHIND_CLOSE: u16 = 4408;

const TERMINAL_HANDSHAKE: Handshake = Handshake {
    protocol: TERMINAL_PROTOCOL,
    no_protocol: NO_TERMINAL_PROTOCOL,
    ticket_refused: TERMINAL_TICKET_REFUSED,
};

/// Threads a close left running because they did not end in [`JOIN_GRACE`],
/// until they end.
#[cfg(unix)]
static LEFT_RUNNING: AtomicUsize = AtomicUsize::new(0);

#[cfg(unix)]
type Shell = Box<dyn Child + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct TerminalId(u64);

#[derive(Debug, thiserror::Error)]
pub(crate) enum TerminalRefusal {
    #[error("cwd must be an absolute path, not {}", .0.display())]
    RelativeCwd(PathBuf),
    #[error("cwd {} is not a directory on this machine", .0.display())]
    NoDirectory(PathBuf),
    #[error("cwd {} is outside the directories this machine lets a hub reach", .0.display())]
    OutsideRoots(PathBuf),
    #[error(
        "{MAX_TERMINALS} terminals are open, the most one server runs; close one and try again"
    )]
    TooMany,
    #[error("no terminal {0:?} runs on this server")]
    Unknown(TerminalId),
    #[error("terminal {0:?} is still starting; close it once it started")]
    Starting(TerminalId),
    #[error("the worktree {} is being removed, so no terminal starts in it", .0.display())]
    BeingRemoved(PathBuf),
    #[error("the server is stopping, so no terminal starts")]
    Stopping,
    #[error("cols and rows must each be from 1 to {MAX_DIMENSION}")]
    BadSize,
    #[error("resume must be a session id, not {0:?}")]
    BadSession(String),
    #[error("a terminal runs either a command or a resumed session, not both")]
    CommandAndResume,
    #[error(
        "the server cannot find the Caudra it started from, so no terminal opens a session; restart the server"
    )]
    NoExecutable,
    #[error("the terminal did not start: {0}")]
    Start(Box<dyn Error + Send + Sync>),
    #[cfg(target_os = "macos")]
    #[error("this machine cannot wait on a terminal's output, so the terminal did not start: {0}")]
    Unwatchable(io::Error),
    #[cfg(unix)]
    #[error(
        "the server lost the thread that collects the exit of closed terminals' shells; restart the server"
    )]
    NoReaper,
    #[cfg(unix)]
    #[error(
        "{REFUSE_FROM_LEFT_RUNNING} or more threads of closed terminals are still running; try again once they end, or restart the server"
    )]
    LeftRunning,
    #[error("the terminal did not resize: {0}")]
    Resize(Box<dyn Error + Send + Sync>),
    #[cfg(target_os = "linux")]
    #[error("terminal {} runs on this machine, not inside a computer", .0.0)]
    NotInComputer(TerminalId),
    #[cfg(target_os = "linux")]
    #[error("terminal {} closed", .0.0)]
    Closed(TerminalId),
    #[cfg(target_os = "linux")]
    #[error("keys are limited to {MAX_INPUT_BYTES} bytes at once")]
    InputTooLarge,
    #[error("terminal task: {0}")]
    Task(#[from] JoinError),
}

impl TerminalRefusal {
    fn start(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::Start(error.into())
    }

    pub(crate) fn status(&self) -> StatusCode {
        match self {
            Self::RelativeCwd(_)
            | Self::NoDirectory(_)
            | Self::BadSize
            | Self::BadSession(_)
            | Self::CommandAndResume => StatusCode::BAD_REQUEST,
            Self::OutsideRoots(_) => StatusCode::FORBIDDEN,
            #[cfg(target_os = "linux")]
            Self::NotInComputer(_) => StatusCode::FORBIDDEN,
            #[cfg(target_os = "linux")]
            Self::Closed(_) => StatusCode::CONFLICT,
            #[cfg(target_os = "linux")]
            Self::InputTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::TooMany => StatusCode::TOO_MANY_REQUESTS,
            Self::Unknown(_) => StatusCode::NOT_FOUND,
            Self::Starting(_) | Self::BeingRemoved(_) => StatusCode::CONFLICT,
            Self::Stopping => StatusCode::SERVICE_UNAVAILABLE,
            #[cfg(unix)]
            Self::NoReaper | Self::LeftRunning => StatusCode::SERVICE_UNAVAILABLE,
            #[cfg(target_os = "macos")]
            Self::Unwatchable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Start(_) | Self::Resize(_) | Self::Task(_) | Self::NoExecutable => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }
}

impl IntoResponse for TerminalRefusal {
    fn into_response(self) -> Response {
        let status = self.status();
        match self {
            #[cfg(unix)]
            Self::NoReaper => tracing::error!(error = %self, "terminal refused"),
            #[cfg(target_os = "macos")]
            Self::Unwatchable(_) => tracing::error!(error = %self, "terminal refused"),
            _ if status == StatusCode::INTERNAL_SERVER_ERROR => {
                tracing::error!(error = %self, "terminal route failed");
            }
            _ => {}
        }
        (status, self.to_string()).into_response()
    }
}

/// The last [`RING_BYTES`] of a terminal's output, and the offset of its end
/// in all the output the terminal wrote.
pub(crate) struct RingBuffer {
    bytes: VecDeque<u8>,
    capacity: usize,
    end_offset: u64,
}

impl RingBuffer {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            capacity,
            end_offset: 0,
        }
    }

    pub(crate) fn push(&mut self, output: &[u8]) {
        self.end_offset += output.len() as u64;
        let kept = &output[output.len().saturating_sub(self.capacity)..];
        let overflow = (self.bytes.len() + kept.len()).saturating_sub(self.capacity);
        self.bytes.drain(..overflow);
        self.bytes.extend(kept);
    }

    pub(crate) fn start_offset(&self) -> u64 {
        self.end_offset - self.bytes.len() as u64
    }

    pub(crate) fn end_offset(&self) -> u64 {
        self.end_offset
    }

    /// Empties the ring, whose output goes on from `offset`.
    #[cfg(unix)]
    fn restart_at(&mut self, offset: u64) {
        self.bytes.clear();
        self.end_offset = offset;
    }

    /// Appends `len` bytes from `cursor` to `into`. The caller keeps them
    /// within the ring.
    fn copy(&self, cursor: u64, len: usize, into: &mut Vec<u8>) {
        let from = usize::try_from(cursor - self.start_offset()).unwrap_or(usize::MAX);
        let until = from + len;
        let (front, back) = self.bytes.as_slices();
        if from < front.len() {
            into.extend_from_slice(&front[from..until.min(front.len())]);
        }
        if until > front.len() {
            into.extend_from_slice(&back[from.saturating_sub(front.len())..until - front.len()]);
        }
    }
}

struct Output {
    ring: RingBuffer,
    boundaries: Boundaries,
    /// Reads the requests to open a file, in a terminal a page started.
    scanner: Option<Scanner>,
    exited: bool,
    /// Raw and sync sockets that read the output.
    pages: usize,
    /// The output no page received, while no socket reads it.
    unseen: Option<Unseen>,
}

/// Output from `from` on, first written at `since`, if yet.
#[derive(Debug, PartialEq)]
struct Unseen {
    from: u64,
    since: Option<Instant>,
}

impl Unseen {
    /// Where the page that took this answers the queries of a replay up to
    /// `until`, when it is not too late to.
    fn answerable(&self, until: u64, now: Instant) -> Option<u64> {
        let since = self.since?;
        (self.from < until && now.saturating_duration_since(since) <= UNSEEN_ANSWER_WINDOW)
            .then_some(self.from)
    }
}

impl Output {
    /// Counts a page that reads output up to `until` from now on, and
    /// takes the unseen output for it. Answers what the page leaves
    /// unseen should it receive nothing more: what it took, or else the
    /// output after `until`, or after where unseen output was to start,
    /// which comes after `now`.
    fn attend(&mut self, until: u64, now: Instant) -> Unseen {
        self.pages += 1;
        match self.unseen.take() {
            Some(unseen) if unseen.since.is_some() => unseen,
            unseen => Unseen {
                from: unseen.map_or(until, |unseen| unseen.from.max(until)),
                since: Some(now),
            },
        }
    }

    /// Stops counting a page that received the output up to `seen_until`.
    /// After the last, what came after it is unseen, no earlier than the
    /// page's `left` says.
    fn release(&mut self, seen_until: u64, left: &Unseen) {
        self.pages = self.pages.saturating_sub(1);
        if self.pages > 0 {
            return;
        }
        let end = self.ring.end_offset();
        let from = seen_until.max(left.from);
        self.unseen = Some(Unseen {
            from,
            since: left.since.filter(|_| end > from),
        });
    }

    /// Counts only output from `from` on as unseen, as pages of an earlier
    /// server received what came before.
    #[cfg(unix)]
    fn unseen_from(&mut self, from: u64) {
        self.unseen = Some(Unseen { from, since: None });
    }

    /// Starts the unseen output's window at its first byte.
    fn wrote(&mut self) {
        let end = self.ring.end_offset();
        if let Some(unseen) = &mut self.unseen
            && unseen.since.is_none()
            && end > unseen.from
        {
            unseen.since = Some(Instant::now());
        }
    }
}

/// A page's socket on a terminal's output, counted until it drops.
struct Attended {
    shared: Arc<Shared>,
    /// The output the page received.
    seen_until: u64,
    left: Unseen,
}

impl Attended {
    fn new(shared: &Arc<Shared>, left: Unseen) -> Self {
        Self {
            shared: Arc::clone(shared),
            seen_until: left.from,
            left,
        }
    }
}

impl Drop for Attended {
    fn drop(&mut self) {
        self.shared.output().release(self.seen_until, &self.left);
    }
}

/// The screen the output drew, and the offset of the output it drew up to.
struct Drawn {
    screen: Screen,
    at: u64,
}

/// The terminal's screen while a sync socket shows it: an emulator costs
/// far more than the ring, so a terminal no sync socket shows has none.
struct Drawing {
    drawn: Option<Drawn>,
    /// Sync sockets that show the screen.
    watchers: usize,
    size: PtySize,
    pixels: Pixels,
}

/// What a page's socket reads at its cursor.
enum Reading {
    /// A frame of output, its tag first.
    Output(Vec<u8>),
    /// The ring dropped output at the cursor.
    Behind,
    /// Nothing more up to the limit read to.
    Idle { exited: bool },
}

/// One input message for the shell, the page that typed it, and its number,
/// which the writer reports to the page once written.
pub(crate) struct Input {
    bytes: Bytes,
    source: Arc<InputSource>,
    seq: u64,
}

/// Where a page resumes: replay from `from` up to `until`, then live output.
#[derive(Debug, PartialEq)]
pub(crate) struct Resume {
    pub from: u64,
    pub until: u64,
    /// The page's cursor is no longer in the ring, so it clears its screen,
    /// and the replay starts at a place outside any sequence.
    pub truncated: bool,
    /// What a truncated replay sends first: the modes at `from`.
    pub restore: Vec<u8>,
    /// The program shows the alternate screen, which the replay may lack
    /// most of, so it is asked to draw it again.
    pub redraw: bool,
    /// The bytes at the end of the replay that no page received, whose
    /// queries the page answers.
    pub unanswered: u64,
}

impl Resume {
    /// A replay of the ring from `from` up to `until`.
    fn within(from: u64, until: u64) -> Self {
        Self {
            from,
            until,
            truncated: false,
            restore: Vec::new(),
            redraw: false,
            unanswered: 0,
        }
    }
}

#[derive(Serialize)]
struct Resumed {
    cursor: u64,
    truncated: bool,
    unanswered: u64,
}

/// The output the reader thread writes and the sockets read, the screen it
/// draws, and the signals that wake them. The screen has a lock of its own,
/// never taken while the ring's is held, and raw sockets wake before the
/// emulator draws, so none waits on it.
struct Shared {
    output: Mutex<Output>,
    screen: Mutex<Drawing>,
    /// Raw sockets: the ring changed, or the terminal exited.
    changes: watch::Sender<()>,
    /// Sync sockets: the screen changed, and whether the terminal exited.
    screen_changes: watch::Sender<bool>,
    /// What a redraw resizes, while the terminal holds it.
    backend: OnceLock<Weak<Backend>>,
    redrawn: Mutex<Option<Instant>>,
    /// Told as the terminal exits.
    node: NodeChanges,
}

type Master = Mutex<Option<Box<dyn MasterPty + Send>>>;

impl Shared {
    fn new() -> Self {
        Self {
            output: Mutex::new(Output {
                ring: RingBuffer::new(RING_BYTES),
                boundaries: Boundaries::default(),
                scanner: None,
                exited: false,
                pages: 0,
                unseen: Some(Unseen {
                    from: 0,
                    since: None,
                }),
            }),
            screen: Mutex::new(Drawing {
                drawn: None,
                watchers: 0,
                size: START_SIZE,
                pixels: Pixels::default(),
            }),
            changes: watch::Sender::new(()),
            screen_changes: watch::Sender::new(false),
            backend: OnceLock::new(),
            redrawn: Mutex::new(None),
            node: NodeChanges::default(),
        }
    }

    fn output(&self) -> MutexGuard<'_, Output> {
        lock(&self.output)
    }

    fn attach(&self, backend: &Arc<Backend>) {
        if self.backend.set(Arc::downgrade(backend)).is_err() {
            tracing::debug!("a terminal's output was attached to a backend twice");
        }
    }

    fn screen(&self) -> MutexGuard<'_, Drawing> {
        lock(&self.screen)
    }

    /// Adds `output` to the ring and wakes raw sockets, then draws what of
    /// it the screen lacks, as a screen started from the ring meanwhile has
    /// some or all of it, and wakes sync sockets.
    fn push(&self, output: &[u8]) {
        let end = {
            let mut held = self.output();
            held.ring.push(output);
            held.boundaries.feed(output);
            if let Some(scanner) = &mut held.scanner {
                scanner.feed(output);
            }
            let start = held.ring.start_offset();
            held.boundaries.forget_before(start);
            held.wrote();
            held.ring.end_offset()
        };
        self.changes.send_replace(());
        if let Some(drawn) = &mut self.screen().drawn {
            let lacking = usize::try_from(end.saturating_sub(drawn.at))
                .map_or(output.len(), |lacking| lacking.min(output.len()));
            drawn.screen.feed(&output[output.len() - lacking..]);
            drawn.at = end;
        }
        self.screen_changes.send_modify(|_| {});
    }

    /// Resizes the screen, and answers the size it had.
    fn resize(&self, size: PtySize, pixels: Pixels) -> (PtySize, Pixels) {
        let mut drawing = self.screen();
        let previous = (
            mem::replace(&mut drawing.size, size),
            mem::replace(&mut drawing.pixels, pixels.clone()),
        );
        if let Some(drawn) = &mut drawing.drawn {
            drawn.screen.resize(size.rows, size.cols, pixels);
        }
        drop(drawing);
        self.screen_changes.send_modify(|_| {});
        previous
    }

    /// Keeps the screen drawn until the watch drops, starting it when no
    /// other sync socket shows it. Says whether the program should draw it
    /// again, and the number of the first pass-through item of the unseen
    /// output whose queries the socket's page answers.
    fn watch_screen(self: &Arc<Self>) -> (ScreenWatch, bool, Option<u64>) {
        let now = Instant::now();
        let mut drawing = self.screen();
        drawing.watchers += 1;
        let (left, redraw, unseen_queries) = if drawing.drawn.is_none() {
            self.start_screen(&mut drawing, now)
        } else {
            let mut output = self.output();
            let end = output.ring.end_offset();
            (output.attend(end, now), false, None)
        };
        (
            ScreenWatch(Attended::new(self, left)),
            redraw,
            unseen_queries,
        )
    }

    /// Draws a copy of what the ring holds from its first place outside any
    /// sequence, with the modes there, taken under a brief hold of the
    /// ring, with only the screen's lock held while it draws, for a page
    /// that attends from now on. Answers what the page leaves unseen,
    /// whether the ring lacks output of the alternate screen the program
    /// shows, and where the pass-through of the unseen output it took
    /// starts.
    fn start_screen(&self, drawing: &mut Drawing, now: Instant) -> (Unseen, bool, Option<u64>) {
        let (left, held, split, at, redraw) = {
            let mut output = self.output();
            let end = output.ring.end_offset();
            let left = output.attend(end, now);
            let ring = &output.ring;
            let start = output.boundaries.start(ring.start_offset());
            let mut held = start.restore;
            let restored = held.len();
            let len = usize::try_from(end - start.at).unwrap_or(RING_BYTES);
            ring.copy(start.at, len, &mut held);
            let split = left.answerable(end, now).map(|from| {
                usize::try_from(from.saturating_sub(start.at))
                    .map_or(held.len(), |unseen_at| restored + unseen_at)
                    .min(held.len())
            });
            let redraw = start.alternate && ring.start_offset() > 0;
            (left, held, split, end, redraw)
        };
        let mut screen = Screen::new(drawing.size.rows, drawing.size.cols, drawing.pixels.clone());
        let (seen, unseen) = held.split_at(split.unwrap_or(held.len()));
        screen.feed(seen);
        let unseen_queries = split.map(|_| screen.pending_end());
        screen.feed(unseen);
        drawing.drawn = Some(Drawn { screen, at });
        (left, redraw, unseen_queries)
    }

    fn finish(&self) {
        self.output().exited = true;
        self.changes.send_replace(());
        self.screen_changes.send_replace(true);
        self.node.terminals();
    }

    fn exited(&self) -> bool {
        self.output().exited
    }

    fn end_offset(&self) -> u64 {
        self.output().ring.end_offset()
    }

    /// A cursor of `None` asks for output from now on. One outside the ring
    /// replays what it holds from its first place outside any sequence.
    /// Counts the page as one that attends from now on, and answers what it
    /// leaves unseen too.
    fn resume(&self, cursor: Option<u64>) -> (Resume, Unseen) {
        let now = Instant::now();
        let mut output = self.output();
        let (start, end) = (output.ring.start_offset(), output.ring.end_offset());
        let left = output.attend(end, now);
        let mut resume = match cursor {
            None => Resume::within(end, end),
            Some(cursor) if (start..=end).contains(&cursor) => Resume::within(cursor, end),
            Some(_) => {
                let start = output.boundaries.start(start);
                Resume {
                    from: start.at,
                    until: end,
                    truncated: true,
                    restore: start.restore,
                    redraw: start.alternate,
                    unanswered: 0,
                }
            }
        };
        resume.unanswered = left
            .answerable(end, now)
            .map_or(0, |from| end.saturating_sub(from.max(resume.from)));
        (resume, left)
    }

    /// Asks the program to draw its screen again, as a program on the
    /// alternate screen does when its size changes: takes a row away, and
    /// gives it back once the program wrote or [`REDRAW_WAIT`] passed. At
    /// most once each [`REDRAW_INTERVAL`].
    async fn redraw(self: Arc<Self>) {
        {
            let mut redrawn = lock(&self.redrawn);
            if redrawn.is_some_and(|at| at.elapsed() < REDRAW_INTERVAL) {
                return;
            }
            *redrawn = Some(Instant::now());
        }
        let mut changes = self.changes.subscribe();
        let shrinking = Arc::clone(&self);
        let shrunk = task::spawn_blocking(move || {
            shrinking.resize_master(|size| PtySize {
                rows: if size.rows > 1 {
                    size.rows - 1
                } else {
                    size.rows + 1
                },
                ..size
            })
        });
        if !matches!(shrunk.await, Ok(true)) {
            return;
        }
        time::sleep(REDRAW_SETTLE).await;
        let _ = time::timeout(REDRAW_WAIT, changes.changed()).await;
        let _ = task::spawn_blocking(move || self.resize_master(|size| size)).await;
    }

    /// Resizes the pseudo terminal to `size` of the screen's, under the
    /// backend's lock as [`Terminal::resize`] does, so a page's resize
    /// meanwhile is never undone.
    fn resize_master(&self, size: impl FnOnce(PtySize) -> PtySize) -> bool {
        let Some(backend) = self.backend.get().and_then(Weak::upgrade) else {
            return false;
        };
        let mut resizing = backend.resizing();
        if !resizing.attached() {
            return false;
        }
        resizing
            .resize(size(self.screen().size))
            .inspect_err(|error| tracing::debug!(%error, "a terminal could not redraw"))
            .is_ok()
    }

    /// Adds output that starts at `offset` of all the terminal wrote,
    /// leaving out what the ring has, and keeping it from `offset` on when
    /// output before it is missing.
    #[cfg(unix)]
    fn push_at(&self, offset: u64, output: &[u8]) {
        let end = self.end_offset();
        if offset > end {
            self.restart_at(offset, &[]);
        }
        let had = usize::try_from(end.saturating_sub(offset)).unwrap_or(usize::MAX);
        if had < output.len() {
            self.push(&output[had..]);
        }
    }

    /// Forgets the output and the screen, keeping output from `offset` on,
    /// which starts in the modes and the sequence `restore` gives a reset
    /// xterm.
    #[cfg(unix)]
    fn restart_at(&self, offset: u64, restore: &[u8]) {
        {
            let mut output = self.output();
            output.ring.restart_at(offset);
            output.boundaries = Boundaries::starting_at(offset, restore);
        }
        let mut drawing = self.screen();
        let Drawing {
            drawn,
            size,
            pixels,
            ..
        } = &mut *drawing;
        if let Some(drawn) = drawn {
            let mut screen = Screen::new(size.rows, size.cols, pixels.clone());
            screen.feed(restore);
            *drawn = Drawn { screen, at: offset };
        }
    }

    fn read(&self, cursor: u64, limit: u64) -> Reading {
        let output = self.output();
        let ring = &output.ring;
        if cursor < ring.start_offset() {
            return Reading::Behind;
        }
        let until = ring.end_offset().min(limit);
        if cursor >= until {
            return Reading::Idle {
                exited: output.exited,
            };
        }
        let len = usize::try_from(until - cursor).map_or(CHUNK_BYTES, |len| len.min(CHUNK_BYTES));
        let mut frame = Vec::with_capacity(len + 1);
        frame.push(OUTPUT_TAG);
        ring.copy(cursor, len, &mut frame);
        Reading::Output(frame)
    }
}

/// A sync socket's hold on its terminal's screen, which lets go of the
/// screen before the socket stops counting as a page, so a page that comes
/// once none is left starts the screen afresh.
struct ScreenWatch(Attended);

impl Drop for ScreenWatch {
    fn drop(&mut self) {
        let mut drawing = self.0.shared.screen();
        drawing.watchers -= 1;
        if drawing.watchers == 0 {
            drawing.drawn = None;
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct OpenRequest {
    cwd: PathBuf,
    command: Option<String>,
    resume: Option<String>,
}

#[cfg(test)]
impl OpenRequest {
    pub(crate) fn new(cwd: PathBuf, command: Option<String>) -> Self {
        Self {
            cwd,
            command,
            resume: None,
        }
    }

    pub(crate) fn resuming(cwd: PathBuf, session: &str) -> Self {
        Self {
            cwd,
            command: None,
            resume: Some(session.to_owned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct TerminalInfo {
    pub id: TerminalId,
    /// In the computer's file system for a terminal inside one.
    pub cwd: PathBuf,
    pub command: Option<String>,
    pub exited: bool,
    /// The computer the terminal runs inside, `None` for one on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<String>,
}

/// A page's terminal in cells, and in CSS pixels as its renderer measured
/// it.
#[derive(Deserialize)]
pub(crate) struct TerminalSize {
    cols: u16,
    rows: u16,
    #[serde(flatten)]
    pixels: Pixels,
}

/// A shell on a pseudo terminal, in a session of its own, and the output it
/// wrote.
pub(crate) struct Terminal {
    id: TerminalId,
    cwd: PathBuf,
    command: Option<String>,
    shared: Arc<Shared>,
    backend: Arc<Backend>,
    /// Taken as the terminal closes, so the thread that writes its input
    /// hears of no more.
    input: Mutex<Option<mpsc::Sender<Input>>>,
    /// The pages that typed into it.
    sources: Arc<InputSources>,
    /// Which of its pages open the files its programs ask for.
    opens: Arc<Opens>,
    /// The requests to open a file read from its output, taken by the task
    /// that resolves them.
    asks: Mutex<Option<mpsc::Receiver<OpenFile>>>,
    closed: AtomicBool,
    computer: Option<Inside>,
}

/// The computer a terminal runs inside: the name it had when the terminal opened, and its ID,
/// which no other computer that later takes the name shares.
#[derive(Clone)]
pub(crate) struct Inside {
    pub name: String,
    #[cfg(target_os = "linux")]
    pub id: ComputerId,
    #[cfg(target_os = "linux")]
    pub boot: u64,
    /// The session whose agent opened the terminal, `None` for one a person opened.
    #[cfg(target_os = "linux")]
    pub opener: Option<String>,
}

/// Where a terminal's pseudo terminal lives.
enum Backend {
    /// In this server, which started the shell.
    Pty(Pty),
    /// In a holder process, which outlives this server.
    #[cfg(unix)]
    Held(Held),
    #[cfg(target_os = "linux")]
    Computer(InComputer),
}

/// A pseudo terminal this server opened, and what runs on it.
struct Pty {
    /// Taken on Windows once the shell exited, which closes the pseudo
    /// console so the reader gets what is left.
    master: Master,
    process: Process,
    /// Taken as the terminal closes, which ends the threads that read its
    /// output and write its input: a process that left the terminal's
    /// session may hold it open, and never read.
    #[cfg(unix)]
    workers: Mutex<Option<Workers>>,
}

/// A terminal's backend locked while its size changes, so a page's resize
/// and a redraw never undo each other.
enum Resizing<'a> {
    Pty(MutexGuard<'a, Option<Box<dyn MasterPty + Send>>>),
    #[cfg(unix)]
    Held(MutexGuard<'a, held::Sending>),
    #[cfg(target_os = "linux")]
    Computer(&'a InComputer),
}

impl Backend {
    fn resizing(&self) -> Resizing<'_> {
        match self {
            Self::Pty(pty) => Resizing::Pty(lock(&pty.master)),
            #[cfg(unix)]
            Self::Held(held) => Resizing::Held(held.sending()),
            #[cfg(target_os = "linux")]
            Self::Computer(computer) => Resizing::Computer(computer),
        }
    }
}

impl Resizing<'_> {
    /// Whether the terminal still has a size to set.
    fn attached(&self) -> bool {
        match self {
            Self::Pty(master) => master.is_some(),
            #[cfg(unix)]
            Self::Held(sending) => sending.attached(),
            #[cfg(target_os = "linux")]
            Self::Computer(computer) => computer.attached(),
        }
    }

    fn resize(&mut self, size: PtySize) -> Result<(), Box<dyn Error + Send + Sync>> {
        match self {
            Self::Pty(master) => match master.as_ref() {
                Some(master) => Ok(master.resize(size)?),
                None => Ok(()),
            },
            #[cfg(unix)]
            Self::Held(sending) => Ok(sending.resize(held::holder_size(size))?),
            #[cfg(target_os = "linux")]
            Self::Computer(computer) => {
                computer.resize(size);
                Ok(())
            }
        }
    }
}

impl Terminal {
    /// Starts `program` in `cwd` with the server's environment, a terminal
    /// type of its own, and nothing that names the terminal the server runs
    /// in.
    fn start(
        id: TerminalId,
        cwd: PathBuf,
        command: Option<String>,
        mut program: CommandBuilder,
        node: NodeChanges,
        #[cfg(unix)] reaper: Sender<Shell>,
        #[cfg(unix)] left_running: &'static AtomicUsize,
    ) -> Result<Self, TerminalRefusal> {
        let pair = native_pty_system()
            .openpty(START_SIZE)
            .map_err(TerminalRefusal::start)?;
        #[cfg(unix)]
        let (cancel, reader, writer) = watched(&*pair.master)?;
        #[cfg(windows)]
        let (reader, writer) = (
            pair.master
                .try_clone_reader()
                .map_err(TerminalRefusal::start)?,
            pair.master.take_writer().map_err(TerminalRefusal::start)?,
        );
        program.cwd(&cwd);
        let token = for_a_page(&mut program)?;
        let shell = pair
            .slave
            .spawn_command(program)
            .map_err(TerminalRefusal::start)?;
        drop(pair.slave);
        let (asks, asked) = mpsc::channel(QUEUED_ASKS);
        let mut shared = Shared {
            node,
            ..Shared::new()
        };
        shared
            .output
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .scanner = Some(Scanner::new(token, asks));
        let shared = Arc::new(shared);
        let (input, inputs) = mpsc::channel(QUEUED_INPUT);
        #[cfg(windows)]
        let process = Process::of(shell.as_ref(), &shared);
        #[cfg(unix)]
        let process = Process::of(shell, reaper);
        let backend = Arc::new(Backend::Pty(Pty {
            master: Mutex::new(Some(pair.master)),
            process,
            #[cfg(unix)]
            workers: Mutex::default(),
        }));
        shared.attach(&backend);
        let terminal = Self {
            id,
            cwd,
            command,
            shared: Arc::clone(&shared),
            backend: Arc::clone(&backend),
            input: Mutex::new(Some(input)),
            sources: Arc::default(),
            opens: Arc::new(Opens::new()),
            asks: Mutex::new(Some(asked)),
            closed: AtomicBool::new(false),
            computer: None,
        };
        #[cfg(unix)]
        {
            let output = spawn(OUTPUT_THREAD, left_running, move || {
                read_output(&reader.master, || reader.ready(), &shared);
            })?;
            let input = spawn(INPUT_THREAD, left_running, move || {
                write_input(&writer.master, || writer.ready(), inputs);
            })?;
            if let Some(pty) = terminal.pty() {
                *lock(&pty.workers) = Some(Workers {
                    cancel,
                    threads: [output, input],
                });
            }
        }
        #[cfg(windows)]
        {
            spawn(OUTPUT_THREAD, move || {
                read_output(reader, || Ok(true), &shared)
            })?;
            spawn(INPUT_THREAD, move || {
                write_input(writer, || Ok(true), inputs)
            })?;
            let mut shell = shell;
            spawn(WAIT_THREAD, move || {
                let Backend::Pty(pty) = &*backend;
                close_console(shell.wait(), &pty.master);
            })?;
        }
        tracing::info!(
            terminal = id.0,
            cwd = %terminal.cwd.display(),
            "terminal started"
        );
        tracing::debug!(
            terminal = id.0,
            command = terminal.command.as_deref(),
            "terminal command"
        );
        Ok(terminal)
    }

    fn info(&self) -> TerminalInfo {
        TerminalInfo {
            id: self.id,
            cwd: self.cwd.clone(),
            command: self.command.clone(),
            exited: self.shared.exited(),
            computer: self.computer.as_ref().map(|inside| inside.name.clone()),
        }
    }

    fn resize(&self, size: &TerminalSize) -> Result<(), TerminalRefusal> {
        let valid = 1..=MAX_DIMENSION;
        if !(valid.contains(&size.cols) && valid.contains(&size.rows) && size.pixels.valid()) {
            return Err(TerminalRefusal::BadSize);
        }
        let mut resizing = self.backend.resizing();
        if !resizing.attached() {
            return Ok(());
        }
        let pty_size = PtySize {
            rows: size.rows,
            cols: size.cols,
            pixel_width: size.pixels.pixel_width.round() as u16,
            pixel_height: size.pixels.pixel_height.round() as u16,
        };
        let (previous, previous_pixels) = self.shared.resize(pty_size, size.pixels.clone());
        resizing.resize(pty_size).map_err(|error| {
            self.shared.resize(previous, previous_pixels);
            TerminalRefusal::Resize(error)
        })
    }

    fn pty(&self) -> Option<&Pty> {
        match &*self.backend {
            Backend::Pty(pty) => Some(pty),
            #[cfg(unix)]
            Backend::Held(_) => None,
            #[cfg(target_os = "linux")]
            Backend::Computer(_) => None,
        }
    }

    #[cfg(unix)]
    fn held(&self) -> Option<&Held> {
        match &*self.backend {
            Backend::Held(held) => Some(held),
            Backend::Pty(_) => None,
            #[cfg(target_os = "linux")]
            Backend::Computer(_) => None,
        }
    }
}

impl Drop for Terminal {
    /// Kills what the terminal still runs when it goes without a close, as
    /// when the server unwinds from a panic. A holder's terminal runs on.
    fn drop(&mut self) {
        if *self.closed.get_mut() {
            return;
        }
        #[cfg(unix)]
        if self.held().is_some() {
            held::detach_all(&[&*self]);
            return;
        }
        close_all(&[&*self]);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts a thread that counts in `left_running` while a close leaves it
/// running.
#[cfg(unix)]
fn spawn(
    name: &str,
    left_running: &'static AtomicUsize,
    run: impl FnOnce() + Send + 'static,
) -> Result<Worker, TerminalRefusal> {
    let (ending, ended) = channel();
    let fate = Arc::new(Fate {
        state: AtomicU8::new(Fate::RUNS),
        left_running,
    });
    let running = Running {
        _ending: ending,
        fate: Arc::clone(&fate),
    };
    let thread = thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _running = running;
            run();
        })
        .map_err(TerminalRefusal::start)?;
    Ok(Worker {
        thread,
        ended,
        fate,
    })
}

/// On Windows a terminal's threads end with its pseudo console, and none is
/// waited for.
#[cfg(windows)]
fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> Result<(), TerminalRefusal> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(run)
        .map(drop)
        .map_err(TerminalRefusal::start)
}

/// A thread of the terminals', and the channel its end, a panic included,
/// disconnects, so a close waits for it no longer than it means to.
#[cfg(unix)]
struct Worker {
    thread: JoinHandle<()>,
    ended: Receiver<()>,
    fate: Arc<Fate>,
}

/// Whether a thread of the terminals' runs, was left running by a close, or
/// ended, so its count of threads left running holds only those that run.
#[cfg(unix)]
struct Fate {
    state: AtomicU8,
    left_running: &'static AtomicUsize,
}

#[cfg(unix)]
impl Fate {
    const RUNS: u8 = 0;
    const LEFT: u8 = 1;
    const ENDED: u8 = 2;

    /// Counts the thread as left running unless it ended, and says whether
    /// it was. The count rises first, so the thread's end never takes it
    /// below zero.
    fn leave(&self) -> bool {
        self.left_running.fetch_add(1, Ordering::AcqRel);
        let left = self
            .state
            .compare_exchange(Self::RUNS, Self::LEFT, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if !left {
            self.left_running.fetch_sub(1, Ordering::AcqRel);
        }
        left
    }

    fn end(&self) {
        if self.state.swap(Self::ENDED, Ordering::AcqRel) == Self::LEFT {
            self.left_running.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// What a thread of the terminals' holds while it runs: its end, a panic
/// included, takes it out of the count of threads left running, then
/// disconnects the channel a close waits on.
#[cfg(unix)]
struct Running {
    _ending: Sender<()>,
    fate: Arc<Fate>,
}

#[cfg(unix)]
impl Drop for Running {
    fn drop(&mut self) {
        self.fate.end();
    }
}

#[cfg(unix)]
impl Worker {
    /// Waits until the thread ended or `deadline` passed.
    fn wait_by(&self, deadline: Instant) {
        let _ = self
            .ended
            .recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }

    /// Joins the thread once it ends, or leaves it running once `deadline`
    /// passed and says so. Says whether it ended.
    fn join_by(self, deadline: Instant) -> bool {
        let name = self.thread.thread().name().unwrap_or_default().to_owned();
        let waited = self
            .ended
            .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        if matches!(waited, Err(RecvTimeoutError::Timeout)) && self.fate.leave() {
            tracing::warn!(
                thread = name,
                left_running = self.fate.left_running.load(Ordering::Acquire),
                grace_ms = JOIN_GRACE.as_millis(),
                "a terminal's thread did not end in time and is left running"
            );
            return false;
        }
        if self.thread.join().is_err() {
            tracing::warn!(thread = name, "a terminal's thread panicked");
        }
        true
    }
}

fn shell() -> OsString {
    env::var_os(SHELL_VARIABLE)
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| FALLBACK_SHELL.into())
}

/// The user's login shell, or `command` run through their shell.
fn program(command: Option<&str>) -> CommandBuilder {
    let Some(command) = command else {
        return CommandBuilder::new_default_prog();
    };
    let mut program = CommandBuilder::new(shell());
    program.args([COMMAND_FLAG, command]);
    program
}

/// The executable this process runs, unless it cannot be named or is not
/// [`usable`](usable_executable).
fn own_executable() -> Option<PathBuf> {
    let executable = env::current_exe()
        .inspect_err(|error| tracing::warn!(%error, "{NO_EXECUTABLE}"))
        .ok()?;
    usable_executable(executable)
}

/// `executable`, unless it is relative, which would name a file in the
/// terminal's directory, or, on Linux, was deleted or replaced since it
/// started.
fn usable_executable(executable: PathBuf) -> Option<PathBuf> {
    let deleted = cfg!(target_os = "linux")
        && executable
            .as_os_str()
            .as_encoded_bytes()
            .ends_with(DELETED_SUFFIX.as_bytes());
    if executable.is_relative() || deleted {
        tracing::warn!(executable = %executable.display(), "{NO_EXECUTABLE}");
        return None;
    }
    Some(executable)
}

/// `caudra` opening `session` in its TUI, started directly, so no shell
/// reads the arguments and no `PATH` picks another Caudra.
fn caudra_resuming(caudra: &FsPath, session: SessionId) -> CommandBuilder {
    let mut program = CommandBuilder::new(caudra);
    program.arg(SESSION_FLAG);
    program.arg(session.to_string());
    program
}

/// Sets the terminal type a page draws, a fresh token its programs ask the
/// page to open files with, which it answers, and the namespace the server
/// resolved, so a Caudra started there uses the server's directories, and
/// drops what tells a program it runs in the terminal the server was started
/// from, or in the server's systemd service, which a page is not.
fn for_a_page(program: &mut CommandBuilder) -> Result<String, TerminalRefusal> {
    let token = random_token().map_err(TerminalRefusal::start)?;
    let environment: Vec<(OsString, OsString)> = env::vars_os()
        .map(|(name, _)| name)
        .chain(program.iter_full_env_as_str().map(|(name, _)| name.into()))
        .filter_map(|name| {
            let value = program.get_env(&name)?.to_owned();
            Some((name, value))
        })
        .collect();
    for variable in host_pane_variables(&environment) {
        program.env_remove(variable);
    }
    for variable in SERVICE_VARIABLES {
        program.env_remove(variable);
    }
    program.env(TERM_VARIABLE, TERM_VALUE);
    program.env(COLORTERM_VARIABLE, COLORTERM_VALUE);
    program.env(WEB_TERMINAL_VARIABLE, WEB_TERMINAL_ON);
    program.env(TOKEN_VARIABLE, &token);
    program.env(
        NAMESPACE_ENV,
        active_app_dir_name().map_err(TerminalRefusal::start)?,
    );
    Ok(token)
}

/// Copies the terminal's output into its ring until every process that
/// holds the terminal open has exited, or `ready` says the terminal closed,
/// then marks the terminal exited, so a page that hears of the exit has all
/// of its output.
fn read_output(
    mut reader: impl Read,
    mut ready: impl FnMut() -> io::Result<bool>,
    shared: &Shared,
) {
    let mut chunk = vec![0; CHUNK_BYTES];
    loop {
        match ready() {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                tracing::debug!(%error, "a terminal's output could not be waited for");
                break;
            }
        }
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => shared.push(&chunk[..read]),
            Err(error) if retryable(&error) => {}
            Err(_) => break,
        }
    }
    shared.finish();
}

/// Whether a read or write of the terminal may succeed once tried again: a
/// signal cut it short, or the non-blocking master had nothing, or no room,
/// as when a process that left the session opened the terminal again.
fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

/// Writes each input to the terminal until it closes. A write the terminal
/// has no room for waits on `ready`, which says once the terminal closed, so
/// a process that never reads cannot hold the thread.
fn write_input(
    mut writer: impl Write,
    mut ready: impl FnMut() -> io::Result<bool>,
    mut inputs: mpsc::Receiver<Input>,
) {
    while let Some(input) = inputs.blocking_recv() {
        let mut rest = &input.bytes[..];
        while !rest.is_empty() {
            let stopped = match writer.write(rest) {
                Ok(0) => Some(io::Error::from(io::ErrorKind::WriteZero)),
                Ok(written) => {
                    rest = &rest[written..];
                    None
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => match ready() {
                    Ok(true) => None,
                    Ok(false) => return,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => None,
                    Err(error) => Some(error),
                },
                Err(error) if error.kind() == io::ErrorKind::Interrupted => None,
                Err(error) => Some(error),
            };
            if let Some(error) = stopped {
                tracing::debug!(%error, "a terminal stopped taking input");
                return;
            }
        }
        if let Err(error) = writer.flush() {
            tracing::debug!(%error, "a terminal stopped taking input");
            return;
        }
        input.source.wrote(input.seq);
    }
}

/// Which way a worker moves bytes through the terminal.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum Waits {
    Readable,
    Writable,
}

/// A worker's own non-blocking duplicate of the terminal's master, and what
/// says the terminal closed, which it waits on together.
#[cfg(unix)]
struct Watched {
    master: File,
    #[cfg(not(target_os = "macos"))]
    cancelled: PipeReader,
    #[cfg(not(target_os = "macos"))]
    waits: Waits,
    /// A kqueue that holds both, the close as a user event: macOS's poll does
    /// not wait on terminals, and select takes no descriptor past FD_SETSIZE.
    #[cfg(target_os = "macos")]
    queue: Arc<OwnedFd>,
}

/// Ends a terminal's workers when dropped. On Linux and other Unix systems by
/// closing the pipe they wait on, which `pipe2` makes close-on-exec as it
/// makes it. On macOS, whose pipes become close-on-exec only after they
/// exist, so a shell started meanwhile would inherit one, by triggering the
/// user event on each worker's kqueue, which no child inherits.
#[cfg(all(unix, not(target_os = "macos")))]
struct Cancel(#[expect(dead_code, reason = "closed when dropped")] PipeWriter);

#[cfg(target_os = "macos")]
struct Cancel([Arc<OwnedFd>; 2]);

#[cfg(target_os = "macos")]
impl Drop for Cancel {
    fn drop(&mut self) {
        let trigger = libc::kevent {
            ident: CANCEL_IDENT,
            filter: libc::EVFILT_USER,
            flags: 0,
            fflags: libc::NOTE_TRIGGER,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        for queue in &self.0 {
            // SAFETY: one change and no events, so the call does not wait.
            let triggered = unsafe {
                libc::kevent(
                    queue.as_raw_fd(),
                    &trigger,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if triggered < 0 {
                tracing::warn!(
                    error = %io::Error::last_os_error(),
                    "a closed terminal's worker was not told it closed"
                );
            }
        }
    }
}

/// What the workers of a terminal with `master` wait on, and what ends them:
/// the reader's, the writer's, and their cancel.
#[cfg(all(unix, not(target_os = "macos")))]
fn watched(master: &dyn MasterPty) -> Result<(Cancel, Watched, Watched), TerminalRefusal> {
    let (cancelled, cancel) = io::pipe().map_err(TerminalRefusal::start)?;
    let also_cancelled = cancelled.try_clone().map_err(TerminalRefusal::start)?;
    let reader = Watched::new(master, cancelled, Waits::Readable)?;
    let writer = Watched::new(master, also_cancelled, Waits::Writable)?;
    Ok((Cancel(cancel), reader, writer))
}

/// What the workers of a terminal with `master` wait on, and what ends them:
/// the reader's, the writer's, and their cancel.
#[cfg(target_os = "macos")]
fn watched(master: &dyn MasterPty) -> Result<(Cancel, Watched, Watched), TerminalRefusal> {
    let reader = Watched::new(master, Waits::Readable)?;
    let writer = Watched::new(master, Waits::Writable)?;
    let cancel = Cancel([Arc::clone(&reader.queue), Arc::clone(&writer.queue)]);
    Ok((cancel, reader, writer))
}

#[cfg(unix)]
impl Watched {
    /// Refuses the terminal, before it starts anything, when the master
    /// cannot be waited on.
    fn new(
        master: &dyn MasterPty,
        #[cfg(not(target_os = "macos"))] cancelled: PipeReader,
        waits: Waits,
    ) -> Result<Self, TerminalRefusal> {
        let fd = master
            .as_raw_fd()
            .ok_or_else(|| TerminalRefusal::start(NO_MASTER_FD))?;
        // SAFETY: the master owns `fd` for as long as this borrow, which only
        // duplicates it.
        let master = unsafe { BorrowedFd::borrow_raw(fd) }
            .try_clone_to_owned()
            .map(File::from)
            .map_err(TerminalRefusal::start)?;
        set_nonblocking(&master).map_err(TerminalRefusal::start)?;
        #[cfg(target_os = "macos")]
        let queue = watch(&master, waits).map_err(TerminalRefusal::Unwatchable)?;
        Ok(Self {
            master,
            #[cfg(not(target_os = "macos"))]
            cancelled,
            #[cfg(not(target_os = "macos"))]
            waits,
            #[cfg(target_os = "macos")]
            queue: Arc::new(queue),
        })
    }

    /// Waits until the master can be read or written, `false` once the
    /// terminal closed.
    #[cfg(not(target_os = "macos"))]
    fn ready(&self) -> io::Result<bool> {
        const NO_TIMEOUT: libc::c_int = -1;
        let events = match self.waits {
            Waits::Readable => libc::POLLIN,
            Waits::Writable => libc::POLLOUT,
        };
        let mut polled = [
            libc::pollfd {
                fd: self.master.as_raw_fd(),
                events,
                revents: 0,
            },
            libc::pollfd {
                fd: self.cancelled.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let count = libc::nfds_t::try_from(polled.len()).unwrap_or_default();
        // SAFETY: `polled` holds `count` pollfd entries.
        if unsafe { libc::poll(polled.as_mut_ptr(), count, NO_TIMEOUT) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let [_, cancel] = polled;
        Ok(cancel.revents == 0)
    }

    /// Waits until the master can be read or written, `false` once the
    /// terminal closed.
    #[cfg(target_os = "macos")]
    fn ready(&self) -> io::Result<bool> {
        // SAFETY: kevent is plain integers and a pointer, for which zero and
        // null are valid.
        let mut events: [libc::kevent; 2] = unsafe { std::mem::zeroed() };
        let room = libc::c_int::try_from(events.len()).unwrap_or_default();
        // SAFETY: `events` holds `room` kevents, there are no changes, and a
        // null timeout waits without end.
        let ready = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                room,
                std::ptr::null(),
            )
        };
        let ready = usize::try_from(ready).map_err(|_| io::Error::last_os_error())?;
        Ok(!events[..ready]
            .iter()
            .any(|event| event.filter == libc::EVFILT_USER))
    }
}

#[cfg(unix)]
fn set_nonblocking(file: &File) -> io::Result<()> {
    // SAFETY: F_GETFL only reads the descriptor's status flags.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: F_SETFL only sets the descriptor's status flags.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A kqueue that reports the master readable or writable, and the terminal
/// closed once [`Cancel`] triggers its user event, which stays triggered.
/// Old macOS releases refuse a pseudo terminal here.
#[cfg(target_os = "macos")]
fn watch(master: &File, waits: Waits) -> io::Result<OwnedFd> {
    // SAFETY: kqueue only creates a descriptor.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `queue` is a fresh descriptor nothing else owns.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    let filter = match waits {
        Waits::Readable => libc::EVFILT_READ,
        Waits::Writable => libc::EVFILT_WRITE,
    };
    let change = |ident: libc::uintptr_t, filter: i16| libc::kevent {
        ident,
        filter,
        flags: libc::EV_ADD | libc::EV_RECEIPT,
        fflags: 0,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let changes = [
        change(
            libc::uintptr_t::try_from(master.as_raw_fd()).unwrap_or_default(),
            filter,
        ),
        change(CANCEL_IDENT, libc::EVFILT_USER),
    ];
    // SAFETY: kevent is plain integers and a pointer, for which zero and
    // null are valid.
    let mut receipts: [libc::kevent; 2] = unsafe { std::mem::zeroed() };
    let count = libc::c_int::try_from(changes.len()).unwrap_or_default();
    // SAFETY: both arrays hold `count` kevents, and EV_RECEIPT answers each
    // change at once, so no timeout is needed.
    let received = unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            changes.as_ptr(),
            count,
            receipts.as_mut_ptr(),
            count,
            std::ptr::null(),
        )
    };
    let received = usize::try_from(received).map_err(|_| io::Error::last_os_error())?;
    if let Some(refused) = receipts[..received]
        .iter()
        .find(|receipt| receipt.flags & libc::EV_ERROR != 0 && receipt.data != 0)
    {
        return Err(io::Error::from_raw_os_error(
            i32::try_from(refused.data).unwrap_or(libc::EINVAL),
        ));
    }
    Ok(queue)
}

/// The threads that read a terminal's output and write its input, and what
/// ends them.
#[cfg(unix)]
struct Workers {
    cancel: Cancel,
    threads: [Worker; 2],
}

#[cfg(unix)]
impl Workers {
    /// Says how many threads it left running.
    fn end(self, deadline: Instant) -> usize {
        drop(self.cancel);
        self.threads
            .into_iter()
            .map(|thread| usize::from(!thread.join_by(deadline)))
            .sum()
    }
}

/// Closes the pseudo console once the shell exited. Windows keeps a pseudo
/// console's output open until it is closed, and closing it hands the reader
/// what is left, then the end.
#[cfg(any(windows, test))]
fn close_console<T>(waited: io::Result<ExitStatus>, console: &Mutex<Option<T>>) {
    if let Err(error) = waited {
        tracing::debug!(%error, "a terminal's shell could not be waited for");
    }
    drop(lock(console).take());
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Signal {
    Hangup,
    Kill,
}

#[cfg(unix)]
impl Signal {
    fn raw(self) -> libc::c_int {
        match self {
            Self::Hangup => libc::SIGHUP,
            Self::Kill => libc::SIGKILL,
        }
    }
}

/// What closing a terminal needs of the processes it started, so a test can
/// stand in for them.
trait Processes {
    /// Sends `signal` to each process still running, or nothing for `None`,
    /// and says how many run.
    fn signal(&self, signal: Option<Signal>) -> usize;
    /// Collects the shell's exit, which frees its process id for another
    /// process, so it comes only after the last signal, from the reaper for
    /// a shell that still runs.
    fn reap(&self);
}

#[derive(Debug, PartialEq)]
struct Stopped {
    killed: usize,
    survived: usize,
}

/// Hangs up on every process, kills those still running after
/// [`KILL_GRACE`] and again on every poll for as long again, as a process
/// may start another between two kills, then reaps the shells.
fn stop(processes: &[&dyn Processes]) -> Stopped {
    let mut running: Vec<&dyn Processes> = processes
        .iter()
        .copied()
        .filter(|processes| processes.signal(Some(Signal::Hangup)) > 0)
        .collect();
    wait_for_exit(&mut running, None);
    let killed = running.len();
    wait_for_exit(&mut running, Some(Signal::Kill));
    let survived = running.iter().map(|processes| processes.signal(None)).sum();
    for processes in processes {
        processes.reap();
    }
    Stopped { killed, survived }
}

/// Sends `signal` on every poll until nothing runs or [`KILL_GRACE`] passed.
fn wait_for_exit(running: &mut Vec<&dyn Processes>, signal: Option<Signal>) {
    let deadline = Instant::now() + KILL_GRACE;
    loop {
        running.retain(|processes| processes.signal(signal) > 0);
        if running.is_empty() || Instant::now() >= deadline {
            return;
        }
        thread::sleep(EXIT_POLL);
    }
}

/// The processes a terminal started: every process in the shell's session,
/// whichever process group it is in. A process that starts a session of its
/// own leaves the terminal's. The shell stays unreaped until the terminal
/// closes, so its process id, which names the session, is not reused.
#[cfg(unix)]
struct Process {
    session: libc::pid_t,
    /// Taken as the shell is reaped, with the way to the reaper, which ends
    /// once no terminal holds one.
    shell: Mutex<Option<(Shell, Sender<Shell>)>>,
}

#[cfg(unix)]
impl Process {
    fn of(shell: Shell, reaper: Sender<Shell>) -> Self {
        Self {
            session: shell
                .process_id()
                .and_then(|pid| libc::pid_t::try_from(pid).ok())
                .unwrap_or_default(),
            shell: Mutex::new(Some((shell, reaper))),
        }
    }
}

#[cfg(unix)]
impl Processes for Process {
    fn signal(&self, signal: Option<Signal>) -> usize {
        static UNLISTED: Once = Once::new();
        let signalled = signal_session(&SystemTable, self.session, signal.map(Signal::raw));
        if let Some(error) = signalled.unlisted {
            UNLISTED.call_once(|| {
                tracing::warn!(%error, "could not list processes; closing a terminal signals only its shell");
            });
        }
        signalled.found
    }

    /// Reaps a shell that exited at once, and hands one that did not, or
    /// could not be waited for, to the reaper.
    fn reap(&self) {
        let Some((mut shell, reaper)) = lock(&self.shell).take() else {
            return;
        };
        match shell.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => tracing::warn!(
                session = self.session,
                "a terminal's shell outlived its kill; the reaper waits for it"
            ),
            Err(error) => tracing::debug!(
                session = self.session,
                %error,
                "a terminal's shell could not be waited for; the reaper tries again"
            ),
        }
        if reaper.send(shell).is_err() {
            tracing::warn!(
                session = self.session,
                "no reaper took a terminal's shell, which stays unreaped"
            );
        }
    }
}

/// The one thread that collects the exit of every shell that outlived its
/// terminal's close, so its process id is freed without a thread per shell.
/// The server starts it with its terminals, and none starts without it.
#[cfg(unix)]
struct Reaper {
    /// Taken as the reaper ends.
    shells: Mutex<Option<Sender<Shell>>>,
    worker: Mutex<Option<Worker>>,
}

#[cfg(unix)]
impl Default for Reaper {
    fn default() -> Self {
        let (shells, adopted) = channel();
        let worker = spawn(REAPER_THREAD, &LEFT_RUNNING, move || reap_shells(&adopted))
            .inspect_err(|error| tracing::error!(%error, "no thread to reap terminals' shells"))
            .ok();
        Self {
            shells: Mutex::new(worker.is_some().then_some(shells)),
            worker: Mutex::new(worker),
        }
    }
}

#[cfg(unix)]
impl Reaper {
    /// The way a terminal hands the reaper its shell, unless the reaper is
    /// gone.
    fn adopter(&self) -> Result<Sender<Shell>, TerminalRefusal> {
        let running = lock(&self.worker)
            .as_ref()
            .is_some_and(|worker| matches!(worker.ended.try_recv(), Err(TryRecvError::Empty)));
        lock(&self.shells)
            .clone()
            .filter(|_| running)
            .ok_or(TerminalRefusal::NoReaper)
    }

    /// Ends the reaper once it reaped the shells it holds, or leaves it
    /// running once `deadline` passed.
    fn end(&self, deadline: Instant) {
        drop(lock(&self.shells).take());
        if let Some(worker) = lock(&self.worker).take() {
            worker.join_by(deadline);
        }
    }
}

#[cfg(unix)]
impl Drop for Reaper {
    fn drop(&mut self) {
        self.end(Instant::now() + JOIN_GRACE);
    }
}

/// Asks each shell it holds whether it exited, every [`REAP_POLL`], until
/// it holds none and no terminal can hand it another.
#[cfg(unix)]
fn reap_shells(adopted: &Receiver<Shell>) {
    let mut waiting: Vec<Shell> = Vec::new();
    loop {
        let next = if waiting.is_empty() {
            adopted.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            adopted.recv_timeout(REAP_POLL)
        };
        match next {
            Ok(shell) => waiting.push(shell),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) if waiting.is_empty() => return,
            Err(RecvTimeoutError::Disconnected) => thread::sleep(REAP_POLL),
        }
        waiting.retain_mut(|shell| unreaped(shell.try_wait()));
    }
}

/// Whether a shell the reaper asked is still to be reaped: it runs, or a
/// signal cut the wait short. One the server cannot wait for at all is no
/// child of the server's any more, and nothing is left to reap.
#[cfg(unix)]
fn unreaped(waited: io::Result<Option<ExitStatus>>) -> bool {
    match waited {
        Ok(Some(_)) => false,
        Ok(None) => true,
        Err(error) if error.kind() == io::ErrorKind::Interrupted => true,
        Err(error) => {
            tracing::warn!(%error, "a terminal's shell could not be waited for");
            false
        }
    }
}

/// On Windows the shell is killed, and closing its pseudo console ends the
/// console programs attached to it. A program that detached runs on.
#[cfg(windows)]
struct Process {
    killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    shared: Arc<Shared>,
}

#[cfg(windows)]
impl Process {
    fn of(shell: &(dyn Child + Send + Sync), shared: &Arc<Shared>) -> Self {
        Self {
            killer: Mutex::new(shell.clone_killer()),
            shared: Arc::clone(shared),
        }
    }
}

#[cfg(windows)]
impl Processes for Process {
    fn signal(&self, signal: Option<Signal>) -> usize {
        let running = !self.shared.exited();
        if running
            && signal.is_some()
            && let Err(error) = lock(&self.killer).kill()
        {
            tracing::debug!(%error, "a terminal's shell could not be killed");
        }
        usize::from(running)
    }

    /// The thread that waits for the shell reaps it.
    fn reap(&self) {}
}

/// Closes every terminal and warns of any process that outlived its kill.
/// Waits for the terminals' threads no longer than [`JOIN_GRACE`], and says
/// how many it left running.
fn close_all(terminals: &[&Terminal]) -> usize {
    let started = Instant::now();
    #[cfg(unix)]
    let (held, holders_told) = held::close_held(terminals);
    #[cfg(windows)]
    let held = 0;
    let processes: Vec<&dyn Processes> = terminals
        .iter()
        .filter_map(|terminal| terminal.pty())
        .map(|pty| &pty.process as &dyn Processes)
        .collect();
    let Stopped { killed, survived } = stop(&processes);
    #[cfg(unix)]
    let deadline = Instant::now() + JOIN_GRACE;
    let left_running: usize = terminals
        .iter()
        .map(|terminal| {
            terminal.closed.store(true, Ordering::Relaxed);
            drop(lock(&terminal.input).take());
            #[cfg(target_os = "linux")]
            if let Backend::Computer(computer) = &*terminal.backend {
                computer.close();
                return 0;
            }
            #[cfg(unix)]
            if let Some(held) = terminal.held() {
                return held.end(Some(holders_told));
            }
            #[cfg(unix)]
            if let Some(workers) = terminal.pty().and_then(|pty| lock(&pty.workers).take()) {
                return workers.end(deadline);
            }
            0
        })
        .sum();
    if survived > 0 {
        tracing::warn!(survived, "processes a terminal started outlived their kill");
    }
    tracing::info!(
        terminals = terminals.len(),
        held,
        killed,
        survived,
        left_running,
        elapsed_ms = started.elapsed().as_millis(),
        "terminals closed"
    );
    left_running
}

/// The server's terminals, which its stop closes, the reaper of their
/// shells, which ends after them, and the count of their threads that closes
/// left running.
pub(crate) struct Terminals {
    open: Mutex<Open>,
    last_id: AtomicU64,
    /// The executable that runs this server, as it started, which a
    /// terminal that resumes a session runs.
    caudra: Option<PathBuf>,
    /// Where a terminal may start, when a hub's are all it serves.
    roots: Option<Arc<Roots>>,
    /// Told as a terminal starts, exits or closes.
    changes: NodeChanges,
    /// The roots of files outside every listed worktree that terminals
    /// opened, by the id each was opened by, the newest last.
    opened_roots: Mutex<VecDeque<(String, PathBuf, Reach)>>,
    #[cfg(unix)]
    reaper: Reaper,
    #[cfg(unix)]
    left_running: &'static AtomicUsize,
    /// The holder processes terminals start in, when the server keeps its
    /// terminals across its restarts.
    #[cfg(unix)]
    holding: Option<Holding>,
    /// Runs once a start took what it needs, before it holds a place.
    #[cfg(test)]
    reserving: Option<Box<dyn Fn() + Send + Sync>>,
    /// Runs once a start holds its place, before the terminal starts.
    #[cfg(test)]
    reserved: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Default for Terminals {
    fn default() -> Self {
        Self {
            open: Mutex::default(),
            last_id: AtomicU64::default(),
            caudra: own_executable(),
            roots: None,
            changes: NodeChanges::default(),
            opened_roots: Mutex::default(),
            #[cfg(unix)]
            reaper: Reaper::default(),
            #[cfg(unix)]
            left_running: &LEFT_RUNNING,
            #[cfg(unix)]
            holding: None,
            #[cfg(test)]
            reserving: None,
            #[cfg(test)]
            reserved: None,
        }
    }
}

/// The places under the limit, the worktrees being removed that no terminal
/// starts in, and whether the server's stop closed them all for good.
#[derive(Default)]
struct Open {
    places: HashMap<TerminalId, Place>,
    claims: Vec<Claimed>,
    last_claim: u64,
    closed: bool,
}

/// Where a terminal started, which holds a worktree it is in, and the
/// terminal, `None` while it is starting. A terminal inside a computer
/// works in none of this machine's directories.
struct Place {
    working: Option<Working>,
    terminal: Option<Arc<Terminal>>,
}

/// A worktree being removed, as claimed and with each symlink resolved.
struct Claimed {
    id: u64,
    roots: [PathBuf; 2],
}

/// A place held under the limit for a terminal starting, freed as it drops
/// unless the terminal started in it, so a start that fails or panics
/// holds no place and no worktree.
#[must_use]
struct Reservation<'a> {
    terminals: &'a Terminals,
    id: TerminalId,
}

/// Terminals refusing to start inside a worktree, until dropped.
#[must_use]
pub(crate) struct TerminalClaim<'a> {
    terminals: &'a Terminals,
    id: u64,
}

/// Why the terminals did not claim a worktree.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unclaimed {
    /// These terminals started inside it, or are starting there.
    Open(Vec<TerminalId>),
    /// The server's stop closed the terminals.
    Stopping,
}

impl Terminals {
    /// Terminals that tell `changes` as one starts, exits or closes.
    pub(crate) fn new(changes: NodeChanges) -> Self {
        Self {
            changes,
            ..Self::default()
        }
    }

    /// Terminals that start only under `roots`, each in its directory as
    /// that resolved, and tell `changes` as [`Self::new`]'s do.
    pub(crate) fn within(roots: Arc<Roots>, changes: NodeChanges) -> Self {
        Self {
            roots: Some(roots),
            changes,
            ..Self::default()
        }
    }

    /// Starts terminals in holder processes in `holders`, which outlive the
    /// server, once [`Self::adopt`] took those a server before left there.
    #[cfg(unix)]
    pub(crate) fn holding(self, holders: TerminalHolders) -> Self {
        Self {
            holding: Holding::new(holders),
            ..self
        }
    }

    /// Attaches to every holder a server before left running, each terminal
    /// under the id it had, and starts the ids of new ones past every id
    /// used before.
    #[cfg(unix)]
    pub(crate) fn adopt(&self) {
        let Some(holding) = &self.holding else {
            return;
        };
        let started = Instant::now();
        let adoption = holding.adopt(self.changes.clone(), self.left_running);
        self.last_id.fetch_max(adoption.last_id, Ordering::Relaxed);
        let adopted = adoption.terminals.len();
        {
            let mut open = self.open();
            for terminal in adoption.terminals {
                open.places.insert(
                    terminal.id,
                    Place {
                        working: Some(Working::new(&terminal.cwd)),
                        terminal: Some(Arc::new(terminal)),
                    },
                );
            }
        }
        if adopted > 0 {
            self.changes.terminals();
        }
        tracing::info!(
            dir = %holding.dir().display(),
            found = adoption.found,
            adopted,
            removed = adoption.removed,
            refused = adoption.refused,
            stale_logs = adoption.stale_logs,
            last_id = adoption.last_id,
            elapsed_ms = started.elapsed().as_millis(),
            "adopted held terminals"
        );
    }

    fn open(&self) -> MutexGuard<'_, Open> {
        lock(&self.open)
    }

    /// Tells of terminals another server took, taken out under the lock,
    /// and lets go of them on a thread of their own, as that joins their
    /// threads, which may wait.
    fn drop_replaced(&self, replaced: Vec<Arc<Terminal>>) {
        if replaced.is_empty() {
            return;
        }
        self.changes.terminals();
        let count = replaced.len();
        if let Err(error) = thread::Builder::new()
            .name(REPLACED_THREAD.to_owned())
            .spawn(move || drop(replaced))
        {
            tracing::warn!(%error, count, "no thread let go of terminals another server took");
        }
    }

    /// Takes out the terminals whose holder another server attached to,
    /// for [`Self::drop_replaced`] once the caller let go of the lock.
    fn take_replaced(open: &mut Open) -> Vec<Arc<Terminal>> {
        #[cfg(unix)]
        {
            let replaced: Vec<TerminalId> = open
                .places
                .iter()
                .filter(|(_, place)| {
                    place
                        .terminal
                        .as_ref()
                        .and_then(|terminal| terminal.held())
                        .is_some_and(Held::replaced)
                })
                .map(|(id, _)| *id)
                .collect();
            replaced
                .iter()
                .filter_map(|id| open.places.remove(id)?.terminal)
                .collect()
        }
        #[cfg(windows)]
        {
            let _ = open;
            Vec::new()
        }
    }

    /// Has no terminal start inside the worktree at `root` until the claim
    /// drops, unless one started or is starting there, counted where its
    /// directory is written or leads, as a removal counts a session.
    pub(crate) fn claim(&self, root: &FsPath) -> Result<TerminalClaim<'_>, Unclaimed> {
        let mut claimed = Claimed {
            id: 0,
            roots: [root.to_path_buf(), judged(root)],
        };
        let mut open = self.open();
        if open.closed {
            return Err(Unclaimed::Stopping);
        }
        let mut inside: Vec<TerminalId> = open
            .places
            .iter()
            .filter(|(_, place)| {
                place
                    .working
                    .as_ref()
                    .is_some_and(|working| claimed.holds(working))
            })
            .map(|(&id, _)| id)
            .collect();
        if !inside.is_empty() {
            inside.sort_unstable();
            return Err(Unclaimed::Open(inside));
        }
        open.last_claim += 1;
        let id = open.last_claim;
        claimed.id = id;
        open.claims.push(claimed);
        Ok(TerminalClaim {
            terminals: self,
            id,
        })
    }

    /// Takes a place under the limit, then starts the terminal without
    /// holding the others, so a slow start keeps no request waiting. Its
    /// directory is looked for once it holds its place, so a worktree removed
    /// before then is gone, and one whose removal comes after is refused.
    pub(crate) fn start(&self, request: OpenRequest) -> Result<TerminalInfo, TerminalRefusal> {
        let OpenRequest {
            cwd,
            command,
            resume,
        } = request;
        if !cwd.is_absolute() {
            return Err(TerminalRefusal::RelativeCwd(cwd));
        }
        let cwd = match &self.roots {
            Some(roots) => roots
                .resolve(&cwd)
                .ok_or(TerminalRefusal::OutsideRoots(cwd))?,
            None => cwd,
        };
        let (program, command) = self.launch(command, resume)?;
        let working = Working::new(&cwd);
        #[cfg(unix)]
        let reaper = self.reaper.adopter().map_err(|refusal| {
            if self.open().closed {
                TerminalRefusal::Stopping
            } else {
                refusal
            }
        })?;
        #[cfg(test)]
        if let Some(reserving) = &self.reserving {
            reserving();
        }
        let reservation = self.reserve(Some(working))?;
        #[cfg(test)]
        if let Some(reserved) = &self.reserved {
            reserved();
        }
        if !cwd.is_dir() {
            return reservation.settle(Err(TerminalRefusal::NoDirectory(cwd)));
        }
        #[cfg(unix)]
        if let Some(holding) = &self.holding {
            match holding.start(
                self.caudra.as_deref(),
                reservation.id,
                &cwd,
                command.clone(),
                program.clone(),
                self.changes.clone(),
                self.left_running,
            ) {
                Ok(terminal) => return reservation.settle(Ok(terminal)),
                Err(error @ HeldError::Unattached(_)) => {
                    return reservation.settle(Err(TerminalRefusal::Start(Box::new(error))));
                }
                Err(error) => tracing::warn!(
                    terminal = reservation.id.0,
                    %error,
                    "no holder started the terminal, so it runs in the server and ends with it"
                ),
            }
        }
        let started = Terminal::start(
            reservation.id,
            cwd,
            command,
            program,
            self.changes.clone(),
            #[cfg(unix)]
            reaper,
            #[cfg(unix)]
            self.left_running,
        );
        reservation.settle(started)
    }

    /// Takes a place under the limit, then has `start` start a login shell
    /// in `computer` on the spec given it, which starts in `cwd` there. A
    /// node held to roots reaches no computer.
    #[cfg(target_os = "linux")]
    pub(crate) async fn start_in_computer<E, Started>(
        &self,
        computer: Inside,
        cwd: String,
        start: impl FnOnce(ComputerPtySpec) -> Started,
    ) -> Result<TerminalInfo, E>
    where
        E: From<TerminalRefusal>,
        Started: Future<Output = Result<PtyJob, E>>,
    {
        if self.roots.is_some() {
            return Err(TerminalRefusal::OutsideRoots(cwd.into()).into());
        }
        let reservation = self.reserve(None)?;
        let job = start(computer::shell_spec(&cwd)).await?;
        let started = computer::start(
            reservation.id,
            computer,
            cwd.into(),
            job,
            self.changes.clone(),
        );
        Ok(reservation.settle(started)?)
    }

    /// What a terminal runs for `command` or for `resume`, and what it shows
    /// it runs. A resume needs the executable the server started from to be
    /// there still, which an upgrade may have removed.
    fn launch(
        &self,
        command: Option<String>,
        resume: Option<String>,
    ) -> Result<(CommandBuilder, Option<String>), TerminalRefusal> {
        let Some(resume) = resume else {
            return Ok((program(command.as_deref()), command));
        };
        if command.is_some() {
            return Err(TerminalRefusal::CommandAndResume);
        }
        let session: SessionId = resume
            .parse()
            .map_err(|_| TerminalRefusal::BadSession(resume))?;
        let caudra = self
            .caudra
            .as_deref()
            .filter(|caudra| caudra.is_file())
            .ok_or(TerminalRefusal::NoExecutable)?;
        let shown = format!("{CAUDRA} {SESSION_FLAG} {session}");
        Ok((caudra_resuming(caudra, session), Some(shown)))
    }

    /// Holds a place under the limit for a terminal that starts in
    /// `working`, unless too many threads of closed terminals still run.
    fn reserve(&self, working: Option<Working>) -> Result<Reservation<'_>, TerminalRefusal> {
        #[cfg(unix)]
        {
            let left_running = self.left_running.load(Ordering::Acquire);
            if left_running >= REFUSE_FROM_LEFT_RUNNING {
                tracing::warn!(
                    left_running,
                    refuse_from = REFUSE_FROM_LEFT_RUNNING,
                    "refused a terminal while closed terminals' threads run"
                );
                return Err(TerminalRefusal::LeftRunning);
            }
        }
        let mut open = self.open();
        if open.closed {
            return Err(TerminalRefusal::Stopping);
        }
        if let Some(working) = &working
            && let Some(claimed) = open.claims.iter().find(|claimed| claimed.holds(working))
        {
            return Err(TerminalRefusal::BeingRemoved(claimed.roots[0].clone()));
        }
        let replaced = Self::take_replaced(&mut open);
        if open.places.len() >= MAX_TERMINALS {
            drop(open);
            self.drop_replaced(replaced);
            tracing::warn!(max = MAX_TERMINALS, "refused a terminal beyond the limit");
            return Err(TerminalRefusal::TooMany);
        }
        let id = TerminalId(self.last_id.fetch_add(1, Ordering::Relaxed) + 1);
        #[cfg(unix)]
        if let Some(holding) = &self.holding {
            holding.remember(id);
        }
        open.places.insert(
            id,
            Place {
                working,
                terminal: None,
            },
        );
        drop(open);
        self.drop_replaced(replaced);
        Ok(Reservation {
            terminals: self,
            id,
        })
    }

    fn get(&self, id: TerminalId) -> Result<Arc<Terminal>, TerminalRefusal> {
        let (terminal, replaced) = {
            let mut open = self.open();
            let replaced = Self::take_replaced(&mut open);
            let terminal = open
                .places
                .get(&id)
                .and_then(|place| place.terminal.clone());
            (terminal, replaced)
        };
        self.drop_replaced(replaced);
        let terminal = terminal.ok_or(TerminalRefusal::Unknown(id))?;
        if self
            .roots
            .as_ref()
            .is_some_and(|roots| !roots.holds(&terminal.cwd))
        {
            return Err(TerminalRefusal::OutsideRoots(terminal.cwd.clone()));
        }
        Ok(terminal)
    }

    pub(crate) fn list(&self) -> Vec<TerminalInfo> {
        let (mut listed, replaced): (Vec<TerminalInfo>, _) = {
            let mut open = self.open();
            let replaced = Self::take_replaced(&mut open);
            let listed = open
                .places
                .values()
                .filter_map(|place| place.terminal.as_ref().map(|t| t.info()))
                .filter(|info| {
                    self.roots
                        .as_ref()
                        .is_none_or(|roots| roots.holds(&info.cwd))
                })
                .collect();
            (listed, replaced)
        };
        self.drop_replaced(replaced);
        listed.sort_by_key(|info| info.id.0);
        listed
    }

    /// Closes a terminal that started. One still starting keeps its place
    /// under the limit, and is refused as still starting.
    pub(crate) fn close(&self, id: TerminalId) -> Result<(), TerminalRefusal> {
        let terminal = match self.open().places.entry(id) {
            Entry::Occupied(place) if place.get().terminal.is_some() => place.remove().terminal,
            Entry::Occupied(_) => return Err(TerminalRefusal::Starting(id)),
            Entry::Vacant(_) => None,
        }
        .ok_or(TerminalRefusal::Unknown(id))?;
        self.changes.terminals();
        close_all(&[&terminal]);
        Ok(())
    }

    /// Whether a terminal that has not exited runs inside computer `computer`.
    #[cfg(target_os = "linux")]
    pub(crate) fn runs_inside(&self, computer: ComputerId) -> bool {
        self.open()
            .places
            .values()
            .filter_map(|place| place.terminal.as_ref())
            .any(|terminal| {
                terminal
                    .computer
                    .as_ref()
                    .is_some_and(|inside| inside.id == computer)
                    && !terminal.shared.exited()
            })
    }

    /// The session that opened each terminal that has not exited and runs inside computer
    /// `computer`, `None` for one no session opened.
    #[cfg(target_os = "linux")]
    pub(crate) fn openers_inside(&self, computer: ComputerId) -> Vec<Option<String>> {
        self.open()
            .places
            .values()
            .filter_map(|place| place.terminal.as_ref())
            .filter_map(|terminal| {
                terminal
                    .computer
                    .as_ref()
                    .filter(|inside| inside.id == computer && !terminal.shared.exited())
                    .map(|inside| inside.opener.clone())
            })
            .collect()
    }

    /// Closes every terminal started inside one of `roots`, counted where
    /// its directory is written or leads, as [`Self::claim`] counts them,
    /// and says how many, apart from those below `except`. Refused, closing
    /// none, while one is still starting there.
    pub(crate) fn close_inside(
        &self,
        roots: &[&FsPath],
        except: &[&FsPath],
    ) -> Result<usize, TerminalRefusal> {
        let resolved: Vec<PathBuf> = roots.iter().map(|root| judged(root)).collect();
        let below: Vec<&FsPath> = roots
            .iter()
            .copied()
            .chain(resolved.iter().map(PathBuf::as_path))
            .collect();
        let closing: Vec<Arc<Terminal>> = {
            let mut open = self.open();
            let inside: Vec<TerminalId> = open
                .places
                .iter()
                .filter(|(_, place)| {
                    place.working.as_ref().is_some_and(|working| {
                        working.below(&below).is_some() && working.below(except).is_none()
                    })
                })
                .map(|(id, _)| *id)
                .collect();
            if let Some(starting) = inside.iter().find(|id| open.places[*id].terminal.is_none()) {
                return Err(TerminalRefusal::Starting(*starting));
            }
            inside
                .iter()
                .filter_map(|id| open.places.remove(id)?.terminal)
                .collect()
        };
        if !closing.is_empty() {
            self.changes.terminals();
            close_all(&closing.iter().map(Arc::as_ref).collect::<Vec<_>>());
        }
        Ok(closing.len())
    }

    /// Closes every terminal, as the server stops, and starts none from
    /// then on, then ends the reaper once it reaped what it holds. One still
    /// starting is closed as its start ends. Terminals in holders run on for
    /// the next server to adopt.
    pub(crate) fn close_every(&self) {
        let closing: Vec<Arc<Terminal>> = {
            let mut open = self.open();
            open.closed = true;
            open.places
                .drain()
                .filter_map(|(_, place)| place.terminal)
                .collect()
        };
        #[cfg(unix)]
        let closing = match &self.holding {
            Some(holding) => holding.leave_running(closing),
            None => closing,
        };
        if !closing.is_empty() {
            self.changes.terminals();
            close_all(&closing.iter().map(Arc::as_ref).collect::<Vec<_>>());
        }
        #[cfg(unix)]
        self.reaper.end(Instant::now() + JOIN_GRACE);
    }
}

impl Claimed {
    fn holds(&self, working: &Working) -> bool {
        working
            .below(&self.roots.each_ref().map(PathBuf::as_path))
            .is_some()
    }
}

impl Reservation<'_> {
    /// Puts a terminal that started in the place, which then stays as the
    /// reservation drops. One whose place went with the server's stop is
    /// closed as it drops.
    fn settle(
        self,
        started: Result<Terminal, TerminalRefusal>,
    ) -> Result<TerminalInfo, TerminalRefusal> {
        let terminal = Arc::new(started?);
        let info = terminal.info();
        let mut open = self.terminals.open();
        let place = open
            .places
            .get_mut(&self.id)
            .ok_or(TerminalRefusal::Unknown(self.id))?;
        place.terminal = Some(terminal);
        drop(open);
        self.terminals.changes.terminals();
        Ok(info)
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut open = self.terminals.open();
        if let Entry::Occupied(place) = open.places.entry(self.id)
            && place.get().terminal.is_none()
        {
            place.remove();
        }
    }
}

impl Drop for TerminalClaim<'_> {
    fn drop(&mut self) {
        self.terminals
            .open()
            .claims
            .retain(|claimed| claimed.id != self.id);
    }
}

pub(crate) async fn open(
    State(state): State<Arc<NodeState>>,
    Json(request): Json<OpenRequest>,
) -> Result<(StatusCode, Json<TerminalInfo>), TerminalRefusal> {
    let terminals = Arc::clone(&state.terminals);
    let info = spawn_blocking(move || terminals.start(request)).await??;
    if let Ok(terminal) = state.terminals.get(info.id) {
        serve_asks(&state, &terminal);
    }
    Ok((StatusCode::CREATED, Json(info)))
}

/// Resolves the requests to open a file that `terminal`'s programs print,
/// from when it started, or for one a server before started, from its
/// first socket on.
fn serve_asks(state: &Arc<NodeState>, terminal: &Arc<Terminal>) {
    if let Some(asks) = lock(&terminal.asks).take() {
        task::spawn(open::serve(
            Arc::clone(state),
            Arc::downgrade(terminal),
            asks,
        ));
    }
}

pub(crate) async fn list(State(state): State<Arc<NodeState>>) -> Json<Vec<TerminalInfo>> {
    Json(state.terminals.list())
}

pub(crate) async fn resize(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<TerminalId>,
    Json(size): Json<TerminalSize>,
) -> Result<StatusCode, TerminalRefusal> {
    let terminal = state.terminals.get(id)?;
    task::spawn_blocking(move || terminal.resize(&size)).await??;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn close(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<TerminalId>,
) -> Result<StatusCode, TerminalRefusal> {
    state.terminals.get(id)?;
    let terminals = Arc::clone(&state.terminals);
    task::spawn_blocking(move || terminals.close(id)).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Admits a socket to terminal `id` while it runs, for which the hub hands
/// the page a ticket of its own.
pub(crate) async fn ticket(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<TerminalId>,
) -> Result<StatusCode, TerminalRefusal> {
    state.terminals.get(id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Upgrades a request the hub admitted with its ticket for terminal `id`,
/// then streams its output from the cursor the page's hello names and
/// takes its input.
pub(crate) async fn connect(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<TerminalId>,
    Extension(holder): Extension<Principal>,
    mut request: Request,
) -> Response {
    let accepted = match accept_held(&mut request, &TERMINAL_HANDSHAKE, &state.auth, &holder) {
        Ok(accepted) => accepted,
        Err(refusal) => return *refusal,
    };
    let terminal = match state.terminals.get(id) {
        Ok(terminal) => terminal,
        Err(refusal) => return refusal.into_response(),
    };
    let Some(slot) = state.sockets.slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_SOCKETS).into_response();
    };
    serve_asks(&state, &terminal);
    let limits = state.sockets.limits();
    let policy = if let Some(policy) = &state.policy {
        let Some(admitted) = request.extensions().get::<PolicyAdmission>().cloned() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        Some(policy.channel(LinkService::Terminal, &terminal.cwd, admitted))
    } else {
        None
    };
    let closed = accepted.closed;
    tokio::spawn(async move {
        match accepted.upgrading.opened().await {
            Ok(socket) => {
                let socket =
                    WebSocketStream::from_raw_socket(socket, Role::Server, Some(config())).await;
                bridge(socket, &terminal, &limits, closed, policy).await;
            }
            Err(error) => tracing::debug!(%error, "a terminal upgrade did not finish"),
        }
        drop(slot);
    });
    accepted.response
}

/// The write buffer holds one message of [`MAX_MESSAGE_BYTES`], the largest
/// the server sends, as a frame of the screen goes in parts, past what the
/// socket writes out at once, so pongs to a page that pings and never reads
/// stop piling up in it.
fn config() -> WebSocketConfig {
    let config = WebSocketConfig::default();
    let max_write_buffer = config.write_buffer_size + MAX_MESSAGE_BYTES;
    config
        .max_message_size(Some(MAX_INPUT_BYTES))
        .max_frame_size(Some(MAX_INPUT_BYTES))
        .max_write_buffer_size(max_write_buffer)
}

/// After the page's hello, sends the output from its cursor, then a control
/// frame with where live output starts, then live output, or in sync mode
/// frames of the screen, while the page's input goes to the terminal.
/// Either side ending ends both.
async fn bridge<S: SocketRead + SocketWrite + Unpin>(
    mut socket: WebSocketStream<S>,
    terminal: &Terminal,
    limits: &SocketLimits,
    stop: CancellationToken,
    policy: Option<ChannelPolicy>,
) {
    let hello = match hello(&mut socket, limits, &stop).await {
        Ok(hello) => hello,
        Err(code) => {
            if let Some(code) = code {
                let _ = time::timeout(limits.close_timeout, close_with(&mut socket, code)).await;
            }
            return;
        }
    };
    let (pongs, heard) = mpsc::channel(QUEUED_PONGS);
    let (acks, mut acked) = watch::channel((0, Instant::now()));
    let source = terminal.sources.source(&hello.client);
    let mut link = PageLink::new(&source, heard, terminal.opens.attach(&hello.client));
    let mut typing = Typing {
        client: hello.client,
        source,
        next: hello.seq,
        pongs,
        acks: (hello.mode == Mode::Sync).then_some(acks),
    };
    let (mut sink, mut stream) = socket.split();
    let ended = stop.child_token();
    let (sent, heard, refusal) = tokio::join!(
        async {
            let close = match hello.mode {
                Mode::Raw => {
                    pump(
                        &mut sink,
                        &terminal.shared,
                        hello_cursor(hello.cursor),
                        limits,
                        &ended,
                        &mut link,
                    )
                    .await
                }
                Mode::Sync => {
                    sync_pump(
                        &mut sink,
                        &terminal.shared,
                        limits,
                        &ended,
                        &mut link,
                        &mut acked,
                    )
                    .await
                }
            };
            ended.cancel();
            close
        },
        async {
            let close = listen(&mut stream, terminal, limits, &ended, &mut typing).await;
            ended.cancel();
            close
        },
        async {
            let revoked = async {
                match &policy {
                    Some(policy) => policy.revoked().await,
                    None => future::pending().await,
                }
            };
            tokio::select! {
                biased;
                reason = revoked => { ended.cancel(); Some(reason) },
                () = ended.cancelled() => None,
            }
        },
    );
    let close = if stop.is_cancelled() {
        Some(CloseCode::Away)
    } else {
        sent.or(heard)
    };
    let Ok(mut socket) = sink.reunite(stream) else {
        return;
    };
    if let Some(reason) = refusal {
        let closing = socket.close(Some(CloseFrame {
            code: CloseCode::Policy,
            reason: reason.into(),
        }));
        let _ = time::timeout(limits.close_timeout, closing).await;
        return;
    }
    match close {
        Some(code) => {
            let _ = time::timeout(limits.close_timeout, close_with(&mut socket, code)).await;
        }
        None => {
            let _ = time::timeout(limits.close_timeout, socket.flush()).await;
        }
    }
}

/// The hello a page opens its socket with. Without one
/// as its first message, the code to close the socket with, or `None` when
/// the page closed it or the server stops.
async fn hello<S: SocketRead + SocketWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    limits: &SocketLimits,
    stop: &CancellationToken,
) -> Result<Hello, Option<CloseCode>> {
    loop {
        let message = tokio::select! {
            biased;
            () = stop.cancelled() => return Err(None),
            message = time::timeout(limits.idle_timeout, socket.next()) => message,
        };
        let body = match message {
            Err(_) => return Err(Some(CloseCode::Away)),
            Ok(None | Some(Ok(Message::Close(_)) | Err(_))) => return Err(None),
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            Ok(Some(Ok(Message::Binary(body)))) => body,
            Ok(Some(Ok(_))) => return Err(Some(CloseCode::Unsupported)),
        };
        return match body.split_first() {
            Some((&CONTROL_TAG, control)) => match serde_json::from_slice(control) {
                Ok(PageControl::Hello(hello))
                    if (1..=MAX_CLIENT_ID).contains(&hello.client.len())
                        && hello.cursor.is_none_or(|cursor| cursor >= END_CURSOR) =>
                {
                    Ok(hello)
                }
                _ => Err(Some(CloseCode::Unsupported)),
            },
            _ => Err(Some(CloseCode::Unsupported)),
        };
    }
}

fn hello_cursor(cursor: Option<i64>) -> Option<u64> {
    cursor.and_then(|cursor| u64::try_from(cursor).ok())
}

/// What ends the socket on the server's side, or `None` once the page did.
async fn pump<S: SocketRead + SocketWrite + Unpin>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    shared: &Arc<Shared>,
    cursor: Option<u64>,
    limits: &SocketLimits,
    ended: &CancellationToken,
    link: &mut PageLink,
) -> Option<CloseCode> {
    let mut changes = shared.changes.subscribe();
    let (resume, left) = shared.resume(cursor);
    let mut attended = Attended::new(shared, left);
    if resume.redraw {
        task::spawn(Arc::clone(shared).redraw());
    }
    if !resume.restore.is_empty() {
        let restore = [&[OUTPUT_TAG], resume.restore.as_slice()].concat();
        if !deliver(sink, Message::Binary(restore.into()), limits, ended).await {
            return None;
        }
    }
    let mut cursor = resume.from;
    let mut replaying = true;
    let mut next_ping = time::Instant::now() + limits.ping_interval;
    loop {
        if time::Instant::now() >= next_ping {
            next_ping += limits.ping_interval;
            if !deliver(sink, Message::Ping(Bytes::new()), limits, ended).await {
                return None;
            }
        }
        for notice in link.due(Instant::now(), cursor, shared.end_offset()) {
            if !deliver(sink, control_frame(&notice), limits, ended).await {
                return None;
            }
        }
        changes.borrow_and_update();
        let limit = if replaying { resume.until } else { u64::MAX };
        let message = match shared.read(cursor, limit) {
            Reading::Behind => {
                tracing::debug!(cursor, "closed a terminal socket that fell behind");
                return Some(CloseCode::from(FELL_BEHIND_CLOSE));
            }
            Reading::Output(frame) => {
                cursor += frame.len() as u64 - 1;
                Message::Binary(frame.into())
            }
            Reading::Idle { .. } if replaying => {
                replaying = false;
                control_frame(&Resumed {
                    cursor,
                    truncated: resume.truncated,
                    unanswered: resume.unanswered,
                })
            }
            Reading::Idle { exited: true } => return Some(CloseCode::from(EXITED_CLOSE)),
            Reading::Idle { exited: false } => {
                tokio::select! {
                    biased;
                    () = ended.cancelled() => return None,
                    changed = changes.changed() => if changed.is_err() {
                        return Some(CloseCode::Away);
                    },
                    () = time::sleep_until(next_ping) => {}
                    () = link.wake() => {}
                }
                continue;
            }
        };
        if !deliver(sink, message, limits, ended).await {
            return None;
        }
        if !replaying {
            attended.seen_until = cursor;
        }
    }
}

/// What ends a sync socket on the server's side, or `None` once the page
/// did. Frames of the screen go out as the page acknowledges them, each
/// notice after the frame whose output it covers. While no frame can go
/// before an ack or a deadline, output does not wake the socket.
async fn sync_pump<S: SocketRead + SocketWrite + Unpin>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    shared: &Arc<Shared>,
    limits: &SocketLimits,
    ended: &CancellationToken,
    link: &mut PageLink,
    acks: &mut watch::Receiver<(u32, Instant)>,
) -> Option<CloseCode> {
    let watching = Arc::clone(shared);
    let Ok((mut watch, redraw, unseen_queries)) =
        task::spawn_blocking(move || watching.watch_screen()).await
    else {
        return Some(CloseCode::Error);
    };
    if redraw {
        task::spawn(Arc::clone(shared).redraw());
    }
    let mut changes = shared.screen_changes.subscribe();
    let mut syncing = Syncing::answering(unseen_queries);
    let mut next_ping = time::Instant::now() + limits.ping_interval;
    loop {
        if time::Instant::now() >= next_ping {
            next_ping += limits.ping_interval;
            if !deliver(sink, Message::Ping(Bytes::new()), limits, ended).await {
                return None;
            }
        }
        let (frame, at) = *acks.borrow_and_update();
        syncing.acked(frame, at);
        changes.borrow_and_update();
        let (end, exited) = {
            let output = shared.output();
            (output.ring.end_offset(), output.exited)
        };
        let Some((polled, poll)) = poll_screen(shared, syncing, exited).await else {
            return Some(CloseCode::Error);
        };
        syncing = polled;
        let (sent, deadline, woken_by_output) = match poll {
            Poll::Frame(frame) => {
                for part in frame.messages(MAX_MESSAGE_BYTES) {
                    if !deliver(sink, Message::Binary(part.into()), limits, ended).await {
                        return None;
                    }
                }
                watch.0.seen_until = frame.at;
                (true, None, false)
            }
            Poll::Wait(deadline) => (false, deadline, true),
            Poll::Hold(deadline) => (false, deadline, false),
        };
        for notice in link.due(Instant::now(), syncing.at(), end) {
            if !deliver(sink, control_frame(&notice), limits, ended).await {
                return None;
            }
        }
        if sent {
            continue;
        }
        if exited {
            return Some(CloseCode::from(EXITED_CLOSE));
        }
        tokio::select! {
            biased;
            () = ended.cancelled() => return None,
            closed = async {
                if woken_by_output {
                    changes.changed().await.is_err()
                } else {
                    changes.wait_for(|&exited| exited).await.is_err()
                }
            } => if closed {
                return Some(CloseCode::Away);
            },
            () = time::sleep_until(next_ping) => {}
            () = link.wake() => {}
            Ok(()) = acks.changed() => {}
            () = async {
                match deadline {
                    Some(deadline) => time::sleep_until(deadline.into()).await,
                    None => future::pending().await,
                }
            } => {}
        }
    }
}

/// Polls `syncing` off the async workers, as the screen's lock may be held
/// while the reader draws, and a frame renders the screen.
async fn poll_screen(
    shared: &Arc<Shared>,
    mut syncing: Syncing,
    exited: bool,
) -> Option<(Syncing, Poll)> {
    let shared = Arc::clone(shared);
    task::spawn_blocking(move || {
        let poll = shared
            .screen()
            .drawn
            .as_ref()
            .map_or(Poll::Wait(None), |drawn| {
                syncing.poll(&drawn.screen, drawn.at, Instant::now(), exited)
            });
        (syncing, poll)
    })
    .await
    .ok()
}

fn control_frame(control: &impl Serialize) -> Message {
    let mut frame = vec![CONTROL_TAG];
    frame.extend(serde_json::to_vec(control).unwrap_or_default());
    Message::Binary(frame.into())
}

async fn deliver<S: SocketRead + SocketWrite + Unpin>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    message: Message,
    limits: &SocketLimits,
    ended: &CancellationToken,
) -> bool {
    unless_stopped(ended, send(sink, message, limits.send_timeout))
        .await
        .unwrap_or(false)
}

/// A page's inputs on one socket: the page, and the
/// number of its next input.
struct Typing {
    client: String,
    source: Arc<InputSource>,
    next: u64,
    pongs: mpsc::Sender<f64>,
    /// The frame a sync socket's page drew last, and when it said so.
    acks: Option<watch::Sender<(u32, Instant)>>,
}

impl Typing {
    /// The input a message carries, `None` for a resend the shell already
    /// has or a ping, or `Err` for a message the page never sends.
    fn take(&mut self, message: Bytes) -> Result<Option<Input>, ()> {
        match message.first() {
            Some(&OUTPUT_TAG) => {
                let seq = self.next;
                self.next += 1;
                Ok(self.source.admit(seq).then(|| Input {
                    bytes: message.slice(1..),
                    source: Arc::clone(&self.source),
                    seq,
                }))
            }
            Some(&CONTROL_TAG) => match serde_json::from_slice(&message[1..]) {
                Ok(PageControl::Ping(clock)) => {
                    if self.pongs.try_send(clock).is_err() {
                        tracing::debug!("dropped a ping from a page that pings too fast");
                    }
                    Ok(None)
                }
                Ok(PageControl::Ack(frame)) => match &self.acks {
                    Some(acks) => {
                        acks.send_replace((frame, Instant::now()));
                        Ok(None)
                    }
                    None => Err(()),
                },
                _ => Err(()),
            },
            _ => Err(()),
        }
    }
}

/// What ends the socket on the page's side, or `None` once it closed or the
/// output side ended.
async fn listen<S: SocketRead + SocketWrite + Unpin>(
    stream: &mut SplitStream<WebSocketStream<S>>,
    terminal: &Terminal,
    limits: &SocketLimits,
    ended: &CancellationToken,
    typing: &mut Typing,
) -> Option<CloseCode> {
    loop {
        let message = tokio::select! {
            biased;
            () = ended.cancelled() => return None,
            message = time::timeout(limits.idle_timeout, stream.next()) => message,
        };
        match message {
            Err(_) => {
                tracing::debug!(timeout = ?limits.idle_timeout, "closed a terminal socket that went quiet");
                return Some(CloseCode::Away);
            }
            Ok(None | Some(Ok(Message::Close(_)))) => return None,
            Ok(Some(Ok(Message::Binary(message)))) => {
                let input = match typing.take(message) {
                    Ok(Some(input)) => input,
                    Ok(None) => continue,
                    Err(()) => return Some(CloseCode::Unsupported),
                };
                terminal.opens.typed(&typing.client);
                let Some(queue) = lock(&terminal.input).clone() else {
                    tracing::debug!(
                        terminal = terminal.id.0,
                        "dropped input for a terminal that closed"
                    );
                    continue;
                };
                match unless_stopped(ended, queue.send(input)).await {
                    None => return None,
                    Some(Err(_)) => tracing::debug!(
                        terminal = terminal.id.0,
                        "dropped input for a terminal that exited"
                    ),
                    Some(Ok(())) => {}
                }
            }
            Ok(Some(Ok(Message::Text(_)))) => return Some(CloseCode::Unsupported),
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(error))) => {
                tracing::debug!(%error, "terminal socket failed");
                return refusal_code(&error);
            }
        }
    }
}

/// A page the tests name themselves, which no rig socket takes.
#[cfg(test)]
const NAMED_PAGE: &str = "named-page";
#[cfg(test)]
const FIRST_INPUT: u64 = 1;

#[cfg(test)]
impl From<Bytes> for Input {
    fn from(bytes: Bytes) -> Self {
        Self {
            bytes,
            source: InputSources::default().source(NAMED_PAGE),
            seq: FIRST_INPUT,
        }
    }
}

#[cfg(test)]
mod output_tests {
    use std::sync::mpsc::{Receiver, channel};

    use test_case::test_case;

    use super::*;

    const LAST_OUTPUT: &[u8] = b"done";
    const WAIT_FAILED: &str = "the shell could not be waited for";
    const LONGER_THAN_THE_ROOM: &[u8] = b"a paste longer than the room";
    const SOME_ROOM: usize = 5;

    /// Reads chunks a test hands it, and ends once the test drops the
    /// sending side, as a pseudo console's output ends once it is closed. It
    /// notes on each read whether the terminal was marked exited by then.
    struct Console {
        chunks: Receiver<Vec<u8>>,
        shared: Arc<Shared>,
        exited_on_read: Arc<Mutex<Vec<bool>>>,
    }

    impl Read for Console {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            lock(&self.exited_on_read).push(self.shared.exited());
            let Ok(chunk) = self.chunks.recv() else {
                return Ok(0);
            };
            into[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    fn console_reader(
        chunks: Receiver<Vec<u8>>,
        shared: &Arc<Shared>,
    ) -> (Console, Arc<Mutex<Vec<bool>>>) {
        let exited_on_read = Arc::default();
        let console = Console {
            chunks,
            shared: Arc::clone(shared),
            exited_on_read: Arc::clone(&exited_on_read),
        };
        (console, exited_on_read)
    }

    #[test_case(Ok(ExitStatus::with_exit_code(0)) ; "wait_succeeds")]
    #[test_case(Err(io::Error::other(WAIT_FAILED)) ; "wait_fails")]
    fn terminal_is_exited_only_once_its_output_is_read(waited: io::Result<ExitStatus>) {
        let shared = Arc::new(Shared::new());
        let (console, chunks) = channel();
        console.send(LAST_OUTPUT.to_vec()).unwrap();
        let console = Mutex::new(Some(console));
        let (reader, exited_on_read) = console_reader(chunks, &shared);

        close_console(waited, &console);
        read_output(reader, || Ok(true), &shared);

        assert!(lock(&console).is_none());
        assert_eq!(*lock(&exited_on_read), [false, false]);
        assert!(shared.exited());
        assert!(shared.output().ring.bytes.iter().eq(LAST_OUTPUT));
    }

    #[test]
    fn closed_terminal_stops_reading_its_output() {
        let shared = Arc::new(Shared::new());
        let (_, chunks) = channel();
        let (reader, exited_on_read) = console_reader(chunks, &shared);

        read_output(reader, || Ok(false), &shared);

        assert!(lock(&exited_on_read).is_empty());
        assert!(shared.exited());
    }

    /// Reads what a test lists in turn, then the end. A non-blocking
    /// terminal that another process opened again may have nothing to read.
    struct Spurious {
        reads: VecDeque<io::Result<Vec<u8>>>,
    }

    impl Read for Spurious {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            let chunk = self.reads.pop_front().unwrap_or(Ok(Vec::new()))?;
            into[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    #[test]
    fn read_with_nothing_to_read_waits_again() {
        let shared = Shared::new();
        let reader = Spurious {
            reads: VecDeque::from([
                Err(io::ErrorKind::WouldBlock.into()),
                Ok(LAST_OUTPUT.to_vec()),
            ]),
        };
        let mut waits = 0;

        read_output(
            reader,
            || {
                waits += 1;
                Ok(true)
            },
            &shared,
        );

        assert_eq!(waits, 3);
        assert!(shared.output().ring.bytes.iter().eq(LAST_OUTPUT));
    }

    /// Takes `room` bytes, then has no room until `ready` makes more.
    struct Full {
        written: Arc<Mutex<Vec<u8>>>,
        room: Arc<Mutex<usize>>,
    }

    impl Write for Full {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            let mut room = lock(&self.room);
            if *room == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let taken = input.len().min(*room);
            *room -= taken;
            lock(&self.written).extend_from_slice(&input[..taken]);
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test_case(true ; "room_comes")]
    #[test_case(false ; "terminal_closes")]
    fn input_the_terminal_has_no_room_for_waits_until_it_has_or_closes(room_comes: bool) {
        let (written, room) = (Arc::default(), Arc::new(Mutex::new(SOME_ROOM)));
        let writer = Full {
            written: Arc::clone(&written),
            room: Arc::clone(&room),
        };
        let (queue, inputs) = mpsc::channel(QUEUED_INPUT);
        queue
            .try_send(Bytes::from_static(LONGER_THAN_THE_ROOM).into())
            .unwrap();
        drop(queue);
        let mut waits = 0;

        write_input(
            writer,
            || {
                waits += 1;
                *lock(&room) = LONGER_THAN_THE_ROOM.len();
                Ok(room_comes)
            },
            inputs,
        );

        let expected = if room_comes {
            LONGER_THAN_THE_ROOM
        } else {
            &LONGER_THAN_THE_ROOM[..SOME_ROOM]
        };
        assert_eq!(waits, 1);
        assert_eq!(*lock(&written), expected);
    }
}

#[cfg(test)]
mod admission_tests {
    use std::fs;
    use std::panic::{self, AssertUnwindSafe};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const ENTERED_WITHIN: Duration = Duration::from_secs(30);
    const STARTING_PANICKED: &str = "a terminal's start panicked";
    const EXITS: &str = "exit";
    const REMOVED_EXECUTABLE: &str = "caudra-upgraded-away";
    const RELATIVE_EXECUTABLE: &str = "target/debug/caudra";

    /// What became of the executable the server started from.
    enum Executable {
        Unknown,
        Removed,
    }

    /// A start that took what it needs before the server's stop closed every
    /// terminal, and holds its place only after, is refused as the server
    /// stopping and starts nothing, as is a removal's claim after the stop.
    #[test]
    fn a_start_that_reserves_after_the_stop_closed_every_terminal_is_refused() {
        let dir = TempDir::new().unwrap();
        let (entered, on_entered) = mpsc::channel();
        let (resume, on_resume) = mpsc::channel::<()>();
        let on_resume = Mutex::new(on_resume);
        let terminals = Terminals {
            reserving: Some(Box::new(move || {
                entered.send(()).unwrap();
                on_resume.lock().unwrap().recv().unwrap();
            })),
            ..Terminals::default()
        };

        let (started, claimed) = thread::scope(|scope| {
            let started =
                scope.spawn(|| terminals.start(OpenRequest::new(dir.path().to_path_buf(), None)));
            on_entered.recv_timeout(ENTERED_WITHIN).unwrap();
            terminals.close_every();
            resume.send(()).unwrap();
            (
                started.join().unwrap(),
                terminals.claim(dir.path()).map(drop),
            )
        });

        let refused = started.unwrap_err();
        assert_eq!(refused.to_string(), TerminalRefusal::Stopping.to_string());
        assert_eq!(
            refused.into_response().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(terminals.open().places.is_empty());
        assert_eq!(claimed, Err(Unclaimed::Stopping));
    }

    /// A start that panics once it holds its place, as many times as there
    /// are places, frees each, so the worktree can be removed, and a terminal
    /// starts there after.
    #[test]
    fn a_start_that_panics_after_it_holds_its_place_frees_the_place() {
        let dir = TempDir::new().unwrap();
        let panics_left = Arc::new(AtomicUsize::new(MAX_TERMINALS));
        let panicking = Arc::clone(&panics_left);
        let terminals = Terminals {
            reserved: Some(Box::new(move || {
                if panicking
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                        left.checked_sub(1)
                    })
                    .is_ok()
                {
                    panic!("{STARTING_PANICKED}");
                }
            })),
            ..Terminals::default()
        };
        let request = || OpenRequest::new(dir.path().to_path_buf(), Some(EXITS.to_owned()));

        for _ in 0..MAX_TERMINALS {
            let panicked = panic::catch_unwind(AssertUnwindSafe(|| terminals.start(request())));
            assert_eq!(
                panicked
                    .unwrap_err()
                    .downcast_ref::<String>()
                    .map(String::as_str),
                Some(STARTING_PANICKED)
            );
        }

        assert!(terminals.open().places.is_empty());
        assert_eq!(terminals.claim(dir.path()).map(drop), Ok(()));
        let started = terminals.start(request());
        terminals.close_every();
        assert!(started.is_ok(), "{started:?}");
        assert_eq!(panics_left.load(Ordering::Acquire), 0);
    }

    #[test_case(Executable::Unknown ; "unknown")]
    #[test_case(Executable::Removed ; "removed")]
    fn resume_without_the_servers_executable_is_refused_and_starts_nothing(executable: Executable) {
        let dir = TempDir::new().unwrap();
        let caudra = match executable {
            Executable::Unknown => None,
            Executable::Removed => {
                let removed = dir.path().join(REMOVED_EXECUTABLE);
                fs::write(&removed, EXITS).unwrap();
                fs::remove_file(&removed).unwrap();
                Some(removed)
            }
        };
        let terminals = Terminals {
            caudra,
            ..Terminals::default()
        };
        let session = SessionId::generate().to_string();

        let started = terminals.start(OpenRequest::resuming(dir.path().to_path_buf(), &session));
        let held = terminals.open().places.len();
        terminals.close_every();

        let refused = started.unwrap_err();
        assert_eq!(
            refused.to_string(),
            TerminalRefusal::NoExecutable.to_string()
        );
        assert_eq!(
            refused.into_response().status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(held, 0);
    }

    #[test]
    fn a_relative_executable_is_not_used() {
        assert_eq!(usable_executable(PathBuf::from(RELATIVE_EXECUTABLE)), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_executable_deleted_since_the_server_started_is_not_used() {
        let mut deleted = env::current_exe().unwrap().into_os_string();
        deleted.push(DELETED_SUFFIX);

        assert_eq!(usable_executable(deleted.into()), None);
    }

    #[test]
    fn an_absolute_executable_is_used() {
        let executable = env::current_exe().unwrap();

        assert_eq!(usable_executable(executable.clone()), Some(executable));
    }

    #[test]
    fn a_command_beside_a_resume_is_refused() {
        let dir = TempDir::new().unwrap();
        let terminals = Terminals::default();
        let request = OpenRequest {
            command: Some(EXITS.to_owned()),
            ..OpenRequest::resuming(dir.path().to_path_buf(), &SessionId::generate().to_string())
        };

        let refused = terminals.start(request).unwrap_err();

        assert_eq!(
            refused.to_string(),
            TerminalRefusal::CommandAndResume.to_string()
        );
        assert_eq!(refused.into_response().status(), StatusCode::BAD_REQUEST);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::iter;
    use std::net::SocketAddr;
    #[cfg(target_os = "macos")]
    use std::os::fd::RawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::Command;
    use std::sync::LazyLock;

    use futures_util::SinkExt;
    use http::Method;
    use http::header::{ORIGIN, SEC_WEBSOCKET_PROTOCOL};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, DuplexStream, duplex};
    use tokio::net::TcpStream;
    use tokio::runtime::{Builder, Runtime};
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::Error as SocketError;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use caudra_terminal_holder::session::{self, ProcessTable};
    use caudra_terminal_host::PANE_ENVIRONMENT;
    use portable_pty::ChildKiller;

    use super::boundary::CHECKPOINT_BYTES;
    use super::screen::{FRAME_PART_TAG, FRAMES_IN_FLIGHT, SYNC_TAG};
    use super::*;
    use crate::SERVE_LIMITS;
    use crate::acp_socket::{ACP_PROTOCOL, SOCKET_LIMITS, TICKET_PATH, TICKET_PROTOCOL_PREFIX};
    use crate::auth::UNAUTHORIZED;
    use crate::events::EVENTS_PATH;
    use crate::slow_link::{LinkSpec, SlowLink};
    use crate::test_server::{
        RAW_MODE, Reply, SYNC_MODE, TestServer, echo, own_acp_path,
        pongs_buffered_for_a_ping_flood, reads_watched, self_path, short_page_frame_bytes,
        terminal_hello,
    };
    use crate::workbench::PROTOCOL as WORKBENCH_PROTOCOL;
    use crate::workbench::intel::NOT_ANALYSED;

    const PAGE_SCHEME: &str = "http://";
    const ID_PLACEHOLDER: &str = "{id}";
    const ID_FIELD: &str = "id";
    const TICKET_FIELD: &str = "ticket";
    /// Long enough for anything a terminal test waits for, so a terminal
    /// that never answers fails the test instead of hanging it.
    const WAIT: Duration = Duration::from_secs(30);
    const PIDS_MARKER: &str = "pids ";
    /// A shell and a child of it in its process group, which print their
    /// process ids and wait.
    const SAME_GROUP: &str = r#"exec /bin/sh -c 'sleep 1000 & echo "pids $! $$"; wait'"#;
    /// The same with job control on, so the child gets a group of its own.
    const OWN_GROUP: &str = r#"exec /bin/sh -c 'set -m; sleep 1000 & echo "pids $! $$"; wait'"#;
    /// The same with hangups ignored, so only a kill ends them.
    const IGNORES_HANGUP: &str =
        r#"exec /bin/sh -c 'trap "" HUP; sleep 1000 & echo "pids $! $$"; wait'"#;
    /// A background job in a group of its own that only a kill ends.
    const OWN_GROUP_IGNORES_HANGUP: &str =
        r#"exec /bin/sh -c 'set -m; trap "" HUP; sleep 1000 & echo "pids $! $$"; wait'"#;
    /// A shell that ignores hangups and starts a process that does too until
    /// it is killed, so a kill can land between two of its starts.
    const FORKS_IGNORING_HANGUP: &str = r#"exec /bin/sh -c 'trap "" HUP; echo "pids $$"; while :; do sleep 1000 & sleep 0.01; done'"#;
    const PRINTS_ITS_PID_AND_EXITS: &str = r#"echo "pids $$""#;
    const WAITS_FOR_INPUT: &str = "exec cat";
    const PING_CLOCK: f64 = 12.5;
    const OPENED_FILE: &str = "opened.ts";
    const OPEN_FIELD: &str = "open";
    const OPEN_REFUSED_FIELD: &str = "openRefused";
    const UNKNOWN_WORKTREE: &str = "unknown";
    const NESTED_DIRECTORY: &str = "nested";
    const NESTED_FILE: &str = "inside.ts";
    const TYPE_FIELD: &str = "type";
    const PATHS_FIELD: &str = "paths";
    /// The type of the frame a workbench watch starts with once it is live.
    const WATCH_READY: &str = "ready";
    /// The field only the control frame that says where live output starts has.
    const RESUMED_FIELD: &str = "cursor";
    const UNKNOWN_MODE: &str = "fast";
    const RAW_READ_WAITED: &str = "a raw read waited on the screen's lock";
    /// Names a page for each socket the rig opens.
    static PAGES: AtomicUsize = AtomicUsize::new(0);
    const FIRST_LINE: &[u8] = b"one\n";
    const SECOND_LINE: &[u8] = b"two\n";
    /// [`FIRST_LINE`] as the terminal echoes it, then as `cat` prints it.
    const ECHOED_AND_PRINTED: &str = "one\r\none";
    /// A tag no page message starts with.
    const UNKNOWN_TAG: u8 = b'x';
    const FIRST_WORD: &str = "one";
    const SECOND_WORD: &str = "two";
    const TWO_WORDS: &str = "exec /bin/sh -c 'printf one; read x; printf two; read y'";
    const LAST_WORD: &str = "done";
    const PRINTS_AND_EXITS: &str = "printf done";
    const TERMINAL_TYPE: &str = r#"printf '%s %s %s' "$TERM" "$COLORTERM" "$CAUDRA_WEB_TERMINAL""#;
    const TRUECOLOR_XTERM_IN_A_PAGE: &str = "xterm-256color truecolor 1";
    const INHERITED_TERM: &str = "dumb";
    const PRINTS_ITS_ENVIRONMENT: &str = "env; printf done";
    const HOST_VALUE: &str = "from-the-servers-terminal";
    /// What hosts, multiplexers, terminal apps and editors set beside the
    /// variables a host forwards, Orca's secrets among them, and an overlay of
    /// Orca's, VS Code's askpass and its commit editor, each beside what marks
    /// it, all of one value.
    const HOST_SET_VARIABLES: &[&str] = &[
        "ORCA_AGENT_HOOK_TOKEN",
        "ORCA_CONFIG_TOKEN",
        "ORCA_OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG_DIR",
        "GIT_ASKPASS",
        "VSCODE_GIT_ASKPASS_MAIN",
        "GIT_EDITOR",
        "VSCODE_GIT_EDITOR_MAIN",
        "VSCODE_GIT_IPC_HANDLE",
        "VSCODE_NONCE",
        "ALACRITTY_WINDOW_ID",
        "KONSOLE_DBUS_SESSION",
        "VTE_VERSION",
        "WINDOWID",
        "GHOSTTY_RESOURCES_DIR",
        "TERMINATOR_UUID",
        "ORCA_AGENT_LAUNCH_TOKEN",
        "ORCA_CLOUD_AUTH_TOKEN",
        "ORCA_AGENT_HOOK_PORT",
        "ORCA_AGENT_HOOK_ENDPOINT",
        "ZELLIJ",
        "ZELLIJ_SESSION_NAME",
        "TMUX",
        "TMUX_PANE",
        "STY",
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "ZELLIJ_PANE_ID",
        "WEZTERM_PANE",
        "ITERM_SESSION_ID",
        "KITTY_WINDOW_ID",
        "KITTY_LISTEN_ON",
        "KITTY_PID",
        "LC_TERMINAL",
        "LC_TERMINAL_VERSION",
        "TERM_SESSION_ID",
        "WT_SESSION",
        "VSCODE_IPC_HOOK_CLI",
        "NVIM",
        "NVIM_LISTEN_ADDRESS",
    ];
    /// The user's own configuration of the terminal, host and agents the
    /// server runs with, none beside what marks a host's.
    const KEPT_CONFIGURATION: &[&str] = &[
        "ZELLIJ_CONFIG_DIR",
        "ZELLIJ_CONFIG_FILE",
        "WEZTERM_CONFIG_FILE",
        "WEZTERM_CONFIG_DIR",
        "HERDR_CONFIG_PATH",
        "ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX",
        "NVIM_APPNAME",
        "OPENCODE_CONFIG_DIR",
        "CODEX_HOME",
        "GIT_ASKPASS",
        "GIT_EDITOR",
    ];
    /// What marks a [`KEPT_CONFIGURATION`] variable as a host's own, which
    /// the server's environment may hold.
    const HOST_MARKS: &[&str] = &[
        "VSCODE_GIT_ASKPASS_MAIN",
        "VSCODE_GIT_ASKPASS_NODE",
        "VSCODE_GIT_EDITOR_MAIN",
        "VSCODE_GIT_EDITOR_NODE",
        "ORCA_OPENCODE_CONFIG_DIR",
        "ORCA_CODEX_HOME",
    ];
    /// Where Orca's data account keeps the state and data of what runs in its
    /// terminals, the server's Caudra among them.
    const ORCA_DATA_ACCOUNT: &[(&str, &str, &str)] = &[
        ("XDG_STATE_HOME", "ORCA_DATA_ACCOUNT_STATE_HOME", "state"),
        ("XDG_DATA_HOME", "ORCA_DATA_ACCOUNT_DATA_HOME", "data"),
    ];
    const RESOLVES_ITS_STATE_DIR: &str = "CAUDRA_TEST_RESOLVES_ITS_STATE_DIR";
    const STATE_DIR_RESOLVER: &str = "terminal::tests::state_dir_resolver_process";
    const STATE_DIR_MARK: &str = "state-dir=";
    const PRINTS_ITS_NAMESPACE: &str = r#"printf 'namespace=%s\n' "$CAUDRA_NAMESPACE""#;
    const NAMESPACE_MARK: &str = "namespace=";
    const SERVES_IN_A_NAMESPACE: &str = "CAUDRA_TEST_SERVES_IN_A_NAMESPACE";
    const NAMESPACED_SERVER: &str = "terminal::tests::namespaced_server_process";
    const GIVEN_NAMESPACE: &str = "caudra-given-namespace";
    const RESUME_FIELD: &str = "resume";
    const PROBE: &str = "probe";
    const ARGUMENTS_FILE: &str = "arguments";
    const DECOY_DIR: &str = "decoys";
    const DECOY_RAN: &str = "decoy-ran";
    const PATH_VARIABLE: &str = "PATH";
    const EXECUTABLE_MODE: u32 = 0o755;
    const SCRIPT_HEADER: &str = "#!/bin/sh\n";
    /// A shell that ignores hangups and names itself with bytes that are no
    /// UTF-8, a `)` and a `(` among them.
    #[cfg(target_os = "linux")]
    const RENAMES_ITSELF: &str = r#"exec /bin/sh -c 'trap "" HUP; printf "\377\376 )(x" > /proc/$$/comm; echo "pids $$"; while :; do sleep 1; done'"#;
    /// Leaves the terminal's session and keeps the terminal open.
    #[cfg(target_os = "linux")]
    const ESCAPES_HOLDING_THE_TERMINAL: &str =
        r#"exec /bin/sh -c 'setsid /bin/sh -c "echo \"pids \$\$\"; exec sleep 1000" & wait'"#;
    const LOGIN_SHELL: &str = "/bin/sh";
    const HOME_VARIABLE: &str = "HOME";
    const ASKS_ITS_NAME: &[u8] = b"echo \"argv0 $0\"\n";
    const LOGIN_SHELL_NAME: &str = "argv0 -sh";
    /// Kills a fake process takes before it dies.
    const KILLS_TO_DIE: usize = 3;
    const PRINTS_ITS_SIZE: &str = "exec /bin/sh -c 'read x; stty size'";
    /// After a line of input, a cell of its own true colour for most of a
    /// screen of [`WIDE_COLS`] by [`WIDE_ROWS`], then [`LAST_WORD`].
    const PRINTS_A_TRUE_COLOUR_SCREEN: &str = r#"exec /bin/sh -c 'read x; i=0; while [ $i -lt 11000 ]; do printf "\033[38;2;%d;%d;%dm\033[48;2;%d;%d;%dmx" $((i % 256)) $((i / 256)) $((i * 7 % 256)) $((i * 3 % 256)) $((i * 5 % 256)) $((i / 47 % 256)); i=$((i + 1)); done; printf "\033[mdone"; read y'"#;
    const WIDE_COLS: u16 = 200;
    const WIDE_ROWS: u16 = 60;
    const TYPED_LINES: [&[u8]; 4] = [b"one\n", b"two\n", b"three\n", b"four\n"];
    const LAST_TYPED: &str = "four";
    const NEW_COLS: u16 = 123;
    const NEW_ROWS: u16 = 45;
    const CELL_WIDTH: f64 = 9.0;
    const CELL_HEIGHT: f64 = 17.5;
    const NEW_SIZE: &str = "45 123";
    const ENTER: &[u8] = b"\n";
    const RELATIVE_DIR: &str = "relative/dir";
    const MISSING_DIR: &str = "missing";
    const PLAIN_FILE: &str = "file.txt";
    /// More output than the ring and the loopback buffers between server and
    /// page hold together.
    const FLOOD_BYTES: usize = 32 * 1024 * 1024;
    /// The alternate screen, mouse reports and bracketed paste, as `printf`
    /// reads them and as a page gets them back.
    const ALTERNATE_MODES_SET: &str = "\\033[?1049h\\033[?1000h\\033[?2004h";
    const ALTERNATE_MODES_RESTORED: &[u8] = b"\x1b[?1049h\x1b[?1000h\x1b[?2004h";
    const PICTURE_BYTES: usize = RING_BYTES + RING_BYTES / 2;
    const PICTURE_BYTE: char = 'A';
    const PICTURE_DRAWN: &str = "drawn";
    const REDRAWN: &str = "redrawn";
    const SLEEP_SECONDS: f32 = 0.05;
    /// Prime, so each byte of the stream says where it is.
    const STREAM_MODULUS: usize = 251;
    const ODD_WRITE: usize = 7_919;
    /// A pipe far smaller than a frame, so the server writes the next frame
    /// only once the page read most of the last.
    const TINY_PIPE: usize = 1024;
    const REPLAY_CHUNKS: usize = 4;
    const LIVE_OUTPUT: &[u8] = b"live";
    const PASTE_ON: &[u8] = b"\x1b[?2004h";
    const DEVICE_ATTRIBUTES: &[u8] = b"\x1b[c";
    const SECONDARY_ATTRIBUTES: &[u8] = b"\x1b[>c";
    const UNANSWERED_FIELD: &str = "unanswered";
    const TOUCHES: &str = "touch";
    const START_FAILED: &str = "no pseudo terminal";
    /// Leaves the terminal's session holding the terminal in raw mode, so it
    /// keeps all input for the process, which never reads it. A background
    /// job's input is not the terminal, so it sets the one it writes to.
    #[cfg(target_os = "linux")]
    const ESCAPES_AND_NEVER_READS: &str = r#"exec /bin/sh -c 'setsid /bin/sh -c "stty raw -echo <&1; echo \"pids \$\$\"; exec sleep 1000" & wait'"#;
    #[cfg(target_os = "linux")]
    const CLOSES: usize = 3;
    #[cfg(target_os = "linux")]
    const DESCRIPTORS: &str = "/proc/self/fd";
    /// Far more input than a terminal holds for a process yet to read it.
    const PASTE_BYTES: usize = 256 * 1024;
    const READY: &str = "ready";
    /// Takes no input, with the terminal in raw mode so it keeps all of it.
    const NEVER_READS: &str = "exec /bin/sh -c 'stty raw -echo; echo ready; exec sleep 1000'";
    /// More input than the terminal and the queue to it hold.
    const INPUT_FILLING_FRAMES: usize = 128;
    const INPUT_FILLING_BYTES: usize = 512;
    const WRITES_FOREVER: &str = "exec cat /dev/zero";
    const HELD_FOR: Duration = Duration::from_secs(3600);
    const SHORT_LENGTH_MASK: u8 = 0x7f;
    /// RFC 6455: these short lengths say the length follows in more bytes.
    const LENGTH_IN_TWO_BYTES: u8 = 126;
    const LENGTH_IN_EIGHT_BYTES: u8 = 127;
    const CLOSED_BEFORE_SIGN_OUT: &str = "the socket closed before its device was signed out";
    /// Far less than the send and idle timeouts, which would close a socket
    /// that the sign-out left open.
    const SIGNED_OUT_WITHIN: Duration = Duration::from_secs(5);
    const SOCKET_OUTLIVED_SIGN_OUT: &str = "a socket outlived its device's sign-out";
    const STREAM_OUTLIVED_SIGN_OUT: &str = "an event stream outlived its device's sign-out";
    const SNAPSHOT_EVENT_LINE: &str = "event: snapshot";
    const NO_SNAPSHOT: &str = "the event stream sent no snapshot";
    const STILL_READING: &str = "the server read past input the shell never took";
    const UNBOUNDED_PONGS: &str = "the server buffered pongs past its write buffer cap";
    /// Long enough for a socket to fill the buffers it writes to.
    const QUIET: Duration = Duration::from_millis(300);
    #[cfg(target_os = "macos")]
    const DEV_NULL: &str = "/dev/null";
    /// The slow profile: a 300 ms round trip at 256 kbit/s.
    const SLOW_RTT: Duration = Duration::from_millis(300);
    const SLOW_KBPS: u64 = 256;
    const SLOW_STALL: Duration = Duration::from_secs(2);
    /// Lines of a flood far longer than the slow link carries while the
    /// tests run, of at least [`MIN_FLOOD_LINE`] bytes each.
    const FLOOD_LINES: usize = 200_000;
    const MIN_FLOOD_LINE: usize = "1\r\n".len();
    /// Lines the slow link carries in about a second.
    const CUT_LINES: usize = 6_000;
    /// A line of the [`CUT_LINES`] flood the link is cut after.
    const CUT_AFTER: &str = "\r\n500\r\n";
    /// What the raw page reads of the flood before the test looks at it.
    const LAGGING_READ: usize = 4 * 1024;

    type Client = WebSocketStream<TcpStream>;

    /// A sync frame a page heard, how many notices came before it, and the
    /// messages it came in.
    struct Heard {
        number: u32,
        at: u64,
        notices: usize,
        parts: usize,
    }

    /// What a page heard on one socket.
    #[derive(Default)]
    struct Page {
        /// The output, or in sync mode the bodies of the frames.
        output: Vec<u8>,
        /// The control frame, and how much output came before it.
        resumed: Option<(Value, usize)>,
        /// Every other control frame, and how much output came before each.
        notices: Vec<(Value, usize)>,
        frames: Vec<Heard>,
        /// The parts of a frame whose last part is still to come.
        parts: Vec<Vec<u8>>,
        close: Option<u16>,
    }

    impl Page {
        fn shows(&self, text: &str) -> bool {
            contains(&self.output, text)
        }

        fn replayed(&self) -> &[u8] {
            &self.output[..self.resumed.as_ref().unwrap().1]
        }

        fn heard(&self, notice: &Value) -> bool {
            self.notices.iter().any(|(heard, _)| heard == notice)
        }
    }

    struct Rig {
        server: TestServer,
        runtime: Runtime,
        dir: TempDir,
    }

    impl Rig {
        fn start() -> Self {
            Self::start_with(SOCKET_LIMITS)
        }

        fn start_with(socket_limits: SocketLimits) -> Self {
            Self {
                server: TestServer::start_serving(SERVE_LIMITS, socket_limits, echo()),
                runtime: Builder::new_current_thread().enable_all().build().unwrap(),
                dir: TempDir::new().unwrap(),
            }
        }

        fn api(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
            let secret = self.server.server.secret().expose().to_owned();
            self.server.send(method, path, |request| {
                let request = request.bearer_auth(secret);
                match body {
                    Some(body) => request.json(&body),
                    None => request,
                }
            })
        }

        fn open_in(&self, cwd: &std::path::Path, command: Option<&str>) -> Reply {
            self.api(
                Method::POST,
                &self_path(TERMINALS_PATH),
                Some(json!({ "cwd": cwd, "command": command })),
            )
        }

        fn open(&self, command: Option<&str>) -> TerminalId {
            let reply = self.open_in(self.dir.path(), command);
            assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
            let info: Value = serde_json::from_str(&reply.body).unwrap();
            TerminalId(info[ID_FIELD].as_u64().unwrap())
        }

        fn ticket_at(&self, path: &str) -> String {
            let reply = self.api(Method::POST, path, None);
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            body[TICKET_FIELD].as_str().unwrap().to_owned()
        }

        fn ticket(&self, id: TerminalId) -> String {
            self.ticket_at(&at(TERMINAL_TICKET_PATH, id))
        }

        /// A ticket from `path` for whoever holds `credential`.
        fn ticket_for(&self, path: &str, credential: &str) -> String {
            let reply = self.server.send(Method::POST, path, |request| {
                request.bearer_auth(credential)
            });
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            body[TICKET_FIELD].as_str().unwrap().to_owned()
        }

        /// The chat socket, opened with `ticket` from a page this server
        /// served.
        fn open_chat(&self, ticket: &str) -> Client {
            self.open_socket(&own_acp_path(), ACP_PROTOCOL, ticket)
        }

        /// The socket at `path` speaking `protocol`, opened with `ticket` from
        /// a page this server served.
        fn open_socket(&self, path: &str, protocol: &str, ticket: &str) -> Client {
            let addr = self.server.server.url().addr();
            let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
            let protocols = format!("{protocol}, {TICKET_PROTOCOL_PREFIX}{ticket}");
            let headers = request.headers_mut();
            headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
            headers.insert(ORIGIN, format!("{PAGE_SCHEME}{addr}").parse().unwrap());
            self.runtime.block_on(async {
                let stream = TcpStream::connect(addr).await.unwrap();
                client_async(request, stream).await.unwrap().0
            })
        }

        /// The command that has the terminal, once a line is typed, ask to
        /// open `file` in the rig's directory at line 3.
        fn asks_to_open(&self, file: &str) -> String {
            let path = self.dir.path().join(file).to_string_lossy().into_owned();
            format!(
                r#"read line; printf '\033]7520;open:token=%s:path=%s:line=3\007' "${TOKEN_VARIABLE}" "{}"; exec cat"#,
                STANDARD.encode(path)
            )
        }

        /// The workbench watch on `worktree`.
        fn open_watch(&self, worktree: &str) -> Client {
            let ticket = self.ticket_at(&self_path(&format!("/worktrees/{worktree}/watch/ticket")));
            let path = self_path(&format!("/worktrees/{worktree}/watch/connect"));
            self.open_socket(&path, WORKBENCH_PROTOCOL, &ticket)
        }

        /// The worktree id the page gets for a file a program in a terminal
        /// opens in the rig's directory, which no project lists.
        fn loose_worktree(&self) -> String {
            fs::write(self.dir.path().join(OPENED_FILE), "").unwrap();
            let id = self.open(Some(&self.asks_to_open(OPENED_FILE)));
            let mut typist = self.connect(id, 0);
            self.type_in(&mut typist, FIRST_LINE);
            let mut typed = Page::default();
            self.read_until(&mut typist, &mut typed, |page| open_notice(page).is_some());
            open_notice(&typed).unwrap()[OPEN_FIELD]["worktree"]
                .as_str()
                .unwrap()
                .to_owned()
        }

        /// The next text frame on `client`, as JSON.
        fn next_frame(&self, client: &mut Client) -> Value {
            self.runtime.block_on(async {
                time::timeout(WAIT, async {
                    loop {
                        if let Message::Text(text) = client.next().await.unwrap().unwrap() {
                            return serde_json::from_str(&text).unwrap();
                        }
                    }
                })
                .await
                .unwrap()
            })
        }

        /// The code `client` was closed with, reading past whatever else
        /// arrives first.
        fn close_code(&self, client: &mut Client) -> Option<u16> {
            self.runtime.block_on(async {
                time::timeout(WAIT, async {
                    while let Some(Ok(message)) = client.next().await {
                        if let Message::Close(frame) = message {
                            return frame.map(|frame| u16::from(frame.code));
                        }
                    }
                    None
                })
                .await
                .expect("the socket did not close in time")
            })
        }

        /// A socket to terminal `id` that offered `ticket` and said nothing
        /// yet.
        fn handshake(
            &self,
            id: TerminalId,
            ticket: Option<&str>,
        ) -> Result<Client, Box<SocketError>> {
            self.handshake_over(id, ticket, self.server.server.url().addr())
        }

        /// [`Self::handshake`] over a connection to `dialled`, which carries
        /// it to the server.
        fn handshake_over(
            &self,
            id: TerminalId,
            ticket: Option<&str>,
            dialled: SocketAddr,
        ) -> Result<Client, Box<SocketError>> {
            let addr = self.server.server.url().addr();
            let mut request = format!("ws://{addr}{}", at(TERMINAL_CONNECT_PATH, id))
                .into_client_request()
                .unwrap();
            let protocols = match ticket {
                Some(ticket) => format!("{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"),
                None => TERMINAL_PROTOCOL.to_owned(),
            };
            let headers = request.headers_mut();
            headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
            headers.insert(ORIGIN, format!("{PAGE_SCHEME}{addr}").parse().unwrap());
            self.runtime.block_on(async {
                let stream = TcpStream::connect(dialled).await.unwrap();
                client_async(request, stream)
                    .await
                    .map(|(client, _)| client)
                    .map_err(Box::new)
            })
        }

        /// A socket to terminal `id` whose page, new to the terminal, asked
        /// for output from `cursor`.
        fn connect_with(
            &self,
            id: TerminalId,
            cursor: i64,
            ticket: Option<&str>,
        ) -> Result<Client, Box<SocketError>> {
            let client = self.handshake(id, ticket)?;
            Ok(self.new_page(client, cursor, RAW_MODE))
        }

        /// A socket to terminal `id` over `link`, whose page, new to the
        /// terminal, asked for `mode` from `cursor`.
        fn connect_over(&self, link: &SlowLink, id: TerminalId, cursor: i64, mode: &str) -> Client {
            let client = self
                .handshake_over(id, Some(&self.ticket(id)), link.addr())
                .unwrap();
            self.new_page(client, cursor, mode)
        }

        fn new_page(&self, mut client: Client, cursor: i64, mode: &str) -> Client {
            let page = format!("page-{}", PAGES.fetch_add(1, Ordering::Relaxed));
            self.send_frame(
                &mut client,
                &terminal_hello(&page, FIRST_INPUT, cursor, mode),
            );
            client
        }

        /// A socket to terminal `id` whose page takes frames of its screen.
        fn connect_sync(&self, id: TerminalId) -> Client {
            let mut client = self.handshake(id, Some(&self.ticket(id))).unwrap();
            self.send_frame(
                &mut client,
                &terminal_hello(NAMED_PAGE, FIRST_INPUT, END_CURSOR, SYNC_MODE),
            );
            client
        }

        fn connect(&self, id: TerminalId, cursor: i64) -> Client {
            self.connect_with(id, cursor, Some(&self.ticket(id)))
                .unwrap()
        }

        /// A socket to terminal `id` a signed-in browser opened, and its
        /// device's id.
        fn connect_as_device(&self, id: TerminalId) -> (Client, String) {
            let token = self.server.device_token();
            let reply = self
                .server
                .send(Method::POST, &at(TERMINAL_TICKET_PATH, id), |request| {
                    request.bearer_auth(&token)
                });
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            let ticket = body[TICKET_FIELD].as_str().unwrap();
            let client = self.connect_with(id, 0, Some(ticket)).unwrap();
            (client, self.server.device_id(&token))
        }

        fn read_until(&self, client: &mut Client, page: &mut Page, done: impl Fn(&Page) -> bool) {
            self.runtime.block_on(async {
                time::timeout(WAIT, async {
                    while !done(page) && page.close.is_none() {
                        match client.next().await {
                            Some(Ok(Message::Binary(frame))) => match frame[0] {
                                CONTROL_TAG => {
                                    let control: Value =
                                        serde_json::from_slice(&frame[1..]).unwrap();
                                    let at = page.output.len();
                                    if control.get(RESUMED_FIELD).is_some() {
                                        page.resumed = Some((control, at));
                                    } else {
                                        page.notices.push((control, at));
                                    }
                                }
                                OUTPUT_TAG => page.output.extend_from_slice(&frame[1..]),
                                FRAME_PART_TAG => page.parts.push(frame[1..].to_vec()),
                                SYNC_TAG => {
                                    page.parts.push(frame[1..].to_vec());
                                    let parts = mem::take(&mut page.parts);
                                    let (header, _) =
                                        parts[0].split_at(size_of::<u32>() + size_of::<u64>());
                                    let (number, at) = header.split_at(size_of::<u32>());
                                    for part in &parts {
                                        let (part_header, body) = part.split_at(header.len());
                                        assert_eq!(part_header, header, "a part of another frame");
                                        page.output.extend_from_slice(body);
                                    }
                                    page.frames.push(Heard {
                                        number: u32::from_be_bytes(number.try_into().unwrap()),
                                        at: u64::from_be_bytes(at.try_into().unwrap()),
                                        notices: page.notices.len(),
                                        parts: parts.len(),
                                    });
                                }
                                tag => panic!("a frame tagged {tag}"),
                            },
                            Some(Ok(Message::Close(frame))) => {
                                page.close = frame.map(|frame| u16::from(frame.code));
                            }
                            Some(Ok(_)) => {}
                            None | Some(Err(_)) => return,
                        }
                    }
                })
                .await
                .expect("the terminal did not answer in time");
            });
        }

        fn control(&self, client: &mut Client, control: Value) {
            let mut frame = vec![CONTROL_TAG];
            frame.extend(serde_json::to_vec(&control).unwrap());
            self.send_frame(client, &frame);
        }

        fn type_in(&self, client: &mut Client, input: &[u8]) {
            self.send_frame(client, &[&[OUTPUT_TAG], input].concat());
        }

        fn send_frame(&self, client: &mut Client, frame: &[u8]) {
            self.runtime
                .block_on(client.send(Message::binary(frame.to_vec())))
                .unwrap();
        }

        /// The process ids a command that prints [`PIDS_MARKER`] printed.
        fn pids(&self, id: TerminalId) -> Vec<libc::pid_t> {
            let mut client = self.connect(id, 0);
            let mut page = Page::default();
            self.read_until(&mut client, &mut page, |page| {
                printed_pids(&page.output).is_some()
            });
            printed_pids(&page.output).unwrap()
        }

        fn listed(&self) -> Vec<TerminalInfo> {
            let reply = self.api(Method::GET, &self_path(TERMINALS_PATH), None);
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            serde_json::from_str(&reply.body).unwrap()
        }
    }

    fn at(template: &str, id: TerminalId) -> String {
        self_path(&template.replace(ID_PLACEHOLDER, &id.0.to_string()))
    }

    /// The notice that had `page` open a file, if one did.
    fn open_notice(page: &Page) -> Option<&Value> {
        page.notices
            .iter()
            .map(|(notice, _)| notice)
            .find(|notice| notice.get(OPEN_FIELD).is_some())
    }

    /// A resize as a page sends it, with cells of [`CELL_WIDTH`] by
    /// [`CELL_HEIGHT`].
    fn resize_to(cols: u16, rows: u16) -> Value {
        json!({
            "cols": cols,
            "rows": rows,
            "cellWidth": CELL_WIDTH,
            "cellHeight": CELL_HEIGHT,
            "pixelWidth": f64::from(cols) * CELL_WIDTH,
            "pixelHeight": f64::from(rows) * CELL_HEIGHT,
        })
    }

    fn contains(output: &[u8], text: &str) -> bool {
        output
            .windows(text.len())
            .any(|window| window == text.as_bytes())
    }

    fn printed_pids(output: &[u8]) -> Option<Vec<libc::pid_t>> {
        let output = String::from_utf8_lossy(output);
        let (_, rest) = output.split_once(PIDS_MARKER)?;
        let (line, _) = rest.split_once('\n')?;
        Some(
            line.split_whitespace()
                .map(|pid| pid.parse().unwrap())
                .collect(),
        )
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn alive(pid: libc::pid_t) -> bool {
        session::runs(pid)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn alive(pid: libc::pid_t) -> bool {
        held(pid)
    }

    /// Whether `pid` still names a process, a zombie included.
    fn held(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// A reaper no test ends, for terminals a test starts on their own.
    static TEST_REAPER: LazyLock<Reaper> = LazyLock::new(Reaper::default);

    fn start_in(dir: &std::path::Path, program: CommandBuilder) -> Terminal {
        let reaper = TEST_REAPER.adopter().unwrap();
        Terminal::start(
            TerminalId(1),
            dir.to_path_buf(),
            None,
            program,
            NodeChanges::default(),
            reaper,
            &LEFT_RUNNING,
        )
        .unwrap()
    }

    fn type_into(terminal: &Terminal, input: &[u8]) {
        lock(&terminal.input)
            .as_ref()
            .unwrap()
            .try_send(Bytes::copy_from_slice(input).into())
            .unwrap();
    }

    /// What the terminal wrote once `done` holds for it or it exited.
    fn output_until(terminal: &Terminal, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let mut changes = terminal.shared.changes.subscribe();
        runtime.block_on(async {
            time::timeout(WAIT, async {
                loop {
                    changes.borrow_and_update();
                    let (held, exited) = {
                        let output = terminal.shared.output();
                        (ring_holds(&output.ring), output.exited)
                    };
                    if exited || done(&held) {
                        return held;
                    }
                    changes.changed().await.unwrap();
                }
            })
            .await
            .expect("the terminal did not answer in time")
        })
    }

    fn stream(len: usize) -> Vec<u8> {
        (0..len)
            .map(|at| u8::try_from(at % STREAM_MODULUS).unwrap())
            .collect()
    }

    fn ring_holds(ring: &RingBuffer) -> Vec<u8> {
        let mut held = Vec::new();
        let len = usize::try_from(ring.end_offset() - ring.start_offset()).unwrap();
        ring.copy(ring.start_offset(), len, &mut held);
        held
    }

    #[test_case(&[RING_BYTES + 5] ; "one_write_larger_than_the_ring")]
    #[test_case(&[RING_BYTES - 1, ODD_WRITE] ; "a_write_that_overflows")]
    #[test_case(&[CHUNK_BYTES; 40] ; "many_writes")]
    #[test_case(&[ODD_WRITE] ; "less_than_the_ring")]
    fn ring_keeps_only_the_last_two_mebibytes(writes: &[usize]) {
        let total: usize = writes.iter().sum();
        let written = stream(total);
        let mut ring = RingBuffer::new(RING_BYTES);

        let mut at = 0;
        for len in writes {
            ring.push(&written[at..at + len]);
            at += len;
        }

        let kept = total.min(RING_BYTES);
        assert_eq!(ring.end_offset(), total as u64);
        assert_eq!(ring.start_offset(), (total - kept) as u64);
        assert_eq!(ring_holds(&ring), written[total - kept..]);
    }

    #[test_case(0 ; "from_the_ring_start")]
    #[test_case(1 ; "one_byte_in")]
    #[test_case(RING_BYTES / 2 + 3 ; "halfway")]
    #[test_case(RING_BYTES ; "at_the_end")]
    fn replay_from_any_cursor_in_the_ring_has_no_gap(into_ring: usize) {
        let total = RING_BYTES + RING_BYTES / 2;
        let written = stream(total);
        let shared = Shared::new();
        for chunk in written.chunks(ODD_WRITE) {
            shared.push(chunk);
        }
        let start = (total - RING_BYTES) as u64;
        let mut cursor = start + into_ring as u64;
        let mut replayed = Vec::new();

        while let Reading::Output(frame) = shared.read(cursor, u64::MAX) {
            assert_eq!(frame[0], OUTPUT_TAG);
            assert!(frame.len() <= CHUNK_BYTES + 1);
            cursor += frame.len() as u64 - 1;
            replayed.extend_from_slice(&frame[1..]);
        }

        assert_eq!(cursor, total as u64);
        assert_eq!(
            replayed,
            written[usize::try_from(start).unwrap() + into_ring..]
        );
    }

    enum Asked {
        End,
        AtTheStart,
        InTheRing,
        AtTheEnd,
        BeforeTheRing,
        PastTheEnd,
    }

    #[test_case(Asked::End ; "end")]
    #[test_case(Asked::AtTheStart ; "at_the_start")]
    #[test_case(Asked::InTheRing ; "in_the_ring")]
    #[test_case(Asked::AtTheEnd ; "at_the_end")]
    #[test_case(Asked::BeforeTheRing ; "before_the_ring")]
    #[test_case(Asked::PastTheEnd ; "past_the_end")]
    fn page_resumes_where_the_ring_still_holds_its_cursor(asked: Asked) {
        let shared = Shared::new();
        let text = vec![b'x'; RING_BYTES + ODD_WRITE - PASTE_ON.len()];
        shared.push(&[PASTE_ON, &text].concat());
        let (start, end) = (ODD_WRITE as u64, (RING_BYTES + ODD_WRITE) as u64);
        let in_the_ring = start + 1;
        let checkpoint = start.next_multiple_of(CHECKPOINT_BYTES);

        let (cursor, expected) = match asked {
            Asked::End => (None, (end, false)),
            Asked::AtTheStart => (Some(start), (start, false)),
            Asked::InTheRing => (Some(in_the_ring), (in_the_ring, false)),
            Asked::AtTheEnd => (Some(end), (end, false)),
            Asked::BeforeTheRing => (Some(start - 1), (checkpoint, true)),
            Asked::PastTheEnd => (Some(end + 1), (checkpoint, true)),
        };

        let (from, truncated) = expected;
        assert_eq!(
            shared.resume(cursor).0,
            Resume {
                from,
                until: end,
                truncated,
                restore: if truncated {
                    PASTE_ON.to_vec()
                } else {
                    Vec::new()
                },
                redraw: false,
                unanswered: end - from,
            }
        );
    }

    #[test]
    fn replay_ends_at_the_output_it_started_with_though_more_arrives_meanwhile() {
        let shared = Arc::new(Shared::new());
        let replay = stream(REPLAY_CHUNKS * CHUNK_BYTES);
        shared.push(&replay);
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();

        let page = runtime.block_on(async {
            let (server_end, page_end) = duplex(TINY_PIPE);
            let server = WebSocketStream::from_raw_socket(server_end, Role::Server, None).await;
            let mut socket = WebSocketStream::from_raw_socket(page_end, Role::Client, None).await;
            let (mut sink, _stream) = server.split();
            let ended = CancellationToken::new();
            let hearing = async {
                let mut page = Page::default();
                let mut live_sent = false;
                while page.resumed.is_none() || page.output.len() < replay.len() + LIVE_OUTPUT.len()
                {
                    let Some(Ok(Message::Binary(frame))) = socket.next().await else {
                        panic!("the socket ended before the replay did");
                    };
                    match frame[0] {
                        CONTROL_TAG => {
                            let control: Value = serde_json::from_slice(&frame[1..]).unwrap();
                            if control.get(RESUMED_FIELD).is_some() {
                                page.resumed = Some((control, page.output.len()));
                            }
                        }
                        _ => page.output.extend_from_slice(&frame[1..]),
                    }
                    if !live_sent {
                        live_sent = true;
                        shared.push(LIVE_OUTPUT);
                    }
                }
                ended.cancel();
                page
            };
            let source = InputSources::default().source(NAMED_PAGE);
            let (_pongs, heard) = mpsc::channel(QUEUED_PONGS);
            let mut link = PageLink::new(&source, heard, Arc::new(Opens::new()).attach(NAMED_PAGE));
            let (_, page) = tokio::join!(
                pump(
                    &mut sink,
                    &shared,
                    Some(0),
                    &SOCKET_LIMITS,
                    &ended,
                    &mut link
                ),
                hearing
            );
            page
        });

        let (control, _) = page.resumed.as_ref().unwrap();
        assert_eq!(page.replayed(), replay);
        assert_eq!(control["cursor"], replay.len() as u64);
        assert_eq!(&page.output[replay.len()..], LIVE_OUTPUT);
    }

    /// The screen's frame of `shared` as a new sync page gets it.
    fn first_frame(shared: &Shared) -> Vec<u8> {
        let drawing = shared.screen();
        let drawn = drawing.drawn.as_ref().unwrap();
        match Syncing::default().poll(&drawn.screen, drawn.at, Instant::now(), false) {
            Poll::Frame(frame) => frame.body,
            Poll::Wait(_) | Poll::Hold(_) => panic!("a new sync page got no frame"),
        }
    }

    fn times_in(output: &[u8], text: &[u8]) -> usize {
        output
            .windows(text.len())
            .filter(|window| *window == text)
            .count()
    }

    #[test]
    fn screen_starts_from_the_ring_for_a_sync_socket_and_stops_after_the_last() {
        let shared = Arc::new(Shared::new());
        shared.push(LIVE_OUTPUT);

        let first = shared.watch_screen();
        let second = shared.watch_screen();
        drop(first);
        let drawn = first_frame(&shared);
        drop(second);

        assert_eq!(times_in(&drawn, LIVE_OUTPUT), 1);
        assert!(shared.screen().drawn.is_none());
    }

    /// The test holds the screen's lock, so the reader that pushes waits on
    /// it once the ring has the output and raw sockets heard of it, and the
    /// screen the test starts then from the ring already has what the
    /// reader then would draw.
    #[test]
    fn raw_socket_wakes_and_reads_while_the_screen_is_held_and_the_screen_draws_output_once() {
        let shared = Shared::new();
        let mut raw = shared.changes.subscribe();
        let sync = shared.screen_changes.subscribe();
        let deadline = Instant::now() + WAIT;
        let mut drawing = shared.screen();

        let (read, reader_waited, sync_woken_early) = thread::scope(|scope| {
            let reader = scope.spawn(|| shared.push(LIVE_OUTPUT));
            while !raw.has_changed().unwrap() {
                assert!(Instant::now() < deadline, "{RAW_READ_WAITED}");
                thread::yield_now();
            }
            raw.borrow_and_update();
            let Reading::Output(read) = shared.read(0, u64::MAX) else {
                panic!("{RAW_READ_WAITED}");
            };
            let reader_waited = !reader.is_finished();
            let sync_woken_early = sync.has_changed().unwrap();
            shared.start_screen(&mut drawing, Instant::now());
            drop(drawing);
            reader.join().unwrap();
            (read, reader_waited, sync_woken_early)
        });

        assert_eq!(&read[1..], LIVE_OUTPUT);
        assert!(reader_waited);
        assert!(!sync_woken_early);
        assert!(sync.has_changed().unwrap());
        assert_eq!(
            shared.screen().drawn.as_ref().unwrap().at,
            LIVE_OUTPUT.len() as u64
        );
        assert_eq!(times_in(&first_frame(&shared), LIVE_OUTPUT), 1);
    }

    #[test]
    fn cursor_the_ring_dropped_reads_as_behind() {
        let shared = Shared::new();
        shared.push(&stream(RING_BYTES + ODD_WRITE));

        assert!(matches!(shared.read(0, u64::MAX), Reading::Behind));
    }

    #[test]
    fn only_the_first_page_answers_the_output_no_page_received() {
        let shared = Arc::new(Shared::new());
        shared.push(DEVICE_ATTRIBUTES);

        let (first, left) = shared.resume(Some(0));
        let _attended = Attended::new(&shared, left);
        let (second, _) = shared.resume(Some(0));

        assert_eq!(first.unanswered, DEVICE_ATTRIBUTES.len() as u64);
        assert_eq!(second.unanswered, 0);
    }

    #[test]
    fn a_page_that_asked_for_output_from_now_on_answers_nothing() {
        let shared = Shared::new();
        shared.push(DEVICE_ATTRIBUTES);

        assert_eq!(shared.resume(None).0.unanswered, 0);
    }

    #[test]
    fn a_page_that_leaves_before_any_output_leaves_all_of_it_unseen() {
        let shared = Arc::new(Shared::new());
        let (resume, left) = shared.resume(Some(0));
        drop(Attended::new(&shared, left));

        assert_eq!(resume.unanswered, 0);
        assert_eq!(
            shared.output().unseen,
            Some(Unseen {
                from: 0,
                since: None
            })
        );
    }

    #[test_case(UNSEEN_ANSWER_WINDOW, Some(0) ; "within_the_window")]
    #[test_case(UNSEEN_ANSWER_WINDOW + Duration::from_millis(1), None ; "past_the_window")]
    fn a_page_answers_unseen_output_only_within_the_window_of_its_first_byte(
        after: Duration,
        answers: Option<u64>,
    ) {
        let shared = Shared::new();
        shared.push(DEVICE_ATTRIBUTES);
        let mut output = shared.output();
        let since = output.unseen.as_ref().unwrap().since.unwrap();
        let end = output.ring.end_offset();

        let left = output.attend(end, since + after);

        assert_eq!(left.answerable(end, since + after), answers);
    }

    #[test]
    fn once_the_last_page_leaves_the_output_after_what_it_received_is_unseen() {
        let shared = Arc::new(Shared::new());
        shared.push(LIVE_OUTPUT);
        let (_, left) = shared.resume(Some(0));
        let mut attended = Attended::new(&shared, left);
        attended.seen_until = LIVE_OUTPUT.len() as u64;
        let (_, other) = shared.resume(None);
        let mut staying = Attended::new(&shared, other);

        drop(attended);
        shared.push(DEVICE_ATTRIBUTES);
        let unseen_while_one_stayed = shared.output().unseen.is_some();
        staying.seen_until = shared.end_offset();
        drop(staying);
        shared.push(DEVICE_ATTRIBUTES);
        let (resume, _) = shared.resume(Some(0));

        assert!(!unseen_while_one_stayed);
        assert_eq!(resume.unanswered, DEVICE_ATTRIBUTES.len() as u64);
    }

    #[test]
    fn a_page_that_left_inside_its_replay_leaves_what_it_took_unseen() {
        let shared = Arc::new(Shared::new());
        shared.push(DEVICE_ATTRIBUTES);
        let (_, left) = shared.resume(Some(0));

        drop(Attended::new(&shared, left));
        let (resume, _) = shared.resume(Some(0));

        assert_eq!(resume.unanswered, DEVICE_ATTRIBUTES.len() as u64);
    }

    #[test]
    fn a_truncated_replay_answers_the_ring_but_not_the_modes_restored_before_it() {
        let shared = Shared::new();
        let text = vec![b'x'; RING_BYTES + ODD_WRITE - PASTE_ON.len()];
        shared.push(&[PASTE_ON, &text].concat());

        let (resume, _) = shared.resume(Some(0));

        assert!(resume.truncated);
        assert_eq!(resume.restore, PASTE_ON);
        assert_eq!(resume.unanswered, resume.until - resume.from);
    }

    #[test]
    fn a_sync_page_that_starts_the_screen_answers_only_the_queries_no_page_received() {
        let shared = Arc::new(Shared::new());
        shared.push(DEVICE_ATTRIBUTES);
        let (_, left) = shared.resume(Some(0));
        let mut raw = Attended::new(&shared, left);
        raw.seen_until = DEVICE_ATTRIBUTES.len() as u64;
        drop(raw);
        shared.push(SECONDARY_ATTRIBUTES);

        let (_watch, _, unseen_queries) = shared.watch_screen();
        let drawing = shared.screen();
        let drawn = drawing.drawn.as_ref().unwrap();
        let Poll::Frame(frame) =
            Syncing::answering(unseen_queries).poll(&drawn.screen, drawn.at, Instant::now(), false)
        else {
            panic!("a new sync page got no frame");
        };

        assert_eq!(times_in(&frame.body, SECONDARY_ATTRIBUTES), 1);
        assert_eq!(times_in(&frame.body, DEVICE_ATTRIBUTES), 0);
    }

    #[test]
    fn a_sync_page_that_joins_a_shown_screen_answers_nothing_before_it() {
        let shared = Arc::new(Shared::new());
        let _first = shared.watch_screen();
        shared.push(DEVICE_ATTRIBUTES);

        let (_second, _, unseen_queries) = shared.watch_screen();

        assert_eq!(unseen_queries, None);
        assert_eq!(times_in(&first_frame(&shared), DEVICE_ATTRIBUTES), 0);
    }

    #[test]
    fn page_gets_acks_for_what_the_shell_got() {
        let rig = Rig::start();
        let id = rig.open(Some(WAITS_FOR_INPUT));
        let mut client = rig.connect(id, 0);
        rig.type_in(&mut client, FIRST_LINE);
        rig.control(&mut client, json!({ "ping": PING_CLOCK }));
        let mut page = Page::default();

        rig.read_until(&mut client, &mut page, |page| {
            page.heard(&json!({ "echoAck": 1 })) && page.heard(&json!({ "pong": PING_CLOCK }))
        });

        assert!(page.resumed.is_some());
        assert!(page.heard(&json!({ "inputAck": 1 })));
    }

    /// A program asks with the token its terminal got, once the page that
    /// typed into it last typed, and only that page opens the file.
    #[test]
    fn a_file_a_program_asks_for_opens_in_the_page_that_typed_last() {
        let rig = Rig::start();
        fs::write(rig.dir.path().join(OPENED_FILE), "").unwrap();
        let id = rig.open(Some(&rig.asks_to_open(OPENED_FILE)));
        let mut watching = rig.connect(id, 0);
        let mut typist = rig.connect(id, 0);
        rig.type_in(&mut typist, FIRST_LINE);
        let mut typed = Page::default();

        rig.read_until(&mut typist, &mut typed, |page| open_notice(page).is_some());
        let mut watched = Page::default();
        for clock in [PING_CLOCK, PING_CLOCK + 1.0] {
            rig.control(&mut watching, json!({ "ping": clock }));
            rig.read_until(&mut watching, &mut watched, |page| {
                page.heard(&json!({ "pong": clock }))
            });
        }

        let opened = open_notice(&typed).unwrap();
        assert_eq!(opened[OPEN_FIELD]["path"], OPENED_FILE);
        assert_eq!(opened[OPEN_FIELD]["loose"], true);
        assert_eq!(opened[OPEN_FIELD]["line"], 3);
        assert!(open_notice(&watched).is_none());
        let worktree = opened[OPEN_FIELD]["worktree"].as_str().unwrap();
        let read = format!("/worktrees/{worktree}/read?path={OPENED_FILE}");
        let unknown = format!("/worktrees/{UNKNOWN_WORKTREE}/read?path={OPENED_FILE}");
        assert_eq!(
            rig.api(Method::GET, &self_path(&read), None).status,
            StatusCode::OK
        );
        assert_eq!(
            rig.api(Method::GET, &self_path(&unknown), None).status,
            StatusCode::NOT_FOUND
        );
    }

    /// A file opened outside every checkout is watched in its own directory
    /// alone, as that directory may be the home directory, whose whole tree no
    /// watch could walk in time.
    #[test]
    fn the_directory_a_program_opens_a_file_in_is_watched_at_its_top() {
        let rig = Rig::start();
        let root = rig.dir.path();
        let nested = root.join(NESTED_DIRECTORY);
        fs::create_dir(&nested).unwrap();
        let worktree = rig.loose_worktree();

        let mut watch = rig.open_watch(&worktree);
        assert_eq!(rig.next_frame(&mut watch)[TYPE_FIELD], WATCH_READY);
        fs::write(nested.join(NESTED_FILE), LAST_WORD).unwrap();
        fs::write(root.join(OPENED_FILE), LAST_WORD).unwrap();
        let mut told = Vec::new();
        while !told.contains(&json!(OPENED_FILE)) {
            let frame = rig.next_frame(&mut watch);
            told.extend(frame[PATHS_FIELD].as_array().cloned().unwrap_or_default());
        }

        let deep = format!("{NESTED_DIRECTORY}/{NESTED_FILE}");
        assert!(!told.contains(&json!(deep)), "{told:?}");
    }

    #[test]
    fn code_intelligence_skips_the_directory_a_program_opens_a_file_in() {
        let rig = Rig::start();
        let worktree = rig.loose_worktree();

        let status = rig.api(
            Method::GET,
            &self_path(&format!("/worktrees/{worktree}/intel/status")),
            None,
        );

        assert_eq!(status.status, StatusCode::OK, "{}", status.body);
        assert_eq!(
            serde_json::from_str::<Value>(&status.body).unwrap(),
            json!({"enabled": false, "state": "unavailable", "reason": NOT_ANALYSED})
        );
    }

    #[test_case(None, OPENED_FILE, OPEN_FIELD, "path", OPENED_FILE ; "where_the_terminal_started")]
    #[test_case(Some(NESTED_DIRECTORY), NESTED_FILE, OPEN_FIELD, "path", NESTED_FILE ; "where_the_page_says_it_is")]
    #[test_case(None, NESTED_FILE, OPEN_REFUSED_FIELD, "reason", open::NO_FILE ; "missing")]
    fn a_path_clicked_in_a_terminal_resolves_from_its_directory(
        cwd: Option<&str>,
        clicked: &str,
        notice: &str,
        field: &str,
        expected: &str,
    ) {
        let rig = Rig::start();
        fs::write(rig.dir.path().join(OPENED_FILE), "").unwrap();
        fs::create_dir(rig.dir.path().join(NESTED_DIRECTORY)).unwrap();
        fs::write(rig.dir.path().join(NESTED_DIRECTORY).join(NESTED_FILE), "").unwrap();
        let id = rig.open(Some(WAITS_FOR_INPUT));
        let cwd = cwd.map(|cwd| rig.dir.path().join(cwd));

        let reply = rig.api(
            Method::POST,
            &at(TERMINAL_OPEN_PATH, id),
            Some(json!({ "path": clicked, "line": 2, "cwd": cwd })),
        );

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(body[notice][field], expected);
    }

    #[test]
    fn input_resent_after_a_reconnect_reaches_the_shell_once() {
        let rig = Rig::start();
        let id = rig.open(Some(WAITS_FOR_INPUT));
        let mut first = rig.handshake(id, Some(&rig.ticket(id))).unwrap();
        rig.send_frame(
            &mut first,
            &terminal_hello(NAMED_PAGE, FIRST_INPUT, END_CURSOR, RAW_MODE),
        );
        rig.type_in(&mut first, FIRST_LINE);
        let mut before = Page::default();
        rig.read_until(&mut first, &mut before, |page| {
            page.heard(&json!({ "inputAck": 1 })) && page.shows(ECHOED_AND_PRINTED)
        });
        drop(first);

        let mut second = rig.handshake(id, Some(&rig.ticket(id))).unwrap();
        rig.send_frame(
            &mut second,
            &terminal_hello(NAMED_PAGE, FIRST_INPUT, END_CURSOR, RAW_MODE),
        );
        rig.type_in(&mut second, FIRST_LINE);
        rig.type_in(&mut second, SECOND_LINE);
        let mut after = Page::default();
        rig.read_until(&mut second, &mut after, |page| {
            page.heard(&json!({ "inputAck": 2 })) && page.shows(SECOND_WORD)
        });

        assert_eq!(after.notices[0].0, json!({ "inputAck": 1 }));
        assert!(!after.shows(FIRST_WORD));
    }

    #[test_case(None, &[OUTPUT_TAG, b'x'] ; "input_before_a_hello")]
    #[test_case(None, &[CONTROL_TAG, b'{', b'}'] ; "control_other_than_a_hello")]
    #[test_case(None, b"\0{\"hello\":{\"client\":\"p\",\"seq\":1,\"cursor\":-2,\"mode\":\"raw\"}}" ; "cursor_below_minus_one")]
    #[test_case(None, b"\0{\"hello\":{\"client\":\"\",\"seq\":1,\"mode\":\"raw\"}}" ; "nameless_page")]
    #[test_case(None, b"\0{\"hello\":{\"client\":\"p\",\"seq\":1,\"cursor\":0}}" ; "hello_without_a_mode")]
    #[test_case(None, &terminal_hello(NAMED_PAGE, FIRST_INPUT, 0, UNKNOWN_MODE) ; "hello_with_an_unknown_mode")]
    #[test_case(Some(terminal_hello(NAMED_PAGE, FIRST_INPUT, 0, RAW_MODE)), &[UNKNOWN_TAG] ; "unknown_tag_after_the_hello")]
    #[test_case(Some(terminal_hello(NAMED_PAGE, FIRST_INPUT, 0, RAW_MODE)), &[CONTROL_TAG, b'{', b'}'] ; "unknown_control_after_the_hello")]
    #[test_case(Some(terminal_hello(NAMED_PAGE, FIRST_INPUT, 0, RAW_MODE)), b"\0{\"ack\":1}" ; "frame_ack_on_a_raw_socket")]
    fn page_that_breaks_the_protocol_closes_as_unsupported(opened: Option<Vec<u8>>, sent: &[u8]) {
        let rig = Rig::start();
        let id = rig.open(Some(WAITS_FOR_INPUT));
        let mut client = rig.handshake(id, Some(&rig.ticket(id))).unwrap();
        if let Some(hello) = opened {
            rig.send_frame(&mut client, &hello);
        }

        rig.send_frame(&mut client, sent);

        assert_eq!(
            rig.close_code(&mut client),
            Some(u16::from(CloseCode::Unsupported))
        );
    }

    #[test]
    fn sync_page_gets_frames_as_it_acks_them_and_echo_acks_after_the_echo() {
        let rig = Rig::start();
        let id = rig.open(Some(WAITS_FOR_INPUT));
        let mut client = rig.connect_sync(id);
        let mut page = Page::default();
        rig.read_until(&mut client, &mut page, |page| !page.frames.is_empty());
        let first = (page.frames[0].number, page.frames[0].at);

        rig.type_in(&mut client, FIRST_LINE);
        rig.control(&mut client, json!({ "ack": first.0 }));
        rig.read_until(&mut client, &mut page, |page| {
            page.heard(&json!({ "echoAck": 1 }))
        });

        let echoed = page
            .notices
            .iter()
            .position(|(notice, _)| *notice == json!({ "echoAck": 1 }))
            .unwrap();
        let (_, shown) = page.notices[echoed];
        let numbers: Vec<u32> = page.frames.iter().map(|frame| frame.number).collect();
        let before = page
            .frames
            .iter()
            .rfind(|frame| frame.notices <= echoed)
            .unwrap();
        assert_eq!(first, (1, 0));
        assert_eq!(numbers, (1..=numbers.len() as u32).collect::<Vec<_>>());
        assert!(contains(&page.output[..shown], FIRST_WORD));
        assert!(before.at > 0);
        assert!(page.resumed.is_none());
        assert!(page.heard(&json!({ "inputAck": 1 })));
    }

    /// Acks that come while the socket waits on one are not lost, so frames
    /// go on past the two in flight.
    #[test]
    fn sync_page_that_acks_each_frame_keeps_getting_frames_as_it_types() {
        let rig = Rig::start();
        let id = rig.open(Some(WAITS_FOR_INPUT));
        let mut client = rig.connect_sync(id);
        let mut page = Page::default();

        for line in TYPED_LINES {
            let heard = page.frames.len();
            rig.read_until(&mut client, &mut page, |page| page.frames.len() > heard);
            let last = page.frames.last().unwrap().number;
            rig.control(&mut client, json!({ "ack": last }));
            rig.type_in(&mut client, line);
        }
        rig.read_until(&mut client, &mut page, |page| page.shows(LAST_TYPED));

        assert!(page.shows(LAST_TYPED));
        assert!(page.frames.len() > TYPED_LINES.len());
        assert_eq!(page.close, None);
    }

    /// After a line of input, prints `lines` numbered lines, then
    /// [`LAST_WORD`].
    fn floods(lines: usize) -> String {
        format!("exec /bin/sh -c 'read x; seq 1 {lines}; printf {LAST_WORD}; read y'")
    }

    fn slow_link(rig: &Rig) -> SlowLink {
        SlowLink::start(
            rig.server.server.url().addr(),
            LinkSpec::of(SLOW_RTT, SLOW_KBPS),
        )
        .unwrap()
    }

    /// Each page has a link of its own. The sync page acks each frame as it
    /// gets it, as a page acks once it drew one. A stall holds both links
    /// while the flood runs, and the sync page's socket rides it out. The
    /// flood is far more than the raw page's link carries in the time the
    /// sync page took, so the raw page still shows its start.
    #[test_case(Duration::ZERO ; "steady")]
    #[test_case(SLOW_STALL ; "stalled")]
    fn over_a_slow_link_a_sync_page_shows_the_end_of_a_flood_while_a_raw_page_lags(
        stall: Duration,
    ) {
        let rig = Rig::start();
        let id = rig.open(Some(&floods(FLOOD_LINES)));
        let (raw_link, sync_link) = (slow_link(&rig), slow_link(&rig));
        let mut raw = rig.connect_over(&raw_link, id, 0, RAW_MODE);
        let mut sync = rig.connect_over(&sync_link, id, END_CURSOR, SYNC_MODE);
        let mut synced = Page::default();
        rig.read_until(&mut sync, &mut synced, |page| !page.frames.is_empty());

        let started = Instant::now();
        rig.type_in(&mut sync, ENTER);
        raw_link.stall(stall);
        sync_link.stall(stall);
        while !synced.shows(LAST_WORD) && synced.close.is_none() {
            let heard = synced.frames.len();
            rig.control(&mut sync, json!({ "ack": synced.frames[heard - 1].number }));
            rig.read_until(&mut sync, &mut synced, |page| page.frames.len() > heard);
        }
        let round_trips = (started.elapsed().as_millis() / SLOW_RTT.as_millis()) as usize;
        let mut lagging = Page::default();
        rig.read_until(&mut raw, &mut lagging, |page| {
            page.output.len() >= LAGGING_READ
        });

        assert_eq!(synced.close, None);
        assert!(synced.frames.len() <= 1 + FRAMES_IN_FLIGHT * (round_trips + 1));
        assert!(synced.output.len() < FLOOD_LINES * MIN_FLOOD_LINE / 10);
        assert!(!lagging.shows(LAST_WORD));
    }

    /// The cut loses what the link still carried, which the next socket
    /// replays from the ring.
    #[test]
    fn raw_page_whose_link_was_cut_reconnects_where_it_was_and_loses_nothing() {
        let rig = Rig::start();
        let id = rig.open(Some(&floods(CUT_LINES)));
        let link = slow_link(&rig);
        let mut first = rig.connect_over(&link, id, 0, RAW_MODE);
        let mut before = Page::default();
        rig.read_until(&mut first, &mut before, |page| page.resumed.is_some());
        rig.type_in(&mut first, ENTER);
        rig.read_until(&mut first, &mut before, |page| page.shows(CUT_AFTER));

        link.cut();
        rig.read_until(&mut first, &mut before, |_| false);
        let mut second = rig.connect_over(&link, id, before.output.len() as i64, RAW_MODE);
        let mut after = Page::default();
        rig.read_until(&mut second, &mut after, |page| {
            page.resumed.is_some()
                && contains(
                    &[before.output.as_slice(), &page.output].concat(),
                    LAST_WORD,
                )
        });

        let flood: String = (1..=CUT_LINES).map(|line| format!("{line}\r\n")).collect();
        let heard = [before.output, after.output].concat();
        assert!(contains(&heard, &format!("{flood}{LAST_WORD}")));
        assert_eq!(after.resumed.unwrap().0["truncated"], false);
    }

    /// A full screen of true colour is far more than the write buffer
    /// holds past what the socket writes out at once.
    #[test]
    fn frame_larger_than_the_write_buffer_reaches_a_sync_page_in_parts() {
        let rig = Rig::start();
        let id = rig.open(Some(PRINTS_A_TRUE_COLOUR_SCREEN));
        let resized = rig.api(
            Method::PUT,
            &at(TERMINAL_PATH, id),
            Some(resize_to(WIDE_COLS, WIDE_ROWS)),
        );
        assert_eq!(resized.status, StatusCode::NO_CONTENT, "{}", resized.body);
        let mut raw = rig.connect(id, 0);
        rig.type_in(&mut raw, ENTER);
        rig.read_until(&mut raw, &mut Page::default(), |page| {
            page.output.ends_with(LAST_WORD.as_bytes())
        });

        let mut client = rig.connect_sync(id);
        let mut page = Page::default();
        rig.read_until(&mut client, &mut page, |page| !page.frames.is_empty());

        assert_eq!(page.close, None);
        assert!(page.frames[0].parts > 1);
        assert!(page.output.len() > config().max_write_buffer_size);
        assert!(page.shows(LAST_WORD));
    }

    #[test]
    fn exited_terminal_sends_a_last_frame_then_closes_a_sync_page_as_exited() {
        let rig = Rig::start();
        let id = rig.open(Some(PRINTS_AND_EXITS));
        let mut client = rig.connect_sync(id);
        let mut page = Page::default();

        rig.read_until(&mut client, &mut page, |_| false);

        assert!(page.shows(LAST_WORD));
        assert_eq!(page.close, Some(EXITED_CLOSE));
    }

    #[test]
    fn page_replays_from_its_cursor_then_hears_live_output() {
        let rig = Rig::start();
        let id = rig.open(Some(TWO_WORDS));
        let mut first = rig.connect(id, 0);
        let mut seen = Page::default();
        rig.read_until(&mut first, &mut seen, |page| {
            page.resumed.is_some() && page.shows(FIRST_WORD)
        });

        rig.type_in(&mut first, ENTER);
        rig.read_until(&mut first, &mut seen, |page| page.shows(SECOND_WORD));
        let after_first_word = seen
            .output
            .windows(FIRST_WORD.len())
            .position(|window| window == FIRST_WORD.as_bytes())
            .unwrap()
            + FIRST_WORD.len();
        let mut second = rig.connect(id, after_first_word as i64);
        let mut resumed = Page::default();
        rig.read_until(&mut second, &mut resumed, |page| page.resumed.is_some());

        let (control, _) = resumed.resumed.as_ref().unwrap();
        let (first_control, first_replayed) = seen.resumed.as_ref().unwrap();
        assert_eq!(resumed.replayed(), &seen.output[after_first_word..]);
        assert_eq!(control["cursor"], seen.output.len() as u64);
        assert_eq!(control["truncated"], false);
        assert_eq!(first_control[UNANSWERED_FIELD], *first_replayed as u64);
        assert_eq!(control[UNANSWERED_FIELD], 0);
    }

    #[test]
    fn exited_terminal_sends_all_its_output_then_closes_as_exited() {
        let rig = Rig::start();
        let id = rig.open(Some(PRINTS_AND_EXITS));
        let mut client = rig.connect(id, 0);
        let mut page = Page::default();

        rig.read_until(&mut client, &mut page, |_| false);

        assert!(page.shows(LAST_WORD));
        assert!(page.resumed.is_some());
        assert_eq!(page.close, Some(EXITED_CLOSE));
    }

    #[test]
    fn terminal_says_it_is_a_truecolor_xterm_in_a_page_whatever_the_server_inherited() {
        let dir = TempDir::new().unwrap();
        let mut program = program(Some(TERMINAL_TYPE));
        program.env(TERM_VARIABLE, INHERITED_TERM);
        program.env(COLORTERM_VARIABLE, INHERITED_TERM);
        program.env(WEB_TERMINAL_VARIABLE, INHERITED_TERM);
        let terminal = start_in(dir.path(), program);

        let output = output_until(&terminal, |_| false);

        assert!(
            contains(&output, TRUECOLOR_XTERM_IN_A_PAGE),
            "{}",
            String::from_utf8_lossy(&output)
        );
    }

    #[test]
    fn terminal_hides_the_terminal_and_the_service_the_server_runs_in() {
        let dir = TempDir::new().unwrap();
        let mut program = program(Some(PRINTS_ITS_ENVIRONMENT));
        for variable in PANE_ENVIRONMENT
            .iter()
            .chain(HOST_SET_VARIABLES)
            .chain(&SERVICE_VARIABLES)
        {
            program.env(variable, HOST_VALUE);
        }
        let terminal = start_in(dir.path(), program);

        let output = output_until(&terminal, |_| false);

        let printed = String::from_utf8_lossy(&output);
        assert!(contains(&output, LAST_WORD), "{printed}");
        assert!(!contains(&output, HOST_VALUE), "{printed}");
    }

    #[test]
    fn terminal_without_a_command_runs_a_login_shell() {
        let dir = TempDir::new().unwrap();
        let mut program = program(None);
        program.env(SHELL_VARIABLE, LOGIN_SHELL);
        program.env(HOME_VARIABLE, dir.path());
        let terminal = start_in(dir.path(), program);

        type_into(&terminal, ASKS_ITS_NAME);
        let output = output_until(&terminal, |output| contains(output, LOGIN_SHELL_NAME));

        assert!(
            contains(&output, LOGIN_SHELL_NAME),
            "{}",
            String::from_utf8_lossy(&output)
        );
    }

    #[test]
    fn thread_left_running_leaves_the_count_once_it_ends() {
        static LEFT_RUNNING: AtomicUsize = AtomicUsize::new(0);
        let blocked = |held: Receiver<()>| {
            spawn(OUTPUT_THREAD, &LEFT_RUNNING, move || {
                let _ = held.recv();
            })
            .unwrap()
        };
        let (release_first, first_held) = channel();
        assert!(!blocked(first_held).join_by(Instant::now()));
        drop(release_first);
        let deadline = Instant::now() + WAIT;
        while LEFT_RUNNING.load(Ordering::Acquire) > 0 {
            assert!(
                Instant::now() < deadline,
                "the first thread never left the count"
            );
            thread::sleep(EXIT_POLL);
        }
        let (_release_second, second_held) = channel();

        let second_ended = blocked(second_held).join_by(Instant::now());

        assert!(!second_ended);
        assert_eq!(LEFT_RUNNING.load(Ordering::Acquire), 1);
    }

    /// A shell that answers the reaper's waits in turn, then says on its way
    /// out whether it was reaped.
    #[derive(Debug)]
    struct Scripted {
        waits: VecDeque<io::Result<Option<ExitStatus>>>,
        reaped: bool,
        dropped: Sender<bool>,
    }

    impl Scripted {
        fn shell(
            waits: impl IntoIterator<Item = io::Result<Option<ExitStatus>>>,
        ) -> (Shell, Receiver<bool>) {
            let (dropped, reaped) = channel();
            let shell = Self {
                waits: waits.into_iter().collect(),
                reaped: false,
                dropped,
            };
            (Box::new(shell), reaped)
        }
    }

    impl Drop for Scripted {
        fn drop(&mut self) {
            let _ = self.dropped.send(self.reaped);
        }
    }

    impl ChildKiller for Scripted {
        fn kill(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            unreachable!("closing a terminal kills by its session")
        }
    }

    impl Child for Scripted {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            let waited = self.waits.pop_front().unwrap_or(Ok(None));
            self.reaped = matches!(waited, Ok(Some(_)));
            waited
        }

        fn wait(&mut self) -> io::Result<ExitStatus> {
            unreachable!("the reaper never blocks on one shell")
        }

        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    fn exited() -> io::Result<Option<ExitStatus>> {
        Ok(Some(ExitStatus::with_exit_code(0)))
    }

    fn interrupted() -> io::Result<Option<ExitStatus>> {
        Err(io::ErrorKind::Interrupted.into())
    }

    #[test_case(vec![Ok(None), Ok(None), Ok(None), exited()] ; "still_running")]
    #[test_case(vec![interrupted(), interrupted(), exited()] ; "wait_interrupted")]
    fn shell_that_outlives_its_kill_is_reaped_once_it_exits(
        waits: Vec<io::Result<Option<ExitStatus>>>,
    ) {
        let reaper = Reaper::default();
        let (shell, reaped) = Scripted::shell(waits);
        let process = Process::of(shell, reaper.adopter().unwrap());

        process.reap();
        drop(process);

        assert_eq!(reaped.recv_timeout(WAIT), Ok(true));
    }

    #[test]
    fn terminal_is_refused_before_it_starts_anything_once_the_reaper_is_gone() {
        let dir = TempDir::new().unwrap();
        let terminals = Terminals::default();
        terminals.reaper.end(Instant::now() + JOIN_GRACE);
        let marker = dir.path().join(PLAIN_FILE);

        let refused = terminals
            .start(OpenRequest::new(
                dir.path().to_path_buf(),
                Some(format!("{TOUCHES} {}", marker.display())),
            ))
            .unwrap_err();

        assert_eq!(refused.to_string(), TerminalRefusal::NoReaper.to_string());
        assert_eq!(
            refused.into_response().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(terminals.open().places.is_empty());
        assert!(!marker.exists());
    }

    #[test]
    fn terminal_is_refused_before_it_starts_anything_while_closed_ones_threads_run() {
        static LEFT_RUNNING: AtomicUsize = AtomicUsize::new(REFUSE_FROM_LEFT_RUNNING);
        let dir = TempDir::new().unwrap();
        let terminals = Terminals {
            left_running: &LEFT_RUNNING,
            ..Terminals::default()
        };
        let marker = dir.path().join(PLAIN_FILE);
        let request = || {
            OpenRequest::new(
                dir.path().to_path_buf(),
                Some(format!("{TOUCHES} {}", marker.display())),
            )
        };

        let refused = terminals.start(request()).unwrap_err();
        assert!(terminals.open().places.is_empty());
        assert!(!marker.exists());
        LEFT_RUNNING.store(REFUSE_FROM_LEFT_RUNNING - 1, Ordering::Release);
        let started = terminals.start(request());
        terminals.close_every();

        assert_eq!(
            refused.to_string(),
            TerminalRefusal::LeftRunning.to_string()
        );
        assert_eq!(
            refused.into_response().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(started.is_ok(), "{started:?}");
    }

    #[test]
    fn reaper_whose_thread_ended_takes_no_shell() {
        let (shells, _adopted) = channel();
        let worker = spawn(REAPER_THREAD, &LEFT_RUNNING, || {}).unwrap();
        let _ = worker.ended.recv();
        let reaper = Reaper {
            shells: Mutex::new(Some(shells)),
            worker: Mutex::new(Some(worker)),
        };

        assert!(matches!(reaper.adopter(), Err(TerminalRefusal::NoReaper)));
    }

    /// Holds a place for a terminal starting where no worktree is removed.
    fn reserved(terminals: &Terminals) -> Result<Reservation<'_>, TerminalRefusal> {
        terminals.reserve(Some(Working::new(&env::temp_dir())))
    }

    #[test]
    fn failed_start_of_a_terminal_refused_a_delete_frees_its_place() {
        let terminals = Terminals::default();
        let mut starting: Vec<Reservation> = (0..MAX_TERMINALS)
            .map(|_| reserved(&terminals).unwrap())
            .collect();
        let first = starting.swap_remove(0);
        let refused = terminals.close(first.id);

        let failed = first.settle(Err(TerminalRefusal::start(START_FAILED)));
        let after = reserved(&terminals);

        assert!(matches!(refused, Err(TerminalRefusal::Starting(_))));
        assert!(matches!(failed, Err(TerminalRefusal::Start(_))));
        assert!(after.is_ok());
    }

    /// Kills a process a test started, on its way out, or only if it failed
    /// for a process the server reaps, whose process id another may get.
    #[cfg(target_os = "linux")]
    struct KillOnDrop {
        pid: libc::pid_t,
        only_on_failure: bool,
    }

    #[cfg(target_os = "linux")]
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            if !self.only_on_failure || thread::panicking() {
                // SAFETY: kill only sends a signal.
                unsafe { libc::kill(self.pid, libc::SIGKILL) };
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn delete_kills_a_process_whose_name_is_no_utf8() {
        let rig = Rig::start();
        let id = rig.open(Some(RENAMES_ITSELF));
        let [renamed] = rig.pids(id)[..] else {
            panic!("the shell did not print its process id");
        };
        let _renamed = KillOnDrop {
            pid: renamed,
            only_on_failure: true,
        };
        let stat_is_utf8 = fs::read_to_string(format!("/proc/{renamed}/stat")).is_ok();

        let reply = rig.api(Method::DELETE, &at(TERMINAL_PATH, id), None);

        assert!(!stat_is_utf8);
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        assert!(!held(renamed));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closed_terminal_frees_its_output_though_an_escaped_process_holds_it_open() {
        let dir = TempDir::new().unwrap();
        let terminals = Terminals::default();
        let id = terminals
            .start(OpenRequest::new(
                dir.path().to_path_buf(),
                Some(ESCAPES_HOLDING_THE_TERMINAL.to_owned()),
            ))
            .unwrap()
            .id;
        let terminal = terminals.get(id).unwrap();
        let printed = output_until(&terminal, |output| printed_pids(output).is_some());
        let [escaped] = printed_pids(&printed).unwrap()[..] else {
            panic!("the shell did not print the escaped process id");
        };
        let _escaped = KillOnDrop {
            pid: escaped,
            only_on_failure: false,
        };
        let output = Arc::downgrade(&terminal.shared);
        drop(terminal);

        terminals.close(id).unwrap();

        assert!(alive(escaped));
        assert!(output.upgrade().is_none());
    }

    #[test]
    fn delete_of_a_terminal_still_starting_keeps_its_place_under_the_limit() {
        let terminals = Terminals::default();
        let starting: Vec<Reservation> = (0..MAX_TERMINALS)
            .map(|_| reserved(&terminals).unwrap())
            .collect();

        let refused = terminals.close(starting[0].id).unwrap_err();
        let beyond = reserved(&terminals);

        assert_eq!(
            refused.to_string(),
            TerminalRefusal::Starting(starting[0].id).to_string()
        );
        assert_eq!(refused.into_response().status(), StatusCode::CONFLICT);
        assert!(matches!(beyond, Err(TerminalRefusal::TooMany)));
    }

    #[test]
    fn opening_and_closing_a_terminal_tell_the_terminals_changed() {
        let dir = TempDir::new().unwrap();
        let changes = NodeChanges::default();
        let mut told = changes.subscribe();
        let terminals = Terminals::new(changes);

        let id = terminals
            .start(OpenRequest::new(
                dir.path().to_path_buf(),
                Some(WAITS_FOR_INPUT.to_owned()),
            ))
            .unwrap()
            .id;
        assert!(told.has_changed().unwrap());
        let opened = told.borrow_and_update().terminals;
        terminals.close(id).unwrap();

        assert!(told.borrow().terminals > opened);
    }

    /// Waits on `watched` from a thread of its own, so a wait that never
    /// ends fails the test, and hands it back.
    fn ready_in_time(watched: Watched) -> (Watched, bool) {
        let (answered, answer) = channel();
        thread::spawn(move || {
            let ready = watched.ready().unwrap();
            answered.send((watched, ready)).unwrap();
        });
        answer
            .recv_timeout(WAIT)
            .expect("the terminal was not waited on")
    }

    #[test]
    fn worker_waits_on_the_terminal_until_it_closes() {
        let pair = native_pty_system().openpty(START_SIZE).unwrap();
        let (cancel, reader, writer) = watched(&*pair.master).unwrap();
        let mut slave = File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(pair.master.tty_name().unwrap())
            .unwrap();
        slave.write_all(LIVE_OUTPUT).unwrap();

        let (reader, output) = ready_in_time(reader);
        let (_, room) = ready_in_time(writer);
        drop(cancel);
        let (_, after_close) = ready_in_time(reader);

        assert!(output);
        assert!(room);
        assert!(!after_close);
    }

    /// Runs on macOS, where a descriptor past FD_SETSIZE once kept the
    /// reader from ever waking for the close.
    #[cfg(target_os = "macos")]
    #[test]
    fn idle_reader_past_what_select_takes_ends_once_the_terminal_closes() {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit only fills `limit`.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
            0
        );
        limit.rlim_cur = libc::rlim_t::try_from(libc::FD_SETSIZE * 2)
            .unwrap()
            .min(limit.rlim_max);
        // SAFETY: setrlimit only reads `limit`.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
        let past_select = RawFd::try_from(libc::FD_SETSIZE).unwrap();
        let pair = native_pty_system().openpty(START_SIZE).unwrap();
        let mut below = Vec::new();
        while below
            .last()
            .is_none_or(|file: &File| file.as_raw_fd() < past_select)
        {
            below.push(File::open(DEV_NULL).unwrap());
        }
        let (cancel, reader, _writer) = watched(&*pair.master).unwrap();
        let watched = [reader.master.as_raw_fd(), reader.queue.as_raw_fd()];
        let shared = Arc::new(Shared::new());
        let reading = Arc::clone(&shared);
        let worker = spawn(OUTPUT_THREAD, &LEFT_RUNNING, move || {
            read_output(&reader.master, || reader.ready(), &reading);
        })
        .unwrap();

        drop(cancel);

        assert!(watched.iter().all(|fd| *fd >= past_select), "{watched:?}");
        assert!(worker.join_by(Instant::now() + WAIT));
        assert!(shared.exited());
    }

    #[test]
    fn close_leaves_a_thread_that_never_ends_running_once_its_grace_passed() {
        let dir = TempDir::new().unwrap();
        let terminal = start_in(dir.path(), program(Some(WAITS_FOR_INPUT)));
        drop(lock(&terminal.input).take());
        lock(&terminal.pty().unwrap().workers)
            .take()
            .unwrap()
            .end(Instant::now() + JOIN_GRACE);
        let (release, held) = channel::<()>();
        let held = Arc::new(Mutex::new(held));
        let blocked = || {
            let held = Arc::clone(&held);
            spawn(OUTPUT_THREAD, &LEFT_RUNNING, move || {
                let _ = lock(&held).recv();
            })
            .unwrap()
        };
        let pair = native_pty_system().openpty(START_SIZE).unwrap();
        let (cancel, _reader, _writer) = watched(&*pair.master).unwrap();
        *lock(&terminal.pty().unwrap().workers) = Some(Workers {
            cancel,
            threads: [blocked(), blocked()],
        });
        let (closed, closing) = channel();

        let closer = thread::spawn(move || {
            closed.send(close_all(&[&terminal])).unwrap();
        });
        let left_running = closing.recv_timeout(WAIT);
        drop(release);

        assert_eq!(left_running, Ok(2));
        closer.join().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_a_terminal_an_escaped_process_holds_leaves_none_of_its_threads_running() {
        let dir = TempDir::new().unwrap();
        let terminal = start_in(dir.path(), program(Some(ESCAPES_HOLDING_THE_TERMINAL)));
        let printed = output_until(&terminal, |output| printed_pids(output).is_some());
        let [escaped] = printed_pids(&printed).unwrap()[..] else {
            panic!("the shell did not print the escaped process id");
        };
        let _escaped = KillOnDrop {
            pid: escaped,
            only_on_failure: false,
        };

        assert_eq!(close_all(&[&terminal]), 0);
    }

    #[cfg(target_os = "linux")]
    fn entries(dir: &str) -> usize {
        fs::read_dir(dir).unwrap().count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_terminals_whose_escaped_process_never_reads_their_input_leaves_no_thread_or_descriptor()
     {
        let dir = TempDir::new().unwrap();
        let mut escaped = Vec::new();
        let mut close_one = || {
            let terminal = start_in(dir.path(), program(Some(ESCAPES_AND_NEVER_READS)));
            let printed = output_until(&terminal, |output| printed_pids(output).is_some());
            let [pid] = printed_pids(&printed).unwrap()[..] else {
                panic!("the shell did not print the escaped process id");
            };
            escaped.push(KillOnDrop {
                pid,
                only_on_failure: false,
            });
            let queue = lock(&terminal.input).clone().unwrap();
            while queue
                .try_send(Bytes::from(vec![b'x'; MAX_INPUT_BYTES]).into())
                .is_ok()
            {}
            drop(queue);
            close_all(&[&terminal])
        };
        close_one();
        let before = entries(DESCRIPTORS);

        let left_running: Vec<usize> = (0..CLOSES).map(|_| close_one()).collect();

        assert_eq!(left_running, [0; CLOSES]);
        assert_eq!(entries(DESCRIPTORS), before);
    }

    #[test]
    fn input_larger_than_the_terminal_holds_arrives_whole() {
        let dir = TempDir::new().unwrap();
        let counts_its_input = format!(
            "exec /bin/sh -c 'stty raw -echo; echo {READY}; head -c {PASTE_BYTES} | wc -c'"
        );
        let terminal = start_in(dir.path(), program(Some(&counts_its_input)));
        output_until(&terminal, |output| contains(output, READY));
        let counted = PASTE_BYTES.to_string();

        for frame in vec![b'x'; PASTE_BYTES].chunks(MAX_INPUT_BYTES) {
            type_into(&terminal, frame);
        }
        let output = output_until(&terminal, |output| contains(output, &counted));

        assert!(
            contains(&output, &counted),
            "{}",
            String::from_utf8_lossy(&output)
        );
    }

    #[test]
    fn terminal_keeps_the_users_configuration_of_the_terminal_the_server_runs_in() {
        let dir = TempDir::new().unwrap();
        let mut program = program(Some(PRINTS_ITS_ENVIRONMENT));
        for mark in HOST_MARKS {
            program.env_remove(mark);
        }
        for variable in KEPT_CONFIGURATION {
            program.env(variable, HOST_VALUE);
        }
        let terminal = start_in(dir.path(), program);

        let output = output_until(&terminal, |_| false);

        let printed = String::from_utf8_lossy(&output);
        for variable in KEPT_CONFIGURATION {
            assert!(
                printed.contains(&format!("{variable}={HOST_VALUE}")),
                "{variable}: {printed}"
            );
        }
    }

    /// Prints the state directory Caudra resolves from its environment, when
    /// a test runs it as a child process. A no-op otherwise.
    #[test]
    fn state_dir_resolver_process() {
        if env::var_os(RESOLVES_ITS_STATE_DIR).is_none() {
            return;
        }
        let state_dir = caudra_storage::paths::state_dir_path().unwrap();
        println!("\n{STATE_DIR_MARK}{}", state_dir.display());
    }

    fn resolved_state_dir(printed: &[u8]) -> PathBuf {
        let printed = String::from_utf8_lossy(printed);
        let line = printed
            .lines()
            .find_map(|line| line.split_once(STATE_DIR_MARK))
            .unwrap_or_else(|| panic!("no state directory printed: {printed}"))
            .1;
        PathBuf::from(line.trim_end())
    }

    /// A page's `caudra` must find the sessions the server keeps, which
    /// Orca's data account moves into its own homes.
    #[test]
    fn terminal_resolves_the_state_dir_the_server_does() {
        let dir = TempDir::new().unwrap();
        let resolver = env::current_exe().unwrap();
        let arguments = ["--exact", STATE_DIR_RESOLVER, "--nocapture"];
        let mut server = Command::new(&resolver);
        let mut program = CommandBuilder::new(&resolver);
        server
            .args(arguments)
            .env(RESOLVES_ITS_STATE_DIR, HOST_VALUE);
        program.args(arguments);
        program.env(RESOLVES_ITS_STATE_DIR, HOST_VALUE);
        for (variable, record, home) in ORCA_DATA_ACCOUNT {
            let home = dir.path().join(home);
            server.env(variable, &home).env(record, &home);
            program.env(variable, &home);
            program.env(record, &home);
        }
        let servers = resolved_state_dir(&server.output().unwrap().stdout);
        let terminal = start_in(dir.path(), program);

        let pages = resolved_state_dir(&output_until(&terminal, |_| false));

        assert!(servers.starts_with(dir.path()), "{}", servers.display());
        assert_eq!(pages, servers);
    }

    fn printed_namespace(printed: &[u8]) -> String {
        let printed = String::from_utf8_lossy(printed);
        printed
            .lines()
            .find_map(|line| line.split_once(NAMESPACE_MARK))
            .unwrap_or_else(|| panic!("no namespace printed: {printed}"))
            .1
            .trim_end()
            .to_owned()
    }

    /// A `caudra` typed in a terminal of a server whose namespace came from
    /// its build must still use the server's directories.
    #[test]
    fn terminal_names_the_namespace_the_server_resolved_when_none_was_given() {
        let dir = TempDir::new().unwrap();
        let mut program = program(Some(PRINTS_ITS_NAMESPACE));
        program.env_remove(NAMESPACE_ENV);
        let terminal = start_in(dir.path(), program);

        let printed = printed_namespace(&output_until(&terminal, |_| false));

        assert_eq!(printed, active_app_dir_name().unwrap());
    }

    /// Prints the namespace a terminal gets, when a test runs it as a child
    /// process. A no-op otherwise.
    #[test]
    fn namespaced_server_process() {
        if env::var_os(SERVES_IN_A_NAMESPACE).is_none() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let terminal = start_in(dir.path(), program(Some(PRINTS_ITS_NAMESPACE)));
        let output = output_until(&terminal, |_| false);
        println!("\n{}", String::from_utf8_lossy(&output));
    }

    #[test]
    fn terminal_names_the_namespace_the_server_was_given() {
        let server = Command::new(env::current_exe().unwrap())
            .args(["--exact", NAMESPACED_SERVER, "--nocapture"])
            .env(SERVES_IN_A_NAMESPACE, HOST_VALUE)
            .env(NAMESPACE_ENV, GIVEN_NAMESPACE)
            .output()
            .unwrap();

        assert_eq!(printed_namespace(&server.stdout), GIVEN_NAMESPACE);
    }

    #[test_case("--help" ; "a_flag")]
    #[test_case("two words" ; "two_words")]
    #[test_case("" ; "empty")]
    fn resume_of_no_session_id_is_refused_and_starts_nothing(resume: &str) {
        let rig = Rig::start();

        let reply = rig.api(
            Method::POST,
            &self_path(TERMINALS_PATH),
            Some(json!({ "cwd": rig.dir.path(), RESUME_FIELD: resume })),
        );

        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
        assert_eq!(
            reply.body,
            TerminalRefusal::BadSession(resume.to_owned()).to_string()
        );
        assert_eq!(rig.listed(), []);
    }

    /// The server's Caudra, as a script that records its arguments, and a
    /// directory holding another `caudra` that records it ran.
    struct Probe {
        caudra: PathBuf,
        arguments: PathBuf,
        decoys: PathBuf,
        decoy_ran: PathBuf,
    }

    impl Probe {
        fn in_dir(dir: &std::path::Path) -> Self {
            let caudra = dir.join(PROBE);
            let arguments = dir.join(ARGUMENTS_FILE);
            script(
                &caudra,
                &format!(r#"printf '%s\n' "$@" > '{}'"#, arguments.display()),
            );
            let decoys = dir.join(DECOY_DIR);
            fs::create_dir(&decoys).unwrap();
            let decoy_ran = dir.join(DECOY_RAN);
            script(
                &decoys.join(CAUDRA),
                &format!("touch '{}'", decoy_ran.display()),
            );
            Self {
                caudra,
                arguments,
                decoys,
                decoy_ran,
            }
        }

        fn arguments(&self) -> String {
            fs::read_to_string(&self.arguments).unwrap_or_default()
        }

        /// The server's `PATH` with the other `caudra` first.
        fn decoy_first(&self) -> OsString {
            let path = env::var_os(PATH_VARIABLE).unwrap_or_default();
            env::join_paths(iter::once(self.decoys.clone()).chain(env::split_paths(&path))).unwrap()
        }
    }

    fn script(path: &std::path::Path, body: &str) {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(EXECUTABLE_MODE)
            .open(path)
            .unwrap();
        file.write_all(format!("{SCRIPT_HEADER}{body}\n").as_bytes())
            .unwrap();
    }

    fn resumed_arguments(session: SessionId) -> String {
        format!("{SESSION_FLAG}\n{session}\n")
    }

    #[test]
    fn resume_runs_the_servers_caudra_not_one_on_the_path() {
        let dir = TempDir::new().unwrap();
        let probe = Probe::in_dir(dir.path());
        let session = SessionId::generate();
        let mut program = caudra_resuming(&probe.caudra, session);
        program.env(PATH_VARIABLE, probe.decoy_first());
        let terminal = start_in(dir.path(), program);

        output_until(&terminal, |_| false);

        assert_eq!(probe.arguments(), resumed_arguments(session));
        assert!(!probe.decoy_ran.exists());
    }

    #[test]
    fn terminal_that_resumes_a_session_runs_the_servers_caudra() {
        let dir = TempDir::new().unwrap();
        let probe = Probe::in_dir(dir.path());
        let terminals = Terminals {
            caudra: Some(probe.caudra.clone()),
            ..Terminals::default()
        };
        let session = SessionId::generate();

        let info = terminals
            .start(OpenRequest::resuming(
                dir.path().to_path_buf(),
                &session.to_string(),
            ))
            .unwrap();
        assert_eq!(
            info.command,
            Some(format!("{CAUDRA} {SESSION_FLAG} {session}"))
        );
        output_until(&terminals.get(info.id).unwrap(), |_| false);
        terminals.close_every();

        assert_eq!(probe.arguments(), resumed_arguments(session));
    }

    #[derive(Debug, PartialEq)]
    enum Event {
        Signalled(Option<Signal>),
        Reaped,
    }

    /// A shell that ignores hangups and dies only on its [`KILLS_TO_DIE`]th
    /// kill, as when it starts a process between two kills.
    #[derive(Default)]
    struct Stubborn {
        events: Mutex<Vec<Event>>,
    }

    impl Stubborn {
        fn kills(&self) -> usize {
            let events = lock(&self.events);
            events
                .iter()
                .filter(|event| **event == Event::Signalled(Some(Signal::Kill)))
                .count()
        }
    }

    impl Processes for Stubborn {
        fn signal(&self, signal: Option<Signal>) -> usize {
            lock(&self.events).push(Event::Signalled(signal));
            usize::from(self.kills() < KILLS_TO_DIE)
        }

        fn reap(&self) {
            lock(&self.events).push(Event::Reaped);
        }
    }

    #[test]
    fn kill_is_resent_until_nothing_runs_and_the_shell_is_reaped_last() {
        let stubborn = Stubborn::default();

        let stopped = stop(&[&stubborn]);

        assert_eq!(stubborn.kills(), KILLS_TO_DIE);
        let events = lock(&stubborn.events);
        assert_eq!(
            stopped,
            Stopped {
                killed: 1,
                survived: 0
            }
        );
        assert_eq!(events.last(), Some(&Event::Reaped));
        assert_eq!(
            events
                .iter()
                .filter(|event| **event == Event::Reaped)
                .count(),
            1
        );
    }

    enum Offer {
        Nothing,
        UsedTicket,
        OtherTerminalsTicket,
        ChatTicket,
    }

    #[test_case(Offer::Nothing ; "no_ticket")]
    #[test_case(Offer::UsedTicket ; "used_ticket")]
    #[test_case(Offer::OtherTerminalsTicket ; "another_terminals_ticket")]
    #[test_case(Offer::ChatTicket ; "chat_ticket")]
    fn upgrade_without_a_fresh_ticket_for_this_terminal_is_unauthorized(offer: Offer) {
        let rig = Rig::start();
        let id = rig.open(Some(WAITS_FOR_INPUT));
        let other = rig.open(Some(WAITS_FOR_INPUT));
        let ticket = match offer {
            Offer::Nothing => None,
            Offer::UsedTicket => {
                let ticket = rig.ticket(id);
                let _first = rig.connect_with(id, END_CURSOR, Some(&ticket)).unwrap();
                Some(ticket)
            }
            Offer::OtherTerminalsTicket => Some(rig.ticket(other)),
            Offer::ChatTicket => Some(rig.ticket_at(TICKET_PATH)),
        };

        let Err(error) = rig.connect_with(id, END_CURSOR, ticket.as_deref()) else {
            panic!("upgraded without a fresh ticket for this terminal");
        };
        let SocketError::Http(response) = *error else {
            panic!("refused without an answer: {error}");
        };

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.body().as_deref(), Some(UNAUTHORIZED.as_bytes()));
    }

    #[test]
    fn ticket_for_no_terminal_is_not_found() {
        let rig = Rig::start();

        let reply = rig.api(Method::POST, &at(TERMINAL_TICKET_PATH, TerminalId(1)), None);

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(
            reply.body,
            TerminalRefusal::Unknown(TerminalId(1)).to_string()
        );
    }

    #[test_case(SAME_GROUP ; "same_group")]
    #[test_case(OWN_GROUP ; "own_group")]
    #[test_case(IGNORES_HANGUP ; "ignores_hangup")]
    #[test_case(OWN_GROUP_IGNORES_HANGUP ; "own_group_ignores_hangup")]
    fn delete_kills_every_process_the_terminal_started(command: &str) {
        let rig = Rig::start();
        let id = rig.open(Some(command));
        let pids = rig.pids(id);
        assert!(pids.iter().all(|pid| alive(*pid)), "{pids:?}");

        let reply = rig.api(Method::DELETE, &at(TERMINAL_PATH, id), None);

        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        assert!(pids.iter().all(|pid| !alive(*pid)), "{pids:?}");
        assert!(rig.listed().is_empty());
    }

    #[test]
    fn server_stop_leaves_no_process_behind() {
        let rig = Rig::start();
        let first = rig.open(Some(SAME_GROUP));
        let second = rig.open(Some(OWN_GROUP));
        let third = rig.open(Some(OWN_GROUP_IGNORES_HANGUP));
        let pids = [rig.pids(first), rig.pids(second), rig.pids(third)].concat();
        let Rig { server, .. } = rig;

        drop(server);

        assert!(pids.iter().all(|pid| !alive(*pid)), "{pids:?}");
    }

    #[test]
    fn delete_ends_a_process_that_starts_others_while_it_is_killed() {
        let rig = Rig::start();
        let id = rig.open(Some(FORKS_IGNORING_HANGUP));
        let [session] = rig.pids(id)[..] else {
            panic!("the shell did not print its process id");
        };

        let reply = rig.api(Method::DELETE, &at(TERMINAL_PATH, id), None);

        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        // The last kill can land just as the close's deadline passes, and a
        // loaded machine may take a moment to end what it hit.
        let deadline = Instant::now() + WAIT;
        loop {
            let left = SystemTable.members(session).unwrap();
            if left.is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "{left:?}");
            thread::sleep(EXIT_POLL);
        }
    }

    #[test]
    fn exited_shell_stays_unreaped_until_its_terminal_closes() {
        let rig = Rig::start();
        let id = rig.open(Some(PRINTS_ITS_PID_AND_EXITS));
        let [shell] = rig.pids(id)[..] else {
            panic!("the shell did not print its process id");
        };
        let mut client = rig.connect(id, END_CURSOR);
        let mut page = Page::default();
        rig.read_until(&mut client, &mut page, |_| false);

        let held_after_exit = held(shell);
        let reply = rig.api(Method::DELETE, &at(TERMINAL_PATH, id), None);

        assert_eq!(page.close, Some(EXITED_CLOSE));
        assert!(held_after_exit);
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        assert!(!held(shell));
    }

    #[test]
    fn terminal_dropped_without_a_close_kills_what_it_started() {
        let dir = TempDir::new().unwrap();
        let terminal = start_in(dir.path(), program(Some(SAME_GROUP)));
        let pids = printed_pids(&output_until(&terminal, |output| {
            printed_pids(output).is_some()
        }))
        .unwrap();

        drop(terminal);

        assert!(pids.iter().all(|pid| !alive(*pid)), "{pids:?}");
    }

    enum Cwd {
        Relative,
        Missing,
        File,
    }

    #[test_case(Cwd::Relative ; "relative")]
    #[test_case(Cwd::Missing ; "missing")]
    #[test_case(Cwd::File ; "file")]
    fn terminal_opens_only_in_an_existing_directory(cwd: Cwd) {
        let rig = Rig::start();
        let file = rig.dir.path().join(PLAIN_FILE);
        fs::write(&file, LAST_WORD).unwrap();
        let (cwd, refusal) = match cwd {
            Cwd::Relative => {
                let cwd = PathBuf::from(RELATIVE_DIR);
                (cwd.clone(), TerminalRefusal::RelativeCwd(cwd))
            }
            Cwd::Missing => {
                let cwd = rig.dir.path().join(MISSING_DIR);
                (cwd.clone(), TerminalRefusal::NoDirectory(cwd))
            }
            Cwd::File => (file.clone(), TerminalRefusal::NoDirectory(file)),
        };

        let reply = rig.open_in(&cwd, None);

        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert_eq!(reply.body, refusal.to_string());
    }

    #[test]
    fn terminal_beyond_the_limit_is_refused_until_one_closes() {
        let rig = Rig::start();
        let open: Vec<TerminalId> = (0..MAX_TERMINALS)
            .map(|_| rig.open(Some(WAITS_FOR_INPUT)))
            .collect();

        let refused = rig.open_in(rig.dir.path(), Some(WAITS_FOR_INPUT));
        rig.api(Method::DELETE, &at(TERMINAL_PATH, open[0]), None);
        let after_close = rig.open_in(rig.dir.path(), Some(WAITS_FOR_INPUT));

        assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.body, TerminalRefusal::TooMany.to_string());
        assert_eq!(after_close.status, StatusCode::CREATED);
    }

    #[test]
    fn resize_reaches_the_shell() {
        let rig = Rig::start();
        let id = rig.open(Some(PRINTS_ITS_SIZE));

        let reply = rig.api(
            Method::PUT,
            &at(TERMINAL_PATH, id),
            Some(resize_to(NEW_COLS, NEW_ROWS)),
        );
        let mut client = rig.connect(id, 0);
        rig.type_in(&mut client, ENTER);
        let mut page = Page::default();
        rig.read_until(&mut client, &mut page, |page| page.shows(NEW_SIZE));

        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        assert!(
            page.shows(NEW_SIZE),
            "{}",
            String::from_utf8_lossy(&page.output)
        );
    }

    #[test_case(resize_to(0, NEW_ROWS) ; "no_columns")]
    #[test_case(resize_to(NEW_COLS, 0) ; "no_rows")]
    #[test_case(resize_to(MAX_DIMENSION + 1, NEW_ROWS) ; "too_wide")]
    #[test_case(json!({ "cols": NEW_COLS, "rows": NEW_ROWS, "cellWidth": -CELL_WIDTH, "cellHeight": CELL_HEIGHT, "pixelWidth": 0, "pixelHeight": 0 }) ; "negative_cell")]
    fn size_outside_the_range_is_refused(size: Value) {
        let rig = Rig::start();
        let id = rig.open(Some(WAITS_FOR_INPUT));

        let reply = rig.api(Method::PUT, &at(TERMINAL_PATH, id), Some(size));

        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert_eq!(reply.body, TerminalRefusal::BadSize.to_string());
    }

    #[test]
    fn input_frame_over_the_cap_closes_as_too_big() {
        let rig = Rig::start();
        let id = rig.open(Some(WAITS_FOR_INPUT));
        let mut client = rig.connect(id, END_CURSOR);

        rig.type_in(&mut client, &vec![b'x'; MAX_INPUT_BYTES + 1]);
        let mut page = Page::default();
        rig.read_until(&mut client, &mut page, |_| false);

        assert_eq!(page.close, Some(u16::from(CloseCode::Size)));
    }

    /// The slow page reads nothing until the flood has ended, by which time
    /// the ring holds only its last part.
    #[test]
    fn page_that_falls_behind_is_dropped_and_resumes_from_the_ring() {
        let rig = Rig::start();
        let id = rig.open(Some(&format!("exec head -c {FLOOD_BYTES} /dev/zero")));
        let mut slow = rig.connect(id, 0);
        let deadline = Instant::now() + WAIT;
        while !rig.listed()[0].exited {
            assert!(Instant::now() < deadline, "the flood did not end in time");
            thread::sleep(EXIT_POLL);
        }

        let mut dropped = Page::default();
        rig.read_until(&mut slow, &mut dropped, |_| false);
        let mut resumed_client = rig.connect(id, dropped.output.len() as i64);
        let mut resumed = Page::default();
        rig.read_until(&mut resumed_client, &mut resumed, |_| false);

        assert_eq!(dropped.close, Some(FELL_BEHIND_CLOSE));
        let (control, replayed) = resumed.resumed.as_ref().unwrap();
        assert_eq!(control["truncated"], true);
        assert!(
            (RING_BYTES - CHECKPOINT_BYTES as usize..=RING_BYTES).contains(replayed),
            "{replayed}"
        );
        assert_eq!(resumed.close, Some(EXITED_CLOSE));
    }

    /// The program shows the alternate screen and wrote a picture longer
    /// than the ring.
    #[cfg(unix)]
    #[test]
    fn page_that_lost_a_picture_longer_than_the_ring_gets_the_modes_and_a_redraw() {
        let dir = TempDir::new().unwrap();
        let draws = format!(
            "trap 'printf {REDRAWN}' WINCH; printf '{ALTERNATE_MODES_SET}\\033]1337;File=inline=1:'; \
             head -c {PICTURE_BYTES} /dev/zero | tr '\\0' {PICTURE_BYTE}; printf '\\007{PICTURE_DRAWN}'; \
             while :; do sleep {SLEEP_SECONDS}; done"
        );
        let terminal = start_in(dir.path(), program(Some(&draws)));
        output_until(&terminal, |held| contains(held, PICTURE_DRAWN));

        let (resume, _) = terminal.shared.resume(Some(0));
        let mut replay = Vec::new();
        let mut cursor = resume.from;
        while let Reading::Output(frame) = terminal.shared.read(cursor, resume.until) {
            cursor += frame.len() as u64 - 1;
            replay.extend_from_slice(&frame[1..]);
        }
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(Arc::clone(&terminal.shared).redraw());
        let redrawn = output_until(&terminal, |held| contains(held, REDRAWN));

        assert!(resume.truncated && resume.redraw);
        assert_eq!(resume.restore, ALTERNATE_MODES_RESTORED);
        assert!(replay.starts_with(PICTURE_DRAWN.as_bytes()));
        assert!(contains(&redrawn, REDRAWN));
    }

    /// The shell reads no input, so the socket waits on the terminal's input
    /// queue when its device is signed out.
    #[test]
    fn signed_out_device_terminal_socket_closes_while_the_shell_reads_nothing() {
        let rig = Rig::start();
        let id = rig.open(Some(NEVER_READS));
        let (mut client, device) = rig.connect_as_device(id);
        let mut page = Page::default();
        rig.read_until(&mut client, &mut page, |page| page.shows(READY));
        rig.runtime.block_on(async {
            for _ in 0..INPUT_FILLING_FRAMES {
                let frame =
                    Message::binary([&[OUTPUT_TAG], &[b'x'; INPUT_FILLING_BYTES][..]].concat());
                client.send(frame).await.unwrap();
            }
            client.send(Message::Ping(Bytes::new())).await.unwrap();
            let answered = time::timeout(QUIET, async {
                while let Some(Ok(message)) = client.next().await {
                    if matches!(message, Message::Pong(_)) {
                        return;
                    }
                }
            })
            .await;
            assert!(answered.is_err(), "{STILL_READING}");
        });

        let signed_out = Instant::now();
        let closed_after = rig.server.while_signing_out(&device, || {
            rig.read_until(&mut client, &mut page, |_| false);
            signed_out.elapsed()
        });

        assert_eq!(page.close, Some(u16::from(CloseCode::Away)));
        assert!(
            closed_after < SIGNED_OUT_WITHIN,
            "{SOCKET_OUTLIVED_SIGN_OUT}"
        );
    }

    /// One sign-out ends all that its device holds open: the chat socket, a
    /// terminal's socket, and the event stream.
    #[test]
    fn signing_a_device_out_closes_its_chat_terminal_and_status_stream() {
        let rig = Rig::start();
        let id = rig.open(Some(NEVER_READS));
        let token = rig.server.device_token();
        let mut page = Page::default();
        let ticket = rig.ticket_for(&at(TERMINAL_TICKET_PATH, id), &token);
        let mut terminal = rig.connect_with(id, 0, Some(&ticket)).unwrap();
        rig.read_until(&mut terminal, &mut page, |page| page.shows(READY));
        let mut chat = rig.open_chat(&rig.ticket_for(TICKET_PATH, &token));
        let request = rig
            .server
            .request(Method::GET, EVENTS_PATH)
            .bearer_auth(&token);
        let mut status = rig.server.block_on(async { request.send().await.unwrap() });
        assert_eq!(status.status(), StatusCode::OK);
        let mut streamed = String::new();
        rig.server.block_on(async {
            time::timeout(WAIT, async {
                while !streamed.contains(SNAPSHOT_EVENT_LINE) {
                    let chunk = status.chunk().await.unwrap().expect(NO_SNAPSHOT);
                    streamed.push_str(&String::from_utf8_lossy(&chunk));
                }
            })
            .await
            .expect(NO_SNAPSHOT);
        });

        let device = rig.server.device_id(&token);

        let signed_out = Instant::now();
        let (chat_close, rest, closed_after) = rig.server.while_signing_out(&device, || {
            rig.read_until(&mut terminal, &mut page, |_| false);
            let chat_close = rig.close_code(&mut chat);
            let rest = rig.server.block_on(async {
                time::timeout(SIGNED_OUT_WITHIN, async {
                    while status.chunk().await.is_ok_and(|chunk| chunk.is_some()) {}
                })
                .await
            });
            (chat_close, rest, signed_out.elapsed())
        });

        assert_eq!(
            page.close,
            Some(u16::from(CloseCode::Away)),
            "{SOCKET_OUTLIVED_SIGN_OUT}"
        );
        assert_eq!(
            chat_close,
            Some(u16::from(CloseCode::Away)),
            "{SOCKET_OUTLIVED_SIGN_OUT}"
        );
        assert!(rest.is_ok(), "{STREAM_OUTLIVED_SIGN_OUT}");
        assert!(
            closed_after < SIGNED_OUT_WITHIN,
            "{SOCKET_OUTLIVED_SIGN_OUT}"
        );
    }

    /// The shell writes without end, and the page reads nothing past the
    /// head of a frame larger than the pipe between them, so the socket is
    /// stuck sending that frame when its device is signed out.
    #[test]
    fn signed_out_device_terminal_socket_closes_while_its_page_reads_nothing() {
        let dir = TempDir::new().unwrap();
        let terminal = Arc::new(start_in(dir.path(), program(Some(WRITES_FOREVER))));
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let signed_out = CancellationToken::new();
        let (server_end, page) = duplex(TINY_PIPE);
        let served = runtime.spawn({
            let terminal = Arc::clone(&terminal);
            let signed_out = signed_out.clone();
            async move {
                let socket =
                    WebSocketStream::from_raw_socket(server_end, Role::Server, Some(config()))
                        .await;
                let limits = SocketLimits {
                    ping_interval: HELD_FOR,
                    idle_timeout: HELD_FOR,
                    send_timeout: HELD_FOR,
                    ..SOCKET_LIMITS
                };
                bridge(socket, &terminal, &limits, signed_out, None).await;
            }
        });
        let _page = runtime.block_on(async {
            let (mut page, _) = page_said_hello(page).await;
            time::timeout(WAIT, read_to_a_frame_larger_than(page.get_mut(), TINY_PIPE))
                .await
                .expect("the shell's output never filled the pipe");
            page
        });

        assert!(!served.is_finished(), "{CLOSED_BEFORE_SIGN_OUT}");
        signed_out.cancel();
        let closed = runtime.block_on(async { time::timeout(SIGNED_OUT_WITHIN, served).await });

        assert!(matches!(closed, Ok(Ok(()))), "{SOCKET_OUTLIVED_SIGN_OUT}");
        close_all(&[&terminal]);
    }

    /// The page pings without end and reads nothing past the frame that says
    /// where live output starts, of which the shell writes none, so each
    /// ping's pong waits in the server's write buffer, then reads all of it
    /// once it closes.
    #[test]
    fn page_that_pings_and_never_reads_holds_a_bounded_buffer() {
        let dir = TempDir::new().unwrap();
        let terminal = Arc::new(start_in(dir.path(), program(Some(WAITS_FOR_INPUT))));
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (server_end, page) = duplex(TINY_PIPE);
        let (server_end, server_waits) = reads_watched(server_end);
        runtime.spawn({
            let terminal = Arc::clone(&terminal);
            async move {
                let socket =
                    WebSocketStream::from_raw_socket(server_end, Role::Server, Some(config()))
                        .await;
                let limits = SocketLimits {
                    ping_interval: HELD_FOR,
                    idle_timeout: HELD_FOR,
                    send_timeout: HELD_FOR,
                    close_timeout: WAIT,
                    ..SOCKET_LIMITS
                };
                bridge(socket, &terminal, &limits, CancellationToken::new(), None).await;
            }
        });
        let bound = WebSocketConfig::default().write_buffer_size + CHUNK_BYTES + 2 * TINY_PIPE;

        let buffered = runtime.block_on(async {
            let (mut page, hello_bytes) = page_said_hello(page).await;
            while let Some(Ok(frame)) = page.next().await {
                let frame = frame.into_data();
                if frame[0] == CONTROL_TAG
                    && serde_json::from_slice::<Value>(&frame[1..]).unwrap()[RESUMED_FIELD]
                        .is_number()
                {
                    break;
                }
            }
            pongs_buffered_for_a_ping_flood(&mut page, bound, server_waits, hello_bytes).await
        });

        assert!(buffered <= bound, "{buffered} > {bound}: {UNBOUNDED_PONGS}");
        close_all(&[&terminal]);
    }

    /// The page end of a socket, once it sent its hello, and the bytes the
    /// hello took on the wire.
    async fn page_said_hello(page: DuplexStream) -> (WebSocketStream<DuplexStream>, usize) {
        let mut page = WebSocketStream::from_raw_socket(page, Role::Client, None).await;
        let frame = terminal_hello(NAMED_PAGE, FIRST_INPUT, END_CURSOR, RAW_MODE);
        let sent = short_page_frame_bytes(frame.len());
        page.send(Message::binary(frame)).await.unwrap();
        (page, sent)
    }

    /// Reads the server's frames whole off the wire until the head of one
    /// whose payload is larger than `bytes`.
    async fn read_to_a_frame_larger_than(page: &mut DuplexStream, bytes: usize) {
        loop {
            let mut head = [0; 2];
            page.read_exact(&mut head).await.unwrap();
            let len = match head[1] & SHORT_LENGTH_MASK {
                LENGTH_IN_TWO_BYTES => u64::from(page.read_u16().await.unwrap()),
                LENGTH_IN_EIGHT_BYTES => page.read_u64().await.unwrap(),
                len => u64::from(len),
            };
            if len > bytes as u64 {
                return;
            }
            let mut payload = vec![0; len as usize];
            page.read_exact(&mut payload).await.unwrap();
        }
    }

    #[test]
    fn terminals_list_until_deleted() {
        let rig = Rig::start();
        let first = rig.open(Some(WAITS_FOR_INPUT));
        let second = rig.open(None);

        let both = rig.listed();
        let deleted = rig.api(Method::DELETE, &at(TERMINAL_PATH, first), None);
        let left = rig.listed();
        let deleted_again = rig.api(Method::DELETE, &at(TERMINAL_PATH, first), None);

        let cwd = rig.dir.path().to_path_buf();
        assert_eq!(
            both,
            [
                TerminalInfo {
                    id: first,
                    cwd: cwd.clone(),
                    command: Some(WAITS_FOR_INPUT.to_owned()),
                    exited: false,
                    computer: None,
                },
                TerminalInfo {
                    id: second,
                    cwd,
                    command: None,
                    exited: false,
                    computer: None,
                },
            ]
        );
        assert_eq!(deleted.status, StatusCode::NO_CONTENT);
        assert_eq!(
            left.iter().map(|info| info.id).collect::<Vec<_>>(),
            [second]
        );
        assert_eq!(deleted_again.status, StatusCode::NOT_FOUND);
    }
}
