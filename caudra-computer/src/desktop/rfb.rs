//! A desktop reached over VNC (RFB) on the host's loopback. One task per desktop keeps the
//! connection, applies every update the guest sends to the in-memory screen, and reconnects with
//! backoff when the guest drops it or sends something malformed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};
use vnc::{
    ClientKeyEvent, ClientMouseEvent, PixelFormat, VncClient, VncConnector, VncEncoding, VncError,
    VncEvent, X11Event,
};

use super::input::Input;
use super::screen::{Frame, Geometry, Rect, Screen};
use super::{Desktop, DesktopError, DesktopTarget, lock, secret};

const LOOPBACK: &str = "127.0.0.1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const FIRST_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
/// A session that lasted this long starts the next reconnect from the first backoff again.
const STABLE_SESSION: Duration = Duration::from_secs(5);
/// How often the guest is asked for whatever changed on its screen.
const REFRESH_INTERVAL: Duration = Duration::from_millis(100);
/// How long a screenshot waits for a desktop that was never seen yet.
const FIRST_SCREEN_WAIT: Duration = Duration::from_secs(10);
/// A screenshot is taken once the guest sent nothing for this long, or after the longest wait.
const QUIET: Duration = Duration::from_millis(120);
const LONGEST_SETTLE: Duration = Duration::from_millis(1500);
/// The most updates a guest may send in a second before its session ends.
pub const MAX_UPDATES_PER_SECOND: u32 = 20_000;
const RATE_WINDOW: Duration = Duration::from_secs(1);
const COMMAND_QUEUE: usize = 16;

enum Command {
    Refresh,
    Inputs(Vec<Input>, oneshot::Sender<Result<(), DesktopError>>),
}

#[derive(Default)]
enum Link {
    #[default]
    Connecting,
    Connected,
    Failed(String),
}

/// What the session task and the callers share: the screen, a counter the task bumps for every
/// update it applied, and how the connection stands.
#[derive(Default)]
struct Shared {
    screen: Mutex<Option<Screen>>,
    updates: watch::Sender<u64>,
    link: Mutex<Link>,
}

impl Shared {
    fn apply(&self, event: VncEvent) -> Result<(), DesktopError> {
        let mut screen = lock(&self.screen);
        match event {
            VncEvent::SetResolution(size) => match screen.as_mut() {
                Some(screen) => screen.resize(size.width, size.height)?,
                None => *screen = Some(Screen::new(size.width, size.height)?),
            },
            VncEvent::RawImage(rect, pixels) => drawn(&mut screen)?.paint(&rect.into(), &pixels)?,
            VncEvent::Copy(to, from) => drawn(&mut screen)?.copy(&to.into(), &from.into())?,
            VncEvent::JpegImage(..) => {
                return Err(DesktopError::Malformed(
                    "the desktop sent a JPEG rectangle it was never offered".to_owned(),
                ));
            }
            VncEvent::Error(error) => return Err(DesktopError::Protocol(error)),
            _ => return Ok(()),
        }
        drop(screen);
        self.updates.send_modify(|count| *count += 1);
        Ok(())
    }

    fn set_link(&self, link: Link) {
        *lock(&self.link) = link;
    }

    fn unreachable(&self) -> DesktopError {
        DesktopError::Unreachable(match &*lock(&self.link) {
            Link::Failed(error) => error.clone(),
            _ => "the desktop is still starting".to_owned(),
        })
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
        let task = tokio::spawn(keep(target, Arc::clone(&shared), receiver));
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
        lock(&self.shared.screen).as_ref().map(Screen::geometry)
    }

    async fn send(&self, inputs: Vec<Input>) -> Result<(), DesktopError> {
        if !matches!(*lock(&self.shared.link), Link::Connected) {
            return Err(self.shared.unreachable());
        }
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Inputs(inputs, reply))
            .await
            .map_err(|_| self.shared.unreachable())?;
        answer.await.map_err(|_| self.shared.unreachable())?
    }
}

async fn settled_frame(
    shared: &Shared,
    commands: &mpsc::Sender<Command>,
) -> Result<Frame, DesktopError> {
    let mut updates = shared.updates.subscribe();
    let shown = timeout(FIRST_SCREEN_WAIT, async {
        while lock(&shared.screen).is_none() {
            if updates.changed().await.is_err() {
                break;
            }
        }
    })
    .await;
    if shown.is_err() || lock(&shared.screen).is_none() {
        return Err(shared.unreachable());
    }
    let _ = commands.try_send(Command::Refresh);
    let settle_until = Instant::now() + LONGEST_SETTLE;
    updates.mark_unchanged();
    while Instant::now() < settle_until
        && let Ok(Ok(())) = timeout(QUIET, updates.changed()).await
    {
        updates.mark_unchanged();
    }
    lock(&shared.screen)
        .as_ref()
        .map(Screen::frame)
        .ok_or_else(|| shared.unreachable())
}

/// Connects to `target` again and again, waiting longer after each session that failed fast.
async fn keep(target: DesktopTarget, shared: Arc<Shared>, mut commands: mpsc::Receiver<Command>) {
    let mut backoff = FIRST_BACKOFF;
    loop {
        let started = Instant::now();
        let ended = connect(&target, &shared, &mut commands, MAX_UPDATES_PER_SECOND).await;
        let Err(error) = ended else { return };
        tracing::warn!(computer = %target.computer, port = target.port, %error, "desktop session ended");
        shared.set_link(Link::Failed(error.to_string()));
        if started.elapsed() >= STABLE_SESSION {
            backoff = FIRST_BACKOFF;
        }
        let retry = sleep(backoff);
        tokio::pin!(retry);
        loop {
            tokio::select! {
                () = &mut retry => break,
                command = commands.recv() => match command {
                    Some(Command::Inputs(_, reply)) => {
                        let _ = reply.send(Err(shared.unreachable()));
                    }
                    Some(Command::Refresh) => {}
                    None => return,
                },
            }
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

async fn connect(
    target: &DesktopTarget,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    max_updates: u32,
) -> Result<(), DesktopError> {
    shared.set_link(Link::Connecting);
    let unreachable = |error: std::io::Error| DesktopError::Unreachable(error.to_string());
    let password = secret::read(&target.password_file).map_err(unreachable)?;
    let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect((LOOPBACK, target.port)))
        .await
        .map_err(|_| DesktopError::Unreachable("the connection timed out".to_owned()))?
        .map_err(unreachable)?;
    session(stream, password, shared, commands, max_updates).await
}

/// One VNC session over `stream`, until the guest ends it, it fails, or every caller is gone.
async fn session<S>(
    stream: S,
    password: String,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    max_updates: u32,
) -> Result<(), DesktopError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    let client = timeout(CONNECT_TIMEOUT, handshake(stream, password))
        .await
        .map_err(|_| DesktopError::Unreachable("the VNC handshake timed out".to_owned()))??;
    shared.set_link(Link::Connected);
    let mut refresh = interval(REFRESH_INTERVAL);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut window = Instant::now();
    let mut in_window = 0u32;
    loop {
        let step = tokio::select! {
            event = client.recv_event() => Step::Event(event.map_err(protocol)?),
            command = commands.recv() => match command {
                Some(command) => Step::Command(command),
                None => return Ok(()),
            },
            _ = refresh.tick() => Step::Command(Command::Refresh),
        };
        match step {
            Step::Event(event) => {
                if window.elapsed() >= RATE_WINDOW {
                    window = Instant::now();
                    in_window = 0;
                }
                in_window += 1;
                if in_window > max_updates {
                    return Err(DesktopError::Flooded(max_updates));
                }
                shared.apply(event)?;
            }
            Step::Command(Command::Refresh) => {
                client.input(X11Event::Refresh).await.map_err(protocol)?
            }
            Step::Command(Command::Inputs(inputs, reply)) => {
                let sent = send_inputs(&client, inputs).await;
                let failed = sent.as_ref().err().map(ToString::to_string);
                let _ = reply.send(sent);
                if let Some(error) = failed {
                    return Err(DesktopError::Protocol(error));
                }
            }
        }
    }
}

enum Step {
    Event(VncEvent),
    Command(Command),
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
        client.input(event).await.map_err(protocol)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use caudra_storage::id::ComputerId;
    use flate2::{Compress, Compression, FlushCompress};
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, WriteHalf, duplex, split};
    use tokio::sync::{mpsc, oneshot};
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    use super::{Command, RfbDesktop, Shared, session};
    use crate::desktop::input::Input;
    use crate::desktop::screen::BYTES_PER_PIXEL;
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
    const KEY_EVENT: u8 = 4;
    const POINTER_EVENT: u8 = 5;
    const WIDTH: u16 = 4;
    const HEIGHT: u16 = 2;
    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const PIPE_BYTES: usize = 1 << 16;
    const WAIT: Duration = Duration::from_secs(10);
    const PAST_ZRLE_BOUND: u32 = 64 * 1024 * 1024 + 1;
    const PAST_TEXT_BOUND: u32 = 2 * 1024 * 1024;
    const WIDER_THAN_THE_BOUND: u16 = 8193;
    const FLOOD_LIMIT: u32 = 3;
    const KEYSYM_A: u32 = 0x61;

    struct Guest {
        writes: WriteHalf<DuplexStream>,
        received: mpsc::UnboundedReceiver<Vec<u8>>,
    }

    struct Running {
        shared: Arc<Shared>,
        commands: mpsc::Sender<Command>,
        ended: JoinHandle<Result<(), DesktopError>>,
    }

    fn start(client: DuplexStream, password: &str, max_updates: u32) -> Running {
        let shared = Arc::new(Shared::default());
        let (commands, mut receiver) = mpsc::channel(super::COMMAND_QUEUE);
        let (password, session_shared) = (password.to_owned(), Arc::clone(&shared));
        let ended = tokio::spawn(async move {
            session(
                client,
                password,
                &session_shared,
                &mut receiver,
                max_updates,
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
    async fn serve(mut stream: DuplexStream, width: u16) -> Guest {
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
            stream.write_u16(HEIGHT).await.unwrap();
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

    async fn connected(password: &str, width: u16, max_updates: u32) -> (Guest, Running) {
        let (client, server) = duplex(PIPE_BYTES);
        let running = start(client, password, max_updates);
        (serve(server, width).await, running)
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

    fn zrle_solid(x: u16, y: u16, width: u16, height: u16, color: [u8; 3]) -> Vec<u8> {
        let tile = [&[ZRLE_SOLID_TILE][..], &color].concat();
        let mut compressed = Vec::with_capacity(PIPE_BYTES);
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

    async fn ended(running: Running) -> Result<(), DesktopError> {
        timeout(WAIT, running.ended).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn zrle_raw_and_copy_rect_updates_land_on_the_screen() {
        let (mut guest, running) = connected(PASSWORD, WIDTH, super::MAX_UPDATES_PER_SECOND).await;
        let mut updates = running.shared.updates.subscribe();

        let message = update(&[
            zrle_solid(0, 0, 2, 2, RED),
            raw(2, 0, 2, 2, GREEN),
            copy_rect(2, 1, 1, 1, (0, 0)),
        ]);
        guest.writes.write_all(&message).await.unwrap();
        timeout(WAIT, updates.wait_for(|count| *count >= 4))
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
    async fn inputs_reach_the_guest_as_rfb_events() {
        let (mut guest, running) = connected(PASSWORD, WIDTH, super::MAX_UPDATES_PER_SECOND).await;
        let key = [&[KEY_EVENT, 1, 0, 0][..], &KEYSYM_A.to_be_bytes()].concat();
        let pointer = [POINTER_EVENT, 1, 0, 3, 0, 1];

        let (reply, answer) = oneshot::channel();
        let inputs = vec![
            Input::Key {
                keysym: KEYSYM_A,
                down: true,
            },
            Input::Pointer {
                x: 3,
                y: 1,
                buttons: 1,
            },
        ];
        running
            .commands
            .send(Command::Inputs(inputs, reply))
            .await
            .unwrap();
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
        let mut received = Vec::new();
        while !contains(&received, &key) || !contains(&received, &pointer) {
            received.extend(timeout(WAIT, guest.received.recv()).await.unwrap().unwrap());
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    #[tokio::test]
    async fn a_wrong_password_ends_the_session() {
        let (_guest, running) =
            connected(WRONG_PASSWORD, WIDTH, super::MAX_UPDATES_PER_SECOND).await;

        assert!(matches!(
            ended(running).await,
            Err(DesktopError::Protocol(_))
        ));
    }

    #[test_case(WIDER_THAN_THE_BOUND, Vec::new() ; "a_screen_wider_than_the_bound")]
    #[test_case(WIDTH, update(&[raw(3, 0, 2, 1, RED)]) ; "a_rectangle_outside_the_screen")]
    #[test_case(WIDTH, update(&[copy_rect(0, 0, 2, 2, (3, 0))]) ; "a_copy_from_outside_the_screen")]
    #[test_case(WIDTH, update(&[[rect(0, 0, 1, 1, ZRLE), PAST_ZRLE_BOUND.to_be_bytes().to_vec()].concat()]) ; "zrle_past_the_compressed_bound")]
    #[test_case(WIDTH, update(&[rect(0, 0, 1, 1, TIGHT)]) ; "an_encoding_never_offered")]
    #[test_case(WIDTH, [&[SERVER_CUT_TEXT, 0, 0, 0][..], &PAST_TEXT_BOUND.to_be_bytes()].concat() ; "cut_text_past_the_bound")]
    #[test_case(WIDTH, vec![UNKNOWN_MESSAGE] ; "an_unknown_message")]
    #[tokio::test]
    async fn a_malformed_guest_ends_the_session_with_an_error(width: u16, sent: Vec<u8>) {
        let (mut guest, running) = connected(PASSWORD, width, super::MAX_UPDATES_PER_SECOND).await;

        let _ = guest.writes.write_all(&sent).await;

        assert!(ended(running).await.is_err());
        drop(guest);
    }

    #[tokio::test]
    async fn a_guest_flooding_updates_ends_the_session() {
        let (mut guest, running) = connected(PASSWORD, WIDTH, FLOOD_LIMIT).await;
        let pixels: Vec<Vec<u8>> = (0..WIDTH).map(|x| raw(x, 0, 1, 1, RED)).collect();

        guest.writes.write_all(&update(&pixels)).await.unwrap();

        assert!(matches!(
            ended(running).await,
            Err(DesktopError::Flooded(FLOOD_LIMIT))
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

        let sent = desktop.send(Vec::new()).await;

        assert!(matches!(sent, Err(DesktopError::Unreachable(_))));
    }
}
