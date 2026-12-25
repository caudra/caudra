//! A computer's desktop viewer: a socket that streams the screen as the JPEG bands that changed,
//! on the browser viewer's quality ladder, from the one stream every viewer of the computer
//! shares, and once the screen settles, the bands sent lossily again as a still: a PNG, or a
//! sharper JPEG where the picture or the link asks for one. It takes the user's pointer, keys and
//! screen size while they hold the desktop. The user's first press takes a desktop no one holds,
//! and the agent's input is refused from then until they hand it back.

use std::collections::VecDeque;
use std::future::pending;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::{Path, Query, Request, State};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::computer::wire::MAX_CLIPBOARD_BYTES;
use caudra_browser::codrive::CoDrive;
use caudra_browser::ladder::{Interval, Ladder, SETTLE, STATS_INTERVAL, STILL_QUALITY};
use caudra_browser::wire::{
    ClientMessage, Codec, FRAME_FORMAT_VERSION, KeyEvent, MouseEvent, Picture, TouchEvent,
    encode_frame,
};
use caudra_computer::desktop::control::{Control, Owner, Writer, epoch_millis};
use caudra_computer::desktop::input::{self, Input};
use caudra_computer::desktop::screen::{Cursor, Geometry, Rect};
use caudra_computer::desktop::stream::Encoding;
use caudra_computer::desktop::{DesktopError, DesktopTarget, Desktops, keys, stream};
use caudra_config::LinkService;
use caudra_storage::id::ComputerId;
use futures_util::future::{BoxFuture, OptionFuture};
use futures_util::{FutureExt, Sink, StreamExt};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::{
    CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode,
};
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use super::codrive::RunView;
use super::streams::{Stream, Tick, codec};
use super::{ComputerRefusal, ComputerService, TargetQuery, desktop, service};
use crate::acp_socket::{Handshake, TOO_MANY_SOCKETS, accept_held, send};
use crate::auth::Principal;
use crate::link::{ChannelPolicy, PolicyAdmission};
use crate::node::NodeState;

pub(crate) const DESKTOP_CONNECT_PATH: &str = "/computers/{name}/desktop/connect";
pub(crate) const DESKTOP_PROTOCOL: &str = "caudra.desktop";
const HANDSHAKE: Handshake = Handshake {
    protocol: DESKTOP_PROTOCOL,
    no_protocol: "Ask for the caudra.desktop subprotocol",
    ticket_refused: "Request a fresh ticket for this computer's desktop",
};
/// Raised whenever a message of the desktop viewer changes shape.
const STREAM_PROTOCOL_VERSION: u32 = 6;
/// How often the viewer looks for bands to send while the ladder has room for a frame.
const POLL: Duration = Duration::from_millis(60);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest message a viewer sends: past a clipboard write of [`MAX_CLIPBOARD_BYTES`] whose
/// every byte JSON escapes as six.
const MAX_INPUT_BYTES: usize = 8 * MAX_CLIPBOARD_BYTES;
/// The user's inputs waiting for the desktop, and the steps they wait in, past which the socket
/// reads nothing more until the desktop took some.
const MAX_QUEUED_INPUTS: usize = 1024;
const MAX_QUEUED_STEPS: usize = 64;
/// The bytes a viewer's socket holds unsent before it counts as stalled.
const MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;
/// The wheel's pixels a browser reports for one notch.
const WHEEL_NOTCH: f64 = 100.0;
const FULL_SCALE: f64 = 1.0;
/// The level auto lowers to on a link slow enough that a still goes as a JPEG.
const SLOW_LEVEL: usize = 2;
const DATA_SAVER_STILL_QUALITY: u8 = 70;
/// How soon a still of the same bands may go again, as after the budget refused the last one.
const REPEAT_STILL_GAP: Duration = Duration::from_secs(2);
/// The largest PNG a still goes as, past which it goes as a JPEG.
const MAX_PNG_BYTES: usize = MAX_QUEUED_BYTES / 2;
const TYPE_FIELD: &str = "type";
const ID_FIELD: &str = "id";
/// What the type of every clipboard call starts with.
const CLIPBOARD_CALL: &str = "clipboard";
const NOT_ON_A_DESKTOP: &str = "is not something a desktop viewer does";
pub(super) const TOO_MANY_VIEWERS: &str =
    "This desktop streams to as many viewers as it can. Close another viewer of it first.";
const CLIPBOARD_BUSY: &str = "The desktop's clipboard is still busy with your last request.";

/// What a desktop viewer sends: a clipboard call, which runs beside the viewer's other messages,
/// and those messages.
#[derive(Deserialize)]
#[serde(untagged)]
enum Incoming {
    Clipboard(ClipboardRequest),
    Viewer(ViewerMessage),
}

/// The browser viewer's input, and what only a desktop takes.
#[derive(Deserialize)]
#[serde(untagged)]
enum ViewerMessage {
    Desktop(DesktopMessage),
    Browser(ClientMessage),
}

/// The desktop's clipboard, which the user reads or sets while they hold the desktop at
/// `generation`, the one the viewer was shown. The answer names `id`.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum ClipboardRequest {
    ClipboardRead {
        id: u64,
        generation: u64,
    },
    ClipboardWrite {
        id: u64,
        generation: u64,
        text: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum DesktopMessage {
    /// Gives the desktop back, unless the user no longer holds it at `generation`, the one the
    /// viewer was shown.
    HandBack {
        generation: u64,
        #[serde(default)]
        note: Option<String>,
    },
    /// Lets the session waiting on `hold` go on without the desktop, which the user keeps.
    StopWaiting { hold: u64 },
    /// Asks for the whole screen again, as after a frame that did not decode.
    Refresh,
    /// Pins the picture's quality, or leaves it to the link, and sends the whole screen again.
    Picture { mode: Picture },
    /// The image codecs the viewer decodes. A viewer that never says gets JPEG only.
    Decodes { codecs: Vec<Codec> },
    /// Gives the desktop a `width` by `height` screen, unless the user no longer holds it at
    /// `generation`, the one the viewer was shown.
    Resolution {
        width: u16,
        height: u16,
        generation: u64,
    },
}

/// What the server tells a desktop viewer, besides frames.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Outgoing<'a> {
    #[serde(rename_all = "camelCase")]
    Hello {
        protocol: u32,
        frame_format: u32,
    },
    Control {
        owner: Owner,
        generation: u64,
        hold: Option<HoldView<'a>>,
    },
    AgentCursor {
        x: u16,
        y: u16,
        action: &'static str,
    },
    /// The pointer the guest draws, a PNG in base64 with its hotspot at (`x`, `y`), which the
    /// screen's frames leave out. No PNG when the guest draws none.
    Cursor {
        png: Option<String>,
        x: u16,
        y: u16,
    },
    Pong {
        t: f64,
    },
    /// What the last stats interval of the viewer's stream did.
    Stats(Interval),
    /// The run that drives the desktop and its newest step, as the viewer's run bar shows them.
    Run(RunView),
    /// How clipboard call `id` ended: the text read, empty after a write, or why it failed.
    ClipboardResult {
        id: u64,
        text: String,
        truncated: bool,
        error: Option<String>,
    },
    Error {
        message: String,
    },
}

/// The hold as the browser viewer shows a held tab's, with the id a stop names.
#[derive(Serialize)]
struct HoldView<'a> {
    id: u64,
    session: &'a str,
    title: Option<&'a str>,
    reason: Option<&'a str>,
    since: u64,
}

#[derive(Serialize)]
struct FrameHeader {
    seq: u64,
    ts: u64,
    width: u16,
    height: u16,
    level: usize,
    still: bool,
    rect: [u16; 4],
    codec: Codec,
}

/// Admits a socket to computer `name`'s desktop while it runs, for which the hub hands the page
/// a ticket of its own.
pub(super) async fn ticket(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?
        .computers()
        .await?
        .desktop(&name, None)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn connect(
    State(state): State<Arc<NodeState>>,
    Path(name): Path<String>,
    Query(target): Query<TargetQuery>,
    Extension(holder): Extension<Principal>,
    mut request: Request,
) -> Response {
    let accepted = match accept_held(&mut request, &HANDSHAKE, &state.auth, &holder) {
        Ok(accepted) => accepted,
        Err(refusal) => return *refusal,
    };
    let service = match service(&state) {
        Ok(service) => Arc::clone(service),
        Err(refusal) => return refusal.into_response(),
    };
    let target = match desktop_of(&service, &name, target).await {
        Ok(target) => target,
        Err(refusal) => return refusal.into_response(),
    };
    let computer = target.computer;
    let Some(slot) = state.sockets.slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_SOCKETS).into_response();
    };
    let policy = match &state.policy {
        Some(policy) => {
            let Some(admitted) = request.extensions().get::<PolicyAdmission>().cloned() else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            Some(policy.channel(LinkService::Terminal, None, admitted))
        }
        None => None,
    };
    let Some(stream) = service.streams().join(&service, &name, target) else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_VIEWERS).into_response();
    };
    let closed = accepted.closed;
    tokio::spawn(async move {
        if let Ok(socket) = accepted.upgrading.opened().await {
            let socket =
                WebSocketStream::from_raw_socket(socket, Role::Server, Some(config())).await;
            tokio::select! {
                () = closed.cancelled() => (),
                () = state.stop.cancelled() => (),
                () = view(socket, &service, &stream, computer, policy) => (),
            }
        }
        drop(slot);
    });
    accepted.response
}

async fn desktop_of(
    service: &ComputerService,
    name: &str,
    target: TargetQuery,
) -> Result<DesktopTarget, ComputerRefusal> {
    Ok(service
        .computers()
        .await?
        .desktop_at(name, target.id.as_ref(), target.boot)
        .await?)
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_INPUT_BYTES))
        .max_frame_size(Some(MAX_INPUT_BYTES))
        .max_write_buffer_size(MAX_QUEUED_BYTES)
}

/// One viewer's place in the stream: the frames on their way, each with the screen it shows, the
/// bands it was sent, and the keys and wheel the user holds.
#[derive(Default)]
struct Viewer {
    ladder: Ladder<Geometry>,
    /// The tick each band was last sent at, of `screen`.
    sent: Vec<u64>,
    /// The bands of `screen` sent lossily since their last still.
    lossy: Vec<bool>,
    screen: Option<Geometry>,
    /// The screen of the newest frame the viewer painted, as its ack told, which the user's
    /// pointer counts in. The viewer acks a frame as it paints it, so its input that comes after
    /// an ack aims at that frame's screen.
    painted: Option<Geometry>,
    /// How many ticks of the stream had changed the screen when the viewer last looked.
    damage_seen: Option<u64>,
    changed: Option<Instant>,
    /// When the last still went, and the bands it was of.
    last_still: Option<(Instant, Vec<bool>)>,
    /// Whether the viewer decodes PNG.
    png: bool,
    pressed: Pressed,
    /// The guest's pointer as the viewer was last told it.
    cursor: Option<Arc<Cursor>>,
}

/// What the user holds on the desktop: keys down, and the wheel turned short of a notch.
#[derive(Default)]
struct Pressed {
    keys: Vec<u32>,
    wheel: (f64, f64),
}

/// What a viewer's message asks for: an answer at once, or a step to wait its turn in the lane.
enum Taken {
    Answer(Outgoing<'static>),
    Queue(Step),
}

/// What the lane carries out, in the order the viewer asked.
enum Step {
    Send(Batch),
    TakeControl,
    /// Gives the desktop back once the user's clipboard writes into the guest ended.
    HandBack {
        generation: u64,
        note: Option<String>,
    },
    /// Answers a ping once everything asked before it was carried out.
    Pong(f64),
}

/// The user's inputs, which `claims` a desktop no one holds with, `aimed` at the screen their
/// coordinates count in, when they count in one.
struct Batch {
    inputs: Vec<Input>,
    claims: bool,
    aimed: Option<Geometry>,
}

/// The user's input on its way to the desktop, one step at a time in the order it came, so the
/// socket goes on reading clipboard calls, hand-backs and acks while the desktop takes a batch.
/// Inputs that come while a batch goes join the next one.
#[derive(Default)]
struct Lane<'a> {
    queued: VecDeque<Step>,
    /// The inputs `queued` holds.
    inputs: usize,
    going: Option<BoxFuture<'a, Option<Outgoing<'static>>>>,
}

impl<'a> Lane<'a> {
    /// Whether the socket may read another message.
    fn has_room(&self) -> bool {
        self.inputs < MAX_QUEUED_INPUTS && self.queued.len() < MAX_QUEUED_STEPS
    }

    fn queue(&mut self, step: Step) {
        if let Step::Send(batch) = &step {
            self.inputs += batch.inputs.len();
        }
        match (self.queued.back_mut(), step) {
            (Some(Step::Send(last)), Step::Send(batch))
                if last.claims == batch.claims && last.aimed == batch.aimed =>
            {
                last.inputs.extend(batch.inputs);
            }
            (_, step) => self.queued.push_back(step),
        }
    }

    /// Starts the next step once the one going ended.
    fn go(&mut self, service: &'a ComputerService, stream: &'a Stream, computer: ComputerId) {
        if self.going.is_some() {
            return;
        }
        let Some(step) = self.queued.pop_front() else {
            return;
        };
        if let Step::Send(batch) = &step {
            self.inputs -= batch.inputs.len();
        }
        self.going = Some(Box::pin(step.run(service, stream, computer)));
    }
}

impl Step {
    /// Carries the step out, with what to tell the viewer.
    async fn run(
        self,
        service: &ComputerService,
        stream: &Stream,
        computer: ComputerId,
    ) -> Option<Outgoing<'static>> {
        let desktops = service.desktops();
        let controls = desktops.controls();
        match self {
            Self::Send(Batch {
                inputs,
                claims,
                aimed,
            }) => sent(desktops, stream, computer, inputs, claims, aimed).await,
            Self::TakeControl => {
                controls.take_over(computer);
                sent(desktops, stream, computer, Vec::new(), false, None).await
            }
            Self::HandBack { generation, note } => {
                if controls.generation(computer) == generation {
                    controls.settle(computer, Writer::User).await;
                }
                controls.hand_back(computer, generation, note);
                None
            }
            Self::Pong(t) => Some(Outgoing::Pong { t }),
        }
    }
}

/// How a viewer's input counts the screen it lands on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Aim {
    /// A press, a move or the wheel, placed on the screen the viewer painted, and dropped once
    /// the desktop no longer shows it, as after a resize.
    Painted,
    /// A button let go, placed on the screen shown now whatever the viewer painted, so nothing
    /// stays pressed.
    Released,
    /// Keys and text, which land wherever the guest's focus is.
    Anywhere,
}

fn aim_of(message: &ClientMessage) -> Aim {
    match message {
        ClientMessage::Mouse {
            event: MouseEvent::Released,
            ..
        } => Aim::Released,
        ClientMessage::Mouse { .. } | ClientMessage::Wheel { .. } => Aim::Painted,
        _ => Aim::Anywhere,
    }
}

/// What to answer `text`, which reads as no message a desktop viewer sends: the result of the
/// clipboard call it names, so the viewer stops waiting for it, else the error.
fn malformed(text: &str, error: &serde_json::Error) -> Outgoing<'static> {
    let message = error.to_string();
    let call = serde_json::from_str::<Value>(text)
        .ok()
        .filter(|value| {
            value[TYPE_FIELD]
                .as_str()
                .is_some_and(|kind| kind.starts_with(CLIPBOARD_CALL))
        })
        .and_then(|value| value[ID_FIELD].as_u64());
    match call {
        Some(id) => clipboard_refused(id, message),
        None => Outgoing::Error { message },
    }
}

/// Serves the viewer until it leaves, the computer stops, or the link's policy revokes it.
pub(super) async fn view<S: AsyncRead + AsyncWrite + Unpin>(
    socket: WebSocketStream<S>,
    service: &ComputerService,
    stream: &Stream,
    computer: ComputerId,
    policy: Option<ChannelPolicy>,
) {
    let (mut sink, mut messages) = socket.split();
    let mut revocation = pin!(revoked(policy.as_ref()));
    if let Some(reason) = revocation.as_mut().now_or_never() {
        return close(&mut sink, reason).await;
    }
    let mut control = service.desktops().controls().watch(computer);
    let closed = control.borrow().closed;
    let hello = Outgoing::Hello {
        protocol: STREAM_PROTOCOL_VERSION,
        frame_format: FRAME_FORMAT_VERSION,
    };
    if !tell(&mut sink, &hello).await || !told_control(&mut sink, &mut control, service).await {
        return;
    }
    let mut run = service.codrives().watch(computer);
    let told = told_run(&mut sink, &mut run).await;
    let mut viewer = Viewer::default();
    let mut lane = Lane::default();
    let mut clipboard: Option<BoxFuture<'_, Outgoing<'static>>> = None;
    let mut resizing: Option<BoxFuture<'_, Option<Outgoing<'static>>>> = None;
    let mut next_size: Option<Resolution> = None;
    let mut poll = interval(POLL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut stats = interval(STATS_INTERVAL);
    if told {
        'viewing: loop {
            if let Some(reason) = revocation.as_mut().now_or_never() {
                close(&mut sink, reason).await;
                break 'viewing;
            }
            lane.go(service, stream, computer);
            tokio::select! {
                reason = revocation.as_mut() => {
                    close(&mut sink, reason).await;
                    break 'viewing;
                }
                message = messages.next(), if lane.has_room() => {
                    let Some(Ok(message)) = message else { break 'viewing };
                    let Message::Text(text) = message else {
                        if matches!(message, Message::Close(_)) { break 'viewing }
                        continue;
                    };
                    let answer = match serde_json::from_str::<Incoming>(&text) {
                        Ok(Incoming::Clipboard(request)) if clipboard.is_some() => {
                            Some(clipboard_refused(request.id(), CLIPBOARD_BUSY.to_owned()))
                        }
                        Ok(Incoming::Clipboard(request)) => {
                            clipboard = Some(Box::pin(clipboard_call(service, computer, stream.boot, request)));
                            None
                        }
                        Ok(Incoming::Viewer(ViewerMessage::Desktop(DesktopMessage::Resolution {
                            width,
                            height,
                            generation,
                        }))) => {
                            let asked = Resolution { size: (width, height), generation };
                            match resizing {
                                Some(_) => next_size = Some(asked),
                                None => resizing = Some(resized(service, computer, stream.boot, asked)),
                            }
                            None
                        }
                        Ok(Incoming::Viewer(message)) => match viewer.take(message, service, stream, computer) {
                            Some(Taken::Answer(answer)) => Some(answer),
                            Some(Taken::Queue(step)) => {
                                lane.queue(step);
                                None
                            }
                            None => None,
                        },
                        Err(error) => Some(malformed(&text, &error)),
                    };
                    if let Some(answer) = answer
                        && !tell(&mut sink, &answer).await
                    {
                        break 'viewing;
                    }
                }
                Some(answer) = OptionFuture::from(lane.going.as_mut()) => {
                    lane.going = None;
                    if let Some(answer) = answer
                        && !tell(&mut sink, &answer).await
                    {
                        break 'viewing;
                    }
                }
                Some(answer) = OptionFuture::from(clipboard.as_mut()) => {
                    clipboard = None;
                    if !tell(&mut sink, &answer).await {
                        break 'viewing;
                    }
                }
                Some(answer) = OptionFuture::from(resizing.as_mut()) => {
                    resizing = next_size.take().map(|asked| resized(service, computer, stream.boot, asked));
                    if let Some(answer) = answer
                        && !tell(&mut sink, &answer).await
                    {
                        break 'viewing;
                    }
                }
                changed = run.changed() => {
                    if changed.is_err() || !told_run(&mut sink, &mut run).await {
                        break 'viewing;
                    }
                }
                changed = control.changed() => {
                    if changed.is_err()
                        || control.borrow().closed != closed
                        || !told_control(&mut sink, &mut control, service).await
                    {
                        break 'viewing;
                    }
                }
                _ = stats.tick() => {
                    if let Some((interval, _)) = viewer.ladder.tick()
                        && !tell(&mut sink, &Outgoing::Stats(interval)).await
                    {
                        break 'viewing;
                    }
                }
                _ = poll.tick() => {
                    let Ok(tick) = stream.latest() else { break 'viewing };
                    let Some(tick) = tick else { continue };
                    viewer.noticed(tick.damage);
                    if let Some(cursor) = viewer.cursor_change(&tick, stream, service.desktops())
                        && !tell(&mut sink, &cursor).await
                    {
                        break 'viewing;
                    }
                    if !viewer.ladder.open() {
                        continue;
                    }
                    for frame in viewer.next_frames(&tick, stream, service.desktops()).await {
                        if !send(&mut sink, Message::Binary(frame.into()), SEND_TIMEOUT).await {
                            break 'viewing;
                        }
                    }
                }
            }
        }
    }
    drop(run);
    service.codrives().unwatched(computer);
}

async fn revoked(policy: Option<&ChannelPolicy>) -> String {
    match policy {
        Some(policy) => policy.revoked().await,
        None => pending().await,
    }
}

async fn close(sink: &mut (impl Sink<Message, Error = SocketError> + Unpin), reason: String) {
    let close = Message::Close(Some(CloseFrame {
        code: CloseCode::Policy,
        reason: reason.into(),
    }));
    let _ = send(sink, close, SEND_TIMEOUT).await;
}

async fn tell(
    sink: &mut (impl Sink<Message, Error = SocketError> + Unpin),
    message: &Outgoing<'_>,
) -> bool {
    match serde_json::to_string(message) {
        Ok(text) => send(sink, Message::Text(text.into()), SEND_TIMEOUT).await,
        Err(_) => false,
    }
}

async fn told_run(
    sink: &mut (impl Sink<Message, Error = SocketError> + Unpin),
    run: &mut watch::Receiver<RunView>,
) -> bool {
    let view = run.borrow_and_update().clone();
    tell(sink, &Outgoing::Run(view)).await
}

impl ClipboardRequest {
    fn id(&self) -> u64 {
        match self {
            Self::ClipboardRead { id, .. } | Self::ClipboardWrite { id, .. } => *id,
        }
    }
}

/// Runs `request` on computer `computer`'s clipboard, answering how it ended.
async fn clipboard_call(
    service: &ComputerService,
    computer: ComputerId,
    boot: Option<u64>,
    request: ClipboardRequest,
) -> Outgoing<'static> {
    let (id, generation, text) = match request {
        ClipboardRequest::ClipboardRead { id, generation } => (id, generation, None),
        ClipboardRequest::ClipboardWrite {
            id,
            generation,
            text,
        } => (id, generation, Some(text)),
    };
    match desktop::user_clipboard(service, computer, boot, generation, text).await {
        Ok(reply) => Outgoing::ClipboardResult {
            id,
            text: reply.text,
            truncated: reply.truncated,
            error: None,
        },
        Err(refusal) => clipboard_refused(id, refusal.to_string()),
    }
}

fn clipboard_refused(id: u64, error: String) -> Outgoing<'static> {
    Outgoing::ClipboardResult {
        id,
        text: String::new(),
        truncated: false,
        error: Some(error),
    }
}

/// A screen size the user asked for while they held the desktop at `generation`.
struct Resolution {
    size: (u16, u16),
    generation: u64,
}

/// Gives computer `computer`'s desktop the size `asked` names, answering a refusal.
fn resized(
    service: &ComputerService,
    computer: ComputerId,
    boot: Option<u64>,
    asked: Resolution,
) -> BoxFuture<'_, Option<Outgoing<'static>>> {
    Box::pin(async move {
        desktop::user_resize(service, computer, boot, asked.generation, asked.size)
            .await
            .err()
            .map(|refusal| Outgoing::Error {
                message: refusal.to_string(),
            })
    })
}

/// Changes how the run driving the desktop goes on, as the user asked, answering a refusal.
fn co_drive(
    service: &ComputerService,
    computer: ComputerId,
    change: impl FnOnce(&mut CoDrive) -> Result<(), &'static str>,
) -> Option<Outgoing<'static>> {
    service
        .codrives()
        .user(computer, change)
        .err()
        .map(|message| Outgoing::Error { message })
}

/// Tells the viewer who holds the desktop now, for which session, and where the agent's
/// pointer last landed.
async fn told_control(
    sink: &mut (impl Sink<Message, Error = SocketError> + Unpin),
    control: &mut watch::Receiver<Control>,
    service: &ComputerService,
) -> bool {
    let (owner, generation, hold, cursor) = {
        let control = control.borrow_and_update();
        (
            control.owner,
            control.generation,
            control.hold.clone(),
            control.cursor,
        )
    };
    let title = hold
        .as_ref()
        .and_then(|hold| service.session_title(&hold.session));
    let hold = hold.as_ref().map(|hold| HoldView {
        id: hold.id,
        session: &hold.session,
        title: title.as_deref(),
        reason: hold.reason.as_deref(),
        since: hold.since,
    });
    let told = Outgoing::Control {
        owner,
        generation,
        hold,
    };
    if !tell(sink, &told).await {
        return false;
    }
    match cursor {
        Some(cursor) => {
            let cursor = Outgoing::AgentCursor {
                x: cursor.x,
                y: cursor.y,
                action: cursor.action,
            };
            tell(sink, &cursor).await
        }
        None => true,
    }
}

impl Viewer {
    /// Carries out the viewer's `message`, or the step it asks the lane for, with what to
    /// answer it.
    fn take(
        &mut self,
        message: ViewerMessage,
        service: &ComputerService,
        stream: &Stream,
        computer: ComputerId,
    ) -> Option<Taken> {
        let message = match message {
            ViewerMessage::Desktop(DesktopMessage::HandBack { generation, note }) => {
                return Some(Taken::Queue(Step::HandBack { generation, note }));
            }
            ViewerMessage::Desktop(DesktopMessage::StopWaiting { hold }) => {
                service.desktops().controls().stop_waiting(computer, hold);
                return None;
            }
            ViewerMessage::Desktop(DesktopMessage::Refresh) => {
                self.sent.clear();
                self.ladder.forget_in_flight();
                return None;
            }
            ViewerMessage::Desktop(DesktopMessage::Picture { mode }) => {
                self.ladder.set_picture(mode);
                self.sent.clear();
                return None;
            }
            ViewerMessage::Desktop(DesktopMessage::Decodes { codecs }) => {
                self.png = codecs.contains(&Codec::Png);
                return None;
            }
            ViewerMessage::Desktop(DesktopMessage::Resolution { .. }) => return None,
            ViewerMessage::Browser(message) => message,
        };
        let changed = match message {
            ClientMessage::Steer { text } => {
                co_drive(service, computer, |codrive| codrive.steer(&text))
            }
            ClientMessage::Pause => co_drive(service, computer, CoDrive::pause),
            ClientMessage::Resume => co_drive(service, computer, CoDrive::resume),
            ClientMessage::Step => co_drive(service, computer, CoDrive::step),
            ClientMessage::EndRun => co_drive(service, computer, CoDrive::release),
            message => return self.input(message, stream),
        };
        changed.map(Taken::Answer)
    }

    /// The step the viewer's input `message` asks for, or what to answer it.
    fn input(&mut self, message: ClientMessage, stream: &Stream) -> Option<Taken> {
        match message {
            ClientMessage::Ack { seq } => {
                if let Some(painted) = self.ladder.acked(seq).pop() {
                    self.painted = Some(painted);
                }
                None
            }
            ClientMessage::Ping { t } => Some(Taken::Queue(Step::Pong(t))),
            ClientMessage::TakeControl => Some(Taken::Queue(Step::TakeControl)),
            ClientMessage::Resize { .. }
            | ClientMessage::Ime { .. }
            | ClientMessage::Touch {
                event: TouchEvent::TouchCancel,
                ..
            } => None,
            message => {
                let aim = aim_of(&message);
                let screen = match aim {
                    Aim::Painted => self.painted.clone()?,
                    Aim::Released | Aim::Anywhere => stream
                        .latest()
                        .ok()
                        .flatten()
                        .map(|tick| tick.frame.geometry.clone())
                        .or_else(|| self.painted.clone())?,
                };
                let size = (screen.width, screen.height);
                let (inputs, claims) = match inputs_of(&message, size, &mut self.pressed) {
                    Ok(Some(inputs)) => inputs,
                    Ok(None) => return None,
                    Err(message) => return Some(Taken::Answer(Outgoing::Error { message })),
                };
                if inputs.is_empty() {
                    return None;
                }
                let aimed = (aim == Aim::Painted).then_some(screen);
                Some(Taken::Queue(Step::Send(Batch {
                    inputs,
                    claims,
                    aimed,
                })))
            }
        }
    }

    /// Counts the ticks that changed the screen since the viewer last looked, `damage` of them
    /// so far, as frames the stream made, whether or not the ladder had room to send them.
    fn noticed(&mut self, damage: u64) {
        let seen = self
            .damage_seen
            .replace(damage)
            .unwrap_or(damage.saturating_sub(1));
        for _ in seen..damage {
            self.ladder.produced();
        }
    }

    /// The guest's pointer when it changed since the viewer was told it, once the computer's
    /// viewers may be sent its pixels.
    fn cursor_change(
        &mut self,
        tick: &Tick,
        stream: &Stream,
        desktops: &Desktops,
    ) -> Option<Outgoing<'static>> {
        let now = desktops
            .open(&tick.target)
            .and_then(|desktop| desktop.cursor());
        let unchanged = match (&now, &self.cursor) {
            (Some(now), Some(told)) => Arc::ptr_eq(now, told),
            (now, told) => now.is_none() && told.is_none(),
        };
        if unchanged
            || now.as_ref().is_some_and(|cursor| {
                !stream.charge(u64::from(cursor.width) * u64::from(cursor.height))
            })
        {
            return None;
        }
        self.cursor.clone_from(&now);
        let (png, (x, y)) = match now {
            Some(cursor) => (Some(STANDARD.encode(&cursor.png)), cursor.hotspot),
            None => (None, (0, 0)),
        };
        Some(Outgoing::Cursor { png, x, y })
    }

    /// The frames to send of `tick`: the bands that changed since the viewer was sent them, as
    /// many runs of them as the ladder has room for, or once the screen settled, a still of the
    /// bands sent lossily.
    async fn next_frames(
        &mut self,
        tick: &Tick,
        stream: &Stream,
        desktops: &Desktops,
    ) -> Vec<Vec<u8>> {
        let geometry = &tick.frame.geometry;
        if self.screen.as_ref() != Some(geometry) || self.sent.len() != tick.changed.len() {
            self.screen = Some(geometry.clone());
            self.sent = vec![0; tick.changed.len()];
            self.lossy = vec![false; tick.changed.len()];
        }
        let pending: Vec<bool> = tick
            .changed
            .iter()
            .zip(&self.sent)
            .map(|(changed, sent)| changed > sent)
            .collect();
        if !pending.contains(&true) {
            return self.stills(tick, stream, desktops).await;
        }
        let (quality, scale) = self.ladder.step();
        let encoding = Encoding::Jpeg { quality, scale };
        let mut frames = Vec::new();
        for run in stream::runs(&pending, self.ladder.room()) {
            let rect = stream::band_rect(&tick.frame, &run);
            let Some(frame) = self
                .framed(tick, stream, desktops, &rect, encoding, false)
                .await
            else {
                break;
            };
            self.ladder.changed(rect.pixels());
            self.sent[run.clone()].copy_from_slice(&tick.changed[run.clone()]);
            self.lossy[run].fill(true);
            frames.push(frame);
        }
        self.changed = Some(Instant::now());
        frames
    }

    /// Once the screen stood still for [`SETTLE`] and every frame was acknowledged, the bands
    /// sent lossily again as [`Self::still_encoding`] asks, unless a still of the same bands went
    /// moments ago. A still the budget refuses goes again later.
    async fn stills(&mut self, tick: &Tick, stream: &Stream, desktops: &Desktops) -> Vec<Vec<u8>> {
        let settled = self
            .changed
            .is_some_and(|changed| changed.elapsed() >= SETTLE);
        let repeated = self
            .last_still
            .as_ref()
            .is_some_and(|(at, bands)| *bands == self.lossy && at.elapsed() < REPEAT_STILL_GAP);
        if !settled || !self.ladder.caught_up() || !self.lossy.contains(&true) || repeated {
            return Vec::new();
        }
        let lossy = self.lossy.clone();
        let encoding = self.still_encoding();
        let mut frames = Vec::new();
        for run in stream::runs(&lossy, self.ladder.room()) {
            let rect = stream::band_rect(&tick.frame, &run);
            let Some(frame) = self
                .framed(tick, stream, desktops, &rect, encoding, true)
                .await
            else {
                break;
            };
            self.lossy[run].fill(false);
            frames.push(frame);
        }
        self.last_still = Some((Instant::now(), lossy));
        frames
    }

    /// How a still goes: a JPEG at the data saver's quality, or at a sharper one on a slow link
    /// or to a viewer that decodes no PNG, else a PNG.
    fn still_encoding(&self) -> Encoding {
        let jpeg = |quality| Encoding::Jpeg {
            quality,
            scale: FULL_SCALE,
        };
        match self.ladder.picture() {
            Picture::DataSaver => jpeg(DATA_SAVER_STILL_QUALITY),
            Picture::Auto if self.ladder.level() >= SLOW_LEVEL => jpeg(STILL_QUALITY),
            _ if !self.png => jpeg(STILL_QUALITY),
            _ => Encoding::Png,
        }
    }

    /// `rect` of `tick`'s screen as a frame `encoding` asks for, a PNG too large to queue going
    /// as a sharp JPEG instead. None when the computer's viewers were sent all they may be for
    /// now or it did not encode.
    async fn framed(
        &mut self,
        tick: &Tick,
        stream: &Stream,
        desktops: &Desktops,
        rect: &Rect,
        encoding: Encoding,
        still: bool,
    ) -> Option<Vec<u8>> {
        if !stream.charge(rect.pixels()) {
            self.ladder.refused();
            return None;
        }
        let started = Instant::now();
        let mut encoding = encoding;
        let mut image = tick.encoded(desktops, rect, encoding).await?;
        if encoding == Encoding::Png && image.len() > MAX_PNG_BYTES {
            encoding = Encoding::Jpeg {
                quality: STILL_QUALITY,
                scale: FULL_SCALE,
            };
            image = tick.encoded(desktops, rect, encoding).await?;
        }
        let codec = codec(encoding);
        self.ladder.encoded(started.elapsed(), codec);
        let Rect {
            x,
            y,
            width,
            height,
        } = *rect;
        let header = FrameHeader {
            seq: self.ladder.next_seq(),
            ts: epoch_millis(),
            width: tick.frame.geometry.width,
            height: tick.frame.geometry.height,
            level: self.ladder.level(),
            still,
            rect: [x, y, width, height],
            codec,
        };
        let bytes = encode_frame(&header, &image);
        self.ladder.sent(bytes.len(), tick.frame.geometry.clone());
        Some(bytes)
    }
}

/// Sends the user's `inputs` to the desktop the stream shows now, while they hold it, after what
/// the agent left pressed. Input that `claims` takes a desktop no one holds. Input `aimed` at a
/// screen the desktop no longer shows, as after a resize, is dropped.
async fn sent(
    desktops: &Desktops,
    stream: &Stream,
    computer: ComputerId,
    inputs: Vec<Input>,
    claims: bool,
    aimed: Option<Geometry>,
) -> Option<Outgoing<'static>> {
    let fence = desktops.controls().user_input(computer, claims)?;
    let tick = stream.latest().ok()??;
    match desktops.send_user(&tick.target, inputs, fence, aimed).await {
        Ok(()) | Err(DesktopError::ScreenChanged) => None,
        Err(error) => Some(Outgoing::Error {
            message: error.to_string(),
        }),
    }
}

/// The inputs a viewer's `message` sends a `screen` sized desktop, and whether they reach for it
/// as a press or typing does. None for a message that sends nothing, an error for one no desktop
/// takes. Text is typed once the keys the user holds are let go, so a paste with Ctrl held types
/// the text rather than shortcuts.
fn inputs_of(
    message: &ClientMessage,
    (width, height): (u16, u16),
    pressed: &mut Pressed,
) -> Result<Option<(Vec<Input>, bool)>, String> {
    let at = |x: f64, y: f64| {
        let edge = |at: f64, size: u16| at.clamp(0.0, f64::from(size.saturating_sub(1))) as u16;
        (edge(x, width), edge(y, height))
    };
    Ok(Some(match message {
        ClientMessage::Mouse {
            event,
            x,
            y,
            buttons,
            ..
        } => {
            let (x, y) = at(*x, *y);
            let buttons = input::dom_buttons(u8::try_from(*buttons).unwrap_or(u8::MAX));
            let pointer = Input::Pointer { x, y, buttons };
            (vec![pointer], *event == MouseEvent::Pressed)
        }
        ClientMessage::Wheel { x, y, dx, dy, .. } => {
            let wheel = &mut pressed.wheel;
            wheel.0 += dx;
            wheel.1 += dy;
            let notches = |turned: &mut f64| {
                let whole = (*turned / WHEEL_NOTCH).trunc();
                *turned -= whole * WHEEL_NOTCH;
                whole as i32
            };
            let (right, down) = (notches(&mut wheel.0), notches(&mut wheel.1));
            if (right, down) == (0, 0) {
                return Ok(None);
            }
            (input::scroll(at(*x, *y), right, down), true)
        }
        ClientMessage::Key(key) => {
            let Some(keysym) = keys::dom_key(&key.key) else {
                return Ok(None);
            };
            let down = key.event == KeyEvent::KeyDown;
            pressed.keys.retain(|held| *held != keysym);
            if down {
                pressed.keys.push(keysym);
            }
            (vec![Input::Key { keysym, down }], down)
        }
        ClientMessage::InsertText { text } | ClientMessage::Paste { text } => {
            let typed = keys::typed(text).map_err(|error| error.to_string())?;
            let let_go = pressed.keys.drain(..).map(|keysym| Input::Key {
                keysym,
                down: false,
            });
            (let_go.chain(typed).collect(), true)
        }
        other => {
            let name = serde_json::to_value(other)
                .ok()
                .and_then(|value| value[TYPE_FIELD].as_str().map(str::to_owned))
                .unwrap_or_default();
            return Err(format!("{name} {NOT_ON_A_DESKTOP}"));
        }
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use caudra_agent::tools::native::computer::wire::MAX_CLIPBOARD_BYTES;
    use caudra_agent::tools::native::computer::wire::{AgentCall, AgentRequest, PROTOCOL_VERSION};
    use caudra_browser::ladder::DATA_SAVER_LEVEL;
    use caudra_browser::wire::{ClientMessage, KeyEvent, KeyInput, MouseButton, MouseEvent};
    use caudra_computer::backend::{Command, ImageInfo};
    use caudra_computer::catalog::{USER_LABEL, VNC_LABEL};
    use caudra_computer::desktop::DesktopError;
    use caudra_computer::desktop::fake::FakeDesktop;
    use caudra_computer::desktop::input::Input;
    use caudra_computer::desktop::keys;
    use caudra_computer::fake::CannedExec;
    use caudra_config::spaces::CallerSpace;

    use futures_util::{SinkExt, Stream, StreamExt};
    use serde_json::{Value, json};
    use test_case::test_case;
    use tokio::io::{DuplexStream, duplex};
    use tokio::sync::mpsc;
    use tokio::time;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::protocol::Role;
    use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

    use super::super::desktop::{
        CLIPBOARD_NOT_HELD, GET_CLIPBOARD, RESIZE_NOT_HELD, SET_CLIPBOARD,
    };
    use super::{NOT_ON_A_DESKTOP, Pressed, TYPE_FIELD, Viewer as Place, inputs_of, view};
    use crate::test_server::TestServer;

    const SCREEN: (u16, u16) = (1280, 800);
    const NAME: &str = "box";
    const IMAGE: &str = "docker.io/library/debian:stable";
    const IMAGE_USER: &str = "ubuntu";
    const VNC_PORT: &str = "5901";
    const SESSION: &str = "ses_01h455vb4pex5vsknk084sn02q";
    const SOCKET_BYTES: usize = 1024 * 1024;
    const WAIT: Duration = Duration::from_secs(30);
    const CONTROL_MESSAGE: &str = "control";
    const CLIPBOARD_RESULT: &str = "clipboardResult";
    const GENERATION_FIELD: &str = "generation";
    const OWNER_FIELD: &str = "owner";
    const USER_OWNER: &str = "user";
    const CLIPBOARD_TEXT: &str = "copied in the guest";
    const READ_ID: u64 = 1;
    const WRITE_ID: u64 = 2;
    const LETTER: &str = "a";
    const LETTER_KEYSYM: u32 = 0x61;
    const CONTROL: &str = "Control";
    const CONTROL_KEYSYM: u32 = 0xffe3;
    const HALF_NOTCH: f64 = 50.0;
    const WHEEL_DOWN: u8 = 1 << 4;
    const FRAME_LENGTH_BYTES: usize = 4;
    const STILL_FIELD: &str = "still";
    const STATS_MESSAGE: &str = "stats";
    const ERROR_MESSAGE: &str = "error";
    const SHARP: &str = "sharp";
    const AUTO: &str = "auto";
    const DATA_SAVER: &str = "dataSaver";
    const JPEG: &str = "jpeg";
    const PNG: &str = "png";
    const RESIZED: (u16, u16) = (1920, 1080);
    const ODD_SIZE: (u16, u16) = (1921, 1080);
    const MALFORMED_ID: u64 = 7;
    const UNCLAIMED_OWNER: &str = "unclaimed";
    const PRESS_AT: (u16, u16) = (5, 5);
    /// A character JSON escapes as six bytes.
    const ESCAPED: char = '\u{1}';
    const DAMAGE_SEEN_FIRST: u64 = 3;
    const DAMAGE_SEEN_NEXT: u64 = 7;
    const PONG_MESSAGE: &str = "pong";
    const EXEC_POLL: Duration = Duration::from_millis(10);

    fn mouse(event: MouseEvent, x: f64, y: f64) -> ClientMessage {
        ClientMessage::Mouse {
            event,
            x,
            y,
            button: MouseButton::Left,
            buttons: 1,
            click_count: 1,
            modifiers: 0,
        }
    }

    fn key(event: KeyEvent) -> ClientMessage {
        key_of(LETTER, event)
    }

    fn key_of(name: &str, event: KeyEvent) -> ClientMessage {
        ClientMessage::Key(KeyInput {
            event,
            key: name.to_owned(),
            code: String::new(),
            key_code: 0,
            text: String::new(),
            modifiers: 0,
            location: 0,
            repeat: false,
            commands: Vec::new(),
        })
    }

    #[test_case(MouseEvent::Pressed, true ; "a_press_reaches_for_the_desktop")]
    #[test_case(MouseEvent::Moved, false ; "a_move_only_watches")]
    fn the_pointer_lands_inside_the_screen(event: MouseEvent, reaches: bool) {
        let message = mouse(event, -5.0, 9000.0);

        let sent = inputs_of(&message, SCREEN, &mut Pressed::default()).unwrap();

        let pointer = Input::Pointer {
            x: 0,
            y: SCREEN.1 - 1,
            buttons: 1,
        };
        assert_eq!(sent, Some((vec![pointer], reaches)));
    }

    #[test_case(KeyEvent::KeyDown, true ; "a_key_pressed")]
    #[test_case(KeyEvent::KeyUp, false ; "a_key_let_go")]
    fn keys_send_their_keysym(event: KeyEvent, down: bool) {
        let sent = inputs_of(&key(event), SCREEN, &mut Pressed::default()).unwrap();

        let keysym = Input::Key {
            keysym: LETTER_KEYSYM,
            down,
        };
        assert_eq!(sent, Some((vec![keysym], down)));
    }

    #[test]
    fn the_wheel_turns_a_notch_once_it_moved_one() {
        let mut pressed = Pressed::default();
        let turn = |dy| ClientMessage::Wheel {
            x: 0.0,
            y: 0.0,
            dx: 0.0,
            dy,
            modifiers: 0,
        };

        let short = inputs_of(&turn(HALF_NOTCH), SCREEN, &mut pressed).unwrap();
        let turned = inputs_of(&turn(HALF_NOTCH), SCREEN, &mut pressed).unwrap();

        assert_eq!(short, None);
        let (inputs, _) = turned.unwrap();
        assert!(inputs.contains(&Input::Pointer {
            x: 0,
            y: 0,
            buttons: WHEEL_DOWN
        }));
        assert_eq!(pressed.wheel, (0.0, 0.0));
    }

    #[test]
    fn a_paste_lets_go_of_the_keys_held_and_presses_none_again() {
        let mut pressed = Pressed::default();
        inputs_of(&key_of(CONTROL, KeyEvent::KeyDown), SCREEN, &mut pressed).unwrap();

        let paste = ClientMessage::Paste {
            text: LETTER.to_owned(),
        };
        let (sent, _) = inputs_of(&paste, SCREEN, &mut pressed).unwrap().unwrap();

        let let_go = Input::Key {
            keysym: CONTROL_KEYSYM,
            down: false,
        };
        assert_eq!(sent[0], let_go);
        assert_eq!(sent[1..], keys::typed(LETTER).unwrap());
        assert!(pressed.keys.is_empty());
    }

    #[test]
    fn a_browser_message_is_refused() {
        let refused = inputs_of(&ClientMessage::Reload, SCREEN, &mut Pressed::default());

        assert_eq!(refused, Err(format!("reload {NOT_ON_A_DESKTOP}")));
    }

    /// Computer [`NAME`] on a desktop image, and a viewer of it once it showed the screen, with
    /// the control generation it was shown first.
    fn viewed_desktop() -> (TestServer, Viewer, u64) {
        let server = TestServer::start();
        let labels = BTreeMap::from([
            (USER_LABEL.to_owned(), IMAGE_USER.to_owned()),
            (VNC_LABEL.to_owned(), VNC_PORT.to_owned()),
        ]);
        let service = Arc::clone(server.server.computers());
        service.fake_backend().unwrap().add_image(
            IMAGE,
            ImageInfo {
                labels,
                ..ImageInfo::default()
            },
        );
        let create = AgentRequest::Create {
            name: NAME.to_owned(),
            image: IMAGE.to_owned(),
            cpus: None,
            memory_mib: None,
            disk_gib: None,
            network: None,
            restrict_admin: false,
        };
        let created: Result<Value, String> = server
            .block_on(server.server.sessions_reach().call(AgentCall {
                version: PROTOCOL_VERSION,
                session: Some(SESSION.to_owned()),
                space: CallerSpace::default(),
                user: false,
                computer: None,
                boot: None,
                review: None,
                control: None,
                lease: None,
                node: None,
                apps: None,
                request: create,
            }))
            .into();
        created.unwrap();
        let (viewer, generation) = server.block_on(async move {
            let target = service
                .computers()
                .await
                .unwrap()
                .desktop(NAME, None)
                .await
                .unwrap();
            let computer = target.computer;
            let stream = service.streams().join(&service, NAME, target).unwrap();
            let (served, client) = duplex(SOCKET_BYTES);
            let served = WebSocketStream::from_raw_socket(served, Role::Server, None).await;
            let mut client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
            tokio::spawn(async move {
                view(served, &service, &stream, computer, None).await;
            });
            let generation = told(&mut client, CONTROL_MESSAGE).await[GENERATION_FIELD]
                .as_u64()
                .unwrap();
            (client, generation)
        });
        (server, viewer, generation)
    }

    type Viewer = WebSocketStream<DuplexStream>;

    /// The next message of `kind` the viewer is told, past frames and other messages.
    async fn told(
        viewer: &mut (impl Stream<Item = Result<Message, SocketError>> + Unpin),
        kind: &str,
    ) -> Value {
        time::timeout(WAIT, async {
            loop {
                if let Message::Text(text) = viewer.next().await.unwrap().unwrap() {
                    let told: Value = serde_json::from_str(&text).unwrap();
                    if told[TYPE_FIELD] == kind {
                        return told;
                    }
                }
            }
        })
        .await
        .unwrap()
    }

    /// Waits until the viewer is told no one holds the desktop.
    async fn unclaimed(viewer: &mut (impl Stream<Item = Result<Message, SocketError>> + Unpin)) {
        while told(viewer, CONTROL_MESSAGE).await[OWNER_FIELD] != UNCLAIMED_OWNER {}
    }

    /// The answer to clipboard call `id` that went through with `text`.
    fn clipboard_result(id: u64, text: &str) -> Value {
        json!({"type": CLIPBOARD_RESULT, "id": id, "text": text, "truncated": false, "error": null})
    }

    /// Sends `message`, answering the control generation once the viewer was told the user
    /// holds the desktop.
    async fn taken(viewer: &mut Viewer, message: Value) -> u64 {
        viewer
            .send(Message::text(message.to_string()))
            .await
            .unwrap();
        loop {
            let control = told(viewer, CONTROL_MESSAGE).await;
            if control[OWNER_FIELD] == USER_OWNER {
                return control[GENERATION_FIELD].as_u64().unwrap();
            }
        }
    }

    /// What the viewer is told of clipboard call `id`, which `text` sets the clipboard to.
    async fn clipboard(viewer: &mut Viewer, id: u64, generation: u64, text: Option<&str>) -> Value {
        let call = match text {
            Some(text) => {
                json!({"type": "clipboardWrite", "id": id, "generation": generation, "text": text})
            }
            None => json!({"type": "clipboardRead", "id": id, "generation": generation}),
        };
        viewer.send(Message::text(call.to_string())).await.unwrap();
        told(viewer, CLIPBOARD_RESULT).await
    }

    fn canned(stdout: &[u8]) -> CannedExec {
        CannedExec {
            stdout: stdout.to_vec(),
            ..CannedExec::default()
        }
    }

    #[test]
    fn the_user_reads_and_sets_the_clipboard_while_they_control_the_desktop() {
        let (server, mut viewer, _) = viewed_desktop();
        let backend = server.server.computers().fake_backend().unwrap();
        backend.on_exec(
            Command::Shell(GET_CLIPBOARD.to_owned()),
            canned(CLIPBOARD_TEXT.as_bytes()),
        );
        backend.on_exec(Command::Shell(SET_CLIPBOARD.to_owned()), canned(b""));

        let (read, written) = server.block_on(async {
            let generation = taken(&mut viewer, json!({"type": "takeControl"})).await;
            let read = clipboard(&mut viewer, READ_ID, generation, None).await;
            let written = clipboard(&mut viewer, WRITE_ID, generation, Some(CLIPBOARD_TEXT)).await;
            (read, written)
        });

        assert_eq!(read, clipboard_result(READ_ID, CLIPBOARD_TEXT));
        assert_eq!(written, clipboard_result(WRITE_ID, ""));
    }

    #[test_case(false ; "a_desktop_the_user_never_took")]
    #[test_case(true ; "a_generation_the_user_handed_back")]
    fn the_clipboard_is_refused_outside_the_shown_control(handed_back: bool) {
        let (server, mut viewer, first) = viewed_desktop();
        let backend = server.server.computers().fake_backend().unwrap();
        backend.on_exec(
            Command::Shell(GET_CLIPBOARD.to_owned()),
            canned(CLIPBOARD_TEXT.as_bytes()),
        );
        let execs = backend.execs();

        let refused = server.block_on(async {
            let shown = match handed_back {
                true => {
                    let generation = taken(&mut viewer, json!({"type": "takeControl"})).await;
                    let hand_back = json!({"type": "handBack", "generation": generation});
                    viewer
                        .send(Message::text(hand_back.to_string()))
                        .await
                        .unwrap();
                    taken(&mut viewer, json!({"type": "takeControl"})).await;
                    generation
                }
                false => first,
            };
            clipboard(&mut viewer, READ_ID, shown, None).await
        });

        assert_eq!(refused["error"], CLIPBOARD_NOT_HELD);
        assert_eq!(backend.execs(), execs);
    }

    /// The header of binary frame `bytes`.
    fn header_of(bytes: &[u8]) -> Value {
        let (length, rest) = bytes.split_at(FRAME_LENGTH_BYTES);
        let length = u32::from_be_bytes(length.try_into().unwrap()) as usize;
        serde_json::from_slice(&rest[..length]).unwrap()
    }

    /// Acknowledges each frame the viewer is sent until one that `wanted` picks, answering its
    /// header and the header of the frame before it.
    async fn frame_where(viewer: &mut Viewer, wanted: impl Fn(&Value) -> bool) -> (Value, Value) {
        time::timeout(WAIT, async {
            let mut before = Value::Null;
            loop {
                let Message::Binary(bytes) = viewer.next().await.unwrap().unwrap() else {
                    continue;
                };
                let header = header_of(&bytes);
                let ack = json!({"type": "ack", "seq": header["seq"]});
                viewer.send(Message::text(ack.to_string())).await.unwrap();
                if wanted(&header) {
                    return (header, before);
                }
                before = header;
            }
        })
        .await
        .unwrap()
    }

    async fn told_to(viewer: &mut Viewer, message: Value) {
        viewer
            .send(Message::text(message.to_string()))
            .await
            .unwrap();
    }

    #[test_case(SHARP, true, PNG, 0 ; "sharp_settles_lossless")]
    #[test_case(AUTO, true, PNG, 0 ; "auto_settles_lossless")]
    #[test_case(DATA_SAVER, true, JPEG, DATA_SAVER_LEVEL ; "data_saver_settles_on_a_jpeg")]
    #[test_case(SHARP, false, JPEG, 0 ; "a_viewer_without_png_settles_on_a_jpeg")]
    fn a_settled_screen_goes_again_as_a_still_the_picture_asks_for(
        mode: &str,
        decodes_png: bool,
        codec: &str,
        level: usize,
    ) {
        let (server, mut viewer, _) = viewed_desktop();

        let (still, before) = server.block_on(async {
            if decodes_png {
                told_to(
                    &mut viewer,
                    json!({"type": "decodes", "codecs": [JPEG, PNG]}),
                )
                .await;
            }
            told_to(&mut viewer, json!({"type": "picture", "mode": mode})).await;
            frame_where(&mut viewer, |header| header[STILL_FIELD] == true).await
        });

        assert_eq!(still["codec"], codec);
        assert_eq!(still["rect"], json!([0, 0, SCREEN.0, SCREEN.1]));
        assert_eq!(before["codec"], JPEG);
        assert_eq!(before["level"], level);
    }

    #[test]
    fn a_new_picture_sends_the_whole_screen_again_at_its_level() {
        let (server, mut viewer, _) = viewed_desktop();

        let (again, _) = server.block_on(async {
            frame_where(&mut viewer, |header| header[STILL_FIELD] == true).await;
            told_to(&mut viewer, json!({"type": "picture", "mode": DATA_SAVER})).await;
            frame_where(&mut viewer, |header| header[STILL_FIELD] == false).await
        });

        assert_eq!(again["level"], DATA_SAVER_LEVEL);
        assert_eq!(again["rect"], json!([0, 0, SCREEN.0, SCREEN.1]));
    }

    #[test]
    fn stats_tell_what_changed_what_was_held_back_and_the_encoding() {
        let (server, mut viewer, _) = viewed_desktop();

        let stats = server.block_on(async { told(&mut viewer, STATS_MESSAGE).await });

        assert_eq!(
            stats["changedPixels"],
            u64::from(SCREEN.0) * u64::from(SCREEN.1)
        );
        assert_eq!(stats["refused"], 0);
        assert_eq!(stats["codec"], JPEG);
        assert!(stats["encodeMs"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn the_user_resizes_the_desktop_they_hold() {
        let (server, mut viewer, _) = viewed_desktop();

        let (resized, _) = server.block_on(async {
            let generation = taken(&mut viewer, json!({"type": "takeControl"})).await;
            let resolution = json!({"type": "resolution", "width": RESIZED.0, "height": RESIZED.1, "generation": generation});
            told_to(&mut viewer, resolution).await;
            frame_where(&mut viewer, |header| header["width"] == RESIZED.0).await
        });

        assert_eq!(resized["height"], RESIZED.1);
    }

    #[test_case(false, RESIZED ; "a_desktop_the_user_never_took")]
    #[test_case(true, ODD_SIZE ; "a_size_out_of_bounds")]
    fn a_resize_is_refused_with_why(take: bool, size: (u16, u16)) {
        let (server, mut viewer, first) = viewed_desktop();

        let refused = server.block_on(async {
            let generation = match take {
                true => taken(&mut viewer, json!({"type": "takeControl"})).await,
                false => first,
            };
            let resolution = json!({"type": "resolution", "width": size.0, "height": size.1, "generation": generation});
            told_to(&mut viewer, resolution).await;
            told(&mut viewer, ERROR_MESSAGE).await
        });

        let expected = match take {
            true => DesktopError::Size(size.0, size.1).to_string(),
            false => RESIZE_NOT_HELD.to_owned(),
        };
        assert_eq!(refused["message"], expected);
    }

    /// The fake desktop of computer [`NAME`].
    fn fake_desktop(server: &TestServer) -> Arc<FakeDesktop> {
        let service = server.server.computers();
        let computer = server.block_on(async {
            let computers = service.computers().await.unwrap();
            computers.desktop(NAME, None).await.unwrap().computer
        });
        service.fake_desktops().unwrap().desktop(computer)
    }

    /// The header of the next frame the viewer is sent, which it does not acknowledge.
    async fn next_frame(viewer: &mut Viewer) -> Value {
        time::timeout(WAIT, async {
            loop {
                if let Message::Binary(bytes) = viewer.next().await.unwrap().unwrap() {
                    return header_of(&bytes);
                }
            }
        })
        .await
        .unwrap()
    }

    /// Sends `message`, then waits for the viewer to have carried out what it asked.
    async fn carried_out(viewer: &mut Viewer, message: Value) {
        told_to(viewer, message).await;
        told_to(viewer, json!({"type": "ping", "t": 0.0})).await;
        told(viewer, PONG_MESSAGE).await;
    }

    fn pointer(event: &str, buttons: u8) -> Value {
        json!({"type": "mouse", "event": event, "x": PRESS_AT.0, "y": PRESS_AT.1, "button": "left", "buttons": buttons})
    }

    #[test]
    fn two_frames_that_did_not_decode_leave_the_stream_going() {
        let (server, mut viewer, _) = viewed_desktop();

        let third = server.block_on(async {
            for _ in 0..2 {
                next_frame(&mut viewer).await;
                told_to(&mut viewer, json!({"type": "refresh"})).await;
            }
            next_frame(&mut viewer).await
        });

        assert_eq!(third["rect"], json!([0, 0, SCREEN.0, SCREEN.1]));
    }

    #[test]
    fn a_press_aimed_before_a_resize_is_dropped_and_its_release_lands() {
        let (server, mut viewer, _) = viewed_desktop();
        let desktop = fake_desktop(&server);

        server.block_on(async {
            frame_where(&mut viewer, |_| true).await;
            taken(&mut viewer, json!({"type": "takeControl"})).await;
            desktop.resize(RESIZED.0, RESIZED.1);
            while next_frame(&mut viewer).await["width"] != RESIZED.0 {}
            carried_out(&mut viewer, pointer("mousePressed", 1)).await;
            carried_out(&mut viewer, pointer("mouseReleased", 0)).await;
        });

        let released = Input::Pointer {
            x: PRESS_AT.0,
            y: PRESS_AT.1,
            buttons: 0,
        };
        assert_eq!(desktop.inputs(), [released]);
    }

    #[test]
    fn pointer_traffic_holds_back_neither_a_clipboard_answer_nor_a_hand_back() {
        let (server, viewer, _) = viewed_desktop();
        let backend = server.server.computers().fake_backend().unwrap();
        backend.on_exec(
            Command::Shell(GET_CLIPBOARD.to_owned()),
            canned(CLIPBOARD_TEXT.as_bytes()),
        );
        let stop = Arc::new(AtomicBool::new(false));

        let read = server.block_on(async {
            let mut viewer = viewer;
            frame_where(&mut viewer, |_| true).await;
            let generation = taken(&mut viewer, json!({"type": "takeControl"})).await;
            let (mut sink, mut heard) = viewer.split();
            let (ask, mut asked) = mpsc::unbounded_channel::<Value>();
            let moved = Message::text(pointer("mouseMoved", 0).to_string());
            let flooding = Arc::clone(&stop);
            let flood = tokio::spawn(async move {
                while !flooding.load(Ordering::Relaxed) {
                    while let Ok(message) = asked.try_recv() {
                        sink.send(Message::text(message.to_string())).await.unwrap();
                    }
                    sink.send(moved.clone()).await.unwrap();
                }
            });
            ask.send(json!({"type": "clipboardRead", "id": READ_ID, "generation": generation}))
                .unwrap();
            let read = told(&mut heard, CLIPBOARD_RESULT).await;
            ask.send(json!({"type": "handBack", "generation": generation}))
                .unwrap();
            unclaimed(&mut heard).await;
            stop.store(true, Ordering::Relaxed);
            let _ = flood.await;
            read
        });

        assert_eq!(read, clipboard_result(READ_ID, CLIPBOARD_TEXT));
    }

    #[test]
    fn a_hand_back_waits_until_the_users_clipboard_write_ended() {
        let (server, mut viewer, _) = viewed_desktop();
        let backend = server.server.computers().fake_backend().unwrap();
        let hanging = CannedExec {
            hangs: true,
            ..CannedExec::default()
        };
        backend.on_exec(Command::Shell(SET_CLIPBOARD.to_owned()), hanging);

        let (killed_by_the_hand_back, written) = server.block_on(async {
            let generation = taken(&mut viewer, json!({"type": "takeControl"})).await;
            let (execs, kills) = (backend.execs(), backend.kills());
            let write = json!({"type": "clipboardWrite", "id": WRITE_ID, "generation": generation, "text": CLIPBOARD_TEXT});
            told_to(&mut viewer, write).await;
            time::timeout(WAIT, async {
                while backend.execs() == execs {
                    time::sleep(EXEC_POLL).await;
                }
            })
            .await
            .unwrap();
            told_to(&mut viewer, json!({"type": "handBack", "generation": generation})).await;
            let written = told(&mut viewer, CLIPBOARD_RESULT).await;
            unclaimed(&mut viewer).await;
            (backend.kills() > kills, written)
        });

        assert!(killed_by_the_hand_back);
        assert_eq!(written["id"], WRITE_ID);
        assert!(written["error"].is_string());
    }

    #[test]
    fn a_malformed_clipboard_call_is_answered_by_its_id() {
        let (server, mut viewer, _) = viewed_desktop();

        let answer = server.block_on(async {
            told_to(
                &mut viewer,
                json!({"type": "clipboardRead", "id": MALFORMED_ID}),
            )
            .await;
            told(&mut viewer, CLIPBOARD_RESULT).await
        });

        assert_eq!(answer["id"], MALFORMED_ID);
        assert!(answer["error"].is_string());
    }

    #[test]
    fn a_clipboard_write_at_the_limit_reaches_the_desktop_however_json_escapes_it() {
        let (server, mut viewer, _) = viewed_desktop();
        let backend = server.server.computers().fake_backend().unwrap();
        backend.on_exec(Command::Shell(SET_CLIPBOARD.to_owned()), canned(b""));
        let text = ESCAPED.to_string().repeat(MAX_CLIPBOARD_BYTES);

        let written = server.block_on(async {
            let generation = taken(&mut viewer, json!({"type": "takeControl"})).await;
            clipboard(&mut viewer, WRITE_ID, generation, Some(&text)).await
        });

        assert_eq!(written["error"], Value::Null);
    }

    #[test]
    fn every_tick_that_changed_the_screen_counts_as_produced_with_the_window_full_or_not() {
        let mut place = Place::default();

        place.noticed(DAMAGE_SEEN_FIRST);
        place.noticed(DAMAGE_SEEN_FIRST);
        place.noticed(DAMAGE_SEEN_NEXT);

        let (interval, _) = place.ladder.tick().unwrap();
        assert_eq!(interval.produced, 1 + DAMAGE_SEEN_NEXT - DAMAGE_SEEN_FIRST);
        assert_eq!(interval.sent, 0);
    }
}
