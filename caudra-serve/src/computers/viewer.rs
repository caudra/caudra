//! A computer's desktop viewer: a socket that streams the screen as the JPEG bands that changed,
//! on the browser viewer's quality ladder, from the one stream every viewer of the computer
//! shares, and takes the user's pointer and keys while they hold the desktop. The user's first
//! press takes a desktop no one holds, and the agent's input is refused from then until they
//! hand it back.

use std::future::pending;
use std::path::Path as FsPath;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Extension;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::codrive::CoDrive;
use caudra_browser::ladder::{Ladder, SETTLE, STATS_INTERVAL, STILL_QUALITY};
use caudra_browser::wire::{
    ClientMessage, FRAME_FORMAT_VERSION, KeyEvent, MouseEvent, TouchEvent, encode_frame,
};
use caudra_computer::desktop::control::{Control, Owner, epoch_millis};
use caudra_computer::desktop::input::{self, Input};
use caudra_computer::desktop::screen::{Cursor, Rect};
use caudra_computer::desktop::{DesktopTarget, Desktops, keys, stream};
use caudra_config::LinkService;
use caudra_storage::id::ComputerId;
use futures_util::{FutureExt, Sink, StreamExt};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::{
    CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode,
};
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use super::codrive::RunView;
use super::streams::{Stream, Tick};
use super::{ComputerRefusal, ComputerService, GUEST_ROOT, service};
use crate::acp_socket::{Handshake, TOO_MANY_SOCKETS, accept_held, send};
use crate::auth::Principal;
use crate::link::{ChannelPolicy, PolicyAdmission};
use crate::node::NodeState;

pub(crate) const DESKTOP_TICKET_PATH: &str = "/computers/{name}/desktop/ticket";
pub(crate) const DESKTOP_CONNECT_PATH: &str = "/computers/{name}/desktop/connect";
pub(crate) const DESKTOP_PROTOCOL: &str = "caudra.desktop";
const HANDSHAKE: Handshake = Handshake {
    protocol: DESKTOP_PROTOCOL,
    no_protocol: "Ask for the caudra.desktop subprotocol",
    ticket_refused: "Request a fresh ticket for this computer's desktop",
};
/// Raised whenever a message of the desktop viewer changes shape.
const STREAM_PROTOCOL_VERSION: u32 = 4;
/// How often the viewer looks for bands to send while the ladder has room for a frame.
const POLL: Duration = Duration::from_millis(60);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest message a viewer sends: a paste.
const MAX_INPUT_BYTES: usize = 256 * 1024;
/// The bytes a viewer's socket holds unsent before it counts as stalled.
const MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;
/// The wheel's pixels a browser reports for one notch.
const WHEEL_NOTCH: f64 = 100.0;
const FULL_SCALE: f64 = 1.0;
const TYPE_FIELD: &str = "type";
const NOT_ON_A_DESKTOP: &str = "is not something a desktop viewer does";
pub(super) const TOO_MANY_VIEWERS: &str =
    "This desktop streams to as many viewers as it can. Close another viewer of it first.";

/// What a desktop viewer sends: the browser viewer's input, and what only a desktop takes.
#[derive(Deserialize)]
#[serde(untagged)]
enum Incoming {
    Desktop(DesktopMessage),
    Browser(ClientMessage),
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
}

/// What the server tells a desktop viewer, besides frames and the ladder's stats.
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
    /// The run that drives the desktop and its newest step, as the viewer's run bar shows them.
    Run(RunView),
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
    let target = match desktop_of(&service, &name).await {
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
            Some(policy.channel(LinkService::Terminal, FsPath::new(GUEST_ROOT), admitted))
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
) -> Result<DesktopTarget, ComputerRefusal> {
    Ok(service.computers().await?.desktop(name, None).await?)
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_INPUT_BYTES))
        .max_frame_size(Some(MAX_INPUT_BYTES))
        .max_write_buffer_size(MAX_QUEUED_BYTES)
}

/// One viewer's place in the stream: the frames on their way, the bands it was sent, and the
/// keys and wheel the user holds.
#[derive(Default)]
struct Viewer {
    ladder: Ladder<()>,
    /// The tick each band was last sent at, of a screen of `size`.
    sent: Vec<u64>,
    size: Option<(u16, u16)>,
    changed: Option<Instant>,
    still_due: bool,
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
    let mut poll = interval(POLL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut stats = interval(STATS_INTERVAL);
    if told {
        'viewing: loop {
            tokio::select! {
                biased;
                reason = revocation.as_mut() => {
                    close(&mut sink, reason).await;
                    break 'viewing;
                }
                message = messages.next() => {
                    let Some(Ok(message)) = message else { break 'viewing };
                    let Message::Text(text) = message else {
                        if matches!(message, Message::Close(_)) { break 'viewing }
                        continue;
                    };
                    let answer = match serde_json::from_str::<Incoming>(&text) {
                        Ok(message) => viewer.take(message, service, stream, computer).await,
                        Err(error) => Some(Outgoing::Error { message: error.to_string() }),
                    };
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
                _ = poll.tick() => {
                    let Ok(tick) = stream.latest() else { break 'viewing };
                    let Some(tick) = tick else { continue };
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
                _ = stats.tick() => {
                    if let Some((stats, _)) = viewer.ladder.tick() {
                        let Ok(text) = serde_json::to_string(&stats) else { break 'viewing };
                        if !send(&mut sink, Message::Text(text.into()), SEND_TIMEOUT).await {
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
    /// Carries out the viewer's `message`, with what to answer it.
    async fn take(
        &mut self,
        message: Incoming,
        service: &ComputerService,
        stream: &Stream,
        computer: ComputerId,
    ) -> Option<Outgoing<'static>> {
        let desktops = service.desktops();
        let controls = desktops.controls();
        let message = match message {
            Incoming::Desktop(DesktopMessage::HandBack { generation, note }) => {
                controls.hand_back(computer, generation, note);
                return None;
            }
            Incoming::Desktop(DesktopMessage::StopWaiting { hold }) => {
                controls.stop_waiting(computer, hold);
                return None;
            }
            Incoming::Desktop(DesktopMessage::Refresh) => {
                self.sent.clear();
                return None;
            }
            Incoming::Browser(message) => message,
        };
        match message {
            ClientMessage::Ack { seq } => {
                self.ladder.acked(seq);
                None
            }
            ClientMessage::Ping { t } => Some(Outgoing::Pong { t }),
            ClientMessage::Steer { text } => {
                co_drive(service, computer, |codrive| codrive.steer(&text))
            }
            ClientMessage::Pause => co_drive(service, computer, CoDrive::pause),
            ClientMessage::Resume => co_drive(service, computer, CoDrive::resume),
            ClientMessage::Step => co_drive(service, computer, CoDrive::step),
            ClientMessage::EndRun => co_drive(service, computer, CoDrive::release),
            ClientMessage::TakeControl => {
                controls.take_over(computer);
                sent(desktops, stream, computer, Vec::new(), false).await
            }
            ClientMessage::Resize { .. }
            | ClientMessage::Ime { .. }
            | ClientMessage::Touch {
                event: TouchEvent::TouchCancel,
                ..
            } => None,
            message => {
                let (inputs, claims) = match inputs_of(&message, self.size?, &mut self.pressed) {
                    Ok(Some(inputs)) => inputs,
                    Ok(None) => return None,
                    Err(message) => return Some(Outgoing::Error { message }),
                };
                if inputs.is_empty() {
                    return None;
                }
                sent(desktops, stream, computer, inputs, claims).await
            }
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
            .viewed(&tick.target)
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
    /// many runs of them as the ladder has room for, or once the screen stood still after frames
    /// of lowered quality, the whole of it at full quality.
    async fn next_frames(
        &mut self,
        tick: &Tick,
        stream: &Stream,
        desktops: &Desktops,
    ) -> Vec<Vec<u8>> {
        let size = (tick.frame.geometry.width, tick.frame.geometry.height);
        if self.size != Some(size) || self.sent.len() != tick.changed.len() {
            self.size = Some(size);
            self.sent = vec![0; tick.changed.len()];
        }
        let pending: Vec<bool> = tick
            .changed
            .iter()
            .zip(&self.sent)
            .map(|(changed, sent)| changed > sent)
            .collect();
        let mut frames = Vec::new();
        if !pending.contains(&true) {
            if self.still_due
                && self
                    .changed
                    .is_some_and(|changed| changed.elapsed() >= SETTLE)
            {
                self.still_due = false;
                let whole = stream::whole(&tick.frame);
                let still = (STILL_QUALITY, FULL_SCALE);
                frames.extend(
                    self.framed(tick, stream, desktops, whole, still, true)
                        .await,
                );
            }
            return frames;
        }
        self.ladder.produced();
        let step = self.ladder.step();
        for run in stream::runs(&pending, self.ladder.room()) {
            let rect = stream::band_rect(&tick.frame, &run);
            let Some(frame) = self.framed(tick, stream, desktops, rect, step, false).await else {
                break;
            };
            self.sent[run.clone()].copy_from_slice(&tick.changed[run]);
            frames.push(frame);
        }
        self.changed = Some(Instant::now());
        self.still_due = self.ladder.level() > 0;
        frames
    }

    /// `rect` of `tick`'s screen as a frame at `(quality, scale)`, None when the computer's
    /// viewers were sent all they may be for now or it did not encode.
    async fn framed(
        &mut self,
        tick: &Tick,
        stream: &Stream,
        desktops: &Desktops,
        rect: Rect,
        (quality, scale): (u8, f64),
        still: bool,
    ) -> Option<Vec<u8>> {
        if !stream.charge(rect.pixels()) {
            return None;
        }
        let jpeg = tick.encoded(desktops, &rect, quality, scale).await?;
        let Rect {
            x,
            y,
            width,
            height,
        } = rect;
        let header = FrameHeader {
            seq: self.ladder.next_seq(),
            ts: epoch_millis(),
            width: tick.frame.geometry.width,
            height: tick.frame.geometry.height,
            level: self.ladder.level(),
            still,
            rect: [x, y, width, height],
        };
        let bytes = encode_frame(&header, &jpeg);
        self.ladder.sent(bytes.len(), ());
        Some(bytes)
    }
}

/// Sends the user's `inputs` to the desktop the stream shows now, while they hold it, after what
/// the agent left pressed. Input that `claims` takes a desktop no one holds.
async fn sent(
    desktops: &Desktops,
    stream: &Stream,
    computer: ComputerId,
    inputs: Vec<Input>,
    claims: bool,
) -> Option<Outgoing<'static>> {
    let fence = desktops.controls().user_input(computer, claims)?;
    let tick = stream.latest().ok()??;
    let sent = desktops.send_user(&tick.target, inputs, fence).await;
    sent.err().map(|error| Outgoing::Error {
        message: error.to_string(),
    })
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
    use caudra_browser::wire::{ClientMessage, KeyEvent, KeyInput, MouseButton, MouseEvent};
    use caudra_computer::desktop::input::Input;
    use caudra_computer::desktop::keys;
    use test_case::test_case;

    use super::{NOT_ON_A_DESKTOP, Pressed, inputs_of};

    const SCREEN: (u16, u16) = (1280, 800);
    const LETTER: &str = "a";
    const LETTER_KEYSYM: u32 = 0x61;
    const CONTROL: &str = "Control";
    const CONTROL_KEYSYM: u32 = 0xffe3;
    const HALF_NOTCH: f64 = 50.0;
    const WHEEL_DOWN: u8 = 1 << 4;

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
}
