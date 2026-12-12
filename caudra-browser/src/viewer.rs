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
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::{JoinError, JoinHandle};
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::BrowserError;
use crate::cdp::Event;
use crate::codrive::CoDrive;
use crate::origin;
use crate::page_cursor::PageCursor;
use crate::perform::{ACTION_STILL_RUNNING, FENCE_WAIT};
use crate::screenshot;
use crate::supervisor::{Hold, Supervisor};
use crate::tabs::{Browser, Naming, Taken, ViewerSession};
use crate::wire::{
    ClientMessage, DomInputError, DomInputKind, FRAME_FORMAT_VERSION, FrameHeader, KeyEvent,
    KeyInput, MouseEvent, Owner, STREAM_PROTOCOL_VERSION, ServerMessage, ViewerKind, encode_frame,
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
pub(crate) const GRAB_SCRIPT: &str = include_str!("../assets/grab.js");
pub(crate) const GRAB_FAILED: &str = "grab failed";
pub(crate) const BLANK: &str = "about:blank";
pub(crate) const MOUSE_EVENT: &str = "Input.dispatchMouseEvent";
pub(crate) const KEY_EVENT: &str = "Input.dispatchKeyEvent";
pub(crate) const TOUCH_EVENT: &str = "Input.dispatchTouchEvent";
pub(crate) const IME_EVENT: &str = "Input.imeSetComposition";
pub(crate) const INSERT_TEXT: &str = "Input.insertText";
const NOT_FOR_SCREENCAST: &str = "the screencast viewer takes no DOM view messages";
pub const PAGE_CHANGED: &str = "The page changed before your input reached it. Try again";
pub const SWITCHED_PROFILE: &str =
    "The project switched to another browser profile. Reconnect to open tabs there";

/// One project as its viewers see it, across every browser its tabs are in.
#[derive(Clone)]
pub struct ProjectView {
    pub project: String,
    /// Cancelled once the project switches profile: its viewers end and open no more tabs.
    pub retired: CancellationToken,
    /// The project's tabs in every browser, as one [`ServerMessage::Tabs`].
    pub tabs: Arc<dyn Fn() -> ServerMessage + Send + Sync>,
    /// The running browser that holds one of the project's tabs, by its id.
    pub holding: Arc<Holding>,
    /// Moves whenever the tabs of any browser change, which may be the project's in a browser
    /// other than the viewer's own.
    pub tabs_changed: watch::Receiver<u64>,
}

impl ProjectView {
    /// Sends the project's tabs, unless they are what `last` says was sent before.
    pub(crate) fn send_tabs(&self, out: &mpsc::UnboundedSender<Outgoing>, last: &mut String) {
        let Ok(text) = serde_json::to_string(&(self.tabs)()) else {
            return;
        };
        if *last != text {
            let _ = out.send(Outgoing::Text(text.clone()));
            *last = text;
        }
    }
}

/// Returns once `changed` moves, and never once its sender is gone.
pub(crate) async fn tabs_changed(changed: &mut watch::Receiver<u64>) {
    if changed.changed().await.is_err() {
        future::pending::<()>().await;
    }
}

pub type Holding = dyn Fn(&str) -> Option<Arc<Browser>> + Send + Sync;

/// A viewer's input held back in order while the agent's action under way on the tab it took
/// over finishes, so none of it reaches the page before that.
#[derive(Default)]
pub(crate) struct InputGate {
    /// The tab taken over, and how long the input waits for its fence.
    fence: Option<(Taken, time::Instant)>,
    queued: Vec<ClientMessage>,
}

/// What an [`InputGate`] held back once the agent's action finished: the tab, and the input.
type Opened = (Taken, Vec<ClientMessage>);

impl InputGate {
    /// `message` when the viewer may handle it now, else `None` with it queued: input behind
    /// input held back already, or input that takes the tab over while the agent acts on it.
    /// `take_over` makes the shown tab the user's.
    pub(crate) fn admit(
        &mut self,
        message: ClientMessage,
        take_over: impl FnOnce() -> Option<Taken>,
    ) -> Option<ClientMessage> {
        if !ordered(&message) {
            return Some(message);
        }
        if self.fence.is_none() {
            if !takes_over(&message) {
                return Some(message);
            }
            match take_over() {
                Some(taken) if taken.fence.try_lock().is_err() => {
                    self.fence = Some((taken, time::Instant::now() + FENCE_WAIT));
                }
                _ => return Some(message),
            }
        }
        self.queued.push(message);
        None
    }

    /// The input held back so far, which never reaches the page: the user answered a dialog
    /// after it, which may have moved the page on.
    pub(crate) fn discard(&mut self) -> Vec<ClientMessage> {
        std::mem::take(&mut self.queued)
    }

    /// The input held back once the agent's action finished, or `Err` with it when that took
    /// longer than [`FENCE_WAIT`]. Pending while nothing is held back.
    pub(crate) async fn opened(&mut self) -> Result<Opened, Vec<ClientMessage>> {
        let Some((taken, deadline)) = &self.fence else {
            return future::pending().await;
        };
        let opened = time::timeout_at(*deadline, taken.fence.lock())
            .await
            .is_ok();
        let queued = std::mem::take(&mut self.queued);
        match (self.fence.take(), opened) {
            (Some((taken, _)), true) => Ok((taken, queued)),
            _ => Err(queued),
        }
    }
}

/// The input `opened` let through that may reach the page: none when the agent's action took too
/// long or the tab moved to another document meanwhile, which the user hears of.
pub(crate) fn released(
    browser: &Browser,
    out: &mpsc::UnboundedSender<Outgoing>,
    opened: Result<Opened, Vec<ClientMessage>>,
) -> Vec<ClientMessage> {
    match opened {
        Ok((taken, queued)) if browser.shows(&taken) => queued,
        Ok((_, queued)) => {
            dropped(out, queued, PAGE_CHANGED);
            Vec::new()
        }
        Err(queued) => {
            dropped(out, queued, ACTION_STILL_RUNNING);
            Vec::new()
        }
    }
}

/// Tells a viewer's user that their input `dropped` never reached the page, and `why`.
pub(crate) fn dropped(
    out: &mpsc::UnboundedSender<Outgoing>,
    dropped: Vec<ClientMessage>,
    why: &str,
) {
    if dropped.is_empty() {
        return;
    }
    for message in dropped {
        if let ClientMessage::DomInput { seq, .. } = message {
            let error = Some(DomInputError::Blocked);
            send(out, &ServerMessage::DomInputResult { seq, error });
        }
    }
    let message = why.to_owned();
    send(out, &ServerMessage::Error { message });
}

/// Whether `message` reaches the page or changes the tab the viewer shows, so it keeps its place
/// behind input held back. A dialog answer goes at once: the page takes no input while the
/// dialog is open, and the agent's action under way may be the one waiting for the answer.
fn ordered(message: &ClientMessage) -> bool {
    !matches!(
        message,
        ClientMessage::Dialog { .. }
            | ClientMessage::Ack { .. }
            | ClientMessage::Resize { .. }
            | ClientMessage::Ping { .. }
            | ClientMessage::BlockedRequests
            | ClientMessage::CloseTab { .. }
            | ClientMessage::ClearEmulation { .. }
            | ClientMessage::ClearRoutes { .. }
            | ClientMessage::Screenshot { .. }
            | ClientMessage::TakeControl
            | ClientMessage::HandBack { .. }
            | ClientMessage::StopWaiting
            | ClientMessage::Approve { .. }
            | ClientMessage::Reject { .. }
            | ClientMessage::TakeOverApproval { .. }
            | ClientMessage::Steer { .. }
            | ClientMessage::Pause
            | ClientMessage::Resume
            | ClientMessage::Step
            | ClientMessage::DomRegions { .. }
            | ClientMessage::DomSnapshot
            | ClientMessage::DomGrab { .. }
    )
}

/// Whether `message` makes the tab the user's: input on its page, or the toolbar, a picker
/// answer, or files. A pointer passing over the page or scrolling it does not.
fn takes_over(message: &ClientMessage) -> bool {
    page_input(message)
        || matches!(
            message,
            ClientMessage::Navigate { .. }
                | ClientMessage::Back
                | ClientMessage::Forward
                | ClientMessage::Reload
                | ClientMessage::Stop
                | ClientMessage::Pick { .. }
                | ClientMessage::Files { .. }
        )
}

/// Whether `message` is a click, a key, a touch, or text on the page, which takes a tab no one
/// controls but never one the agent controls, as a stray one would.
fn page_input(message: &ClientMessage) -> bool {
    match message {
        ClientMessage::Mouse { event, .. } => *event != MouseEvent::Moved,
        ClientMessage::DomInput { input, .. } => !passes_over(input),
        ClientMessage::Key(_)
        | ClientMessage::Touch { .. }
        | ClientMessage::Ime { .. }
        | ClientMessage::InsertText { .. }
        | ClientMessage::Paste { .. }
        | ClientMessage::Grab { .. } => true,
        _ => false,
    }
}

/// Whether a DOM viewer's `input` only passes over the page or scrolls it, which a tab the agent
/// controls ignores rather than the user taking it over.
pub(crate) fn passes_over(input: &DomInputKind) -> bool {
    matches!(
        input,
        DomInputKind::Mouse {
            event: MouseEvent::Moved,
            ..
        } | DomInputKind::Wheel { .. }
            | DomInputKind::Scroll { .. }
    )
}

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

pub(crate) struct Viewport {
    pub width: u32,
    pub height: u32,
    pub dpr: f64,
    pub mobile: bool,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            dpr: MIN_DPR,
            mobile: false,
        }
    }
}

impl Viewport {
    pub(crate) fn clamped(width: u32, height: u32, dpr: f64, mobile: bool) -> Self {
        Self {
            width: width.clamp(MIN_SIDE, MAX_SIDE),
            height: height.clamp(MIN_SIDE, MAX_SIDE),
            dpr: dpr.clamp(MIN_DPR, MAX_DPR),
            mobile,
        }
    }

    /// Emulates this viewport on `session`'s tab, and tells the viewer. `false` when a JavaScript
    /// dialog held the tab, which leaves the emulation to the viewer's next attach.
    pub(crate) async fn apply(
        &self,
        session: &ViewerSession,
        out: &mpsc::UnboundedSender<Outgoing>,
    ) -> bool {
        let Self {
            width,
            height,
            dpr,
            mobile,
        } = *self;
        let emulate = async {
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
        };
        let emulated = session
            .browser()
            .unless_dialog(session.tab(), emulate)
            .await
            .is_some();
        send(
            out,
            &ServerMessage::Viewport {
                width,
                height,
                dpr,
                mobile,
            },
        );
        emulated
    }
}

struct Viewer {
    supervisor: Arc<Supervisor>,
    browser: Arc<Browser>,
    /// The project whose tabs the viewer shows.
    view: ProjectView,
    session: Option<ViewerSession>,
    /// A JavaScript dialog held the tab while the viewer prepared it, so the viewer attaches again
    /// once the dialog closes.
    held: bool,
    /// The client asked for a tab another browser holds.
    moved: bool,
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
    /// The screenshot under way, which the loop awaits beside its socket.
    shooting: Option<JoinHandle<ServerMessage>>,
    stats: Stats,
    out: mpsc::UnboundedSender<Outgoing>,
    /// The tab list sent last, as sent.
    last_tabs: String,
    gate: InputGate,
    cursor: PageCursor,
}

/// Serves one screencast viewer of `view`'s tabs in `supervisor`'s browser until `incoming` ends,
/// the socket closed, or the project retires the view.
pub async fn run(
    supervisor: Arc<Supervisor>,
    view: ProjectView,
    mut incoming: mpsc::Receiver<ClientMessage>,
    out: mpsc::UnboundedSender<Outgoing>,
) {
    let _hold: Hold = supervisor.hold(&view.project);
    let mut events = supervisor.subscribe();
    if view.retired.is_cancelled() {
        return;
    }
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
    let retired = view.retired.clone();
    let mut changed = view.tabs_changed.clone();
    let mut viewer = Viewer {
        supervisor,
        browser,
        view,
        session: None,
        held: false,
        moved: false,
        viewport: Viewport::default(),
        level: 0,
        good_ticks: 0,
        rtt_floor: f64::MAX,
        seq: 0,
        in_flight: VecDeque::new(),
        pending: None,
        last_frame_at: Instant::now(),
        still_sent: true,
        still: None,
        shooting: None,
        stats: Stats::default(),
        out,
        last_tabs: String::new(),
        gate: InputGate::default(),
        cursor: PageCursor::default(),
    };
    viewer.send(&ServerMessage::Hello {
        protocol: STREAM_PROTOCOL_VERSION,
        frame_format: FRAME_FORMAT_VERSION,
        kind: ViewerKind::Screencast,
        devtools: viewer.browser.devtools(),
    });
    viewer.send_tabs();
    for download in viewer.browser.viewer_downloads(&viewer.view.project) {
        viewer.send(&download);
    }
    let mut stats = time::interval(STATS_INTERVAL);
    let mut settle = time::interval(SETTLE_CHECK);
    loop {
        tokio::select! {
            () = retired.cancelled() => break,
            () = tabs_changed(&mut changed) => viewer.send_tabs(),
            message = incoming.recv() => match message {
                Some(message) => {
                    viewer.take(message).await;
                    if viewer.moved {
                        break;
                    }
                }
                None => break,
            },
            opened = viewer.gate.opened() => {
                for message in released(&viewer.browser, &viewer.out, opened) {
                    if !viewer.moved {
                        viewer.take(message).await;
                    }
                }
                if viewer.moved {
                    break;
                }
            }
            event = next_event(&mut viewer.session) => match event {
                Some(event) => viewer.on_cdp(&event).await,
                None => viewer.session = None,
            },
            event = events.recv() => match event {
                Ok(event) => viewer.on_event(&event).await,
                Err(broadcast::error::RecvError::Lagged(_)) => viewer.send_tabs(),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = stats.tick() => viewer.on_stats().await,
            _ = settle.tick() => viewer.on_settle(),
            captured = finished(&mut viewer.still) => if let Ok(captured) = captured {
                viewer.on_still(captured);
            },
            shot = finished(&mut viewer.shooting) => if let Ok(shot) = shot {
                viewer.send(&shot);
            },
            found = viewer.cursor.read_done() => viewer.on_cursor(found),
        }
    }
}

pub(crate) async fn next_event(session: &mut Option<ViewerSession>) -> Option<Event> {
    match session {
        Some(session) => session.events.recv().await,
        None => future::pending().await,
    }
}

/// The outcome of `job` once it ends, and never while there is none.
pub(crate) async fn finished<T>(job: &mut Option<JoinHandle<T>>) -> Result<T, JoinError> {
    let Some(running) = job else {
        return future::pending().await;
    };
    let outcome = running.await;
    *job = None;
    outcome
}

pub(crate) fn send(out: &mpsc::UnboundedSender<Outgoing>, message: &ServerMessage) {
    if let Ok(text) = serde_json::to_string(message) {
        let _ = out.send(Outgoing::Text(text));
    }
}

/// The tab of `session` once input from its viewer may reach it, which makes the tab the user's:
/// `None` when it is gone.
pub(crate) async fn claim(browser: &Browser, session: Option<&ViewerSession>) -> Option<String> {
    let tab = session?.tab().to_owned();
    browser.claim_for_user(&tab).await.ok().map(|()| tab)
}

/// The tab of `session` once input the user gave its page may reach it: `None` when it is gone,
/// or the agent controls it, which only an explicit take-over hands the user.
pub(crate) async fn claim_input(
    browser: &Browser,
    session: Option<&ViewerSession>,
) -> Option<String> {
    let tab = session?.tab().to_owned();
    browser.claim_for_input(&tab).await.ok().map(|()| tab)
}

/// Whether a viewer of project `project` showing `shown` passes `event` on: news of another tab
/// or project stays back, and the tab list goes as the viewer's own project's.
pub(crate) fn concerns(project: &str, shown: Option<&str>, event: &ServerMessage) -> bool {
    match event {
        ServerMessage::Tabs { .. } => false,
        ServerMessage::Download {
            project: started, ..
        } => started == project,
        ServerMessage::Console { tab, .. }
        | ServerMessage::Picker { tab, .. }
        | ServerMessage::Selection { tab, .. }
        | ServerMessage::AgentCursor { tab, .. }
        | ServerMessage::RunStep { tab, .. } => shown == Some(tab.as_str()),
        _ => true,
    }
}

/// Opens `url` in a new tab of `view`'s project the user owns, unless the project switched
/// profile, before or while the tab opened.
pub(crate) async fn open_tab(
    browser: &Arc<Browser>,
    view: &ProjectView,
    url: Option<&str>,
    incognito: bool,
) -> Result<String, BrowserError> {
    let switched = || BrowserError::Refused(SWITCHED_PROFILE.to_owned());
    if view.retired.is_cancelled() {
        return Err(switched());
    }
    let id = browser
        .open(
            url.unwrap_or(BLANK),
            Owner::User,
            &view.project,
            incognito,
            Naming::Words,
        )
        .await?;
    if view.retired.is_cancelled() {
        browser.close_tab(&id).await?;
        return Err(switched());
    }
    Ok(id)
}

/// Whether `requested` is one of `view`'s project's tabs in a browser other than `browser`. The
/// viewer then ends, so its client connects again to the browser that holds it.
pub(crate) fn elsewhere(browser: &Browser, view: &ProjectView, requested: Option<&str>) -> bool {
    requested.is_some_and(|id| !browser.belongs(id, &view.project) && (view.holding)(id).is_some())
}

/// The tab a viewer of project `project` shows: `requested` when it is one of the project's, else
/// the project's active tab.
pub(crate) fn shown_tab(
    browser: &Browser,
    project: &str,
    requested: Option<String>,
) -> Result<Option<String>, BrowserError> {
    match requested {
        Some(id) if browser.belongs(&id, project) => Ok(Some(id)),
        Some(id) => Err(BrowserError::NoTab(id)),
        None => Ok(browser.active(project)),
    }
}

/// Handles what every viewer kind of `view`'s project does alike: a message about `session`'s
/// tab rather than how the viewer shows it. Any other message comes back.
pub(crate) async fn control(
    browser: &Arc<Browser>,
    view: &ProjectView,
    session: Option<&ViewerSession>,
    out: &mpsc::UnboundedSender<Outgoing>,
    message: ClientMessage,
) -> Result<Option<ClientMessage>, BrowserError> {
    let claimed = || claim(browser, session);
    match message {
        ClientMessage::Ping { t } => send(out, &ServerMessage::Pong { t }),
        ClientMessage::BlockedRequests => {
            if let Some(session) = session {
                let tab = session.tab().to_owned();
                let requests = browser.blocked_requests(&tab);
                send(out, &ServerMessage::BlockedRequests { tab, requests });
            }
        }
        ClientMessage::CloseTab { id } => holding(view, &id)?.close_tab(&id).await?,
        ClientMessage::ClearEmulation { id } => holding(view, &id)?.clear_emulation(&id).await?,
        ClientMessage::ClearRoutes { id } => holding(view, &id)?.clear_routes(&id).await?,
        ClientMessage::TakeControl => {
            if let Some(session) = session {
                browser.take_over(session.tab());
            }
        }
        ClientMessage::HandBack { note } => {
            if let Some(session) = session {
                browser.hand_back(session.tab(), note)?;
            }
        }
        ClientMessage::StopWaiting => {
            if let Some(session) = session {
                browser.stop_waiting(session.tab())?;
            }
        }
        ClientMessage::Approve { approval } => {
            if let Some(session) = session {
                browser.approve(session.tab(), &approval)?;
            }
        }
        ClientMessage::Reject { approval, note } => {
            if let Some(session) = session {
                browser.reject(session.tab(), &approval, note)?;
            }
        }
        ClientMessage::TakeOverApproval { approval } => {
            if let Some(session) = session {
                browser.take_over_approval(session.tab(), &approval)?;
            }
        }
        ClientMessage::Steer { text } => steer(browser, session, |codrive| codrive.steer(&text))?,
        ClientMessage::Pause => steer(browser, session, CoDrive::pause)?,
        ClientMessage::Resume => steer(browser, session, CoDrive::resume)?,
        ClientMessage::Step => steer(browser, session, CoDrive::step)?,
        ClientMessage::InsertText { text } | ClientMessage::Paste { text } => {
            if claim_input(browser, session).await.is_some()
                && let Some(session) = session
            {
                session.notify(INSERT_TEXT, json!({ "text": clipped(&text) }));
            }
        }
        ClientMessage::Navigate { url } => {
            if let Some(tab) = claimed().await {
                browser.navigate(&tab, &url).await?;
            }
        }
        ClientMessage::Back | ClientMessage::Forward => {
            if let Some(tab) = claimed().await {
                let forward = matches!(message, ClientMessage::Forward);
                browser.history_step(&tab, forward).await?;
            }
        }
        ClientMessage::Reload | ClientMessage::Stop => {
            if let Some(tab) = claimed().await {
                let method = match message {
                    ClientMessage::Reload => "Page.reload",
                    _ => "Page.stopLoading",
                };
                browser.page_call(&tab, method).await?;
            }
        }
        // The agent's action under way waits for the dialog, so the answer never waits for it.
        ClientMessage::Dialog { id, accept, text } => {
            if let Some(session) = session {
                browser
                    .answer_user_dialog(session.tab(), id, accept, &text)
                    .await?;
            }
        }
        ClientMessage::Files { files } => {
            if let Some(tab) = claimed().await {
                browser.choose_files(&tab, &files).await?;
            }
        }
        ClientMessage::Pick { index } => {
            if let Some(tab) = claimed().await {
                browser.pick(&tab, index).await?;
            }
        }
        message => return Ok(Some(message)),
    }
    Ok(None)
}

/// The running browser that holds tab `id` of `view`'s project.
fn holding(view: &ProjectView, id: &str) -> Result<Arc<Browser>, BrowserError> {
    (view.holding)(id).ok_or_else(|| BrowserError::NoTab(id.to_owned()))
}

/// Changes how the run that drives `session`'s tab goes on, as the user asked.
fn steer(
    browser: &Browser,
    session: Option<&ViewerSession>,
    change: impl FnOnce(&mut CoDrive) -> Result<(), &'static str>,
) -> Result<(), BrowserError> {
    let Some(session) = session else {
        return Ok(());
    };
    browser
        .co_drive(session.tab(), change)?
        .map_err(|refusal| BrowserError::Refused(refusal.to_owned()))
}

/// `text` cut to the most a viewer may insert at once.
pub(crate) fn clipped(text: &str) -> String {
    text.chars().take(MAX_INSERT_CHARS).collect()
}

/// `Input.dispatchKeyEvent`'s parameters for `key`: a press with text types it.
pub(crate) fn key_params(key: &KeyInput) -> Value {
    let kind = match (key.event, key.text.is_empty()) {
        (KeyEvent::KeyUp, _) => "keyUp",
        (KeyEvent::KeyDown, true) => "rawKeyDown",
        (KeyEvent::KeyDown, false) => "keyDown",
    };
    let mut params = json!({ "type": kind, "key": key.key, "code": key.code, "windowsVirtualKeyCode": key.key_code, "modifiers": key.modifiers, "location": key.location, "autoRepeat": key.repeat });
    if kind == "keyDown" {
        params["text"] = json!(key.text);
        params["unmodifiedText"] = json!(key.text);
    }
    if !key.commands.is_empty() {
        params["commands"] = json!(key.commands);
    }
    params
}

pub(crate) fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

impl Viewer {
    fn send(&self, message: &ServerMessage) {
        send(&self.out, message);
    }

    fn send_tabs(&mut self) {
        self.view.send_tabs(&self.out, &mut self.last_tabs);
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
            ServerMessage::Tabs { .. } => {
                self.send_tabs();
                if let Some(shown) = self.tab().map(str::to_owned) {
                    if !self.browser.has_tab(&shown) {
                        self.session = None;
                        self.send(&ServerMessage::NeedSwitch {
                            id: self.browser.active(&self.view.project),
                        });
                    } else if self.held && !self.browser.dialog_open(&shown) {
                        self.attach(Some(shown)).await;
                    }
                }
            }
            _ => {}
        }
        if concerns(&self.view.project, self.tab(), event) {
            self.send(event);
        }
    }

    fn on_cursor(&mut self, found: Option<&'static str>) {
        let Some(session) = &self.session else {
            return;
        };
        if let Some(cursor) = self.cursor.changed(session, found) {
            self.send(&ServerMessage::Cursor {
                tab: session.tab().to_owned(),
                cursor: cursor.to_owned(),
            });
        }
    }

    async fn attach(&mut self, requested: Option<String>) {
        self.session = None;
        self.held = false;
        self.cursor.reset();
        if elsewhere(&self.browser, &self.view, requested.as_deref()) {
            self.moved = true;
            return;
        }
        let tab = match shown_tab(&self.browser, &self.view.project, requested) {
            Ok(Some(tab)) => tab,
            Ok(None) => return,
            Err(error) => {
                return self.send(&ServerMessage::Error {
                    message: error.to_string(),
                });
            }
        };
        match self.browser.attach(&tab).await {
            Ok(session) => {
                let applied = self.viewport.apply(&session, &self.out).await;
                let enabled = self
                    .browser
                    .unless_dialog(&tab, session.call("Page.enable", json!({})))
                    .await;
                self.held = !applied || enabled.is_none();
                self.session = Some(session);
                self.start_screencast().await;
            }
            Err(error) => self.send(&ServerMessage::Error {
                message: error.to_string(),
            }),
        }
    }

    async fn start_screencast(&mut self) {
        let Some(session) = self.session.as_ref().filter(|_| !self.held) else {
            return;
        };
        let (quality, scale) = LADDER[self.level];
        let side =
            |css: u32| (f64::from(css) * self.viewport.dpr.min(MAX_STREAM_DPR) * scale).round();
        let restart = async {
            let _ = session.call("Page.stopScreencast", json!({})).await;
            let _ = session
                .call(
                    "Page.startScreencast",
                    json!({ "format": "jpeg", "quality": quality, "maxWidth": side(self.viewport.width), "maxHeight": side(self.viewport.height) }),
                )
                .await;
        };
        self.held = self
            .browser
            .unless_dialog(session.tab(), restart)
            .await
            .is_none();
        self.in_flight.clear();
        self.pending = None;
        self.still_sent = false;
        self.last_frame_at = Instant::now();
    }

    async fn may_input(&self) -> Option<String> {
        claim_input(&self.browser, self.session.as_ref()).await
    }

    /// Whether the input reached the page.
    async fn input(&self, method: &str, params: Value) -> bool {
        if self.may_input().await.is_none() {
            return false;
        }
        self.session
            .as_ref()
            .inspect(|session| session.notify(method, params))
            .is_some()
    }

    /// A pointer passing over the page or scrolling it claims nothing, and a tab the agent drives
    /// ignores it. Whether it reached the page.
    fn hover(&self, params: Value) -> bool {
        self.session
            .as_ref()
            .filter(|session| self.browser.owner(session.tab()) != Some(Owner::Agent))
            .inspect(|session| session.notify(MOUSE_EVENT, params))
            .is_some()
    }

    /// Handles `message` now, unless the input gate holds it back.
    async fn take(&mut self, message: ClientMessage) {
        if matches!(message, ClientMessage::Dialog { .. }) {
            dropped(&self.out, self.gate.discard(), PAGE_CHANGED);
        }
        let (browser, session) = (&self.browser, &self.session);
        let page = page_input(&message);
        let take_over = || {
            let tab = session.as_ref()?.tab();
            match page {
                true => browser.take_over_for_input(tab),
                false => browser.take_over(tab),
            }
        };
        if let Some(message) = self.gate.admit(message, take_over) {
            self.handle(message).await;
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
        let Some(message) = control(
            &self.browser,
            &self.view,
            self.session.as_ref(),
            &self.out,
            message,
        )
        .await?
        else {
            return Ok(());
        };
        match message {
            ClientMessage::Ack { seq } => self.on_ack(seq),
            ClientMessage::Attach { id } => self.attach(id).await,
            ClientMessage::SwitchTab { id } => self.attach(Some(id)).await,
            ClientMessage::Resize {
                width,
                height,
                dpr,
                mobile,
            } => {
                self.viewport = Viewport::clamped(width, height, dpr, mobile);
                if let Some(session) = self.session.as_ref().filter(|_| !self.held) {
                    self.held = !self.viewport.apply(session, &self.out).await;
                }
                self.start_screencast().await;
            }
            ClientMessage::NewTab { url, incognito } => {
                let id = open_tab(&self.browser, &self.view, url.as_deref(), incognito).await?;
                self.attach(Some(id)).await;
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
                let reached = match event {
                    MouseEvent::Moved => self.hover(params),
                    MouseEvent::Pressed | MouseEvent::Released => {
                        self.input(MOUSE_EVENT, params).await
                    }
                };
                if reached && let Some(session) = &self.session {
                    self.cursor.moved(session, x, y);
                }
            }
            ClientMessage::Wheel {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => {
                self.hover(
                    json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy, "modifiers": modifiers }),
                );
            }
            ClientMessage::Key(key) => {
                self.input(KEY_EVENT, key_params(&key)).await;
            }
            ClientMessage::Touch { event, points } => {
                self.input(
                    TOUCH_EVENT,
                    json!({ "type": event, "touchPoints": points, "modifiers": 0 }),
                )
                .await;
            }
            ClientMessage::Ime {
                text,
                sel_start,
                sel_end,
            } => {
                self.input(
                    IME_EVENT,
                    json!({ "text": text, "selectionStart": sel_start, "selectionEnd": sel_end }),
                )
                .await;
            }
            ClientMessage::Grab { on } => {
                if self.may_input().await.is_some()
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
            ClientMessage::Screenshot { area } => screenshot::start(
                &mut self.shooting,
                self.session.as_ref(),
                area,
                self.viewport.dpr,
            )?,
            _ => self.send(&ServerMessage::Error {
                message: NOT_FOR_SCREENCAST.to_owned(),
            }),
        }
        Ok(())
    }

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
        self.send(&grab_node(session, node).await);
    }
}

/// Reads the element the user picked in grab mode, in the page's main world, where frameworks
/// keep their own keys, and then where it comes from in the page's source.
pub(crate) async fn grab_node(session: &ViewerSession, backend_node: i64) -> ServerMessage {
    let picked = async {
        let resolved = session
            .call("DOM.resolveNode", json!({ "backendNodeId": backend_node }))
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
                    .unwrap_or(GRAB_FAILED)
                    .to_owned(),
            )),
            None => Ok(reply["result"]["value"].clone()),
        }
    }
    .await;
    match picked {
        Ok(mut payload) => {
            origin::describe(session.browser(), session.tab(), backend_node, &mut payload).await;
            ServerMessage::Grab {
                payload: Some(payload),
                error: None,
            }
        }
        Err(error) => grab_error(error.to_string()),
    }
}

pub(crate) fn grab_error(error: String) -> ServerMessage {
    ServerMessage::Grab {
        payload: None,
        error: Some(error),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use test_case::test_case;
    use tokio::sync::Mutex as AsyncMutex;
    use tokio::time;

    use super::{FENCE_WAIT, InputGate, LADDER, Taken, concerns, takes_over};
    use crate::codrive::StepStatus;
    use crate::wire::{
        ClientMessage, DomInputKind, DomTarget, Download, DownloadState, MouseButton, MouseEvent,
        ServerMessage,
    };

    fn mouse(event: MouseEvent) -> ClientMessage {
        ClientMessage::Mouse {
            event,
            x: 1.0,
            y: 1.0,
            button: MouseButton::Left,
            buttons: 1,
            click_count: 1,
            modifiers: 0,
        }
    }

    fn wheel() -> ClientMessage {
        ClientMessage::Wheel {
            x: 1.0,
            y: 1.0,
            dx: 0.0,
            dy: 100.0,
            modifiers: 0,
        }
    }

    fn dom_scroll() -> ClientMessage {
        ClientMessage::DomInput {
            seq: 1,
            input: DomInputKind::Scroll {
                target: DomTarget {
                    doc: "d".to_owned(),
                    generation: 1,
                    node: 1,
                    fx: 0.5,
                    fy: 0.5,
                },
                left: 0.0,
                top: 100.0,
            },
        }
    }

    const PING: ClientMessage = ClientMessage::Ping { t: 1.0 };

    fn untouched() -> Option<Taken> {
        panic!("only input that takes the tab over takes it")
    }

    fn taken(fence: &Arc<AsyncMutex<()>>) -> Option<Taken> {
        Some(Taken {
            fence: Arc::clone(fence),
            tab: SHOWN.to_owned(),
            document: String::new(),
        })
    }

    fn answer() -> ClientMessage {
        ClientMessage::Dialog {
            id: 1,
            accept: true,
            text: String::new(),
        }
    }

    #[test_case(mouse(MouseEvent::Pressed), true ; "a_click")]
    #[test_case(ClientMessage::Reload, true ; "the_toolbar")]
    #[test_case(mouse(MouseEvent::Moved), false ; "a_hover")]
    #[test_case(wheel(), false ; "a_wheel")]
    #[test_case(dom_scroll(), false ; "a_dom_scroll")]
    fn only_deliberate_input_takes_a_tab_over(message: ClientMessage, taken: bool) {
        assert_eq!(takes_over(&message), taken);
    }

    #[tokio::test(start_paused = true)]
    async fn input_that_takes_a_tab_over_waits_in_order_for_the_agents_action() {
        let fence = Arc::new(AsyncMutex::new(()));
        let acting = Arc::clone(&fence).lock_owned().await;
        let mut gate = InputGate::default();

        let click = gate.admit(mouse(MouseEvent::Pressed), || taken(&fence));
        let scroll = gate.admit(wheel(), untouched);
        let ping = gate.admit(PING, untouched);
        drop(acting);
        let opened = gate.opened().await.map(|(_, queued)| queued);

        assert_eq!((click, scroll, ping), (None, None, Some(PING)));
        assert_eq!(opened, Ok(vec![mouse(MouseEvent::Pressed), wheel()]));
    }

    #[tokio::test(start_paused = true)]
    async fn input_the_agents_action_outlasts_never_reaches_the_page() {
        let fence = Arc::new(AsyncMutex::new(()));
        let _acting = fence.lock().await;
        let mut gate = InputGate::default();
        let started = time::Instant::now();

        gate.admit(mouse(MouseEvent::Pressed), || taken(&fence));
        let opened = gate.opened().await.map(|(_, queued)| queued);

        assert_eq!(opened, Err(vec![mouse(MouseEvent::Pressed)]));
        assert!(started.elapsed() >= FENCE_WAIT);
        assert_eq!(gate.admit(wheel(), untouched), Some(wheel()));
    }

    #[tokio::test]
    async fn a_dialog_answer_goes_ahead_of_input_the_agents_action_holds_back() {
        let fence = Arc::new(AsyncMutex::new(()));
        let _acting = fence.lock().await;
        let mut gate = InputGate::default();

        let click = gate.admit(mouse(MouseEvent::Pressed), || taken(&fence));
        let answered = gate.admit(answer(), untouched);

        assert_eq!((click, answered), (None, Some(answer())));
    }

    #[tokio::test(start_paused = true)]
    async fn input_held_back_before_a_dialog_answer_never_reaches_the_page() {
        let fence = Arc::new(AsyncMutex::new(()));
        let acting = Arc::clone(&fence).lock_owned().await;
        let mut gate = InputGate::default();

        gate.admit(mouse(MouseEvent::Pressed), || taken(&fence));
        let discarded = gate.discard();
        gate.admit(wheel(), untouched);
        drop(acting);
        let opened = gate.opened().await.map(|(_, queued)| queued);

        assert_eq!(discarded, vec![mouse(MouseEvent::Pressed)]);
        assert_eq!(opened, Ok(vec![wheel()]));
    }

    #[test]
    fn input_on_a_tab_no_action_holds_goes_at_once() {
        let fence = Arc::new(AsyncMutex::new(()));
        let mut gate = InputGate::default();

        let click = gate.admit(mouse(MouseEvent::Pressed), || taken(&fence));

        assert_eq!(click, Some(mouse(MouseEvent::Pressed)));
    }

    const PROJECT: &str = "p1";
    const OTHER_PROJECT: &str = "p2";
    const SHOWN: &str = "t1";
    const OTHER_TAB: &str = "t2";

    fn download(project: &str) -> ServerMessage {
        ServerMessage::Download {
            download: Download {
                guid: "d1".to_owned(),
                url: String::new(),
                name: String::new(),
                state: DownloadState::InProgress,
                bytes: None,
            },
            path: None,
            project: project.to_owned(),
        }
    }

    fn cursor(tab: &str) -> ServerMessage {
        ServerMessage::AgentCursor {
            tab: tab.to_owned(),
            x: 0.0,
            y: 0.0,
            action: String::new(),
        }
    }

    fn run_step(tab: &str) -> ServerMessage {
        ServerMessage::RunStep {
            tab: tab.to_owned(),
            run: "brn_sign-up".to_owned(),
            op: None,
            target: None,
            top: Vec::new(),
            status: StepStatus::Acting,
        }
    }

    #[test_case(download(PROJECT), true ; "its_own_projects_download")]
    #[test_case(run_step(SHOWN), true ; "a_run_step_on_the_shown_tab")]
    #[test_case(run_step(OTHER_TAB), false ; "a_run_step_on_another_tab")]
    #[test_case(download(OTHER_PROJECT), false ; "another_projects_download")]
    #[test_case(cursor(SHOWN), true ; "the_agent_cursor_on_the_shown_tab")]
    #[test_case(cursor(OTHER_TAB), false ; "the_agent_cursor_on_another_tab")]
    fn a_viewer_hears_only_of_its_own_project_and_tab(event: ServerMessage, heard: bool) {
        assert_eq!(concerns(PROJECT, Some(SHOWN), &event), heard);
    }

    #[test]
    fn the_ladder_only_lowers_quality_and_scale() {
        for step in LADDER.windows(2) {
            assert!(step[1].0 < step[0].0);
            assert!(step[1].1 <= step[0].1);
        }
    }
}
