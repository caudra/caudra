//! The DOM viewer (experimental): a sanitized copy of a tab's DOM for a sandboxed frame. A recorder
//! in an isolated world of the tab sends rrweb batches, the server sanitizes each one, the copy
//! loads what it shows through the viewer's capability, and input comes back aimed at nodes.

mod css;
mod recorder;
mod resources;
mod sanitize;

use std::collections::HashMap;
use std::fmt::Write;
use std::future;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{self, Instant, MissedTickBehavior};

use crate::BrowserError;
use crate::cdp::Event;
use crate::screenshot;
use crate::supervisor::{Hold, Supervisor};
use crate::tabs::{Browser, CAPTURE_DEADLINE, ViewerSession};
use crate::viewer::{
    self, GRAB_FAILED, IME_EVENT, INSERT_TEXT, InputGate, KEY_EVENT, MOUSE_EVENT, Outgoing,
    PAGE_CHANGED, ProjectView, TOUCH_EVENT, Viewport, clipped, key_params,
};
use crate::wire::{
    ClientMessage, DomFallbackReason, DomInputError, DomInputKind, DomTarget, FRAME_FORMAT_VERSION,
    MouseButton, MouseEvent, Owner, RegionHeader, STREAM_PROTOCOL_VERSION, ServerMessage,
    ViewerKind, encode_frame,
};
use recorder::{Caller, Recorder};
use sanitize::{FULL_SNAPSHOT, Sanitizer};

pub use resources::{Capabilities, Capability, MAX_RESOURCE_BYTES, Resource, ResourceError};

/// The largest batch the copy takes. A page over it shows in the screencast.
pub const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
/// How long a document may go without a snapshot once it is ready.
pub const SNAPSHOT_DEADLINE: Duration = Duration::from_secs(5);
/// The canvas, video and frame nodes one viewer paints from captures.
pub const MAX_REGIONS: usize = 16;
const REGION_INTERVAL: Duration = Duration::from_millis(200);
const REGION_QUALITY: u8 = 70;
const MIN_REGION_SIDE: f64 = 2.0;
/// 128 bits: a capability's id, and each of the recorder's names in the page.
const NAME_BYTES: usize = 16;
const NAME_PREFIX: &str = "c";
const NO_RANDOMNESS: &str = "the system gave no random bytes";
const HTML_TYPES: &[&str] = &["text/html", "application/xhtml+xml"];
const NOT_HTML_SCHEMES: &[&str] = &[
    "chrome:",
    "chrome-error:",
    "chrome-extension:",
    "devtools:",
    "view-source:",
];
const DRAG_STEPS: u32 = 5;
/// How long a drag waits for the page to start an HTML drag and drop.
const DRAG_START: Duration = Duration::from_millis(250);
const DRAG_INTERCEPTED: &str = "Input.dragIntercepted";
const INTERCEPT_DRAGS: &str = "Input.setInterceptDrags";
const DRAG_EVENT: &str = "Input.dispatchDragEvent";
const NOT_FOR_DOM: &str = "the DOM viewer takes its input as domInput";
/// A picked element the page no longer has as the copy showed it.
pub const GRAB_CHANGED: &str = "The element changed before it was read. Pick it again.";

/// 128 random bits as hex.
fn random_name() -> Result<String, BrowserError> {
    let mut bytes = [0; NAME_BYTES];
    getrandom::fill(&mut bytes)
        .map_err(|error| BrowserError::Refused(format!("{NO_RANDOMNESS}: {error}")))?;
    let mut name = NAME_PREFIX.to_owned();
    for byte in bytes {
        let _ = write!(name, "{byte:02x}");
    }
    Ok(name)
}

/// What the recorder sends through its binding.
#[derive(Deserialize)]
struct Batch {
    doc: String,
    generation: u32,
    events: Vec<Value>,
}

#[derive(Deserialize)]
struct Point {
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    part: [f64; 4],
}

struct Region {
    header: RegionHeader,
    jpeg: Vec<u8>,
}

/// A capability the resource route finds while the copy that owns it lives.
struct Registered {
    supervisor: Arc<Supervisor>,
    capability: Arc<Capability>,
}

impl Drop for Registered {
    fn drop(&mut self) {
        self.supervisor.capabilities().remove(self.capability.id());
    }
}

/// The copy of the attached tab, until it falls back to the screencast.
struct Mirror {
    recorder: Recorder,
    capability: Registered,
    sanitizer: Sanitizer,
    doc: String,
    generation: u32,
    /// Whether the document navigated to has not sent its snapshot yet.
    awaiting: bool,
    regions: Vec<u32>,
    /// The JPEG each region last sent, so an unchanged one is not sent again.
    shown: HashMap<u32, Vec<u8>>,
}

/// The tab the viewer shows. The copy stops before the session detaches.
struct Attached {
    copy: Option<Mirror>,
    session: ViewerSession,
}

/// One capture round over a copy's regions, which runs beside the viewer's loop.
struct RegionJob {
    caller: Caller,
    browser: Arc<Browser>,
    tab: String,
    session: String,
    doc: String,
    generation: u32,
    nodes: Vec<u32>,
}

impl RegionJob {
    async fn run(self) -> Vec<Region> {
        let mut regions = Vec::new();
        for node in self.nodes {
            let Ok(rect) = self
                .caller
                .call("rect", json!([self.doc, self.generation, node]))
                .await
            else {
                continue;
            };
            let Ok(rect) = serde_json::from_value::<Rect>(rect) else {
                continue;
            };
            if rect.width < MIN_REGION_SIDE || rect.height < MIN_REGION_SIDE {
                continue;
            }
            let clip = json!({ "x": rect.x, "y": rect.y, "width": rect.width, "height": rect.height, "scale": 1 });
            let shot = self
                .browser
                .capture(
                    &self.tab,
                    &self.session,
                    json!({ "format": "jpeg", "quality": REGION_QUALITY, "optimizeForSpeed": true, "clip": clip }),
                    CAPTURE_DEADLINE,
                )
                .await;
            let Ok(shot) = shot else {
                break;
            };
            let Ok(jpeg) = STANDARD.decode(shot["data"].as_str().unwrap_or_default()) else {
                continue;
            };
            regions.push(Region {
                header: RegionHeader {
                    node,
                    doc: self.doc.clone(),
                    generation: self.generation,
                    width: rect.width.round() as u32,
                    height: rect.height.round() as u32,
                    part: rect.part,
                },
                jpeg,
            });
        }
        regions
    }
}

struct DomViewer {
    supervisor: Arc<Supervisor>,
    browser: Arc<Browser>,
    /// The project whose tabs the viewer shows.
    view: ProjectView,
    /// `/api/n/<node>/browser/{project}/dom/res/`, under which the copy's resources are.
    resources: String,
    viewport: Viewport,
    attached: Option<Attached>,
    /// A JavaScript dialog held the tab while the viewer prepared it, so the viewer attaches again
    /// once the dialog closes.
    held: bool,
    /// The client asked for a tab another browser holds.
    moved: bool,
    /// When the copy falls back for want of a snapshot.
    snapshot_due: Option<Instant>,
    capturing: Option<JoinHandle<Vec<Region>>>,
    /// The screenshot under way, which the loop awaits beside its socket.
    shooting: Option<JoinHandle<ServerMessage>>,
    out: mpsc::UnboundedSender<Outgoing>,
    /// The tab list sent last, as sent.
    last_tabs: String,
    gate: InputGate,
}

/// Serves one DOM viewer of `view`'s tabs in `supervisor`'s browser until `incoming` ends, the
/// socket closed, or the project retires the view. `resources` is the path its copy loads
/// resources under.
pub async fn run(
    supervisor: Arc<Supervisor>,
    view: ProjectView,
    mut incoming: mpsc::Receiver<ClientMessage>,
    out: mpsc::UnboundedSender<Outgoing>,
    resources: String,
) {
    let _hold: Hold = supervisor.hold(&view.project);
    let mut events = supervisor.subscribe();
    if view.retired.is_cancelled() {
        return;
    }
    let browser = match supervisor.browser().await {
        Ok(browser) => browser,
        Err(error) => {
            viewer::send(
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
    let mut dom = DomViewer {
        supervisor,
        browser,
        view,
        resources,
        viewport: Viewport::default(),
        attached: None,
        held: false,
        moved: false,
        snapshot_due: None,
        capturing: None,
        shooting: None,
        out,
        last_tabs: String::new(),
        gate: InputGate::default(),
    };
    dom.send(&ServerMessage::Hello {
        protocol: STREAM_PROTOCOL_VERSION,
        frame_format: FRAME_FORMAT_VERSION,
        kind: ViewerKind::Dom,
        devtools: dom.browser.devtools(),
    });
    dom.send_tabs();
    for download in dom.browser.viewer_downloads(&dom.view.project) {
        dom.send(&download);
    }
    let mut regions = time::interval(REGION_INTERVAL);
    regions.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = retired.cancelled() => break,
            () = viewer::tabs_changed(&mut changed) => dom.send_tabs(),
            message = incoming.recv() => match message {
                Some(message) => {
                    dom.take(message).await;
                    if dom.moved {
                        break;
                    }
                }
                None => break,
            },
            opened = dom.gate.opened() => {
                for message in viewer::released(&dom.browser, &dom.out, opened) {
                    if !dom.moved {
                        dom.take(message).await;
                    }
                }
                if dom.moved {
                    break;
                }
            }
            event = next_event(&mut dom.attached) => match event {
                Some(event) => dom.on_cdp(&event),
                None => dom.attached = None,
            },
            event = events.recv() => match event {
                Ok(event) => dom.on_event(&event).await,
                Err(broadcast::error::RecvError::Lagged(_)) => dom.send_tabs(),
                Err(broadcast::error::RecvError::Closed) => break,
            },
            () = until(dom.snapshot_due) => dom.on_snapshot_due(),
            _ = regions.tick() => dom.capture_regions(),
            captured = viewer::finished(&mut dom.capturing) => if let Ok(captured) = captured {
                dom.on_regions(captured);
            },
            shot = viewer::finished(&mut dom.shooting) => if let Ok(shot) = shot {
                dom.send(&shot);
            },
        }
    }
}

async fn next_event(attached: &mut Option<Attached>) -> Option<Event> {
    match attached {
        Some(attached) => attached.session.events.recv().await,
        None => future::pending().await,
    }
}

async fn until(due: Option<Instant>) {
    match due {
        Some(due) => time::sleep_until(due).await,
        None => future::pending().await,
    }
}

/// Whether the main frame `frame` of `Page.getFrameTree` or `Page.frameNavigated` holds a
/// document the copy can show.
fn shows_html(frame: &Value) -> bool {
    let url = frame["url"].as_str().unwrap_or_default();
    let mime = frame["mimeType"].as_str().unwrap_or_default();
    !NOT_HTML_SCHEMES
        .iter()
        .any(|scheme| url.starts_with(scheme))
        && (mime.is_empty() || HTML_TYPES.contains(&mime))
}

async fn point(caller: &Caller, target: &DomTarget, reveal: bool) -> Result<Point, DomInputError> {
    let at = caller
        .call(
            "point",
            json!([
                target.doc,
                target.generation,
                target.node,
                target.fx,
                target.fy,
                reveal
            ]),
        )
        .await?;
    serde_json::from_value(at).map_err(|_| DomInputError::Failed)
}

async fn dispatch_call(
    session: &ViewerSession,
    method: &str,
    params: Value,
) -> Result<(), DomInputError> {
    session
        .call(method, params)
        .await
        .map(drop)
        .map_err(|_| DomInputError::Failed)
}

fn left_button(kind: &str, at: &Point, buttons: u32) -> Value {
    json!({ "type": kind, "x": at.x, "y": at.y, "button": MouseButton::Left, "buttons": buttons, "clickCount": 1 })
}

impl DomViewer {
    fn send(&self, message: &ServerMessage) {
        viewer::send(&self.out, message);
    }

    fn send_tabs(&mut self) {
        self.view.send_tabs(&self.out, &mut self.last_tabs);
    }

    fn tab(&self) -> Option<&str> {
        self.attached
            .as_ref()
            .map(|attached| attached.session.tab())
    }

    fn mirror_mut(&mut self) -> Option<&mut Mirror> {
        self.attached.as_mut()?.copy.as_mut()
    }

    fn fall_back(&mut self, reason: DomFallbackReason) {
        self.send(&ServerMessage::DomFallback { reason });
        if let Some(attached) = &mut self.attached {
            attached.copy = None;
        }
        self.snapshot_due = None;
    }

    /// A JavaScript dialog holds the snapshot as long as the page, so the copy then starts again
    /// once the dialog closes rather than falling back.
    fn on_snapshot_due(&mut self) {
        match self.tab().is_some_and(|tab| self.browser.dialog_open(tab)) {
            true => {
                self.held = true;
                self.snapshot_due = None;
            }
            false => self.fall_back(DomFallbackReason::NoSnapshot),
        }
    }

    async fn attach(&mut self, requested: Option<String>) {
        self.attached = None;
        self.snapshot_due = None;
        self.held = false;
        if viewer::elsewhere(&self.browser, &self.view, requested.as_deref()) {
            self.moved = true;
            return;
        }
        let tab = match viewer::shown_tab(&self.browser, &self.view.project, requested) {
            Ok(Some(tab)) => tab,
            Ok(None) => return,
            Err(error) => {
                return self.send(&ServerMessage::Error {
                    message: error.to_string(),
                });
            }
        };
        let session = match self.browser.attach(&tab).await {
            Ok(session) => session,
            Err(error) => {
                self.send(&ServerMessage::Error {
                    message: error.to_string(),
                });
                return;
            }
        };
        let copy = match self.viewport.apply(&session, &self.out).await {
            true => self.browser.unless_dialog(&tab, self.copy(&session)).await,
            false => None,
        };
        let copy = match copy {
            Some(Ok(mirror)) => {
                self.snapshot_due = Some(Instant::now() + SNAPSHOT_DEADLINE);
                Some(mirror)
            }
            Some(Err(reason)) => {
                self.send(&ServerMessage::DomFallback { reason });
                None
            }
            None => {
                self.held = true;
                None
            }
        };
        self.attached = Some(Attached { copy, session });
    }

    /// Enables `session`'s page and copies it, when it shows HTML.
    async fn copy(&self, session: &ViewerSession) -> Result<Mirror, DomFallbackReason> {
        let _ = session.call("Page.enable", json!({})).await;
        let frame = session
            .call("Page.getFrameTree", json!({}))
            .await
            .map(|tree| tree["frameTree"]["frame"].clone())
            .unwrap_or_default();
        match shows_html(&frame) {
            true => self.mirror(session).await,
            false => Err(DomFallbackReason::NotHtml),
        }
    }

    /// Starts a copy of `session`'s tab under a new capability, which the panel trades for its
    /// frame.
    async fn mirror(&self, session: &ViewerSession) -> Result<Mirror, DomFallbackReason> {
        let failed = |error: BrowserError| {
            tracing::warn!(%error, tab = session.tab(), "the DOM view's recorder did not start");
            DomFallbackReason::RecorderFailed
        };
        let capability = Arc::new(Capability::new(
            random_name().map_err(failed)?,
            Arc::clone(&self.browser),
            session.tab().to_owned(),
            session.id().to_owned(),
            &self.resources,
        ));
        self.supervisor
            .capabilities()
            .insert(Arc::clone(&capability));
        let capability = Registered {
            supervisor: Arc::clone(&self.supervisor),
            capability,
        };
        self.send(&ServerMessage::DomSession {
            capability: capability.capability.id().to_owned(),
        });
        let recorder = Recorder::start(session).await.map_err(failed)?;
        Ok(Mirror {
            recorder,
            sanitizer: Sanitizer::new(capability.capability.table()),
            capability,
            doc: String::new(),
            generation: 0,
            awaiting: true,
            regions: Vec::new(),
            shown: HashMap::new(),
        })
    }

    fn on_cdp(&mut self, event: &Value) {
        let params = &event["params"];
        let method = event["method"].as_str().unwrap_or_default();
        match method {
            "Page.frameNavigated" if params["frame"]["parentId"].is_null() => {
                if !shows_html(&params["frame"]) {
                    if self.mirror_mut().is_some() {
                        self.fall_back(DomFallbackReason::NotHtml);
                    }
                    return;
                }
                if let Some(copy) = self.mirror_mut() {
                    copy.awaiting = true;
                }
                self.snapshot_due = None;
            }
            "Page.domContentEventFired" if self.mirror_mut().is_some_and(|copy| copy.awaiting) => {
                self.snapshot_due = Some(Instant::now() + SNAPSHOT_DEADLINE);
            }
            _ => {}
        }
        let Some(copy) = self.mirror_mut() else {
            return;
        };
        let batch = copy.recorder.on_event(event);
        if method.starts_with("Runtime.executionContext") {
            copy.capability
                .capability
                .set_context(copy.recorder.context());
        }
        if let Some(batch) = batch {
            self.on_batch(&batch);
        }
    }

    fn on_batch(&mut self, payload: &str) {
        if payload.len() > MAX_BATCH_BYTES {
            self.fall_back(DomFallbackReason::TooLarge);
            return;
        }
        let Ok(batch) = serde_json::from_str::<Batch>(payload) else {
            return;
        };
        let Some(copy) = self
            .attached
            .as_mut()
            .and_then(|attached| attached.copy.as_mut())
        else {
            return;
        };
        if batch.doc != copy.doc || batch.generation != copy.generation {
            copy.doc = batch.doc;
            copy.generation = batch.generation;
            copy.regions.clear();
            copy.shown.clear();
        }
        let events = copy.sanitizer.events(batch.events);
        if events.iter().any(|event| event["type"] == FULL_SNAPSHOT) {
            copy.awaiting = false;
            self.snapshot_due = None;
        }
        if events.is_empty() {
            return;
        }
        viewer::send(
            &self.out,
            &ServerMessage::DomBatch {
                doc: copy.doc.clone(),
                generation: copy.generation,
                events,
            },
        );
    }

    async fn on_event(&mut self, event: &ServerMessage) {
        match event {
            ServerMessage::Restarted { .. } => {
                self.send(event);
                self.attached = None;
                self.snapshot_due = None;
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
                        self.attached = None;
                        self.snapshot_due = None;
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
        if viewer::concerns(&self.view.project, self.tab(), event) {
            self.send(event);
        }
    }

    fn capture_regions(&mut self) {
        if self.capturing.is_some() {
            return;
        }
        let Some(attached) = &self.attached else {
            return;
        };
        let Some(copy) = attached
            .copy
            .as_ref()
            .filter(|copy| !copy.regions.is_empty())
        else {
            return;
        };
        let Some(caller) = copy.recorder.caller() else {
            return;
        };
        let job = RegionJob {
            caller,
            browser: Arc::clone(&self.browser),
            tab: attached.session.tab().to_owned(),
            session: attached.session.id().to_owned(),
            doc: copy.doc.clone(),
            generation: copy.generation,
            nodes: copy.regions.clone(),
        };
        self.capturing = Some(tokio::spawn(job.run()));
    }

    fn on_regions(&mut self, regions: Vec<Region>) {
        let Some(copy) = self
            .attached
            .as_mut()
            .and_then(|attached| attached.copy.as_mut())
        else {
            return;
        };
        for Region { header, jpeg } in regions {
            let current = header.doc == copy.doc
                && header.generation == copy.generation
                && copy.regions.contains(&header.node);
            if !current || copy.shown.get(&header.node) == Some(&jpeg) {
                continue;
            }
            let _ = self.out.send(Outgoing::Frame(encode_frame(&header, &jpeg)));
            copy.shown.insert(header.node, jpeg);
        }
    }

    /// Handles `message` now, unless the input gate holds it back.
    async fn take(&mut self, message: ClientMessage) {
        if matches!(message, ClientMessage::Dialog { .. }) {
            viewer::dropped(&self.out, self.gate.discard(), PAGE_CHANGED);
        }
        let (browser, attached) = (&self.browser, &self.attached);
        let take_over = || browser.take_over(attached.as_ref()?.session.tab());
        if let Some(message) = self.gate.admit(message, take_over) {
            self.handle(message).await;
        }
    }

    async fn handle(&mut self, message: ClientMessage) {
        let session = self.attached.as_ref().map(|attached| &attached.session);
        let handled =
            match viewer::control(&self.browser, &self.view, session, &self.out, message).await {
                Ok(Some(message)) => self.dispatch(message).await,
                other => other.map(drop),
            };
        if let Err(error) = handled {
            self.send(&ServerMessage::Error {
                message: error.to_string(),
            });
        }
    }

    async fn dispatch(&mut self, message: ClientMessage) -> Result<(), BrowserError> {
        match message {
            ClientMessage::Attach { id } => self.attach(id).await,
            ClientMessage::SwitchTab { id } => self.attach(Some(id)).await,
            ClientMessage::NewTab { url, incognito } => {
                let id =
                    viewer::open_tab(&self.browser, &self.view, url.as_deref(), incognito).await?;
                self.attach(Some(id)).await;
            }
            ClientMessage::Resize {
                width,
                height,
                dpr,
                mobile,
            } => {
                self.viewport = Viewport::clamped(width, height, dpr, mobile);
                if let Some(attached) = self.attached.as_ref().filter(|_| !self.held) {
                    self.held = !self.viewport.apply(&attached.session, &self.out).await;
                }
            }
            ClientMessage::DomInput { seq, input } => {
                let browser = Arc::clone(&self.browser);
                let tab = self.tab().unwrap_or_default().to_owned();
                let error = match browser.unless_dialog(&tab, self.input(input)).await {
                    Some(done) => done.err(),
                    None => Some(DomInputError::Failed),
                };
                self.send(&ServerMessage::DomInputResult { seq, error });
            }
            ClientMessage::DomRegions { mut nodes } => {
                nodes.truncate(MAX_REGIONS);
                if let Some(copy) = self.mirror_mut() {
                    copy.shown.retain(|node, _| nodes.contains(node));
                    copy.regions = nodes;
                }
            }
            ClientMessage::DomSnapshot => {
                if let Some(caller) = self.caller()
                    && let Some(tab) = self.tab()
                {
                    let snapshot = caller.call("snapshot", json!([]));
                    let _ = self.browser.unless_dialog(tab, snapshot).await;
                }
            }
            ClientMessage::DomGrab { target } => {
                let tab = self.tab().unwrap_or_default();
                let picked = self.browser.unless_dialog(tab, self.grab(&target)).await;
                self.send(&picked.unwrap_or_else(|| viewer::grab_error(GRAB_FAILED.to_owned())));
            }
            ClientMessage::Screenshot { area } => screenshot::start(
                &mut self.shooting,
                self.attached.as_ref().map(|attached| &attached.session),
                area,
                self.viewport.dpr,
            )?,
            ClientMessage::Ack { .. } => {}
            _ => self.send(&ServerMessage::Error {
                message: NOT_FOR_DOM.to_owned(),
            }),
        }
        Ok(())
    }

    /// Finds the page's element behind `target` and reads it as the screencast's grab does.
    async fn grab(&self, target: &DomTarget) -> ServerMessage {
        let (Some(caller), Some(attached)) = (self.caller(), &self.attached) else {
            return viewer::grab_error(GRAB_CHANGED.to_owned());
        };
        let session = &attached.session;
        let object = match caller.element(target).await {
            Ok(object) => object,
            Err(
                DomInputError::Document
                | DomInputError::Generation
                | DomInputError::Stale
                | DomInputError::Detached,
            ) => return viewer::grab_error(GRAB_CHANGED.to_owned()),
            Err(_) => return viewer::grab_error(GRAB_FAILED.to_owned()),
        };
        let described = session
            .call("DOM.describeNode", json!({ "objectId": object }))
            .await;
        session.notify("Runtime.releaseObject", json!({ "objectId": object }));
        match described.map(|reply| reply["node"]["backendNodeId"].as_i64()) {
            Ok(Some(node)) => viewer::grab_node(session, node).await,
            _ => viewer::grab_error(GRAB_FAILED.to_owned()),
        }
    }

    fn caller(&self) -> Option<Caller> {
        self.attached.as_ref()?.copy.as_ref()?.recorder.caller()
    }

    /// Whether `input` may reach the tab: none while the agent controls it, and otherwise a
    /// pointer passing over it or scrolling it claims nothing, and anything else makes the tab
    /// the user's.
    async fn may_input(&self, input: &DomInputKind) -> bool {
        let session = self.attached.as_ref().map(|attached| &attached.session);
        match viewer::passes_over(input) {
            true => self
                .tab()
                .is_some_and(|tab| self.browser.owner(tab) != Some(Owner::Agent)),
            false => viewer::claim_input(&self.browser, session).await.is_some(),
        }
    }

    async fn input(&mut self, input: DomInputKind) -> Result<(), DomInputError> {
        let caller = self.caller().ok_or(DomInputError::Document)?;
        if !self.may_input(&input).await {
            return Err(DomInputError::Blocked);
        }
        let Some(attached) = &self.attached else {
            return Err(DomInputError::Failed);
        };
        let session = &attached.session;
        match input {
            DomInputKind::Mouse {
                target,
                event,
                button,
                buttons,
                click_count,
                modifiers,
            } => {
                let at = point(&caller, &target, event == MouseEvent::Pressed).await?;
                session.notify(
                    MOUSE_EVENT,
                    json!({ "type": event, "x": at.x, "y": at.y, "button": button, "buttons": buttons, "clickCount": click_count, "modifiers": modifiers }),
                );
            }
            DomInputKind::Wheel {
                target,
                dx,
                dy,
                modifiers,
            } => {
                let at = point(&caller, &target, false).await?;
                session.notify(
                    MOUSE_EVENT,
                    json!({ "type": "mouseWheel", "x": at.x, "y": at.y, "deltaX": dx, "deltaY": dy, "modifiers": modifiers }),
                );
            }
            DomInputKind::Scroll { target, left, top } => {
                caller
                    .call(
                        "scrollTo",
                        json!([target.doc, target.generation, target.node, left, top]),
                    )
                    .await?;
            }
            DomInputKind::Value { target, value } => {
                caller
                    .call(
                        "setValue",
                        json!([target.doc, target.generation, target.node, clipped(&value)]),
                    )
                    .await?;
            }
            DomInputKind::Focus { target } => {
                caller
                    .call("focus", json!([target.doc, target.generation, target.node]))
                    .await?;
            }
            DomInputKind::Select {
                target,
                start,
                end,
                direction,
            } => {
                caller
                    .call(
                        "select",
                        json!([
                            target.doc,
                            target.generation,
                            target.node,
                            start,
                            end,
                            direction
                        ]),
                    )
                    .await?;
            }
            DomInputKind::Key(key) => session.notify(KEY_EVENT, key_params(&key)),
            DomInputKind::Text { text } => {
                session.notify(INSERT_TEXT, json!({ "text": clipped(&text) }));
            }
            DomInputKind::Ime {
                text,
                sel_start,
                sel_end,
            } => session.notify(
                IME_EVENT,
                json!({ "text": text, "selectionStart": sel_start, "selectionEnd": sel_end }),
            ),
            DomInputKind::Touch { event, points } => {
                let mut touched = Vec::with_capacity(points.len());
                for touch in points {
                    let at = point(&caller, &touch.target, false).await?;
                    touched.push(json!({ "x": at.x, "y": at.y, "id": touch.id }));
                }
                session.notify(
                    TOUCH_EVENT,
                    json!({ "type": event, "touchPoints": touched, "modifiers": 0 }),
                );
            }
            DomInputKind::Drag { target, to } => {
                let from = point(&caller, &target, true).await?;
                let to = point(&caller, &to, false).await?;
                self.drag(&from, &to).await?;
            }
        }
        Ok(())
    }

    /// Presses at `from`, moves to `to` and releases there. A page that starts an HTML drag and
    /// drop gets it dropped at `to`, which a headless window cannot do by itself.
    async fn drag(&mut self, from: &Point, to: &Point) -> Result<(), DomInputError> {
        let Some(attached) = &mut self.attached else {
            return Err(DomInputError::Failed);
        };
        let intercept = |enabled: bool| json!({ "enabled": enabled });
        dispatch_call(&attached.session, INTERCEPT_DRAGS, intercept(true)).await?;
        dispatch_call(
            &attached.session,
            MOUSE_EVENT,
            left_button("mousePressed", from, 1),
        )
        .await?;
        for step in 1..=DRAG_STEPS {
            let along = f64::from(step) / f64::from(DRAG_STEPS);
            let at = Point {
                x: from.x + (to.x - from.x) * along,
                y: from.y + (to.y - from.y) * along,
            };
            dispatch_call(
                &attached.session,
                MOUSE_EVENT,
                left_button("mouseMoved", &at, 1),
            )
            .await?;
        }
        let mut passed = Vec::new();
        let events = &mut attached.session.events;
        let dragged = time::timeout(DRAG_START, async {
            while let Some(event) = events.recv().await {
                if event["method"] == DRAG_INTERCEPTED {
                    return Some(event["params"]["data"].clone());
                }
                passed.push(event);
            }
            None
        })
        .await
        .ok()
        .flatten();
        if let Some(data) = dragged {
            for kind in ["dragEnter", "dragOver", "drop"] {
                dispatch_call(
                    &attached.session,
                    DRAG_EVENT,
                    json!({ "type": kind, "x": to.x, "y": to.y, "data": data }),
                )
                .await?;
            }
        }
        let released = dispatch_call(
            &attached.session,
            MOUSE_EVENT,
            left_button("mouseReleased", to, 0),
        )
        .await;
        let _ = dispatch_call(&attached.session, INTERCEPT_DRAGS, intercept(false)).await;
        for event in passed {
            self.on_cdp(&event);
        }
        released
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(json!({ "url": "http://a.test/", "mimeType": "text/html" }), true ; "html")]
    #[test_case(json!({ "url": "http://a.test/x.xhtml", "mimeType": "application/xhtml+xml" }), true ; "xhtml")]
    #[test_case(json!({ "url": "about:blank", "mimeType": "" }), true ; "blank")]
    #[test_case(json!({ "url": "http://a.test/x.pdf", "mimeType": "application/pdf" }), false ; "pdf")]
    #[test_case(json!({ "url": "http://a.test/x.png", "mimeType": "image/png" }), false ; "image")]
    #[test_case(json!({ "url": "chrome://version/", "mimeType": "text/html" }), false ; "chrome_page")]
    #[test_case(json!({ "url": "chrome-error://chromewebdata/", "mimeType": "text/html" }), false ; "error_page")]
    #[test_case(json!({ "url": "view-source:http://a.test/", "mimeType": "text/html" }), false ; "view_source")]
    fn only_html_documents_get_a_copy(frame: Value, html: bool) {
        assert_eq!(shows_html(&frame), html);
    }

    #[test]
    fn a_name_holds_128_random_bits() {
        let name = random_name().unwrap();
        assert_eq!(name.len(), NAME_PREFIX.len() + NAME_BYTES * 2);
        assert_ne!(name, random_name().unwrap());
    }
}
