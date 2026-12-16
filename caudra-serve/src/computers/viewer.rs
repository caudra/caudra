//! A computer's desktop viewer: a socket that streams the screen as the JPEG rectangles that
//! changed, on the browser viewer's quality ladder, and takes the user's pointer and keys while
//! they hold the desktop. The user's first press takes a desktop no one holds, and the agent's
//! input is refused from then until they hand it back.

use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Extension;
use axum::extract::{Path, Request, State};
use axum::response::{IntoResponse, Response};
use caudra_browser::ladder::{Ladder, SETTLE, STATS_INTERVAL, STILL_QUALITY};
use caudra_browser::wire::{
    ClientMessage, FRAME_FORMAT_VERSION, KeyEvent, MouseEvent, encode_frame,
};
use caudra_computer::desktop::DesktopTarget;
use caudra_computer::desktop::control::{Control, Owner};
use caudra_computer::desktop::input::{self, Input};
use caudra_computer::desktop::keys;
use caudra_computer::desktop::screen::{Frame, Rect};
use caudra_computer::desktop::stream;
use caudra_config::LinkService;
use futures_util::StreamExt;
use futures_util::stream::SplitSink;
use http::StatusCode;
use serde::Serialize;
use tokio::sync::watch;
use tokio::task;
use tokio::time::{MissedTickBehavior, interval};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{
    CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode,
};

use super::{ComputerRefusal, ComputerService, GUEST_ROOT, service};
use crate::acp_socket::{Handshake, TOO_MANY_SOCKETS, accept_held, send};
use crate::auth::Principal;
use crate::link::{ChannelPolicy, PolicyAdmission};
use crate::node::NodeState;
use crate::websocket::Socket as Opened;

pub(crate) const DESKTOP_TICKET_PATH: &str = "/computers/{name}/desktop/ticket";
pub(super) const DESKTOP_CONNECT_PATH: &str = "/computers/{name}/desktop/connect";
pub(crate) const DESKTOP_PROTOCOL: &str = "caudra.desktop";
const HANDSHAKE: Handshake = Handshake {
    protocol: DESKTOP_PROTOCOL,
    no_protocol: "Ask for the caudra.desktop subprotocol",
    ticket_refused: "Request a fresh ticket for this computer's desktop",
};
/// Raised whenever a message of the desktop viewer changes shape.
const STREAM_PROTOCOL_VERSION: u32 = 1;
/// How often the viewer looks for a changed screen while the ladder has room for a frame.
const POLL: Duration = Duration::from_millis(60);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest message a viewer sends: a paste.
const MAX_INPUT_BYTES: usize = 256 * 1024;
const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;
/// The wheel's pixels a browser reports for one notch.
const WHEEL_NOTCH: f64 = 100.0;
const NOT_ON_A_DESKTOP: &str = "is not something a desktop viewer does";

type Sink = SplitSink<WebSocketStream<Opened>, Message>;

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
        hold: Option<HoldView<'a>>,
    },
    AgentCursor {
        x: u16,
        y: u16,
        action: &'static str,
    },
    Pong {
        t: f64,
    },
    Error {
        message: String,
    },
}

/// The hold as the browser viewer shows a held tab's.
#[derive(Serialize)]
struct HoldView<'a> {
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
    let closed = accepted.closed;
    tokio::spawn(async move {
        if let Ok(socket) = accepted.upgrading.opened().await {
            let socket =
                WebSocketStream::from_raw_socket(socket, Role::Server, Some(config())).await;
            tokio::select! {
                () = closed.cancelled() => (),
                () = state.stop.cancelled() => (),
                () = view(socket, &service, &target, policy) => (),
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

/// One viewer's stream: the frames on their way, the picture it holds, and the wheel it turned
/// short of a notch.
#[derive(Default)]
struct Viewer {
    ladder: Ladder<()>,
    shown: Option<Frame>,
    changed: Option<Instant>,
    still_due: bool,
    wheel: (f64, f64),
}

/// Serves the viewer until it leaves, the computer stops, or the link's policy revokes it.
async fn view(
    socket: WebSocketStream<Opened>,
    service: &ComputerService,
    target: &DesktopTarget,
    policy: Option<ChannelPolicy>,
) {
    let desktops = service.desktops();
    let controls = desktops.controls();
    let computer = target.computer;
    let (mut sink, mut stream) = socket.split();
    let mut control = controls.watch(computer);
    let closed = control.borrow().closed;
    let hello = Outgoing::Hello {
        protocol: STREAM_PROTOCOL_VERSION,
        frame_format: FRAME_FORMAT_VERSION,
    };
    if !tell(&mut sink, &hello).await || !told_control(&mut sink, &mut control).await {
        return;
    }
    let mut viewer = Viewer::default();
    let mut poll = interval(POLL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut stats = interval(STATS_INTERVAL);
    loop {
        tokio::select! {
            biased;
            reason = revoked(policy.as_ref()) => {
                let close = Message::Close(Some(CloseFrame { code: CloseCode::Policy, reason: reason.into() }));
                let _ = send(&mut sink, close, SEND_TIMEOUT).await;
                return;
            }
            message = stream.next() => {
                let Some(Ok(message)) = message else { return };
                let Message::Text(text) = message else {
                    if matches!(message, Message::Close(_)) { return }
                    continue;
                };
                let answer = match serde_json::from_str::<ClientMessage>(&text) {
                    Ok(message) => viewer.take(message, service, target).await,
                    Err(error) => Some(Outgoing::Error { message: error.to_string() }),
                };
                if let Some(answer) = answer
                    && !tell(&mut sink, &answer).await
                {
                    return;
                }
            }
            changed = control.changed() => {
                if changed.is_err() || control.borrow().closed != closed || !told_control(&mut sink, &mut control).await {
                    return;
                }
            }
            _ = poll.tick(), if viewer.ladder.open() => {
                if let Some(frame) = viewer.next_frame(service, target).await
                    && !send(&mut sink, Message::Binary(frame.into()), SEND_TIMEOUT).await
                {
                    return;
                }
            }
            _ = stats.tick() => {
                if let Some((stats, _)) = viewer.ladder.tick() {
                    let Ok(text) = serde_json::to_string(&stats) else { return };
                    if !send(&mut sink, Message::Text(text.into()), SEND_TIMEOUT).await {
                        return;
                    }
                }
            }
        }
    }
}

async fn revoked(policy: Option<&ChannelPolicy>) -> String {
    match policy {
        Some(policy) => policy.revoked().await,
        None => std::future::pending().await,
    }
}

async fn tell(sink: &mut Sink, message: &Outgoing<'_>) -> bool {
    match serde_json::to_string(message) {
        Ok(text) => send(sink, Message::Text(text.into()), SEND_TIMEOUT).await,
        Err(_) => false,
    }
}

/// Tells the viewer who holds the desktop now, and where the agent's pointer last landed.
async fn told_control(sink: &mut Sink, control: &mut watch::Receiver<Control>) -> bool {
    let (owner, hold, cursor) = {
        let control = control.borrow_and_update();
        let hold = control.hold.clone();
        (control.owner, hold, control.cursor)
    };
    let hold = hold.as_ref().map(|hold| HoldView {
        session: &hold.session,
        title: None,
        reason: hold.reason.as_deref(),
        since: hold.since,
    });
    if !tell(sink, &Outgoing::Control { owner, hold }).await {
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
        message: ClientMessage,
        service: &ComputerService,
        target: &DesktopTarget,
    ) -> Option<Outgoing<'static>> {
        let desktops = service.desktops();
        let controls = desktops.controls();
        let computer = target.computer;
        let screen = self
            .shown
            .as_ref()
            .map(|frame| (frame.geometry.width, frame.geometry.height));
        match message {
            ClientMessage::Ack { seq } => {
                self.ladder.acked(seq);
                None
            }
            ClientMessage::Ping { t } => Some(Outgoing::Pong { t }),
            ClientMessage::TakeControl => {
                controls.take_over(computer);
                None
            }
            ClientMessage::HandBack { note } => {
                controls.hand_back(computer, note);
                None
            }
            ClientMessage::StopWaiting => {
                controls.stop_waiting(computer);
                None
            }
            ClientMessage::Resize { .. } => None,
            message => {
                let (inputs, claims) = match inputs_of(&message, screen?, &mut self.wheel) {
                    Ok(Some(inputs)) => inputs,
                    Ok(None) => return None,
                    Err(message) => return Some(Outgoing::Error { message }),
                };
                if inputs.is_empty() || !controls.user_input(computer, claims) {
                    return None;
                }
                let sent = desktops.send_user(target, inputs).await;
                sent.err().map(|error| Outgoing::Error {
                    message: error.to_string(),
                })
            }
        }
    }

    /// The next frame to send: the part of the screen that changed since the last, or once the
    /// screen stood still after frames of lowered quality, the whole of it at full quality.
    async fn next_frame(
        &mut self,
        service: &ComputerService,
        target: &DesktopTarget,
    ) -> Option<Vec<u8>> {
        let frame = service.desktops().picture(target).await?;
        let (rect, quality, scale, still) = match stream::damage(self.shown.as_ref(), &frame) {
            Some(rect) => {
                self.ladder.produced();
                let (quality, scale) = self.ladder.step();
                self.changed = Some(Instant::now());
                self.still_due = self.ladder.level() > 0;
                (rect, quality, scale, false)
            }
            None if self.still_due
                && self
                    .changed
                    .is_some_and(|changed| changed.elapsed() >= SETTLE) =>
            {
                self.still_due = false;
                (stream::whole(&frame), STILL_QUALITY, 1.0, true)
            }
            None => return None,
        };
        let encoding = frame.clone();
        let area = rect.clone();
        let jpeg = task::spawn_blocking(move || stream::encode(&encoding, &area, scale, quality))
            .await
            .ok()?
            .inspect_err(|error| tracing::debug!(%error, "a desktop frame did not encode"))
            .ok()?;
        let Rect {
            x,
            y,
            width,
            height,
        } = rect;
        let header = FrameHeader {
            seq: self.ladder.next_seq(),
            ts: epoch_millis(),
            width: frame.geometry.width,
            height: frame.geometry.height,
            level: self.ladder.level(),
            still,
            rect: [x, y, width, height],
        };
        let bytes = encode_frame(&header, &jpeg);
        self.ladder.sent(bytes.len(), ());
        self.shown = Some(frame);
        Some(bytes)
    }
}

/// The inputs a viewer's `message` sends a `screen` sized desktop, and whether they reach for it
/// as a press or typing does. None for a message that sends nothing, an error for one no desktop
/// takes.
fn inputs_of(
    message: &ClientMessage,
    (width, height): (u16, u16),
    wheel: &mut (f64, f64),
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
            (vec![Input::Key { keysym, down }], down)
        }
        ClientMessage::InsertText { text } | ClientMessage::Paste { text } => {
            (keys::typed(text).map_err(|error| error.to_string())?, true)
        }
        other => {
            let name = serde_json::to_value(other)
                .ok()
                .and_then(|value| value["type"].as_str().map(str::to_owned))
                .unwrap_or_default();
            return Err(format!("{name} {NOT_ON_A_DESKTOP}"));
        }
    }))
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use caudra_browser::wire::{ClientMessage, KeyEvent, KeyInput, MouseButton, MouseEvent};
    use caudra_computer::desktop::input::Input;
    use test_case::test_case;

    use super::{NOT_ON_A_DESKTOP, inputs_of};

    const SCREEN: (u16, u16) = (1280, 800);
    const LETTER: &str = "a";
    const LETTER_KEYSYM: u32 = 0x61;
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
        ClientMessage::Key(KeyInput {
            event,
            key: LETTER.to_owned(),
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

        let sent = inputs_of(&message, SCREEN, &mut (0.0, 0.0)).unwrap();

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
        let sent = inputs_of(&key(event), SCREEN, &mut (0.0, 0.0)).unwrap();

        let keysym = Input::Key {
            keysym: LETTER_KEYSYM,
            down,
        };
        assert_eq!(sent, Some((vec![keysym], down)));
    }

    #[test]
    fn the_wheel_turns_a_notch_once_it_moved_one() {
        let mut wheel = (0.0, 0.0);
        let turn = |dy| ClientMessage::Wheel {
            x: 0.0,
            y: 0.0,
            dx: 0.0,
            dy,
            modifiers: 0,
        };

        let short = inputs_of(&turn(HALF_NOTCH), SCREEN, &mut wheel).unwrap();
        let turned = inputs_of(&turn(HALF_NOTCH), SCREEN, &mut wheel).unwrap();

        assert_eq!(short, None);
        let (inputs, _) = turned.unwrap();
        assert!(inputs.contains(&Input::Pointer {
            x: 0,
            y: 0,
            buttons: WHEEL_DOWN
        }));
        assert_eq!(wheel, (0.0, 0.0));
    }

    #[test]
    fn a_browser_message_is_refused() {
        let refused = inputs_of(&ClientMessage::Reload, SCREEN, &mut (0.0, 0.0));

        assert_eq!(refused, Err(format!("reload {NOT_ON_A_DESKTOP}")));
    }
}
