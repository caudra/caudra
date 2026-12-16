//! A desktop reached over VNC (RFB) on the host's loopback. One task per desktop keeps the
//! connection while the desktop is used, applies every update the guest sends to the in-memory
//! screen within a budget of pixels a second, and reconnects with backoff when the guest drops it
//! or sends something malformed. Each connection is a new epoch: nothing drawn in an earlier one is
//! shown, and no input aimed at it is sent.

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout, timeout_at};
use vnc::{
    ClientKeyEvent, ClientMouseEvent, PixelFormat, VncClient, VncConnector, VncEncoding, VncError,
    VncEvent, X11Event,
};

use super::budget::{PIXELS_PER_SECOND, PixelBudget};
use super::input::Input;
use super::listener::{self, Holder};
use super::screen::{Frame, Geometry, Rect, Screen};
use super::{Desktop, DesktopError, DesktopTarget, lock, secret};

const LOOPBACK: &str = "127.0.0.1";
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
/// How long one input call may wait for the desktop, queued and written, before it is dropped.
pub const INPUT_DEADLINE: Duration = Duration::from_secs(10);
/// How long one write may wait for the connection before the session restarts.
const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// A session nobody looked at or sent input to for this long closes until it is used again.
pub const IDLE_SESSION: Duration = Duration::from_secs(5 * 60);
const COMMAND_QUEUE: usize = 16;
/// How a VNC server greets a client, as in `RFB 003.008\n`.
const BANNER_PREFIX: &[u8] = b"RFB ";
const BANNER_BYTES: usize = 12;

enum Command {
    /// Asks the guest for what changed, and wakes a session that went idle.
    Refresh,
    Inputs(Inputs),
}

struct Inputs {
    inputs: Vec<Input>,
    /// The screen the inputs' coordinates point into, which must still be the one shown.
    aimed: Option<Geometry>,
    deadline: Instant,
    reply: oneshot::Sender<Result<(), DesktopError>>,
}

#[derive(Clone, Default)]
enum Link {
    #[default]
    Connecting,
    Connected,
    /// Closed after sitting unused, until the next call.
    Idle,
    Failed(String),
}

#[derive(Clone, Default)]
struct Status {
    link: Link,
    epoch: u64,
    /// The screen's size since the guest gave it in this session.
    geometry: Option<Geometry>,
    /// How many rectangles the guest drew in this session.
    updates: u64,
}

impl Status {
    /// The screen once the guest drew on it in the session that is connected now.
    fn shown(&self) -> Option<&Geometry> {
        match (&self.link, self.updates) {
            (Link::Connected, 1..) => self.geometry.as_ref(),
            _ => None,
        }
    }
}

/// What the session task and the callers share: the screen, how the session stands, and how many
/// callers wait for a frame.
#[derive(Default)]
struct Shared {
    screen: Mutex<Option<Screen>>,
    status: watch::Sender<Status>,
    wanted: AtomicUsize,
}

impl Shared {
    /// Starts a session's epoch, with nothing shown yet.
    fn begin(&self) -> u64 {
        let mut epoch = 0;
        self.status.send_modify(|status| {
            status.epoch += 1;
            epoch = status.epoch;
            status.link = Link::Connected;
            status.geometry = None;
            status.updates = 0;
        });
        epoch
    }

    /// Forgets the session's screen, so none of it is served once it ended.
    fn end(&self, link: Link) {
        *lock(&self.screen) = None;
        self.status.send_modify(|status| {
            status.link = link;
            status.geometry = None;
            status.updates = 0;
        });
    }

    fn set_link(&self, link: Link) {
        self.status.send_modify(|status| status.link = link);
    }

    fn apply(
        &self,
        event: VncEvent,
        epoch: u64,
        budget: &mut PixelBudget,
    ) -> Result<(), DesktopError> {
        let now = std::time::Instant::now();
        let mut screen = lock(&self.screen);
        let drew = match event {
            VncEvent::SetResolution(size) => {
                budget.charge(u64::from(size.width) * u64::from(size.height), now)?;
                match screen.as_mut() {
                    Some(screen) => screen.resize(size.width, size.height)?,
                    None => *screen = Some(Screen::new(size.width, size.height, epoch)?),
                }
                false
            }
            VncEvent::RawImage(rect, pixels) => {
                let rect = Rect::from(rect);
                budget.charge(rect.pixels(), now)?;
                drawn(&mut screen)?.paint(&rect, &pixels)?;
                true
            }
            VncEvent::Copy(to, from) => {
                let to = Rect::from(to);
                budget.charge(to.pixels(), now)?;
                drawn(&mut screen)?.copy(&to, &from.into())?;
                true
            }
            VncEvent::JpegImage(..) => {
                return Err(DesktopError::Malformed(
                    "the desktop sent a JPEG rectangle it was never offered".to_owned(),
                ));
            }
            VncEvent::Error(error) => return Err(DesktopError::Protocol(error)),
            _ => return Ok(()),
        };
        let geometry = screen.as_ref().map(Screen::geometry);
        drop(screen);
        self.status.send_modify(|status| {
            status.geometry = geometry;
            status.updates += u64::from(drew);
        });
        Ok(())
    }

    fn unreachable(&self) -> DesktopError {
        DesktopError::Unreachable(match &self.status.borrow().link {
            Link::Failed(error) => error.clone(),
            Link::Idle => "the desktop session is reconnecting after it sat unused".to_owned(),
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

fn drawn(screen: &mut Option<Screen>) -> Result<&mut Screen, DesktopError> {
    screen.as_mut().ok_or_else(|| {
        DesktopError::Malformed("the desktop drew before it gave its size".to_owned())
    })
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

fn protocol(error: VncError) -> DesktopError {
    DesktopError::Protocol(error.to_string())
}

fn unreachable_io(error: io::Error) -> DesktopError {
    DesktopError::Unreachable(error.to_string())
}

/// Refuses a port that no process, or another user's, listens on.
fn check_listener(port: u16) -> Result<(), DesktopError> {
    match listener::holder(port).map_err(unreachable_io)? {
        Holder::ThisUser => Ok(()),
        Holder::Nobody => Err(DesktopError::Unreachable(format!(
            "nothing listens on the desktop's port {port} yet"
        ))),
        Holder::AnotherUser => Err(DesktopError::Squatted(port)),
    }
}

/// Whether a VNC server held by this user's process greets a client on the host's loopback
/// `port`, which is when a desktop is ready.
pub async fn greets(port: u16) -> Result<(), DesktopError> {
    check_listener(port)?;
    let greeting = async {
        let mut stream = TcpStream::connect((LOOPBACK, port)).await?;
        let mut banner = [0; BANNER_BYTES];
        stream.read_exact(&mut banner).await?;
        Ok::<_, io::Error>(banner.starts_with(BANNER_PREFIX))
    };
    match timeout(CONNECT_TIMEOUT, greeting).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(DesktopError::Malformed(
            "the desktop's port answers with something other than VNC".to_owned(),
        )),
        Ok(Err(error)) => Err(unreachable_io(error)),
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

    async fn send(&self, inputs: Vec<Input>, aimed: Option<Geometry>) -> Result<(), DesktopError> {
        if matches!(self.shared.status.borrow().link, Link::Failed(_)) {
            return Err(self.shared.unreachable());
        }
        let deadline = Instant::now() + INPUT_DEADLINE;
        let (reply, answer) = oneshot::channel();
        let command = Command::Inputs(Inputs {
            inputs,
            aimed,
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
}

/// The screen of the session connected now, once the guest drew on it and then sent nothing for
/// a moment.
async fn settled_frame(
    shared: &Shared,
    commands: &mpsc::Sender<Command>,
) -> Result<Frame, DesktopError> {
    let _wanted = Wanted::hold(&shared.wanted);
    let mut status = shared.status.subscribe();
    let _ = commands.try_send(Command::Refresh);
    let epoch = match timeout(
        FIRST_SCREEN_WAIT,
        status.wait_for(|status| status.shown().is_some()),
    )
    .await
    {
        Ok(Ok(shown)) => shown.epoch,
        _ => return Err(shared.unreachable()),
    };
    let settle_until = Instant::now() + LONGEST_SETTLE;
    while Instant::now() < settle_until
        && let Ok(Ok(())) = timeout(QUIET, status.changed()).await
    {}
    let screen = lock(&shared.screen);
    match screen.as_ref().map(Screen::frame) {
        Some(frame)
            if frame.geometry.epoch == epoch && shared.status.borrow().shown().is_some() =>
        {
            Ok(frame)
        }
        _ => Err(shared.unreachable()),
    }
}

/// What a session may cost: the pixels the guest may draw a second, and how long it may sit
/// unused.
#[derive(Clone, Copy)]
struct Limits {
    pixels_per_second: u64,
    idle: Duration,
}

/// How a session that did not fail ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// Every caller is gone.
    Closed,
    /// Nobody used it for [`Limits::idle`].
    Idle,
}

/// Connects to `target` again and again, waiting longer after each session that failed fast, and
/// only once used again after a session that sat idle.
async fn keep(
    target: DesktopTarget,
    shared: Arc<Shared>,
    mut commands: mpsc::Receiver<Command>,
    limits: Limits,
) {
    let mut backoff = FIRST_BACKOFF;
    let mut waking = None;
    loop {
        let started = Instant::now();
        shared.set_link(Link::Connecting);
        match connect(&target, &shared, &mut commands, waking.take(), limits).await {
            Ok(Ended::Closed) => return,
            Ok(Ended::Idle) => {
                shared.end(Link::Idle);
                backoff = FIRST_BACKOFF;
                match commands.recv().await {
                    Some(command) => waking = Some(command),
                    None => return,
                }
            }
            Err(error) => {
                tracing::warn!(computer = %target.computer, port = target.port, %error, "desktop session ended");
                shared.end(Link::Failed(error.to_string()));
                if started.elapsed() >= STABLE_SESSION {
                    backoff = FIRST_BACKOFF;
                }
                if !refuse_inputs(&shared, &mut commands, backoff).await {
                    return;
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// Answers every input sent during `backoff` with the reason the session ended. False once every
/// caller is gone.
async fn refuse_inputs(
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    backoff: Duration,
) -> bool {
    let retry = sleep(backoff);
    tokio::pin!(retry);
    loop {
        tokio::select! {
            () = &mut retry => return true,
            command = commands.recv() => match command {
                Some(Command::Inputs(inputs)) => {
                    let _ = inputs.reply.send(Err(shared.unreachable()));
                }
                Some(Command::Refresh) => {}
                None => return false,
            },
        }
    }
}

async fn connect(
    target: &DesktopTarget,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    waking: Option<Command>,
    limits: Limits,
) -> Result<Ended, DesktopError> {
    check_listener(target.port)?;
    let password = secret::read(&target.password_file).map_err(unreachable_io)?;
    let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect((LOOPBACK, target.port)))
        .await
        .map_err(|_| DesktopError::Unreachable("the connection timed out".to_owned()))?
        .map_err(unreachable_io)?;
    session(stream, password, shared, commands, waking, limits).await
}

/// One VNC session over `stream`, until the guest ends it, it fails, it sits unused, or every
/// caller is gone. `waking` is the call that woke an idle desktop, carried out once connected.
async fn session<S>(
    stream: S,
    password: String,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    waking: Option<Command>,
    limits: Limits,
) -> Result<Ended, DesktopError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    let client = timeout(CONNECT_TIMEOUT, handshake(stream, password))
        .await
        .map_err(|_| DesktopError::Unreachable("the VNC handshake timed out".to_owned()))??;
    let epoch = shared.begin();
    let mut budget = PixelBudget::new(limits.pixels_per_second, std::time::Instant::now());
    let mut refresh = interval(REFRESH_INTERVAL);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut used = Instant::now();
    if let Some(command) = waking {
        obey(&client, shared, command).await?;
    }
    loop {
        let wanted = shared.wanted.load(Ordering::Relaxed) > 0;
        tokio::select! {
            event = client.recv_event() => shared.apply(event.map_err(protocol)?, epoch, &mut budget)?,
            command = commands.recv() => match command {
                Some(command) => {
                    used = Instant::now();
                    obey(&client, shared, command).await?;
                }
                None => return Ok(Ended::Closed),
            },
            _ = refresh.tick(), if wanted => write(&client, X11Event::Refresh).await?,
            () = sleep_until(used + limits.idle), if !wanted => return Ok(Ended::Idle),
        }
    }
}

/// Carries out `command`. Inputs whose caller left, whose deadline passed, or whose screen is no
/// longer the one shown are dropped unsent.
async fn obey(client: &VncClient, shared: &Shared, command: Command) -> Result<(), DesktopError> {
    let job = match command {
        Command::Refresh => return write(client, X11Event::Refresh).await,
        Command::Inputs(job) => job,
    };
    if job.reply.is_closed() || Instant::now() >= job.deadline {
        return Ok(());
    }
    let shown = shared.status.borrow().shown().cloned();
    if job.aimed.is_some() && job.aimed != shown {
        let _ = job.reply.send(Err(DesktopError::ScreenChanged));
        return Ok(());
    }
    match send_inputs(client, job.inputs).await {
        Ok(()) => {
            let _ = job.reply.send(Ok(()));
            Ok(())
        }
        Err(error) => {
            let _ = job
                .reply
                .send(Err(DesktopError::Protocol(error.to_string())));
            Err(error)
        }
    }
}

async fn handshake<S>(stream: S, password: String) -> Result<VncClient, DesktopError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    VncConnector::new(stream)
        .set_auth_method(async move { Ok(password) })
        .add_encoding(VncEncoding::Zrle)
        .add_encoding(VncEncoding::CopyRect)
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::DesktopSizePseudo)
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

/// Hands `event` to the connection, which counts as stalled when it takes none for
/// [`WRITE_DEADLINE`].
async fn write(client: &VncClient, event: X11Event) -> Result<(), DesktopError> {
    timeout(WRITE_DEADLINE, client.input(event))
        .await
        .map_err(|_| DesktopError::Stalled(WRITE_DEADLINE))?
        .map_err(protocol)
}

async fn send_inputs(client: &VncClient, inputs: Vec<Input>) -> Result<(), DesktopError> {
    for input in inputs {
        let event = match input {
            Input::Pointer { x, y, buttons } => X11Event::PointerEvent(ClientMouseEvent {
                position_x: x,
                position_y: y,
                bottons: buttons,
            }),
            Input::Key { keysym, down } => X11Event::KeyEvent(ClientKeyEvent {
                keycode: keysym,
                down,
            }),
        };
        write(client, event).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::mem::discriminant;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use caudra_storage::id::ComputerId;
    use flate2::{Compress, Compression, FlushCompress};
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, WriteHalf, duplex, split};
    use tokio::sync::{mpsc, oneshot};
    use tokio::task::JoinHandle;
    use tokio::time::{Instant, timeout};

    use super::{
        Command, Ended, INPUT_DEADLINE, Inputs, Limits, RfbDesktop, Shared, Wanted, session,
        settled_frame,
    };
    use crate::desktop::budget::{MIN_CHARGE, PIXELS_PER_SECOND};
    use crate::desktop::input::Input;
    use crate::desktop::screen::{BYTES_PER_PIXEL, Geometry, MAX_PIXELS};
    use crate::desktop::{Desktop, DesktopError, DesktopTarget, lock};

    const PASSWORD: &str = "Rfb-Pw.1";
    const WRONG_PASSWORD: &str = "nope";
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
    const SERVER_CUT_TEXT: u8 = 3;
    const UNKNOWN_MESSAGE: u8 = 99;
    const RAW: i32 = 0;
    const COPY_RECT: i32 = 1;
    const TIGHT: i32 = 7;
    const ZRLE: i32 = 16;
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
        idle: WAIT,
    };
    /// Two rectangles' worth of budget, so the third one floods.
    const TINY_BUDGET: Limits = Limits {
        pixels_per_second: MIN_CHARGE,
        idle: WAIT,
    };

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
        let (password, session_shared) = (password.to_owned(), Arc::clone(&shared));
        let ended = tokio::spawn(async move {
            session(
                client,
                password,
                &session_shared,
                &mut receiver,
                None,
                limits,
            )
            .await
        });
        Running {
            shared,
            commands,
            ended,
        }
    }

    /// Plays a VNC server up to the end of its initialisation, then hands the stream to the test.
    async fn serve(mut stream: DuplexStream, (width, height): (u16, u16)) -> Guest {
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
        let (mut reads, writes) = split(stream);
        let (sender, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut buffer = vec![0; PIPE_BYTES];
            while let Ok(read @ 1..) = reads.read(&mut buffer).await {
                let _ = sender.send(buffer[..read].to_vec());
            }
        });
        Guest { writes, received }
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

    fn pixel(shared: &Shared, x: usize, y: usize) -> [u8; 3] {
        let frame = lock(&shared.screen).as_ref().unwrap().frame();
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

    /// Sends `inputs` aimed at `aimed`, due by `deadline`, and returns the answer to wait for.
    async fn send(
        running: &Running,
        inputs: Vec<Input>,
        aimed: Option<Geometry>,
        deadline: Instant,
    ) -> oneshot::Receiver<Result<(), DesktopError>> {
        let (reply, answer) = oneshot::channel();
        let command = Command::Inputs(Inputs {
            inputs,
            aimed,
            deadline,
            reply,
        });
        running.commands.send(command).await.unwrap();
        answer
    }

    /// Reads what the guest received until it holds `needle`.
    async fn received_until(guest: &mut Guest, needle: &[u8]) -> Vec<u8> {
        let mut received = Vec::new();
        while !contains(&received, needle) {
            received.extend(timeout(WAIT, guest.received.recv()).await.unwrap().unwrap());
        }
        received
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

        let shared = &running.shared;
        assert_eq!(
            [
                pixel(shared, 0, 1),
                pixel(shared, 3, 0),
                pixel(shared, 2, 1),
                pixel(shared, 3, 1)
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
        assert_eq!(
            pixel(
                &running.shared,
                usize::from(width - 1),
                usize::from(height - 1)
            ),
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
        let aimed = Some(shown(&running.shared));
        let answer = send(&running, inputs, aimed, Instant::now() + WAIT).await;
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
        let received = received_until(&mut guest, &pointer).await;

        assert!(contains(&received, &key_event(KEYSYM_A)));
    }

    #[tokio::test]
    async fn inputs_aimed_at_a_screen_no_longer_shown_are_refused() {
        let (_guest, running) = drawn().await;
        let resized = Geometry {
            generation: shown(&running.shared).generation + 1,
            ..shown(&running.shared)
        };

        let answer = send(
            &running,
            vec![key(KEYSYM_A)],
            Some(resized),
            Instant::now() + WAIT,
        )
        .await;

        assert!(matches!(
            timeout(WAIT, answer).await.unwrap().unwrap(),
            Err(DesktopError::ScreenChanged)
        ));
    }

    #[tokio::test]
    async fn inputs_past_their_deadline_are_dropped_unsent() {
        let (mut guest, running) = drawn().await;

        let expired = send(&running, vec![key(KEYSYM_A)], None, Instant::now()).await;
        let answer = send(&running, vec![key(KEYSYM_B)], None, Instant::now() + WAIT).await;
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
        let received = received_until(&mut guest, &key_event(KEYSYM_B)).await;

        assert!(timeout(WAIT, expired).await.unwrap().is_err());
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
    async fn a_frame_waits_for_the_guest_to_draw() {
        let (mut guest, running) = connected(PASSWORD, (WIDTH, HEIGHT), LIMITS).await;
        let shared = Arc::clone(&running.shared);
        let commands = running.commands.clone();
        let frame = tokio::spawn(async move { settled_frame(&shared, &commands).await });

        guest
            .writes
            .write_all(&update(&[raw(0, 0, WIDTH, HEIGHT, RED)]))
            .await
            .unwrap();
        let frame = timeout(WAIT, frame).await.unwrap().unwrap().unwrap();

        assert_eq!(frame.pixels[..3], RED);
        assert_eq!(frame.geometry.epoch, running.shared.status.borrow().epoch);
    }

    #[tokio::test]
    async fn an_ended_session_shows_nothing_of_its_screen() {
        let (_guest, running) = drawn().await;

        running
            .shared
            .end(super::Link::Failed(WRONG_PASSWORD.to_owned()));

        assert!(running.shared.status.borrow().shown().is_none());
        assert!(lock(&running.shared.screen).is_none());
    }

    #[tokio::test]
    async fn each_session_starts_a_new_epoch() {
        let shared = Shared::default();

        let first = shared.begin();
        shared.end(super::Link::Idle);

        assert_eq!(shared.begin(), first + 1);
    }

    #[tokio::test]
    async fn a_wrong_password_ends_the_session() {
        let (_guest, running) = connected(WRONG_PASSWORD, (WIDTH, HEIGHT), LIMITS).await;

        assert!(matches!(
            ended(running).await,
            Err(DesktopError::Protocol(_))
        ));
    }

    fn protocol() -> DesktopError {
        DesktopError::Protocol(String::new())
    }

    #[test_case(WIDER_THAN_THE_BOUND, Vec::new(), protocol() ; "a_screen_wider_than_the_bound")]
    #[test_case(WIDTH, update(&[raw(3, 0, 2, 1, RED)]), protocol() ; "a_rectangle_outside_the_screen")]
    #[test_case(WIDTH, update(&[raw(0, 0, 0, 1, RED)]), protocol() ; "a_rectangle_without_width")]
    #[test_case(WIDTH, update(&[copy_rect(0, 0, 1, 0, (1, 0))]), protocol() ; "a_copy_without_height")]
    #[test_case(WIDTH, update(&[copy_rect(0, 0, 2, 2, (3, 0))]), protocol() ; "a_copy_from_outside_the_screen")]
    #[test_case(WIDTH, update(&[[rect(0, 0, 1, 1, ZRLE), PAST_ZRLE_BOUND.to_be_bytes().to_vec()].concat()]), protocol() ; "zrle_past_the_compressed_bound")]
    #[test_case(WIDTH, update(&[rect(0, 0, 1, 1, TIGHT)]), protocol() ; "an_encoding_never_offered")]
    #[test_case(WIDTH, [&[SERVER_CUT_TEXT, 0, 0, 0][..], &PAST_TEXT_BOUND.to_be_bytes()].concat(), protocol() ; "cut_text_past_the_bound")]
    #[test_case(WIDTH, vec![UNKNOWN_MESSAGE], protocol() ; "an_unknown_message")]
    #[tokio::test]
    async fn a_malformed_guest_ends_the_session_with_an_error(
        width: u16,
        sent: Vec<u8>,
        expected: DesktopError,
    ) {
        let (mut guest, running) = connected(PASSWORD, (width, HEIGHT), LIMITS).await;

        let _ = guest.writes.write_all(&sent).await;
        let error = ended(running).await.unwrap_err();

        assert_eq!(discriminant(&error), discriminant(&expected), "{error}");
        drop(guest);
    }

    #[tokio::test]
    async fn a_guest_drawing_past_the_budget_ends_the_session() {
        let (mut guest, running) = connected(PASSWORD, (WIDTH, HEIGHT), TINY_BUDGET).await;
        let pixels: Vec<Vec<u8>> = (0..WIDTH).map(|x| raw(x, 0, 1, 1, RED)).collect();

        guest.writes.write_all(&update(&pixels)).await.unwrap();

        assert!(matches!(
            ended(running).await,
            Err(DesktopError::Flooded(MIN_CHARGE))
        ));
    }

    #[tokio::test]
    async fn input_to_a_desktop_not_connected_yet_fails_at_once() {
        let desktop = RfbDesktop::spawn(DesktopTarget {
            computer: ComputerId::generate(),
            port: 1,
            guest_port: 5901,
            password_file: PathBuf::from("/nonexistent/password"),
            home: None,
        });

        let sent = timeout(INPUT_DEADLINE / 2, desktop.send(Vec::new(), None)).await;

        assert!(matches!(sent, Ok(Err(DesktopError::Unreachable(_)))));
    }
}
