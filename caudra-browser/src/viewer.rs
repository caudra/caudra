//! The screencast viewer: one socket's worth of JPEG frames from Chromium's screencast, sent with
//! a window of unacknowledged frames and a quality ladder, and the socket's input turned into CDP
//! input events on the tab it shows.

use std::collections::VecDeque;
use std::future;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::task::{JoinError, JoinHandle};
use tokio::time;

use crate::BrowserError;
use crate::cdp::Event;
use crate::supervisor::{Hold, Supervisor};
use crate::tabs::{Browser, ViewerSession};
use crate::wire::{
    ClientMessage, FRAME_FORMAT_VERSION, FrameHeader, KeyEvent, MouseEvent, Owner,
    STREAM_PROTOCOL_VERSION, ServerMessage, ViewerKind, encode_frame,
};

/// JPEG quality and scale, best first. The viewer steps down while frames wait for acks.
const LADDER: &[(u8, f64)] = &[(80, 1.0), (70, 1.0), (55, 0.85), (45, 0.7), (35, 0.55)];
/// Frames sent but not yet acknowledged.
const WINDOW: usize = 2;
/// How long the page must stay still before a lowered level sends one full-quality frame.
const SETTLE: Duration = Duration::from_millis(400);
const SETTLE_CHECK: Duration = Duration::from_millis(100);
const STATS_INTERVAL: Duration = Duration::from_secs(1);
const STILL_QUALITY: u8 = 85;
/// Acks needed in one interval before the ladder moves.
const MIN_ACKS_TO_ADAPT: u64 = 5;
/// Good intervals in a row before the ladder climbs a step.
const GOOD_TICKS_TO_CLIMB: u32 = 3;
const RTT_FLOOR_DECAY: f64 = 1.02;
const SLOW_RTT_FACTOR: f64 = 2.0;
const SLOW_RTT_MARGIN_MS: f64 = 40.0;
const GOOD_RTT_FACTOR: f64 = 1.5;
const GOOD_RTT_MARGIN_MS: f64 = 20.0;
const MAX_STREAM_DPR: f64 = 2.0;
const DEFAULT_WIDTH: u32 = 1280;
const DEFAULT_HEIGHT: u32 = 800;
const MIN_SIDE: u32 = 200;
const MAX_SIDE: u32 = 4000;
const MIN_DPR: f64 = 1.0;
const MAX_DPR: f64 = 4.0;
const MAX_TOUCH_POINTS: u32 = 5;
const MAX_INSERT_CHARS: usize = 100_000;
const GRAB_SCRIPT: &str = include_str!("../assets/grab.js");
const BLANK: &str = "about:blank";
const MOUSE_EVENT: &str = "Input.dispatchMouseEvent";

/// What the viewer hands its socket: text JSON, or one binary frame.
#[derive(Debug, PartialEq)]
pub enum Outgoing {
    Text(String),
    Frame(Vec<u8>),
}

struct Frame {
    jpeg: Vec<u8>,
    header: FrameHeader,
    /// Chromium's own frame number, acked once the client drew it. A still has none.
    chromium: Option<i64>,
}

struct Captured {
    tab: String,
    started: Instant,
    shot: Result<Value, BrowserError>,
}

struct InFlight {
    seq: u64,
    sent_at: Instant,
    chromium: Option<i64>,
}

#[derive(Default)]
struct Stats {
    produced: u64,
    sent: u64,
    acked: u64,
    bytes: u64,
    rtt_total: f64,
    rtt_min: Option<f64>,
}

struct Viewport {
    width: u32,
    height: u32,
    dpr: f64,
    mobile: bool,
}

struct Viewer {
    supervisor: Arc<Supervisor>,
    browser: Arc<Browser>,
    session: Option<ViewerSession>,
    viewport: Viewport,
    level: usize,
    good_ticks: u32,
    rtt_floor: f64,
    seq: u64,
    in_flight: VecDeque<InFlight>,
    pending: Option<Frame>,
    last_frame_at: Instant,
    still_sent: bool,
    /// A full-quality capture under way, which the loop awaits beside its socket.
    still: Option<JoinHandle<Captured>>,
    stats: Stats,
    out: mpsc::UnboundedSender<Outgoing>,
}

/// Serves one screencast viewer until `incoming` ends: the socket closed.
pub async fn run(
    supervisor: Arc<Supervisor>,
    mut incoming: mpsc::Receiver<ClientMessage>,
    out: mpsc::UnboundedSender<Outgoing>,
) {
    let _hold: Hold = supervisor.hold();
    let mut events = supervisor.subscribe();
    let browser = match supervisor.browser().await {
        Ok(browser) => browser,
        Err(error) => {
            send(
                &out,
                &ServerMessage::Error {
                    message: error.to_string(),
                },
            );
            return;
        }
    };
    let mut viewer = Viewer {
        supervisor,
        browser,
        session: None,
        viewport: Viewport {
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            dpr: MIN_DPR,
            mobile: false,
        },
        level: 0,
        good_ticks: 0,
        rtt_floor: f64::MAX,
        seq: 0,
        in_flight: VecDeque::new(),
        pending: None,
        last_frame_at: Instant::now(),
        still_sent: true,
        still: None,
        stats: Stats::default(),
        out,
    };
    viewer.send(&ServerMessage::Hello {
        protocol: STREAM_PROTOCOL_VERSION,
        frame_format: FRAME_FORMAT_VERSION,
        kind: ViewerKind::Screencast,
        devtools: viewer.browser.devtools(),
    });
    viewer.send(&viewer.browser.tabs_message());
    let mut stats = time::interval(STATS_INTERVAL);
    let mut settle = time::interval(SETTLE_CHECK);
    loop {
        tokio::select! {
            message = incoming.recv() => match message {
                Some(message) => viewer.handle(message).await,
                None => break,
            },
            event = next_event(&mut viewer.session) => match event {
                Some(event) => viewer.on_cdp(&event).await,
                None => viewer.session = None,
            },
            event = events.recv() => match event {
                Ok(event) => viewer.on_event(&event).await,
                Err(broadcast::error::RecvError::Lagged(_)) => viewer.send(&viewer.browser.tabs_message()),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = stats.tick() => viewer.on_stats().await,
            _ = settle.tick() => viewer.on_settle(),
            captured = finished(&mut viewer.still) => if let Ok(captured) = captured {
                viewer.on_still(captured);
            },
        }
    }
}

async fn next_event(session: &mut Option<ViewerSession>) -> Option<Event> {
    match session {
        Some(session) => session.events.recv().await,
        None => future::pending().await,
    }
}

async fn finished(still: &mut Option<JoinHandle<Captured>>) -> Result<Captured, JoinError> {
    let Some(capture) = still else {
        return future::pending().await;
    };
    let captured = capture.await;
    *still = None;
    captured
}

fn send(out: &mpsc::UnboundedSender<Outgoing>, message: &ServerMessage) {
    if let Ok(text) = serde_json::to_string(message) {
        let _ = out.send(Outgoing::Text(text));
    }
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

impl Viewer {
    fn send(&self, message: &ServerMessage) {
        send(&self.out, message);
    }

    fn tab(&self) -> Option<&str> {
        self.session.as_ref().map(ViewerSession::tab)
    }

    fn send_frame(&mut self, frame: Frame) {
        self.seq += 1;
        let header = FrameHeader {
            seq: self.seq,
            level: self.level,
            ..frame.header
        };
        let bytes = encode_frame(&header, &frame.jpeg);
        self.stats.sent += 1;
        self.stats.bytes += bytes.len() as u64;
        self.in_flight.push_back(InFlight {
            seq: self.seq,
            sent_at: Instant::now(),
            chromium: frame.chromium,
        });
        let _ = self.out.send(Outgoing::Frame(bytes));
    }

    fn ack_chromium(&self, frame: i64) {
        if let Some(session) = &self.session {
            session.notify("Page.screencastFrameAck", json!({ "sessionId": frame }));
        }
    }

    async fn on_cdp(&mut self, event: &Value) {
        let params = &event["params"];
        match event["method"].as_str().unwrap_or_default() {
            "Page.screencastFrame" => {
                let chromium = params["sessionId"].as_i64().unwrap_or_default();
                self.stats.produced += 1;
                self.last_frame_at = Instant::now();
                self.still_sent = false;
                let Ok(jpeg) = STANDARD.decode(params["data"].as_str().unwrap_or_default()) else {
                    self.ack_chromium(chromium);
                    return;
                };
                let metadata = &params["metadata"];
                let frame = Frame {
                    jpeg,
                    header: FrameHeader {
                        seq: 0,
                        ts: metadata["timestamp"].as_f64().unwrap_or_else(now_seconds),
                        width: metadata["deviceWidth"].as_f64().unwrap_or_default() as u32,
                        height: metadata["deviceHeight"].as_f64().unwrap_or_default() as u32,
                        level: self.level,
                        offset_top: metadata["offsetTop"].as_f64().unwrap_or_default(),
                        scroll_x: metadata["scrollOffsetX"].as_f64().unwrap_or_default(),
                        scroll_y: metadata["scrollOffsetY"].as_f64().unwrap_or_default(),
                        still: false,
                    },
                    chromium: Some(chromium),
                };
                if self.in_flight.len() < WINDOW {
                    self.send_frame(frame);
                } else if let Some(dropped) = self.pending.replace(frame)
                    && let Some(chromium) = dropped.chromium
                {
                    self.ack_chromium(chromium);
                }
            }
            "Overlay.inspectNodeRequested" => {
                self.grab(params["backendNodeId"].as_i64().unwrap_or_default())
                    .await;
            }
            _ => {}
        }
    }

    fn on_ack(&mut self, seq: u64) {
        while let Some(front) = self.in_flight.front() {
            if front.seq > seq {
                break;
            }
            let rtt = front.sent_at.elapsed().as_secs_f64() * 1000.0;
            let chromium = front.chromium;
            self.in_flight.pop_front();
            self.stats.acked += 1;
            self.stats.rtt_total += rtt;
            self.stats.rtt_min = Some(self.stats.rtt_min.map_or(rtt, |min| min.min(rtt)));
            if let Some(chromium) = chromium {
                self.ack_chromium(chromium);
            }
        }
        if self.in_flight.len() < WINDOW
            && let Some(frame) = self.pending.take()
        {
            self.send_frame(frame);
        }
    }

    /// Steps the ladder down while acks come back slower than the link's best, and back up after
    /// a few good intervals.
    async fn on_stats(&mut self) {
        let stats = std::mem::take(&mut self.stats);
        if stats.produced == 0 && stats.sent == 0 {
            return;
        }
        let rtt = match stats.acked {
            0 => 0.0,
            acked => stats.rtt_total / acked as f64,
        };
        if let Some(min) = stats.rtt_min {
            self.rtt_floor = (self.rtt_floor * RTT_FLOOR_DECAY).min(min);
        }
        let previous = self.level;
        if stats.acked >= MIN_ACKS_TO_ADAPT {
            if rtt > self.rtt_floor * SLOW_RTT_FACTOR + SLOW_RTT_MARGIN_MS {
                self.level = (self.level + 1).min(LADDER.len() - 1);
                self.good_ticks = 0;
            } else if rtt < self.rtt_floor * GOOD_RTT_FACTOR + GOOD_RTT_MARGIN_MS {
                self.good_ticks += 1;
                if self.good_ticks >= GOOD_TICKS_TO_CLIMB && self.level > 0 {
                    self.level -= 1;
                    self.good_ticks = 0;
                }
            }
        }
        if previous != self.level {
            self.start_screencast().await;
        }
        let (quality, scale) = LADDER[self.level];
        self.send(&ServerMessage::Stats {
            produced: stats.produced,
            sent: stats.sent,
            acked: stats.acked,
            bytes: stats.bytes,
            rtt_ms: rtt,
            level: self.level,
            quality,
            scale,
        });
    }

    /// A lowered level blurs the last frame; once the page stays still, one full-quality capture
    /// replaces it. The capture runs beside the loop, so input and frames keep flowing meanwhile.
    fn on_settle(&mut self) {
        if self.still_sent
            || self.still.is_some()
            || self.level == 0
            || self.last_frame_at.elapsed() < SETTLE
            || !self.in_flight.is_empty()
        {
            return;
        }
        self.still_sent = true;
        let Some(session) = &self.session else {
            return;
        };
        let tab = session.tab().to_owned();
        let started = Instant::now();
        let shot = session.capture(
            json!({ "format": "jpeg", "quality": STILL_QUALITY, "optimizeForSpeed": true }),
        );
        self.still = Some(tokio::spawn(async move {
            Captured {
                tab,
                started,
                shot: shot.await,
            }
        }));
    }

    /// Sends a finished capture, unless the viewer moved to another tab or a newer frame came.
    fn on_still(&mut self, captured: Captured) {
        if self.tab() != Some(captured.tab.as_str()) || self.last_frame_at > captured.started {
            return;
        }
        let Ok(shot) = captured.shot else {
            return;
        };
        let Ok(jpeg) = STANDARD.decode(shot["data"].as_str().unwrap_or_default()) else {
            return;
        };
        let header = FrameHeader {
            seq: 0,
            ts: now_seconds(),
            width: self.viewport.width,
            height: self.viewport.height,
            level: self.level,
            offset_top: 0.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            still: true,
        };
        self.send_frame(Frame {
            jpeg,
            header,
            chromium: None,
        });
    }

    async fn on_event(&mut self, event: &ServerMessage) {
        match event {
            ServerMessage::Restarted { .. } => {
                self.send(event);
                self.session = None;
                match self.supervisor.browser().await {
                    Ok(browser) => {
                        self.browser = browser;
                        self.attach(None).await;
                    }
                    Err(error) => self.send(&ServerMessage::Error {
                        message: error.to_string(),
                    }),
                }
                return;
            }
            ServerMessage::Tabs { tabs, active } => {
                if let Some(shown) = self.tab()
                    && !tabs.iter().any(|tab| tab.id == shown)
                {
                    self.session = None;
                    self.send(&ServerMessage::NeedSwitch { id: active.clone() });
                }
            }
            ServerMessage::Console { tab, .. }
            | ServerMessage::Picker { tab, .. }
            | ServerMessage::Selection { tab, .. }
            | ServerMessage::OwnerBlocked { tab }
                if self.tab() != Some(tab.as_str()) =>
            {
                return;
            }
            _ => {}
        }
        self.send(event);
    }

    async fn attach(&mut self, requested: Option<String>) {
        self.session = None;
        let Some(tab) = requested.or_else(|| self.browser.active()) else {
            return;
        };
        match self.browser.attach(&tab).await {
            Ok(session) => {
                let _ = session.call("Page.enable", json!({})).await;
                self.session = Some(session);
                self.in_flight.clear();
                self.pending = None;
                self.apply_viewport().await;
                self.start_screencast().await;
            }
            Err(error) => self.send(&ServerMessage::Error {
                message: error.to_string(),
            }),
        }
    }

    async fn apply_viewport(&self) {
        let Some(session) = &self.session else {
            return;
        };
        let Viewport {
            width,
            height,
            dpr,
            mobile,
        } = self.viewport;
        let _ = session
            .call(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": width, "height": height, "deviceScaleFactor": dpr, "mobile": mobile }),
            )
            .await;
        let _ = session
            .call(
                "Emulation.setTouchEmulationEnabled",
                json!({ "enabled": mobile, "maxTouchPoints": MAX_TOUCH_POINTS }),
            )
            .await;
        self.send(&ServerMessage::Viewport {
            width,
            height,
            dpr,
            mobile,
        });
    }

    async fn start_screencast(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let (quality, scale) = LADDER[self.level];
        let side =
            |css: u32| (f64::from(css) * self.viewport.dpr.min(MAX_STREAM_DPR) * scale).round();
        let _ = session.call("Page.stopScreencast", json!({})).await;
        let _ = session
            .call(
                "Page.startScreencast",
                json!({ "format": "jpeg", "quality": quality, "maxWidth": side(self.viewport.width), "maxHeight": side(self.viewport.height) }),
            )
            .await;
        self.in_flight.clear();
        self.pending = None;
        self.still_sent = false;
        self.last_frame_at = Instant::now();
    }

    /// Whether this viewer's input may reach its tab: an unclaimed tab becomes the user's, and a
    /// tab the agent drives drops it.
    fn may_input(&self) -> Option<String> {
        let tab = self.tab()?.to_owned();
        match self.browser.claim_for_user(&tab) {
            Ok(()) => Some(tab),
            Err(_) => {
                self.send(&ServerMessage::OwnerBlocked { tab });
                None
            }
        }
    }

    fn input(&self, method: &str, params: Value) {
        if self.may_input().is_some()
            && let Some(session) = &self.session
        {
            session.notify(method, params);
        }
    }

    /// A pointer passing over the page claims nothing, and a tab the agent drives ignores it.
    fn hover(&self, params: Value) {
        if let Some(session) = &self.session
            && self.browser.owner(session.tab()) != Some(Owner::Agent)
        {
            session.notify(MOUSE_EVENT, params);
        }
    }

    async fn handle(&mut self, message: ClientMessage) {
        let failed = match self.dispatch(message).await {
            Ok(()) => return,
            Err(error) => error,
        };
        self.send(&ServerMessage::Error {
            message: failed.to_string(),
        });
    }

    async fn dispatch(&mut self, message: ClientMessage) -> Result<(), BrowserError> {
        match message {
            ClientMessage::Ack { seq } => self.on_ack(seq),
            ClientMessage::Ping { t } => self.send(&ServerMessage::Pong { t }),
            ClientMessage::Attach { id } => self.attach(id).await,
            ClientMessage::SwitchTab { id } => self.attach(Some(id)).await,
            ClientMessage::Resize {
                width,
                height,
                dpr,
                mobile,
            } => {
                self.viewport = Viewport {
                    width: width.clamp(MIN_SIDE, MAX_SIDE),
                    height: height.clamp(MIN_SIDE, MAX_SIDE),
                    dpr: dpr.clamp(MIN_DPR, MAX_DPR),
                    mobile,
                };
                self.apply_viewport().await;
                self.start_screencast().await;
            }
            ClientMessage::NewTab { url } => {
                let id = self
                    .browser
                    .open(url.as_deref().unwrap_or(BLANK), Owner::User)
                    .await?;
                self.attach(Some(id)).await;
            }
            ClientMessage::CloseTab { id } => self.browser.close_tab(&id).await?,
            ClientMessage::TakeControl => {
                if let Some(tab) = self.tab() {
                    self.browser.take_control(tab);
                }
            }
            ClientMessage::Release => {
                if let Some(tab) = self.tab() {
                    self.browser.release(tab);
                }
            }
            ClientMessage::Mouse {
                event,
                x,
                y,
                button,
                buttons,
                click_count,
                modifiers,
            } => {
                let params = json!({ "type": event, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": click_count, "modifiers": modifiers });
                match event {
                    MouseEvent::Moved => self.hover(params),
                    MouseEvent::Pressed | MouseEvent::Released => self.input(MOUSE_EVENT, params),
                }
            }
            ClientMessage::Wheel {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => self.input(
                MOUSE_EVENT,
                json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy, "modifiers": modifiers }),
            ),
            ClientMessage::Key {
                event,
                key,
                code,
                key_code,
                text,
                modifiers,
                location,
                repeat,
                commands,
            } => {
                let kind = match (event, text.is_empty()) {
                    (KeyEvent::KeyUp, _) => "keyUp",
                    (KeyEvent::KeyDown, true) => "rawKeyDown",
                    (KeyEvent::KeyDown, false) => "keyDown",
                };
                let mut params = json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": key_code, "modifiers": modifiers, "location": location, "autoRepeat": repeat });
                if kind == "keyDown" {
                    params["text"] = json!(text);
                    params["unmodifiedText"] = json!(text);
                }
                if !commands.is_empty() {
                    params["commands"] = json!(commands);
                }
                self.input("Input.dispatchKeyEvent", params);
            }
            ClientMessage::Touch { event, points } => self.input(
                "Input.dispatchTouchEvent",
                json!({ "type": event, "touchPoints": points, "modifiers": 0 }),
            ),
            ClientMessage::Ime {
                text,
                sel_start,
                sel_end,
            } => self.input(
                "Input.imeSetComposition",
                json!({ "text": text, "selectionStart": sel_start, "selectionEnd": sel_end }),
            ),
            ClientMessage::InsertText { text } | ClientMessage::Paste { text } => {
                let text: String = text.chars().take(MAX_INSERT_CHARS).collect();
                self.input("Input.insertText", json!({ "text": text }));
            }
            ClientMessage::Navigate { url } => {
                if let Some(tab) = self.may_input() {
                    self.browser.navigate(&tab, &url).await?;
                }
            }
            ClientMessage::Back | ClientMessage::Forward => {
                if let Some(tab) = self.may_input() {
                    let forward = matches!(message, ClientMessage::Forward);
                    self.browser.history_step(&tab, forward).await?;
                }
            }
            ClientMessage::Reload | ClientMessage::Stop => {
                if let Some(tab) = self.may_input() {
                    let method = match message {
                        ClientMessage::Reload => "Page.reload",
                        _ => "Page.stopLoading",
                    };
                    self.browser.page_call(&tab, method).await?;
                }
            }
            ClientMessage::Dialog { accept, text } => {
                if let Some(tab) = self.may_input() {
                    self.browser.answer_dialog(&tab, accept, &text).await?;
                }
            }
            ClientMessage::Files { files } => {
                if let Some(tab) = self.may_input() {
                    self.browser.choose_files(&tab, &files).await?;
                }
            }
            ClientMessage::Pick { index } => {
                if let Some(tab) = self.may_input() {
                    self.browser.pick(&tab, index).await?;
                }
            }
            ClientMessage::Grab { on } => {
                if self.may_input().is_some()
                    && let Some(session) = &self.session
                {
                    let mode = match on {
                        true => "searchForNode",
                        false => "none",
                    };
                    session.call("DOM.enable", json!({})).await?;
                    session.call("Overlay.enable", json!({})).await?;
                    let highlight = json!({
                        "showInfo": true,
                        "showStyles": true,
                        "contentColor": { "r": 111, "g": 168, "b": 220, "a": 0.55 },
                        "paddingColor": { "r": 147, "g": 196, "b": 125, "a": 0.55 },
                        "marginColor": { "r": 246, "g": 178, "b": 107, "a": 0.55 },
                    });
                    session
                        .call(
                            "Overlay.setInspectMode",
                            json!({ "mode": mode, "highlightConfig": highlight }),
                        )
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Reads the element the user picked in grab mode, in the page's main world, where React keeps
    /// its fiber keys.
    async fn grab(&mut self, node: i64) {
        let Some(session) = &self.session else {
            return;
        };
        let _ = session
            .call(
                "Overlay.setInspectMode",
                json!({ "mode": "none", "highlightConfig": {} }),
            )
            .await;
        let picked = async {
            let resolved = session
                .call("DOM.resolveNode", json!({ "backendNodeId": node }))
                .await?;
            let reply = session
                .call(
                    "Runtime.callFunctionOn",
                    json!({ "objectId": resolved["object"]["objectId"], "functionDeclaration": GRAB_SCRIPT, "awaitPromise": true, "returnByValue": true }),
                )
                .await?;
            match reply.get("exceptionDetails") {
                Some(details) => Err(BrowserError::Page(
                    details["exception"]["description"]
                        .as_str()
                        .unwrap_or("grab failed")
                        .to_owned(),
                )),
                None => Ok(reply["result"]["value"].clone()),
            }
        }
        .await;
        self.send(&match picked {
            Ok(payload) => ServerMessage::Grab {
                payload: Some(payload),
                error: None,
            },
            Err(error) => ServerMessage::Grab {
                payload: None,
                error: Some(error.to_string()),
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ladder_only_lowers_quality_and_scale() {
        for step in LADDER.windows(2) {
            assert!(step[1].0 < step[0].0);
            assert!(step[1].1 <= step[0].1);
        }
    }
}
