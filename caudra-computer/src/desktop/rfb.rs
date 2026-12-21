//! A desktop reached over VNC (RFB) on the host's loopback. One task per desktop keeps the
//! connection while the desktop is used, owns the screen and applies every update the guest sends
//! to it, and reconnects with backoff when the guest drops it or sends something malformed. The
//! guest's bytes wait for a budget of bytes a second before vnc-rs decodes them, and its updates
//! spend a budget of pixels a second. Both budgets and the time the desktop was last used carry
//! over reconnects. Each connection is a new epoch, unique in the process: nothing drawn in an
//! earlier one is shown, and no input aimed at it is sent.

use std::collections::VecDeque;
use std::future::{Future, pending, poll_fn};
use std::io;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{self, JoinHandle};
use tokio::time::{
    Instant, MissedTickBehavior, Sleep, interval, sleep, sleep_until, timeout, timeout_at,
};
use vnc::{
    ClientKeyEvent, ClientMouseEvent, DesktopLayout, DesktopReason, DesktopUpdate, PixelFormat,
    ResizeError, VncClient, VncConnector, VncEncoding, VncError, VncEvent, X11Event,
};
use zeroize::Zeroizing;

use super::budget::{BYTES_PER_SECOND, ByteBudget, MIN_CHARGE, PIXELS_PER_SECOND, PixelBudget};
use super::control::Fence;
use super::input::Input;
use super::listener::{self, Holder};
use super::patch::TargetCheck;
use super::screen::{Cursor, Frame, Geometry, Rect, Screen};
use super::shots::SHOT_LIFETIME;
use super::{Desktop, DesktopError, DesktopTarget, lock, secret};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const FIRST_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
/// A session that lasted this long starts the next reconnect from the first backoff again.
const STABLE_SESSION: Duration = Duration::from_secs(5);
/// How often the guest is asked for whatever changed on its screen while a frame is wanted.
const REFRESH_INTERVAL: Duration = Duration::from_millis(100);
/// How long a screenshot waits for the guest to draw in a session that just connected.
const FIRST_SCREEN_WAIT: Duration = Duration::from_secs(10);
/// A screenshot is taken once the guest sent nothing for this long, or after the longest wait.
const QUIET: Duration = Duration::from_millis(120);
const LONGEST_SETTLE: Duration = Duration::from_millis(1500);
/// How long a screenshot waits for the session task to hand over the screen, or to take its
/// request for a redraw.
const SNAPSHOT_WAIT: Duration = Duration::from_secs(5);
/// How long one input call may wait for the desktop, queued and written, before it is dropped.
pub const INPUT_DEADLINE: Duration = Duration::from_secs(10);
/// How long vnc-rs's queue may take to accept a message, and its connection loop to write what
/// was queued, before the session restarts.
const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// A session nobody looked at or sent input to for this long closes until it is used again, no
/// sooner than a screenshot taken in it expires.
pub const IDLE_SESSION: Duration = SHOT_LIFETIME;
const COMMAND_QUEUE: usize = 16;
/// How a VNC server greets a client, as in `RFB 003.008\n`.
const BANNER_PREFIX: &[u8] = b"RFB ";
const BANNER_BYTES: usize = 12;
/// The bytes of the messages a session queues: a FramebufferUpdateRequest, which vnc-rs's
/// connection loop also writes first, a KeyEvent and a PointerEvent.
const UPDATE_REQUEST_BYTES: u64 = 10;
const KEY_EVENT_BYTES: u64 = 8;
const POINTER_EVENT_BYTES: u64 = 6;
/// A SetDesktopSize of one screen, and the update request vnc-rs sends behind it.
const SET_DESKTOP_SIZE_BYTES: u64 = 34;
/// How long a resize may wait for the session, and for the guest to confirm it.
const RESIZE_WAIT: Duration = Duration::from_secs(15);
const RESIZE_UNKNOWN: &str = "the desktop's VNC server has not said it takes a new size";
const RESIZE_BUSY: &str = "the desktop is still changing size";
const RESIZE_TIMED_OUT: &str = "the desktop did not confirm its new size in time";
const WRONG_PASSWORD: &str = "the desktop refused its password";
const UNSUPPORTED_SECURITY: &str =
    "the desktop asked for a kind of authentication Caudra does not use";
const UNKNOWN_MESSAGE: &str = "the desktop sent a message VNC does not have";
const UNDECODABLE: &str = "the desktop sent an update that could not be decoded";
const CONNECTION_LOST: &str = "the desktop's VNC connection closed";
const REFUSED: &str = "the desktop broke off the VNC session or sent what VNC does not allow";
const JPEG_NEVER_OFFERED: &str = "the desktop sent a JPEG rectangle it was never offered";
const DREW_BEFORE_SIZE: &str = "the desktop drew before it gave its size";
const UNTRACED: &str =
    "the desktop's connection could not be traced to the process that accepted it";
const WRITE_REVOKED: &str = "the user took control of the desktop";

/// Numbers every session in the process, so no two share an epoch.
static EPOCHS: AtomicU64 = AtomicU64::new(0);

enum Command {
    /// Asks the guest for what changed, and wakes a session that went idle.
    Refresh,
    /// Asks the guest to draw the whole screen again, answering the session's epoch and the
    /// number of the request, which [`Status::redrawn`] reaches once the guest drew it whole.
    Redraw(oneshot::Sender<(u64, u64)>),
    Inputs(Inputs),
    /// Asks for the screen of the session connected now, once the guest drew on it.
    Snapshot(oneshot::Sender<Option<Frame>>),
    Resize(Resize),
}

/// A new screen size asked for behind `fence`, answered once the guest took it or refused.
struct Resize {
    width: u16,
    height: u16,
    fence: Option<Fence>,
    reply: Answer,
}

type Answer = oneshot::Sender<Result<(), DesktopError>>;
/// vnc-rs's resize, which dispatches when first polled and then waits for the guest's answer.
type Answering = Pin<Box<dyn Future<Output = Result<DesktopLayout, ResizeError>> + Send>>;

/// A resize written to the guest that it has not answered yet, and who waits for it, if anyone.
struct Resizing {
    answer: Answering,
    reply: Option<Answer>,
}

struct Inputs {
    inputs: Vec<Input>,
    /// The screen the inputs' coordinates point into, which must still be the one shown and
    /// still look as it did around their targets.
    check: Option<TargetCheck>,
    /// The generation the batch was let through at, which a takeover moves past mid-batch.
    fence: Option<Fence>,
    deadline: Instant,
    reply: oneshot::Sender<Result<(), DesktopError>>,
}

/// The inputs queued and not yet written whole, each with the count of bytes written once it is.
type Unwritten = VecDeque<(u64, Input)>;

/// What the connection may write to the guest now.
enum Gate {
    Open,
    /// Only while the fence of the batch in flight stands.
    Fenced(Fence),
    /// Nothing more, as the connection is being dropped.
    Shut,
}

#[derive(Clone, Default)]
enum Link {
    #[default]
    Connecting,
    Connected,
    /// Closed after sitting unused, until the next call.
    Idle,
    Failed(String),
    /// Closed for good, as the computer stopped or its desktop moved.
    Closed,
}

#[derive(Clone, Default)]
struct Status {
    link: Link,
    epoch: u64,
    /// The screen's size since the guest gave it in this session.
    geometry: Option<Geometry>,
    /// How many rectangles the guest drew at this size in this session.
    updates: u64,
    /// The last request to draw the whole screen again that the guest drew whole.
    redrawn: u64,
}

impl Status {
    /// The screen once the guest drew on it, at its size now, in the session connected now.
    fn shown(&self) -> Option<&Geometry> {
        match (&self.link, self.updates) {
            (Link::Connected, 1..) => self.geometry.as_ref(),
            _ => None,
        }
    }
}

/// What the session task and the callers share: how the session stands, and how many callers
/// wait for a frame.
#[derive(Default)]
struct Shared {
    status: watch::Sender<Status>,
    wanted: AtomicUsize,
    /// The pointer image of the session connected now, kept apart from the status so that a
    /// pointer moving over a still screen keeps no screenshot waiting.
    cursor: Mutex<Option<Arc<Cursor>>>,
    /// The screen size each session asks for once connected, as it was last given.
    kept_size: Mutex<Option<(u16, u16)>>,
}

impl Shared {
    /// Starts a session's epoch, with nothing shown yet.
    fn begin(&self) -> u64 {
        let epoch = EPOCHS.fetch_add(1, Ordering::Relaxed) + 1;
        self.status.send_modify(|status| {
            status.epoch = epoch;
            status.link = Link::Connected;
            status.geometry = None;
            status.updates = 0;
            status.redrawn = 0;
        });
        *lock(&self.cursor) = None;
        epoch
    }

    /// Ends the session, so nothing of its screen is served.
    fn end(&self, link: Link) {
        self.status.send_modify(|status| {
            status.link = link;
            status.geometry = None;
            status.updates = 0;
        });
    }

    fn set_link(&self, link: Link) {
        self.status.send_modify(|status| status.link = link);
    }

    fn unreachable(&self) -> DesktopError {
        DesktopError::Unreachable(match &self.status.borrow().link {
            Link::Failed(error) => error.clone(),
            Link::Idle => "the desktop session is reconnecting after it sat unused".to_owned(),
            Link::Closed => "the desktop's session was closed".to_owned(),
            Link::Connecting | Link::Connected => "the desktop is still starting".to_owned(),
        })
    }
}

/// One caller waiting for a frame, for as long as it lives.
struct Wanted<'a>(&'a AtomicUsize);

impl<'a> Wanted<'a> {
    fn hold(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for Wanted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl From<vnc::Rect> for Rect {
    fn from(rect: vnc::Rect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }
    }
}

/// A fixed account of `error`, since the reasons vnc-rs carries can hold the guest's own text.
fn protocol(error: VncError) -> DesktopError {
    DesktopError::Protocol(match error {
        VncError::WrongPassword | VncError::NoPassword => WRONG_PASSWORD,
        VncError::InvalidSecurityTyep(_)
        | VncError::ArdAuthFailed(_)
        | VncError::ArdNotOffered
        | VncError::ArdVersionConflict(_)
        | VncError::ArdProtocol(_) => UNSUPPORTED_SECURITY,
        VncError::WrongServerMessage => UNKNOWN_MESSAGE,
        VncError::InvalidImageData | VncError::WrongPixelFormat | VncError::NoEncoding => {
            UNDECODABLE
        }
        VncError::IoError(_) | VncError::ClientNotRunning | VncError::ConnectError => {
            CONNECTION_LOST
        }
        _ => REFUSED,
    })
}

/// The decoder reports its errors as text, so only the ones vnc-rs words itself are told apart.
fn decoder_failure(message: &str) -> DesktopError {
    if message == VncError::WrongServerMessage.to_string() {
        DesktopError::Protocol(UNKNOWN_MESSAGE)
    } else {
        DesktopError::Protocol(UNDECODABLE)
    }
}

fn unreachable_io(error: io::Error) -> DesktopError {
    DesktopError::Unreachable(error.to_string())
}

/// No RFB bytes leave until the kernel identifies this connection's server as ours.
async fn connect_checked(port: u16) -> Result<TcpStream, DesktopError> {
    let connect = async {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(unreachable_io)?;
        let local = stream.local_addr().map_err(unreachable_io)?;
        if local.ip() != Ipv4Addr::LOCALHOST || local.port() == port {
            return Err(DesktopError::Unreachable(UNTRACED.to_owned()));
        }
        let holder = task::spawn_blocking(move || listener::peer(local.port(), port))
            .await
            .map_err(|_| DesktopError::Unreachable(UNTRACED.to_owned()))?
            .map_err(unreachable_io)?;
        match holder {
            Holder::ThisUser => Ok(stream),
            Holder::Nobody => Err(DesktopError::Unreachable(UNTRACED.to_owned())),
            Holder::AnotherUser => Err(DesktopError::Squatted(port)),
        }
    };
    timeout(CONNECT_TIMEOUT, connect)
        .await
        .map_err(|_| DesktopError::Unreachable("the connection timed out".to_owned()))?
}

/// Whether a VNC server held by this user's process greets a client on the host's loopback
/// `port`, which is when a desktop is ready.
pub async fn greets(port: u16) -> Result<(), DesktopError> {
    let greeting = async {
        let mut stream = connect_checked(port).await?;
        let mut banner = [0; BANNER_BYTES];
        stream
            .read_exact(&mut banner)
            .await
            .map_err(unreachable_io)?;
        Ok::<_, DesktopError>(banner.starts_with(BANNER_PREFIX))
    };
    match timeout(CONNECT_TIMEOUT, greeting).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(DesktopError::Malformed(
            "the desktop's port answers with something other than VNC".to_owned(),
        )),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(DesktopError::Unreachable(
            "the desktop's VNC server did not greet in time".to_owned(),
        )),
    }
}

pub struct RfbDesktop {
    shared: Arc<Shared>,
    commands: mpsc::Sender<Command>,
    task: JoinHandle<()>,
}

impl RfbDesktop {
    /// Starts keeping a session with `target`'s desktop. Needs a Tokio runtime.
    pub fn spawn(target: DesktopTarget) -> Self {
        let shared = Arc::new(Shared::default());
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let limits = Limits {
            pixels_per_second: PIXELS_PER_SECOND,
            bytes_per_second: BYTES_PER_SECOND,
            idle: IDLE_SESSION,
        };
        let task = tokio::spawn(keep(target, Arc::clone(&shared), receiver, limits));
        Self {
            shared,
            commands,
            task,
        }
    }
}

impl Drop for RfbDesktop {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[async_trait]
impl Desktop for RfbDesktop {
    async fn frame(&self) -> Result<Frame, DesktopError> {
        settled_frame(&self.shared, &self.commands).await
    }

    fn geometry(&self) -> Option<Geometry> {
        self.shared.status.borrow().shown().cloned()
    }

    fn cursor(&self) -> Option<Arc<Cursor>> {
        lock(&self.shared.cursor).clone()
    }

    async fn picture(&self) -> Option<Frame> {
        let _ = self.commands.try_send(Command::Refresh);
        let (reply, answer) = oneshot::channel();
        self.commands.try_send(Command::Snapshot(reply)).ok()?;
        timeout(SNAPSHOT_WAIT, answer).await.ok()?.ok().flatten()
    }

    async fn send(
        &self,
        inputs: Vec<Input>,
        check: Option<TargetCheck>,
        fence: Option<Fence>,
    ) -> Result<(), DesktopError> {
        if matches!(
            self.shared.status.borrow().link,
            Link::Failed(_) | Link::Closed
        ) {
            return Err(self.shared.unreachable());
        }
        let deadline = Instant::now() + INPUT_DEADLINE;
        let (reply, answer) = oneshot::channel();
        let command = Command::Inputs(Inputs {
            inputs,
            check,
            fence,
            deadline,
            reply,
        });
        timeout_at(deadline, self.commands.send(command))
            .await
            .map_err(|_| DesktopError::Expired(INPUT_DEADLINE))?
            .map_err(|_| self.shared.unreachable())?;
        timeout_at(deadline, answer)
            .await
            .map_err(|_| DesktopError::Expired(INPUT_DEADLINE))?
            .map_err(|_| self.shared.unreachable())?
    }

    async fn resize(
        &self,
        width: u16,
        height: u16,
        fence: Option<Fence>,
    ) -> Result<(), DesktopError> {
        if matches!(
            self.shared.status.borrow().link,
            Link::Failed(_) | Link::Closed
        ) {
            return Err(self.shared.unreachable());
        }
        let (reply, answer) = oneshot::channel();
        let command = Command::Resize(Resize {
            width,
            height,
            fence,
            reply,
        });
        let resized = async {
            self.commands
                .send(command)
                .await
                .map_err(|_| self.shared.unreachable())?;
            answer.await.map_err(|_| self.shared.unreachable())?
        };
        timeout(RESIZE_WAIT, resized)
            .await
            .map_err(|_| DesktopError::NotResized(RESIZE_TIMED_OUT.to_owned()))?
    }

    fn keep_size(&self, width: u16, height: u16) {
        *lock(&self.shared.kept_size) = Some((width, height));
    }

    fn kept_size(&self) -> Option<(u16, u16)> {
        *lock(&self.shared.kept_size)
    }

    fn close(&self) {
        self.task.abort();
        self.shared.end(Link::Closed);
    }
}

/// The screen of the session connected now, once the guest drew all of it again after this call
/// asked and then sent nothing for a moment. [`DesktopError::Unsettled`] when the guest did not
/// draw it whole within [`LONGEST_SETTLE`] of a screen it had already shown.
async fn settled_frame(
    shared: &Shared,
    commands: &mpsc::Sender<Command>,
) -> Result<Frame, DesktopError> {
    let _wanted = Wanted::hold(&shared.wanted);
    let mut status = shared.status.subscribe();
    let started = Instant::now();
    let shown = status.borrow().shown().is_some();
    let (reply, answer) = oneshot::channel();
    timeout(SNAPSHOT_WAIT, commands.send(Command::Redraw(reply)))
        .await
        .map_err(|_| DesktopError::Stalled(SNAPSHOT_WAIT))?
        .map_err(|_| shared.unreachable())?;
    let (epoch, request) = match timeout(FIRST_SCREEN_WAIT, answer).await {
        Ok(Ok(asked)) => asked,
        _ => return Err(shared.unreachable()),
    };
    let wait = match shown {
        true => LONGEST_SETTLE,
        false => FIRST_SCREEN_WAIT,
    };
    let redrawn = timeout(
        wait,
        status.wait_for(|status| {
            status.epoch != epoch || (status.redrawn >= request && status.shown().is_some())
        }),
    )
    .await;
    match redrawn.map(|waited| waited.map(|status| status.epoch == epoch)) {
        Ok(Ok(true)) => {}
        Ok(_) => return Err(shared.unreachable()),
        Err(_) if shared.status.borrow().epoch == epoch => return Err(DesktopError::Unsettled),
        Err(_) => return Err(shared.unreachable()),
    }
    let settle_until = match shown {
        true => started,
        false => Instant::now(),
    } + LONGEST_SETTLE;
    while let Ok(Ok(())) = timeout(QUIET, status.changed()).await
        && Instant::now() < settle_until
    {}
    let (reply, answer) = oneshot::channel();
    let snapshot = timeout(SNAPSHOT_WAIT, async {
        commands.send(Command::Snapshot(reply)).await.ok()?;
        answer.await.ok().flatten()
    });
    match snapshot.await {
        Ok(Some(frame))
            if frame.geometry.epoch == epoch
                && shared.status.borrow().shown() == Some(&frame.geometry) =>
        {
            Ok(frame)
        }
        _ => Err(shared.unreachable()),
    }
}

/// What a desktop's sessions may cost: the pixels the guest may draw and the bytes it may send a
/// second, and how long a session may sit unused.
struct Limits {
    pixels_per_second: u64,
    bytes_per_second: u64,
    idle: Duration,
}

/// What a desktop's sessions spent, kept across reconnects so that one neither refills the
/// budgets nor counts as use.
struct Spent {
    pixels: PixelBudget,
    bytes: Arc<Mutex<ByteBudget>>,
    /// When a caller last asked for the screen or sent input.
    used: Instant,
}

impl Spent {
    fn new(limits: &Limits) -> Self {
        let now = Instant::now();
        Self {
            pixels: PixelBudget::new(limits.pixels_per_second, now.into_std()),
            bytes: Arc::new(Mutex::new(ByteBudget::new(
                limits.bytes_per_second,
                now.into_std(),
            ))),
            used: now,
        }
    }
}

/// How a session that did not fail ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// Every caller is gone.
    Closed,
    /// Nobody used it for [`Limits::idle`].
    Idle,
    /// Input was queued and then dropped as its caller left or its deadline passed, so the
    /// connection, and what it still had queued, went with it.
    Reset,
}

/// Connects to `target` again and again, waiting longer after each session that failed fast, and
/// only once used again after a session that sat idle or failed with nobody using it.
async fn keep(
    target: DesktopTarget,
    shared: Arc<Shared>,
    mut commands: mpsc::Receiver<Command>,
    limits: Limits,
) {
    let mut spent = Spent::new(&limits);
    let mut backoff = FIRST_BACKOFF;
    let mut waking = None;
    loop {
        let started = Instant::now();
        shared.set_link(Link::Connecting);
        let ended = connect(
            &target,
            &shared,
            &mut commands,
            waking.take(),
            &limits,
            &mut spent,
        )
        .await;
        let idle = match ended {
            Ok(Ended::Closed) => return,
            Ok(Ended::Reset) => {
                shared.end(Link::Connecting);
                continue;
            }
            Ok(Ended::Idle) => true,
            Err(error) => {
                tracing::warn!(computer = %target.computer, port = target.port, %error, "desktop session ended");
                if let Some(readiness) = &target.readiness {
                    readiness.lost(target.computer, &error);
                }
                shared.end(Link::Failed(error.to_string()));
                if started.elapsed() >= STABLE_SESSION {
                    backoff = FIRST_BACKOFF;
                }
                if !refuse_inputs(&shared, &mut commands, backoff, &mut spent.used).await {
                    return;
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
                spent.used.elapsed() >= limits.idle
            }
        };
        if idle {
            shared.end(Link::Idle);
            backoff = FIRST_BACKOFF;
            match commands.recv().await {
                Some(command) => {
                    spent.used = Instant::now();
                    waking = Some(command);
                }
                None => return,
            }
        }
    }
}

/// Answers every call made during `backoff` with the reason the session ended. False once every
/// caller is gone.
async fn refuse_inputs(
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    backoff: Duration,
    used: &mut Instant,
) -> bool {
    let retry = sleep(backoff);
    tokio::pin!(retry);
    loop {
        tokio::select! {
            () = &mut retry => return true,
            command = commands.recv() => {
                *used = Instant::now();
                match command {
                    Some(Command::Inputs(inputs)) => {
                        let _ = inputs.reply.send(Err(shared.unreachable()));
                    }
                    Some(Command::Snapshot(reply)) => {
                        let _ = reply.send(None);
                    }
                    Some(Command::Resize(resize)) => {
                        let _ = resize.reply.send(Err(shared.unreachable()));
                    }
                    Some(Command::Refresh | Command::Redraw(_)) => {}
                    None => return false,
                }
            }
        }
    }
}

async fn connect(
    target: &DesktopTarget,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    waking: Option<Command>,
    limits: &Limits,
    spent: &mut Spent,
) -> Result<Ended, DesktopError> {
    let password = secret::read(&target.password_file).map_err(unreachable_io)?;
    let stream = connect_checked(target.port).await?;
    if let Some(ready) = &target.readiness
        && !ready.current(target.computer).await
    {
        return Ok(Ended::Closed);
    }
    session(stream, password, shared, commands, waking, limits, spent).await
}

/// One VNC session over `stream`, until the guest ends it, it fails, it sits unused, or every
/// caller is gone. `waking` is the call that woke an idle desktop, carried out once connected.
async fn session<S>(
    stream: S,
    password: Zeroizing<String>,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    waking: Option<Command>,
    limits: &Limits,
    spent: &mut Spent,
) -> Result<Ended, DesktopError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    let (written, delivered) = watch::channel(0);
    let gate = Arc::new(Mutex::new(Gate::Open));
    let unwritten = Arc::default();
    let stream = Metered {
        stream,
        reads: Arc::clone(&spent.bytes),
        refill: None,
        handshake: task::try_id(),
        written,
        gate: Arc::clone(&gate),
        unwritten: Arc::clone(&unwritten),
    };
    let client = timeout(CONNECT_TIMEOUT, handshake(stream, password))
        .await
        .map_err(|_| DesktopError::Unreachable("the VNC handshake timed out".to_owned()))??;
    let mut session = Session {
        epoch: shared.begin(),
        client: Arc::new(client),
        shared,
        screen: None,
        queued: UPDATE_REQUEST_BYTES,
        delivered,
        gate,
        unwritten,
        redraws: 0,
        redrawing: None,
        resizing: None,
        kept_size_asked: false,
    };
    let mut refresh = interval(REFRESH_INTERVAL);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    if let Some(command) = waking
        && let Some(ended) = session.obey(command).await?
    {
        return Ok(ended);
    }
    loop {
        let wanted = shared.wanted.load(Ordering::Relaxed) > 0;
        tokio::select! {
            event = session.client.recv_event() => {
                session.apply(event.map_err(protocol)?, &mut spent.pixels)?;
                if let Some(ended) = session.ask_kept_size().await? {
                    return Ok(ended);
                }
            }
            answer = answered(&mut session.resizing) => session.resized(answer),
            command = commands.recv() => match command {
                Some(command) => {
                    spent.used = Instant::now();
                    if let Some(ended) = session.obey(command).await? {
                        return Ok(ended);
                    }
                }
                None => return Ok(Ended::Closed),
            },
            _ = refresh.tick(), if wanted => session.queue(X11Event::Refresh, UPDATE_REQUEST_BYTES).await?,
            () = sleep_until(spent.used + limits.idle), if !wanted => return Ok(Ended::Idle),
        }
    }
}

/// A connected session, which alone holds the screen the guest drew.
struct Session<'a> {
    client: Arc<VncClient>,
    shared: &'a Shared,
    epoch: u64,
    screen: Option<Screen>,
    /// The bytes queued for vnc-rs's connection loop to write so far, its first request included.
    queued: u64,
    /// The bytes vnc-rs's connection loop wrote into the socket so far.
    delivered: watch::Receiver<u64>,
    gate: Arc<Mutex<Gate>>,
    unwritten: Arc<Mutex<Unwritten>>,
    /// The requests to draw the whole screen again asked so far.
    redraws: u64,
    /// The latest of them while the guest has not drawn it whole yet, with the pixels it drew
    /// since.
    redrawing: Option<(u64, u64)>,
    resizing: Option<Resizing>,
    /// Whether the size kept from earlier sessions was asked for in this one.
    kept_size_asked: bool,
}

impl Session<'_> {
    /// Lands `event` on the screen, each event spending at least [`MIN_CHARGE`] of `budget`.
    fn apply(&mut self, event: VncEvent, budget: &mut PixelBudget) -> Result<(), DesktopError> {
        let now = Instant::now().into_std();
        let (drew, resized) = match event {
            VncEvent::SetResolution(size) => {
                self.guest_sized(size.width, size.height);
                (None, self.sized(size.width, size.height, budget)?)
            }
            VncEvent::DesktopUpdate(DesktopUpdate {
                layout: Some(layout),
                reason,
                ..
            }) => {
                if reason != DesktopReason::ThisClient {
                    self.guest_sized(layout.width, layout.height);
                }
                (None, self.sized(layout.width, layout.height, budget)?)
            }
            VncEvent::RawImage(rect, pixels) => {
                let rect = Rect::from(rect);
                budget.charge(rect.pixels(), now)?;
                self.drawn()?.paint(&rect, &pixels)?;
                (Some(rect.pixels()), false)
            }
            VncEvent::Copy(to, from) => {
                let to = Rect::from(to);
                budget.charge(to.pixels(), now)?;
                self.drawn()?.copy(&to, &from.into())?;
                (Some(to.pixels()), false)
            }
            VncEvent::JpegImage(..) => {
                return Err(DesktopError::Malformed(JPEG_NEVER_OFFERED.to_owned()));
            }
            VncEvent::Error(message) => return Err(decoder_failure(&message)),
            VncEvent::Text(text) => {
                return budget.charge(MIN_CHARGE.saturating_add(text.len() as u64), now);
            }
            VncEvent::SetCursor(rect, image) => {
                let rect = Rect::from(rect);
                budget.charge(MIN_CHARGE.max(rect.pixels()), now)?;
                *lock(&self.shared.cursor) = Cursor::from_rgba(&rect, image).map(Arc::new);
                return Ok(());
            }
            _ => return budget.charge(MIN_CHARGE, now),
        };
        let geometry = self.screen.as_ref().map(Screen::geometry);
        let redrawn = match (&mut self.redrawing, drew, &geometry) {
            (Some((request, covered)), Some(pixels), Some(geometry)) => {
                *covered += pixels;
                (*covered >= geometry.pixels()).then_some(*request)
            }
            _ => None,
        };
        if redrawn.is_some() {
            self.redrawing = None;
        }
        self.shared.status.send_modify(|status| {
            status.geometry = geometry;
            if resized {
                status.updates = 0;
            }
            status.updates += u64::from(drew.is_some());
            if let Some(request) = redrawn {
                status.redrawn = request;
            }
        });
        Ok(())
    }

    /// Takes the guest's screen size, spending a whole screen of `budget`. True when it changed.
    fn sized(
        &mut self,
        width: u16,
        height: u16,
        budget: &mut PixelBudget,
    ) -> Result<bool, DesktopError> {
        let area = u64::from(width) * u64::from(height);
        budget.charge(area, Instant::now().into_std())?;
        match self.screen.as_mut() {
            Some(screen) => screen.resize(width, height),
            None => {
                self.screen = Some(Screen::new(width, height, self.epoch)?);
                Ok(true)
            }
        }
    }

    /// Asks the guest for a `width` by `height` screen behind `fence`, answering `reply` once it
    /// took it or refused. One resize at a time, and only once the guest told its layout. Some
    /// when the session ended for it.
    async fn ask_size(
        &mut self,
        width: u16,
        height: u16,
        fence: Option<Fence>,
        reply: Option<Answer>,
    ) -> Result<Option<Ended>, DesktopError> {
        let refusal = match self.client.desktop_layout() {
            _ if self.resizing.is_some() => RESIZE_BUSY,
            None => RESIZE_UNKNOWN,
            Some(layout) if (layout.width, layout.height) == (width, height) => {
                reply_to(reply, Ok(()));
                return Ok(None);
            }
            Some(_) => return self.dispatch_size(width, height, fence, reply).await,
        };
        reply_to(reply, Err(DesktopError::NotResized(refusal.to_owned())));
        Ok(None)
    }

    /// Hands the resize to vnc-rs and waits until its connection loop wrote it, as a batch of
    /// input is: only while `fence` stands, a takeover meanwhile shutting the gate and resetting
    /// the connection. Its bytes count as queued only once vnc-rs took them, so a resize refused
    /// at once leaves no input waiting for bytes that never go. The guest's answer comes later,
    /// to [`Self::resized`].
    async fn dispatch_size(
        &mut self,
        width: u16,
        height: u16,
        mut fence: Option<Fence>,
        reply: Option<Answer>,
    ) -> Result<Option<Ended>, DesktopError> {
        if let Some(fence) = &fence {
            *lock(&self.gate) = Gate::Fenced(fence.clone());
        }
        let client = Arc::clone(&self.client);
        let mut answer: Answering =
            Box::pin(async move { client.resize_desktop(width, height).await });
        let first = poll_fn(|context| Poll::Ready(answer.as_mut().poll(context))).await;
        if let Poll::Ready(refused) = first {
            *lock(&self.gate) = Gate::Open;
            self.answer_resize(refused, reply);
            return Ok(None);
        }
        self.queued += SET_DESKTOP_SIZE_BYTES;
        let delivered = tokio::select! {
            biased;
            () = moved(&mut fence) => Err(None),
            early = answer.as_mut() => Err(Some(early)),
            delivered = timeout(WRITE_DEADLINE, self.delivered()) => Ok(delivered),
        };
        let written = match delivered {
            Err(Some(early)) => {
                if undispatched(&early) {
                    self.queued -= SET_DESKTOP_SIZE_BYTES;
                }
                *lock(&self.gate) = Gate::Open;
                self.answer_resize(early, reply);
                return Ok(None);
            }
            Err(None) => Err(DesktopError::TookControl),
            Ok(delivered) => delivered.unwrap_or(Err(DesktopError::Stalled(WRITE_DEADLINE))),
        };
        match written {
            Ok(()) => {
                *lock(&self.gate) = Gate::Open;
                self.resizing = Some(Resizing { answer, reply });
                Ok(None)
            }
            Err(DesktopError::TookControl) => {
                *lock(&self.gate) = Gate::Shut;
                reply_to(reply, Err(DesktopError::TookControl));
                Ok(Some(Ended::Reset))
            }
            Err(error) => {
                *lock(&self.gate) = Gate::Shut;
                let told = match &error {
                    DesktopError::Stalled(stalled) => DesktopError::Stalled(*stalled),
                    other => DesktopError::Unreachable(other.to_string()),
                };
                reply_to(reply, Err(told));
                Err(error)
            }
        }
    }

    /// Once the guest told its layout, asks for the size an earlier session was given.
    async fn ask_kept_size(&mut self) -> Result<Option<Ended>, DesktopError> {
        if self.kept_size_asked {
            return Ok(None);
        }
        let (Some(_), Some(screen)) = (self.client.desktop_layout(), &self.screen) else {
            return Ok(None);
        };
        self.kept_size_asked = true;
        let shown = screen.geometry();
        let kept = *lock(&self.shared.kept_size);
        match kept {
            Some((width, height)) if (shown.width, shown.height) != (width, height) => {
                self.ask_size(width, height, None, None).await
            }
            _ => Ok(None),
        }
    }

    /// Keeps the size the guest changed to on its own for later sessions, once this one asked
    /// for the size kept and while no resize of its own waits for an answer, so a session that
    /// connects again never undoes the guest's own resolution.
    fn guest_sized(&self, width: u16, height: u16) {
        if !self.kept_size_asked || self.resizing.is_some() {
            return;
        }
        if let Some(kept) = lock(&self.shared.kept_size).as_mut() {
            *kept = (width, height);
        }
    }

    /// Hands the guest's `answer` to the resize in flight to whoever waits for it.
    fn resized(&mut self, answer: Result<DesktopLayout, ResizeError>) {
        if let Some(Resizing { reply, .. }) = self.resizing.take() {
            self.answer_resize(answer, reply);
        }
    }

    /// Hands `answer` to `reply`, and keeps the size the guest took for later sessions.
    fn answer_resize(&self, answer: Result<DesktopLayout, ResizeError>, reply: Option<Answer>) {
        let answer = match answer {
            Ok(layout) => {
                *lock(&self.shared.kept_size) = Some((layout.width, layout.height));
                Ok(())
            }
            Err(error) => {
                tracing::warn!(%error, "the desktop did not take a new size");
                Err(DesktopError::NotResized(error.to_string()))
            }
        };
        reply_to(reply, answer);
    }

    fn drawn(&mut self) -> Result<&mut Screen, DesktopError> {
        self.screen
            .as_mut()
            .ok_or_else(|| DesktopError::Malformed(DREW_BEFORE_SIZE.to_owned()))
    }

    /// Carries out `command`. Inputs whose caller left, whose deadline passed, whose claim the
    /// user took, whose screen is no longer the one shown, or whose targets no longer look as
    /// their screenshot showed them on the screen as drawn now, are dropped unsent. Some when the
    /// session ended for it.
    async fn obey(&mut self, command: Command) -> Result<Option<Ended>, DesktopError> {
        let job = match command {
            Command::Refresh => {
                self.queue(X11Event::Refresh, UPDATE_REQUEST_BYTES).await?;
                return Ok(None);
            }
            Command::Redraw(reply) => {
                self.queue(X11Event::FullRefresh, UPDATE_REQUEST_BYTES)
                    .await?;
                self.redraws += 1;
                self.redrawing = Some((self.redraws, 0));
                let _ = reply.send((self.epoch, self.redraws));
                return Ok(None);
            }
            Command::Snapshot(reply) => {
                let shown = self.shared.status.borrow().shown().is_some();
                let _ = reply.send(self.screen.as_ref().filter(|_| shown).map(Screen::frame));
                return Ok(None);
            }
            Command::Resize(Resize {
                width,
                height,
                fence,
                reply,
            }) => {
                if fence.as_ref().is_some_and(Fence::lost) {
                    let _ = reply.send(Err(DesktopError::TookControl));
                    return Ok(None);
                }
                return self.ask_size(width, height, fence, Some(reply)).await;
            }
            Command::Inputs(job) => job,
        };
        if job.reply.is_closed() || Instant::now() >= job.deadline {
            return Ok(None);
        }
        if job.fence.as_ref().is_some_and(Fence::lost) {
            let _ = job.reply.send(Err(DesktopError::TookControl));
            return Ok(None);
        }
        if let Some(check) = &job.check {
            let shown = self.shared.status.borrow().shown().cloned();
            if shown.as_ref() != Some(check.aimed()) {
                let _ = job.reply.send(Err(DesktopError::ScreenChanged));
                return Ok(None);
            }
            if self
                .screen
                .as_ref()
                .is_none_or(|screen| check.changed(&screen.frame()))
            {
                let _ = job
                    .reply
                    .send(Err(DesktopError::TargetChanged(check.id.clone())));
                return Ok(None);
            }
        }
        self.send_inputs(job).await
    }

    /// Queues each input, checking between them that its caller is still there and its deadline
    /// has not passed, then waits until vnc-rs's connection loop wrote them all into the socket.
    /// That confirms the host's kernel took the bytes, not that the guest read them. Until then
    /// the connection writes only while the batch's fence stands, so a takeover lets none of it
    /// through: the takeover cuts a waiting queue or write short at once, and a batch cut short
    /// shuts the gate and resets the connection, which drops what vnc-rs still had queued.
    async fn send_inputs(&mut self, job: Inputs) -> Result<Option<Ended>, DesktopError> {
        let Inputs {
            inputs,
            mut fence,
            deadline,
            reply,
            ..
        } = job;
        if let Some(fence) = &fence {
            *lock(&self.gate) = Gate::Fenced(fence.clone());
        }
        let sent = self.send_fenced(inputs, &mut fence, deadline, &reply).await;
        let (answer, ended) = match sent {
            Ok(None) => {
                *lock(&self.gate) = Gate::Open;
                let _ = reply.send(Ok(()));
                return Ok(None);
            }
            Ok(Some(DesktopError::Stalled(stalled))) => (
                DesktopError::Stalled(stalled),
                Err(DesktopError::Stalled(stalled)),
            ),
            Ok(Some(refused)) => (refused, Ok(Some(Ended::Reset))),
            Err(error) => (DesktopError::Unreachable(error.to_string()), Err(error)),
        };
        *lock(&self.gate) = Gate::Shut;
        let _ = reply.send(Err(answer));
        ended
    }

    /// Sends `inputs` behind `fence`, answering why the batch stopped short when it did, or the
    /// error that ended the session.
    async fn send_fenced(
        &mut self,
        inputs: Vec<Input>,
        fence: &mut Option<Fence>,
        deadline: Instant,
        reply: &oneshot::Sender<Result<(), DesktopError>>,
    ) -> Result<Option<DesktopError>, DesktopError> {
        for (index, input) in inputs.into_iter().enumerate() {
            if index > 0 && (reply.is_closed() || Instant::now() >= deadline) {
                return Ok(Some(DesktopError::Expired(INPUT_DEADLINE)));
            }
            let (event, bytes) = event_of(input.clone());
            lock(&self.unwritten).push_back((self.queued + bytes, input));
            tokio::select! {
                biased;
                () = moved(fence) => return Ok(Some(DesktopError::TookControl)),
                queued = self.queue(event, bytes) => queued?,
            }
        }
        let write_by = Instant::now() + WRITE_DEADLINE;
        let delivered = tokio::select! {
            biased;
            () = moved(fence) => return Ok(Some(DesktopError::TookControl)),
            delivered = timeout_at(write_by.min(deadline), self.delivered()) => delivered,
        };
        match delivered {
            Ok(delivered) => delivered.map(|()| None),
            Err(_) if deadline < write_by => Ok(Some(DesktopError::Expired(INPUT_DEADLINE))),
            Err(_) => Ok(Some(DesktopError::Stalled(WRITE_DEADLINE))),
        }
    }

    /// Hands `event`, `bytes` on the wire, to vnc-rs's queue, which counts as stalled when it
    /// takes none for [`WRITE_DEADLINE`]. A queued event is not written yet: see
    /// [`Session::delivered`].
    async fn queue(&mut self, event: X11Event, bytes: u64) -> Result<(), DesktopError> {
        timeout(WRITE_DEADLINE, self.client.input(event))
            .await
            .map_err(|_| DesktopError::Stalled(WRITE_DEADLINE))?
            .map_err(protocol)?;
        self.queued += bytes;
        Ok(())
    }

    /// Waits until vnc-rs's connection loop wrote everything queued so far into the socket.
    async fn delivered(&mut self) -> Result<(), DesktopError> {
        let queued = self.queued;
        self.delivered
            .wait_for(|written| *written >= queued)
            .await
            .map(drop)
            .map_err(|_| DesktopError::Protocol(CONNECTION_LOST))
    }
}

/// Resolves with the guest's answer to the resize in flight, never without one.
async fn answered(resizing: &mut Option<Resizing>) -> Result<DesktopLayout, ResizeError> {
    match resizing {
        Some(resizing) => resizing.answer.as_mut().await,
        None => pending().await,
    }
}

fn reply_to(reply: Option<Answer>, answer: Result<(), DesktopError>) {
    if let Some(reply) = reply {
        let _ = reply.send(answer);
    }
}

/// Whether vnc-rs refused the resize `answer` answers before it queued any of its bytes.
fn undispatched(answer: &Result<DesktopLayout, ResizeError>) -> bool {
    matches!(
        answer,
        Err(ResizeError::Unsupported
            | ResizeError::UnsupportedLayout
            | ResizeError::InvalidDimensions
            | ResizeError::Busy
            | ResizeError::DispatchTimeout
            | ResizeError::Disconnected)
    )
}

/// Resolves once `fence`'s generation moved on, never without one.
async fn moved(fence: &mut Option<Fence>) {
    match fence {
        Some(fence) => fence.moved().await,
        None => pending().await,
    }
}

/// `input` as vnc-rs queues it, and its bytes on the wire.
fn event_of(input: Input) -> (X11Event, u64) {
    match input {
        Input::Pointer { x, y, buttons } => (
            X11Event::PointerEvent(ClientMouseEvent {
                position_x: x,
                position_y: y,
                bottons: buttons,
            }),
            POINTER_EVENT_BYTES,
        ),
        Input::Key { keysym, down } => (
            X11Event::KeyEvent(ClientKeyEvent {
                keycode: keysym,
                down,
            }),
            KEY_EVENT_BYTES,
        ),
    }
}

/// The password is copied out of `password`, which wipes itself, only once vnc-rs asks for it.
/// vnc-rs keeps that plain copy for as long as its handshake runs, and nothing here can wipe it.
async fn handshake<S>(stream: S, password: Zeroizing<String>) -> Result<VncClient, DesktopError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    VncConnector::new(stream)
        .set_auth_method(async move { Ok(String::clone(&password)) })
        .add_encoding(VncEncoding::Zrle)
        .add_encoding(VncEncoding::CopyRect)
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::DesktopSizePseudo)
        .add_encoding(VncEncoding::ExtendedDesktopSizePseudo)
        .add_encoding(VncEncoding::CursorPseudo)
        .allow_shared(true)
        .set_pixel_format(PixelFormat::rgba())
        .build()
        .map_err(protocol)?
        .try_start()
        .await
        .map_err(protocol)?
        .finish()
        .map_err(protocol)
}

/// The connection's stream as vnc-rs uses it. A read takes no more of the guest's bytes than the
/// byte budget has left, and waits for it to refill, so nothing reaches the decoder past the
/// budget. It buffers nothing of its own: the bytes go straight into vnc-rs's buffer, and a read
/// dropped while it waits loses none. Writes pass straight through while the gate lets them, and
/// those of vnc-rs's connection loop, which runs in a task of its own after the handshake, are
/// counted. Each input written whole behind a fence is noted on it while the fence still stands,
/// so a takeover lets go of exactly what the agent's written input pressed.
struct Metered<S> {
    stream: S,
    reads: Arc<Mutex<ByteBudget>>,
    refill: Option<Pin<Box<Sleep>>>,
    /// The task the handshake runs in, whose writes come before anything queued.
    handshake: Option<task::Id>,
    written: watch::Sender<u64>,
    gate: Arc<Mutex<Gate>>,
    unwritten: Arc<Mutex<Unwritten>>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Metered<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if buffer.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let allowed = loop {
            if let Some(refill) = this.refill.as_mut() {
                ready!(refill.as_mut().poll(context));
                this.refill = None;
            }
            let mut reads = lock(&this.reads);
            match reads.available(Instant::now().into_std()) {
                0 => this.refill = Some(Box::pin(sleep(reads.refill_wait()))),
                available => break available,
            }
        };
        let wanted = usize::try_from(allowed)
            .unwrap_or(usize::MAX)
            .min(buffer.remaining());
        let mut limited = ReadBuf::new(buffer.initialize_unfilled_to(wanted));
        ready!(Pin::new(&mut this.stream).poll_read(context, &mut limited))?;
        let read = limited.filled().len();
        buffer.advance(read);
        lock(&this.reads).spend(read as u64);
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Metered<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let revoked = || io::Error::new(io::ErrorKind::PermissionDenied, WRITE_REVOKED);
        let gate = lock(&this.gate);
        let fence = match &*gate {
            Gate::Open => None,
            Gate::Fenced(fence) => Some(fence),
            Gate::Shut => return Poll::Ready(Err(revoked())),
        };
        let _standing = match fence {
            Some(fence) => Some(fence.standing().ok_or_else(revoked)?),
            None => None,
        };
        let written = ready!(Pin::new(&mut this.stream).poll_write(context, data))?;
        if task::try_id() != this.handshake {
            let mut total = 0;
            this.written.send_modify(|sent| {
                *sent += written as u64;
                total = *sent;
            });
            let mut unwritten = lock(&this.unwritten);
            while unwritten.front().is_some_and(|(end, _)| *end <= total) {
                if let (Some((_, input)), Some(fence)) = (unwritten.pop_front(), fence) {
                    fence.wrote(&input);
                }
            }
        }
        Poll::Ready(Ok(written))
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    #[cfg(target_os = "macos")]
    use std::net::Ipv4Addr;
    use std::path::PathBuf;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Waker};
    use std::time::Duration;

    use caudra_storage::id::ComputerId;
    use flate2::{Compress, Compression, FlushCompress};
    use test_case::test_case;
    use tokio::io::{
        AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream, ReadBuf, ReadHalf, WriteHalf, duplex,
        split,
    };
    #[cfg(target_os = "macos")]
    use tokio::net::TcpListener;
    use tokio::sync::{mpsc, oneshot, watch};
    use tokio::task::{self, JoinHandle};
    use tokio::time::{Instant, timeout};
    use zeroize::Zeroizing;

    use super::{
        Command, Ended, Gate, INPUT_DEADLINE, Inputs, KEY_EVENT_BYTES, Limits, Metered, REFUSED,
        RESIZE_UNKNOWN, Resize, RfbDesktop, Shared, Spent, Status, UNDECODABLE, UNKNOWN_MESSAGE,
        Wanted, session, settled_frame,
    };
    use crate::desktop::budget::{BYTES_PER_SECOND, ByteBudget, MIN_CHARGE, PIXELS_PER_SECOND};
    use crate::desktop::control::{Controls, Fence};
    use crate::desktop::input::Input;
    use crate::desktop::lock;
    use crate::desktop::patch::{Animated, TargetCheck};
    use crate::desktop::screen::{BYTES_PER_PIXEL, Frame, Geometry, MAX_CURSOR_EDGE, MAX_PIXELS};
    use crate::desktop::stream;
    use crate::desktop::{Desktop, DesktopError, DesktopTarget};

    const PASSWORD: &str = "Rfb-Pw.1";
    const WRONG_PASSWORD_TEXT: &str = "nope";
    const CHALLENGE: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    /// `CHALLENGE` DES-encrypted under `PASSWORD` with VNC's bit-reversed key.
    const RESPONSE: [u8; 16] = [
        0x30, 0x69, 0x7f, 0xf2, 0xd4, 0x52, 0xe5, 0x60, 0x4b, 0x35, 0x87, 0xa4, 0xec, 0x7b, 0x44,
        0x0d,
    ];
    const VERSION: &[u8; 12] = b"RFB 003.008\n";
    const VNC_AUTH: u8 = 2;
    const AUTH_OK: u32 = 0;
    const AUTH_FAILED: u32 = 1;
    const FAILURE_REASON: &[u8] = b"authentication failed";
    const SERVER_PIXEL_FORMAT: [u8; 16] = [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0];
    const SERVER_NAME: &[u8] = b"test desktop";
    const FRAMEBUFFER_UPDATE: u8 = 0;
    const BELL: u8 = 2;
    const SERVER_CUT_TEXT: u8 = 3;
    const UNKNOWN_MESSAGE_TYPE: u8 = 99;
    const RAW: i32 = 0;
    const COPY_RECT: i32 = 1;
    const TIGHT: i32 = 7;
    const ZRLE: i32 = 16;
    const DESKTOP_SIZE: i32 = -223;
    const CURSOR: i32 = -239;
    const UPDATE_REQUEST: u8 = 3;
    const SHOT: &str = "shot";
    const PNG_MAGIC: &[u8] = b"\x89PNG";
    const ZRLE_SOLID_TILE: u8 = 1;
    const ZRLE_TILE: u16 = 64;
    const KEY_EVENT: u8 = 4;
    const POINTER_EVENT: u8 = 5;
    const WIDTH: u16 = 4;
    const HEIGHT: u16 = 2;
    const UHD: (u16, u16) = (3840, 2160);
    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const PIPE_BYTES: usize = 1 << 16;
    const WAIT: Duration = Duration::from_secs(10);
    const SHORT_IDLE: Duration = Duration::from_millis(50);
    const PAST_ZRLE_BOUND: u32 = 64 * 1024 * 1024 + 1;
    const PAST_TEXT_BOUND: u32 = 2 * 1024 * 1024;
    const WIDER_THAN_THE_BOUND: u16 = 8193;
    const KEYSYM_A: u32 = 0x61;
    const KEYSYM_B: u32 = 0x62;
    const LIMITS: Limits = Limits {
        pixels_per_second: PIXELS_PER_SECOND,
        bytes_per_second: BYTES_PER_SECOND,
        idle: WAIT,
    };
    /// Two events' worth of budget, so the third one floods.
    const TINY_BUDGET: Limits = Limits {
        pixels_per_second: MIN_CHARGE,
        ..LIMITS
    };
    /// A byte a second, so a burst holds two.
    const TRICKLE: u64 = 1;
    const BURST_BYTES: usize = 2;
    const SENT_BYTES: &[u8] = b"rfb!";
    /// A pipe the session's first message after the handshake fills, so a guest that reads
    /// nothing more leaves every later write waiting.
    const STALLED_PIPE_BYTES: usize = 1;
    /// The SetPixelFormat and SetEncodings the client sends as it ends its handshake.
    const CLIENT_SETUP_BYTES: usize = 48;
    /// How many messages vnc-rs's input channel holds.
    const VNC_INPUT_SLOTS: usize = 4096;
    /// Past what the stalled connection loop holds and its channel takes, so the last of them
    /// waits for room.
    const QUEUED_KEYS: usize = VNC_INPUT_SLOTS + 2;
    const HALF_A_KEY_EVENT: usize = 4;
    const EXTENDED_DESKTOP_SIZE: i32 = -308;
    const SET_DESKTOP_SIZE: u8 = 251;
    /// Why an ExtendedDesktopSize rectangle came: the server's own change, or this client's ask.
    const SERVER_CHANGED: u16 = 0;
    const THIS_CLIENT_ASKED: u16 = 1;
    const SCREEN_ID: u32 = 42;
    const WIDER: (u16, u16) = (8, 4);

    struct Guest {
        writes: WriteHalf<DuplexStream>,
        received: mpsc::UnboundedReceiver<Vec<u8>>,
    }

    struct Running {
        shared: Arc<Shared>,
        commands: mpsc::Sender<Command>,
        ended: JoinHandle<Result<Ended, DesktopError>>,
    }

    fn start(client: DuplexStream, password: &str, limits: Limits) -> Running {
        let shared = Arc::new(Shared::default());
        let (commands, mut receiver) = mpsc::channel(super::COMMAND_QUEUE);
        let password = Zeroizing::new(password.to_owned());
        let session_shared = Arc::clone(&shared);
        let ended = tokio::spawn(async move {
            let mut spent = Spent::new(&limits);
            session(
                client,
                password,
                &session_shared,
                &mut receiver,
                None,
                &limits,
                &mut spent,
            )
            .await
        });
        Running {
            shared,
            commands,
            ended,
        }
    }

    /// Plays a VNC server up to the end of its initialisation, then hands the stream to the test,
    /// which reads what the guest received as it arrives.
    async fn serve(stream: DuplexStream, size: (u16, u16)) -> Guest {
        let (mut reads, writes) = split(greeted(stream, size).await);
        let (sender, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut buffer = vec![0; PIPE_BYTES];
            while let Ok(read @ 1..) = reads.read(&mut buffer).await {
                let _ = sender.send(buffer[..read].to_vec());
            }
        });
        Guest { writes, received }
    }

    /// Plays a VNC server up to the end of its initialisation, reading nothing after it.
    async fn greeted(mut stream: DuplexStream, (width, height): (u16, u16)) -> DuplexStream {
        let mut version = [0; VERSION.len()];
        stream.write_all(VERSION).await.unwrap();
        stream.read_exact(&mut version).await.unwrap();
        stream.write_all(&[1, VNC_AUTH]).await.unwrap();
        stream.read_u8().await.unwrap();
        stream.write_all(&CHALLENGE).await.unwrap();
        let mut response = [0; CHALLENGE.len()];
        stream.read_exact(&mut response).await.unwrap();
        if response != RESPONSE {
            stream.write_u32(AUTH_FAILED).await.unwrap();
            stream.write_u32(FAILURE_REASON.len() as u32).await.unwrap();
            stream.write_all(FAILURE_REASON).await.unwrap();
        } else {
            stream.write_u32(AUTH_OK).await.unwrap();
            stream.read_u8().await.unwrap();
            stream.write_u16(width).await.unwrap();
            stream.write_u16(height).await.unwrap();
            stream.write_all(&SERVER_PIXEL_FORMAT).await.unwrap();
            stream.write_u32(SERVER_NAME.len() as u32).await.unwrap();
            stream.write_all(SERVER_NAME).await.unwrap();
        }
        stream
    }

    async fn connected(password: &str, size: (u16, u16), limits: Limits) -> (Guest, Running) {
        let (client, server) = duplex(PIPE_BYTES);
        let running = start(client, password, limits);
        (serve(server, size).await, running)
    }

    /// A session on a `WIDTH` by `HEIGHT` screen the guest painted red.
    async fn drawn() -> (Guest, Running) {
        let (mut guest, running) = connected(PASSWORD, (WIDTH, HEIGHT), LIMITS).await;
        let mut status = running.shared.status.subscribe();
        guest
            .writes
            .write_all(&update(&[raw(0, 0, WIDTH, HEIGHT, RED)]))
            .await
            .unwrap();
        timeout(WAIT, status.wait_for(|status| status.shown().is_some()))
            .await
            .unwrap()
            .unwrap();
        (guest, running)
    }

    fn update(rects: &[Vec<u8>]) -> Vec<u8> {
        let mut message = vec![FRAMEBUFFER_UPDATE, 0];
        message.extend((rects.len() as u16).to_be_bytes());
        message.extend(rects.concat());
        message
    }

    fn rect(x: u16, y: u16, width: u16, height: u16, encoding: i32) -> Vec<u8> {
        [x, y, width, height]
            .iter()
            .flat_map(|value| value.to_be_bytes())
            .chain(encoding.to_be_bytes())
            .collect()
    }

    fn raw(x: u16, y: u16, width: u16, height: u16, [red, green, blue]: [u8; 3]) -> Vec<u8> {
        let mut message = rect(x, y, width, height, RAW);
        let pixels = usize::from(width) * usize::from(height);
        message.extend([red, green, blue, 0].repeat(pixels));
        message
    }

    /// A ZRLE rectangle whose every tile is one solid `color`.
    fn zrle_solid(x: u16, y: u16, width: u16, height: u16, color: [u8; 3]) -> Vec<u8> {
        let tiles =
            usize::from(width.div_ceil(ZRLE_TILE)) * usize::from(height.div_ceil(ZRLE_TILE));
        let tile = [&[ZRLE_SOLID_TILE][..], &color].concat().repeat(tiles);
        let mut compressed = Vec::with_capacity(tile.len() + PIPE_BYTES);
        Compress::new(Compression::fast(), true)
            .compress_vec(&tile, &mut compressed, FlushCompress::Sync)
            .unwrap();
        let mut message = rect(x, y, width, height, ZRLE);
        message.extend((compressed.len() as u32).to_be_bytes());
        message.extend(compressed);
        message
    }

    fn copy_rect(x: u16, y: u16, width: u16, height: u16, from: (u16, u16)) -> Vec<u8> {
        let mut message = rect(x, y, width, height, COPY_RECT);
        message.extend(from.0.to_be_bytes());
        message.extend(from.1.to_be_bytes());
        message
    }

    /// An ExtendedDesktopSize rectangle of one `width` by `height` screen, sent for `reason`.
    fn extended_size(reason: u16, (width, height): (u16, u16)) -> Vec<u8> {
        let mut message = rect(reason, 0, width, height, EXTENDED_DESKTOP_SIZE);
        message.extend([1, 0, 0, 0]);
        message.extend(SCREEN_ID.to_be_bytes());
        message.extend(
            [0, 0, width, height]
                .iter()
                .flat_map(|value| value.to_be_bytes()),
        );
        message.extend(0_u32.to_be_bytes());
        message
    }

    /// The guest's screen, `size` with its layout told, painted `color`.
    async fn laid_out(guest: &mut Guest, running: &Running, size: (u16, u16), color: [u8; 3]) {
        let told = update(&[
            extended_size(SERVER_CHANGED, size),
            raw(0, 0, size.0, size.1, color),
        ]);
        guest.writes.write_all(&told).await.unwrap();
        shown_at(running, size).await;
    }

    /// Waits until the session shows a `size` screen.
    async fn shown_at(running: &Running, size: (u16, u16)) {
        let mut status = running.shared.status.subscribe();
        let sized = |status: &Status| {
            status
                .shown()
                .is_some_and(|shown| (shown.width, shown.height) == size)
        };
        timeout(WAIT, status.wait_for(sized))
            .await
            .unwrap()
            .unwrap();
    }

    /// The start of the SetDesktopSize message that asks for a `width` by `height` screen.
    fn set_desktop_size((width, height): (u16, u16)) -> Vec<u8> {
        [
            &[SET_DESKTOP_SIZE, 0][..],
            &width.to_be_bytes(),
            &height.to_be_bytes(),
        ]
        .concat()
    }

    /// Asks the session for a `size` screen behind `fence`, returning the answer to wait for.
    async fn resize(
        running: &Running,
        (width, height): (u16, u16),
        fence: Option<Fence>,
    ) -> oneshot::Receiver<Result<(), DesktopError>> {
        let (reply, answer) = oneshot::channel();
        let command = Command::Resize(Resize {
            width,
            height,
            fence,
            reply,
        });
        running.commands.send(command).await.unwrap();
        answer
    }

    /// The screen the session task holds, once the guest drew on it.
    async fn snapshot(running: &Running) -> Option<Frame> {
        let (reply, answer) = oneshot::channel();
        running
            .commands
            .send(Command::Snapshot(reply))
            .await
            .unwrap();
        timeout(WAIT, answer).await.unwrap().unwrap()
    }

    fn pixel(frame: &Frame, x: usize, y: usize) -> [u8; 3] {
        let start = (y * usize::from(frame.geometry.width) + x) * BYTES_PER_PIXEL;
        frame.pixels[start..start + 3].try_into().unwrap()
    }

    fn shown(shared: &Shared) -> Geometry {
        shared.status.borrow().shown().cloned().unwrap()
    }

    async fn ended(running: Running) -> Result<Ended, DesktopError> {
        timeout(WAIT, running.ended).await.unwrap().unwrap()
    }

    fn key(keysym: u32) -> Input {
        Input::Key { keysym, down: true }
    }

    fn key_event(keysym: u32) -> Vec<u8> {
        [&[KEY_EVENT, 1, 0, 0][..], &keysym.to_be_bytes()].concat()
    }

    /// Sends `inputs` checked by `check`, due by `deadline`, and returns the answer to wait for.
    async fn send(
        running: &Running,
        inputs: Vec<Input>,
        check: Option<TargetCheck>,
        fence: Option<Fence>,
        deadline: Instant,
    ) -> oneshot::Receiver<Result<(), DesktopError>> {
        let (reply, answer) = oneshot::channel();
        let command = Command::Inputs(Inputs {
            inputs,
            check,
            fence,
            deadline,
            reply,
        });
        running.commands.send(command).await.unwrap();
        answer
    }

    /// Reads what the guest received until it holds `needle`.
    async fn received_until(guest: &mut Guest, needle: &[u8]) -> Vec<u8> {
        received_times(guest, needle, 1).await
    }

    /// Reads `stream` a byte at a time into `received` until `done` says it holds enough.
    async fn read_until(
        stream: &mut ReadHalf<DuplexStream>,
        received: &mut Vec<u8>,
        done: impl Fn(&[u8]) -> bool,
    ) {
        while !done(received) {
            received.push(stream.read_u8().await.unwrap());
        }
    }

    /// Reads what the guest received until it holds `needle` `times` times.
    async fn received_times(guest: &mut Guest, needle: &[u8], times: usize) -> Vec<u8> {
        let mut received = Vec::new();
        while received
            .windows(needle.len())
            .filter(|window| *window == needle)
            .count()
            < times
        {
            received.extend(timeout(WAIT, guest.received.recv()).await.unwrap().unwrap());
        }
        received
    }

    /// A check that the whole of the screen still looks as `reference`.
    fn whole_check(reference: Frame) -> TargetCheck {
        TargetCheck {
            id: SHOT.to_owned(),
            regions: vec![stream::whole(&reference)],
            reference,
            animated: Animated::default(),
        }
    }

    /// The request to draw the whole `WIDTH` by `HEIGHT` screen again.
    fn whole_redraw_request() -> Vec<u8> {
        [
            &[UPDATE_REQUEST, 0, 0, 0, 0, 0][..],
            &WIDTH.to_be_bytes(),
            &HEIGHT.to_be_bytes(),
        ]
        .concat()
    }

    /// A cursor pseudo-rectangle of `width` by `height` opaque `color` pixels pointing at `hotspot`.
    fn cursor(
        hotspot: (u16, u16),
        width: u16,
        height: u16,
        [red, green, blue]: [u8; 3],
    ) -> Vec<u8> {
        let mut message = rect(hotspot.0, hotspot.1, width, height, CURSOR);
        let pixels = usize::from(width) * usize::from(height);
        message.extend([red, green, blue, 0].repeat(pixels));
        message.extend(vec![
            u8::MAX;
            usize::from(width.div_ceil(8)) * usize::from(height)
        ]);
        message
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    #[tokio::test]
    async fn zrle_raw_and_copy_rect_updates_land_on_the_screen() {
        let (mut guest, running) = connected(PASSWORD, (WIDTH, HEIGHT), LIMITS).await;
        let mut status = running.shared.status.subscribe();

        let message = update(&[
            zrle_solid(0, 0, 2, 2, RED),
            raw(2, 0, 2, 2, GREEN),
            copy_rect(2, 1, 1, 1, (0, 0)),
        ]);
        guest.writes.write_all(&message).await.unwrap();
        timeout(WAIT, status.wait_for(|status| status.updates >= 3))
            .await
            .unwrap()
            .unwrap();

        let frame = snapshot(&running).await.unwrap();
        assert_eq!(
            [
                pixel(&frame, 0, 1),
                pixel(&frame, 3, 0),
                pixel(&frame, 2, 1),
                pixel(&frame, 3, 1)
            ],
            [RED, GREEN, RED, GREEN]
        );
    }

    #[tokio::test]
    async fn a_whole_4k_screen_in_zrle_tiles_stays_within_the_budget() {
        let (width, height) = UHD;
        let (mut guest, running) = connected(PASSWORD, UHD, LIMITS).await;
        let mut status = running.shared.status.subscribe();
        let tiles = u64::from(width.div_ceil(ZRLE_TILE)) * u64::from(height.div_ceil(ZRLE_TILE));

        let message = update(&[zrle_solid(0, 0, width, height, RED)]);
        guest.writes.write_all(&message).await.unwrap();
        timeout(WAIT, status.wait_for(|status| status.updates >= tiles))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            usize::from(width) * usize::from(height),
            MAX_PIXELS,
            "the burst covers the largest screen"
        );
        let frame = snapshot(&running).await.unwrap();
        assert_eq!(
            pixel(&frame, usize::from(width - 1), usize::from(height - 1)),
            RED
        );
        assert!(!running.ended.is_finished());
    }

    #[tokio::test]
    async fn inputs_reach_the_guest_as_rfb_events() {
        let (mut guest, running) = drawn().await;
        let pointer = [POINTER_EVENT, 1, 0, 3, 0, 1];

        let inputs = vec![
            key(KEYSYM_A),
            Input::Pointer {
                x: 3,
                y: 1,
                buttons: 1,
            },
        ];
        let check = Some(whole_check(snapshot(&running).await.unwrap()));
        let answer = send(&running, inputs, check, None, Instant::now() + WAIT).await;
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
        let received = received_until(&mut guest, &pointer).await;

        assert!(contains(&received, &key_event(KEYSYM_A)));
    }

    #[tokio::test]
    async fn inputs_aimed_at_a_screen_no_longer_shown_are_refused() {
        let (_guest, running) = drawn().await;
        let shown = snapshot(&running).await.unwrap();
        let resized = Frame {
            geometry: Geometry {
                generation: shown.geometry.generation + 1,
                ..shown.geometry.clone()
            },
            ..shown
        };

        let answer = send(
            &running,
            vec![key(KEYSYM_A)],
            Some(whole_check(resized)),
            None,
            Instant::now() + WAIT,
        )
        .await;

        assert!(matches!(
            timeout(WAIT, answer).await.unwrap().unwrap(),
            Err(DesktopError::ScreenChanged)
        ));
    }

    #[tokio::test]
    async fn inputs_whose_target_no_longer_looks_as_shown_write_nothing() {
        let (mut guest, running) = drawn().await;
        let shown = snapshot(&running).await.unwrap();
        guest
            .writes
            .write_all(&update(&[raw(0, 0, 1, 1, GREEN)]))
            .await
            .unwrap();
        let mut status = running.shared.status.subscribe();
        timeout(WAIT, status.wait_for(|status| status.updates >= 2))
            .await
            .unwrap()
            .unwrap();
        let pointer = Input::Pointer {
            x: 0,
            y: 0,
            buttons: 1,
        };

        let refused = send(
            &running,
            vec![pointer],
            Some(whole_check(shown)),
            None,
            Instant::now() + WAIT,
        )
        .await;
        let answer = send(
            &running,
            vec![key(KEYSYM_B)],
            None,
            None,
            Instant::now() + WAIT,
        )
        .await;
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
        let received = received_until(&mut guest, &key_event(KEYSYM_B)).await;

        assert!(matches!(
            timeout(WAIT, refused).await.unwrap().unwrap(),
            Err(DesktopError::TargetChanged(id)) if id == SHOT
        ));
        assert!(!contains(&received, &[POINTER_EVENT, 1, 0, 0, 0, 0]));
    }

    #[tokio::test]
    async fn inputs_past_their_deadline_are_dropped_unsent() {
        let (mut guest, running) = drawn().await;

        let expired = send(&running, vec![key(KEYSYM_A)], None, None, Instant::now()).await;
        let answer = send(
            &running,
            vec![key(KEYSYM_B)],
            None,
            None,
            Instant::now() + WAIT,
        )
        .await;
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
        let received = received_until(&mut guest, &key_event(KEYSYM_B)).await;

        assert!(timeout(WAIT, expired).await.unwrap().is_err());
        assert!(!contains(&received, &key_event(KEYSYM_A)));
    }

    #[tokio::test]
    async fn a_queued_batch_whose_claim_the_user_took_is_dropped_unsent() {
        let (mut guest, running) = drawn().await;
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();
        controls.take_over(computer);

        let taken = send(
            &running,
            vec![key(KEYSYM_A)],
            None,
            Some(claim.fence()),
            Instant::now() + WAIT,
        )
        .await;
        let answer = send(
            &running,
            vec![key(KEYSYM_B)],
            None,
            None,
            Instant::now() + WAIT,
        )
        .await;
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
        let received = received_until(&mut guest, &key_event(KEYSYM_B)).await;

        assert!(matches!(
            timeout(WAIT, taken).await.unwrap().unwrap(),
            Err(DesktopError::TookControl)
        ));
        assert!(!contains(&received, &key_event(KEYSYM_A)));
    }

    #[tokio::test]
    async fn a_takeover_while_the_guest_stalls_lets_none_of_the_queued_batch_through() {
        let (client, server) = duplex(STALLED_PIPE_BYTES);
        let running = start(client, PASSWORD, LIMITS);
        let mut stalled = greeted(server, (WIDTH, HEIGHT)).await;
        let mut setup = [0; CLIENT_SETUP_BYTES];
        timeout(WAIT, stalled.read_exact(&mut setup))
            .await
            .unwrap()
            .unwrap();
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();

        let keys = vec![key(KEYSYM_A); QUEUED_KEYS];
        let answer = send(
            &running,
            keys,
            None,
            Some(claim.fence()),
            Instant::now() + WAIT,
        )
        .await;
        for _ in 0..QUEUED_KEYS {
            task::yield_now().await;
        }
        controls.take_over(computer);
        let refused = timeout(WAIT, answer).await.unwrap().unwrap();
        let mut received = Vec::new();
        timeout(WAIT, stalled.read_to_end(&mut received))
            .await
            .unwrap()
            .unwrap();

        assert!(matches!(refused, Err(DesktopError::TookControl)));
        assert!(matches!(ended(running).await, Ok(Ended::Reset)));
        assert!(!contains(&received, &key_event(KEYSYM_A)));
    }

    #[tokio::test]
    async fn a_session_nobody_uses_goes_idle() {
        let (_guest, running) = connected(
            PASSWORD,
            (WIDTH, HEIGHT),
            Limits {
                idle: SHORT_IDLE,
                ..LIMITS
            },
        )
        .await;

        assert_eq!(ended(running).await.unwrap(), Ended::Idle);
    }

    #[tokio::test]
    async fn a_session_a_frame_waits_on_stays_open() {
        let (_guest, running) = connected(
            PASSWORD,
            (WIDTH, HEIGHT),
            Limits {
                idle: SHORT_IDLE,
                ..LIMITS
            },
        )
        .await;
        let _wanted = Wanted::hold(&running.shared.wanted);
        running.commands.send(Command::Refresh).await.unwrap();

        assert!(timeout(SHORT_IDLE * 4, running.ended).await.is_err());
    }

    #[tokio::test]
    async fn a_frame_waits_for_the_guest_to_draw_the_whole_screen_again() {
        let (mut guest, running) = drawn().await;
        let shared = Arc::clone(&running.shared);
        let commands = running.commands.clone();
        let frame = tokio::spawn(async move { settled_frame(&shared, &commands).await });

        received_times(&mut guest, &whole_redraw_request(), 2).await;
        guest
            .writes
            .write_all(&update(&[raw(0, 0, WIDTH, 1, GREEN)]))
            .await
            .unwrap();
        let mut status = running.shared.status.subscribe();
        timeout(WAIT, status.wait_for(|status| status.updates >= 2))
            .await
            .unwrap()
            .unwrap();
        let halfway = running.shared.status.borrow().redrawn;
        guest
            .writes
            .write_all(&update(&[raw(0, 1, WIDTH, 1, GREEN)]))
            .await
            .unwrap();
        let frame = timeout(WAIT, frame).await.unwrap().unwrap().unwrap();

        assert_eq!(halfway, 0);
        assert_eq!(pixel(&frame, 0, 1), GREEN);
        assert_eq!(frame.geometry.epoch, running.shared.status.borrow().epoch);
    }

    #[tokio::test]
    async fn a_guest_that_never_draws_again_leaves_the_frame_unsettled() {
        let (_guest, running) = drawn().await;

        let frame = settled_frame(&running.shared, &running.commands).await;

        assert!(matches!(frame, Err(DesktopError::Unsettled)));
    }

    #[test_case((1, 1), 2, 2, true ; "a_small_cursor")]
    #[test_case((0, 0), MAX_CURSOR_EDGE + 1, 1, false ; "one_wider_than_the_bound")]
    #[tokio::test]
    async fn the_guests_cursor_image_is_kept_for_viewers_within_the_bound(
        hotspot: (u16, u16),
        width: u16,
        height: u16,
        kept: bool,
    ) {
        let (mut guest, running) = drawn().await;
        let mut status = running.shared.status.subscribe();

        let message = update(&[cursor(hotspot, width, height, GREEN), raw(0, 0, 1, 1, RED)]);
        guest.writes.write_all(&message).await.unwrap();
        timeout(WAIT, status.wait_for(|status| status.updates >= 2))
            .await
            .unwrap()
            .unwrap();
        let cursor = lock(&running.shared.cursor).clone();

        assert_eq!(
            cursor.as_ref().map(|cursor| cursor.hotspot),
            kept.then_some(hotspot)
        );
        assert!(cursor.is_none_or(|cursor| cursor.png.starts_with(PNG_MAGIC)));
    }

    #[tokio::test]
    async fn an_ended_session_shows_nothing_of_its_screen() {
        let (_guest, running) = drawn().await;

        running
            .shared
            .end(super::Link::Failed(WRONG_PASSWORD_TEXT.to_owned()));

        assert!(running.shared.status.borrow().shown().is_none());
        assert!(snapshot(&running).await.is_none());
    }

    #[tokio::test]
    async fn epochs_are_unique_across_desktops() {
        let (first, second) = (Shared::default(), Shared::default());

        let epochs = [first.begin(), second.begin(), first.begin()];

        assert!(epochs.is_sorted() && epochs[0] < epochs[1] && epochs[1] < epochs[2]);
    }

    #[tokio::test]
    async fn a_wrong_password_ends_the_session() {
        let (_guest, running) = connected(WRONG_PASSWORD_TEXT, (WIDTH, HEIGHT), LIMITS).await;

        assert_eq!(
            ended(running).await.unwrap_err().to_string(),
            DesktopError::Protocol(REFUSED).to_string()
        );
    }

    #[tokio::test]
    async fn a_screen_resized_shows_nothing_until_the_guest_draws_again() {
        let (mut guest, running) = drawn().await;
        let mut status = running.shared.status.subscribe();
        let first = shown(&running.shared);

        let resize = update(&[rect(0, 0, WIDTH * 2, HEIGHT, DESKTOP_SIZE)]);
        guest.writes.write_all(&resize).await.unwrap();
        timeout(
            WAIT,
            status.wait_for(|status| {
                status
                    .geometry
                    .as_ref()
                    .is_some_and(|geometry| geometry.generation > first.generation)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        let blank = running.shared.status.borrow().shown().cloned();
        guest
            .writes
            .write_all(&update(&[raw(0, 0, WIDTH * 2, HEIGHT, RED)]))
            .await
            .unwrap();
        timeout(WAIT, status.wait_for(|status| status.shown().is_some()))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(blank, None);
        assert_eq!(shown(&running.shared).width, WIDTH * 2);
    }

    #[test_case(WIDER_THAN_THE_BOUND, Vec::new(), DesktopError::Protocol(UNDECODABLE) ; "a_screen_wider_than_the_bound")]
    #[test_case(WIDTH, update(&[raw(3, 0, 2, 1, RED)]), DesktopError::Protocol(UNDECODABLE) ; "a_rectangle_outside_the_screen")]
    #[test_case(WIDTH, update(&[raw(0, 0, 0, 1, RED)]), DesktopError::Protocol(UNDECODABLE) ; "a_rectangle_without_width")]
    #[test_case(WIDTH, update(&[copy_rect(0, 0, 1, 0, (1, 0))]), DesktopError::Protocol(UNDECODABLE) ; "a_copy_without_height")]
    #[test_case(WIDTH, update(&[copy_rect(0, 0, 2, 2, (3, 0))]), DesktopError::Protocol(UNDECODABLE) ; "a_copy_from_outside_the_screen")]
    #[test_case(WIDTH, update(&[[rect(0, 0, 1, 1, ZRLE), PAST_ZRLE_BOUND.to_be_bytes().to_vec()].concat()]), DesktopError::Protocol(UNDECODABLE) ; "zrle_past_the_compressed_bound")]
    #[test_case(WIDTH, update(&[rect(0, 0, 1, 1, TIGHT)]), DesktopError::Protocol(UNDECODABLE) ; "an_encoding_never_offered")]
    #[test_case(WIDTH, [&[SERVER_CUT_TEXT, 0, 0, 0][..], &PAST_TEXT_BOUND.to_be_bytes()].concat(), DesktopError::Protocol(UNDECODABLE) ; "cut_text_past_the_bound")]
    #[test_case(WIDTH, vec![UNKNOWN_MESSAGE_TYPE], DesktopError::Protocol(UNKNOWN_MESSAGE) ; "an_unknown_message")]
    #[tokio::test]
    async fn a_malformed_guest_ends_the_session_with_its_reason(
        width: u16,
        sent: Vec<u8>,
        expected: DesktopError,
    ) {
        let (mut guest, running) = connected(PASSWORD, (width, HEIGHT), LIMITS).await;

        let _ = guest.writes.write_all(&sent).await;
        let error = ended(running).await.unwrap_err();

        assert_eq!(error.to_string(), expected.to_string());
        drop(guest);
    }

    #[test_case((0..WIDTH).map(|x| update(&[raw(x, 0, 1, 1, RED)])).collect() ; "rectangles")]
    #[test_case(vec![vec![BELL]; 3] ; "bells")]
    #[test_case(vec![[&[SERVER_CUT_TEXT, 0, 0, 0][..], &1u32.to_be_bytes(), b"x"].concat(); 3] ; "cut_text")]
    #[tokio::test]
    async fn every_event_spends_the_budget(messages: Vec<Vec<u8>>) {
        let (mut guest, running) = connected(PASSWORD, (WIDTH, HEIGHT), TINY_BUDGET).await;

        guest.writes.write_all(&messages.concat()).await.unwrap();

        assert!(matches!(
            ended(running).await,
            Err(DesktopError::Flooded(MIN_CHARGE))
        ));
    }

    fn metered(
        stream: DuplexStream,
        per_second: u64,
    ) -> (Metered<DuplexStream>, watch::Receiver<u64>) {
        let (written, delivered) = watch::channel(0);
        let reads = Arc::new(Mutex::new(ByteBudget::new(
            per_second,
            Instant::now().into_std(),
        )));
        let metered = Metered {
            stream,
            reads,
            refill: None,
            handshake: task::try_id(),
            written,
            gate: Arc::new(Mutex::new(Gate::Open)),
            unwritten: Arc::default(),
        };
        (metered, delivered)
    }

    #[tokio::test]
    async fn only_input_written_whole_behind_the_fence_counts_as_pressed() {
        let (client, _server) = duplex(PIPE_BYTES);
        let (mut metered, _) = metered(client, BYTES_PER_SECOND);
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();
        *lock(&metered.gate) = Gate::Fenced(claim.fence());
        lock(&metered.unwritten).extend([
            (KEY_EVENT_BYTES, key(KEYSYM_A)),
            (2 * KEY_EVENT_BYTES, key(KEYSYM_B)),
        ]);

        task::spawn(async move {
            metered.write_all(&key_event(KEYSYM_A)).await.unwrap();
            metered
                .write_all(&key_event(KEYSYM_B)[..HALF_A_KEY_EVENT])
                .await
                .unwrap();
        })
        .await
        .unwrap();
        controls.take_over(computer);

        assert_eq!(
            controls.release_before(computer, &[]),
            [Input::Key {
                keysym: KEYSYM_A,
                down: false
            }]
        );
    }

    #[tokio::test]
    async fn a_gate_whose_fence_fell_writes_nothing() {
        let (client, mut server) = duplex(PIPE_BYTES);
        let (mut metered, _) = metered(client, BYTES_PER_SECOND);
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();
        *lock(&metered.gate) = Gate::Fenced(claim.fence());

        metered.write_all(SENT_BYTES).await.unwrap();
        controls.take_over(computer);
        let refused = metered.write_all(SENT_BYTES).await;
        drop(metered);
        let mut received = Vec::new();
        server.read_to_end(&mut received).await.unwrap();

        assert_eq!(refused.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(received, SENT_BYTES);
    }

    #[tokio::test]
    async fn a_read_past_the_byte_budget_waits_without_taking_the_bytes() {
        let (client, mut server) = duplex(PIPE_BYTES);
        let (mut metered, _) = metered(client, TRICKLE);
        server.write_all(SENT_BYTES).await.unwrap();
        let mut buffer = [0; PIPE_BYTES];

        let first = metered.read(&mut buffer).await.unwrap();
        let mut waiting = ReadBuf::new(&mut buffer);
        let second =
            Pin::new(&mut metered).poll_read(&mut Context::from_waker(Waker::noop()), &mut waiting);

        assert_eq!(first, BURST_BYTES);
        assert!(second.is_pending());
        assert!(waiting.filled().is_empty());
    }

    #[tokio::test]
    async fn only_writes_after_the_handshake_count_as_delivered() {
        let (client, mut server) = duplex(PIPE_BYTES);
        let (mut metered, delivered) = metered(client, BYTES_PER_SECOND);

        metered.write_all(SENT_BYTES).await.unwrap();
        let _metered = tokio::spawn(async move {
            metered.write_all(SENT_BYTES).await.unwrap();
            metered
        })
        .await
        .unwrap();
        let mut received = vec![0; SENT_BYTES.len() * 2];
        server.read_exact(&mut received).await.unwrap();

        assert_eq!(*delivered.borrow(), SENT_BYTES.len() as u64);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_listener_without_an_accepted_descriptor_gets_no_vnc_bytes() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let error = super::connect_checked(port).await.unwrap_err();

        assert!(matches!(error, DesktopError::Unreachable(reason) if reason == super::UNTRACED));
        let (mut stream, _) = timeout(WAIT, listener.accept()).await.unwrap().unwrap();
        assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn input_to_a_desktop_not_connected_yet_fails_at_once() {
        let desktop = RfbDesktop::spawn(DesktopTarget {
            computer: ComputerId::generate(),
            port: 1,
            guest_port: 5901,
            password_file: PathBuf::from("/nonexistent/password"),
            home: None,
            a11y: None,
            windows: false,
            readiness: None,
        });

        let sent = timeout(INPUT_DEADLINE / 2, desktop.send(Vec::new(), None, None)).await;

        assert!(matches!(sent, Ok(Err(DesktopError::Unreachable(_)))));
    }

    #[tokio::test]
    async fn a_resize_the_guest_agrees_to_gives_a_new_screen_and_is_kept() {
        let (mut guest, running) = drawn().await;
        laid_out(&mut guest, &running, WIDER, RED).await;
        let before = shown(&running.shared);

        let answer = resize(&running, (WIDTH, HEIGHT), None).await;
        received_until(&mut guest, &set_desktop_size((WIDTH, HEIGHT))).await;
        let agreed = update(&[extended_size(THIS_CLIENT_ASKED, (WIDTH, HEIGHT))]);
        guest.writes.write_all(&agreed).await.unwrap();
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
        let drawn = update(&[raw(0, 0, WIDTH, HEIGHT, GREEN)]);
        guest.writes.write_all(&drawn).await.unwrap();
        shown_at(&running, (WIDTH, HEIGHT)).await;

        let after = shown(&running.shared);
        assert_eq!((after.width, after.height), (WIDTH, HEIGHT));
        assert!(after.generation > before.generation);
        assert_eq!(*lock(&running.shared.kept_size), Some((WIDTH, HEIGHT)));
    }

    #[test_case(false ; "a_guest_that_never_told_its_layout")]
    #[test_case(true ; "a_desktop_the_user_took")]
    #[tokio::test]
    async fn a_resize_is_refused_before_it_reaches_the_guest(taken: bool) {
        let (_guest, running) = drawn().await;
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();
        if taken {
            controls.take_over(computer);
        }

        let answer = resize(&running, WIDER, Some(claim.fence())).await;

        let expected = match taken {
            true => DesktopError::TookControl,
            false => DesktopError::NotResized(RESIZE_UNKNOWN.to_owned()),
        };
        let refused = timeout(WAIT, answer).await.unwrap().unwrap();
        assert_eq!(refused.unwrap_err().to_string(), expected.to_string());
        assert_eq!(*lock(&running.shared.kept_size), None);
    }

    #[tokio::test]
    async fn a_new_session_asks_for_the_size_kept_once_the_guest_tells_its_layout() {
        let (mut guest, running) = drawn().await;
        *lock(&running.shared.kept_size) = Some(WIDER);

        laid_out(&mut guest, &running, (WIDTH, HEIGHT), RED).await;

        received_until(&mut guest, &set_desktop_size(WIDER)).await;
    }

    #[tokio::test]
    async fn input_right_after_an_accepted_resize_reaches_the_guest_behind_it() {
        let (mut guest, running) = drawn().await;
        laid_out(&mut guest, &running, WIDER, RED).await;

        for size in [(WIDTH, HEIGHT), WIDER, (WIDTH, HEIGHT)] {
            let resized = resize(&running, size, None).await;
            let sent = send(
                &running,
                vec![key(KEYSYM_A)],
                None,
                None,
                Instant::now() + WAIT,
            )
            .await;
            let received = received_until(&mut guest, &key_event(KEYSYM_A)).await;
            let agreed = update(&[extended_size(THIS_CLIENT_ASKED, size)]);
            guest.writes.write_all(&agreed).await.unwrap();

            timeout(WAIT, sent).await.unwrap().unwrap().unwrap();
            timeout(WAIT, resized).await.unwrap().unwrap().unwrap();
            assert!(contains(&received, &set_desktop_size(size)));
        }
    }

    #[tokio::test]
    async fn input_after_a_resize_refused_before_it_went_out_is_not_held_back() {
        let (mut guest, running) = drawn().await;
        laid_out(&mut guest, &running, WIDER, RED).await;
        let uncertain = resize(&running, (WIDTH, HEIGHT), None).await;
        received_until(&mut guest, &set_desktop_size((WIDTH, HEIGHT))).await;
        let elsewhere = update(&[extended_size(THIS_CLIENT_ASKED, WIDER)]);
        guest.writes.write_all(&elsewhere).await.unwrap();
        timeout(WAIT, uncertain)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();

        let refused = resize(&running, (WIDTH, HEIGHT), None).await;
        let sent = send(
            &running,
            vec![key(KEYSYM_B)],
            None,
            None,
            Instant::now() + WAIT,
        )
        .await;

        assert!(matches!(
            timeout(WAIT, refused).await.unwrap().unwrap(),
            Err(DesktopError::NotResized(_))
        ));
        timeout(WAIT, sent).await.unwrap().unwrap().unwrap();
        received_until(&mut guest, &key_event(KEYSYM_B)).await;
    }

    #[tokio::test]
    async fn a_takeover_while_a_resize_is_written_lets_the_rest_of_it_through_to_no_one() {
        let (client, server) = duplex(STALLED_PIPE_BYTES);
        let running = start(client, PASSWORD, LIMITS);
        let mut stalled = greeted(server, WIDER).await;
        let mut setup = [0; CLIENT_SETUP_BYTES];
        timeout(WAIT, stalled.read_exact(&mut setup))
            .await
            .unwrap()
            .unwrap();
        let told = update(&[
            extended_size(SERVER_CHANGED, WIDER),
            raw(0, 0, WIDER.0, WIDER.1, RED),
        ]);
        let (mut reads, mut writes) = split(stalled);
        let mut received = Vec::new();
        let told = async {
            writes.write_all(&told).await.unwrap();
            shown_at(&running, WIDER).await;
        };
        tokio::select! {
            () = told => {}
            () = read_until(&mut reads, &mut received, |_| false) => {}
        }
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();

        let answer = resize(&running, (WIDTH, HEIGHT), Some(claim.fence())).await;
        let started = received.len();
        let begun = |read: &[u8]| read[started..].contains(&SET_DESKTOP_SIZE);
        timeout(WAIT, read_until(&mut reads, &mut received, begun))
            .await
            .unwrap();
        controls.take_over(computer);
        let refused = timeout(WAIT, answer).await.unwrap().unwrap();
        timeout(WAIT, reads.read_to_end(&mut received))
            .await
            .unwrap()
            .unwrap();

        assert!(matches!(refused, Err(DesktopError::TookControl)));
        assert!(matches!(ended(running).await, Ok(Ended::Reset)));
        assert!(!contains(&received, &set_desktop_size((WIDTH, HEIGHT))));
    }

    #[tokio::test]
    async fn a_size_the_guest_changes_to_on_its_own_is_kept_instead() {
        let (mut guest, running) = drawn().await;
        *lock(&running.shared.kept_size) = Some((WIDTH, HEIGHT));
        laid_out(&mut guest, &running, (WIDTH, HEIGHT), RED).await;

        laid_out(&mut guest, &running, WIDER, GREEN).await;

        assert_eq!(*lock(&running.shared.kept_size), Some(WIDER));
    }
}
