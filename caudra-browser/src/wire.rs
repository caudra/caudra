//! What a viewer socket carries. The server sends text JSON [`ServerMessage`]s and binary frames
//! ([`encode_frame`]); the client sends text JSON [`ClientMessage`]s.

use std::path::PathBuf;

use caudra_config::browser::FilterList;
use caudra_storage::id::SpaceId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::codrive::{Driving, Likely, StepStatus};
use crate::discover::{Flavor, Found};
use crate::emulation::Emulation;
use crate::extensions::Extension;
use crate::observe::Op;
use crate::routes::RouteSummary;

/// The JSON messages both ways. Raise it when a message changes shape or meaning.
pub const STREAM_PROTOCOL_VERSION: u32 = 15;
/// The binary frame layout: `u32` big-endian header length, JSON [`FrameHeader`], JPEG bytes.
pub const FRAME_FORMAT_VERSION: u32 = 1;
const HEADER_LENGTH_BYTES: usize = 4;
/// The CSS cursor keywords a [`ServerMessage::Cursor`] carries, and the only ones.
pub const CURSOR_KEYWORDS: &[&str] = &[
    "auto",
    "default",
    "none",
    "context-menu",
    "help",
    "pointer",
    "progress",
    "wait",
    "cell",
    "crosshair",
    "text",
    "vertical-text",
    "alias",
    "copy",
    "move",
    "no-drop",
    "not-allowed",
    "grab",
    "grabbing",
    "all-scroll",
    "col-resize",
    "row-resize",
    "n-resize",
    "e-resize",
    "s-resize",
    "w-resize",
    "ne-resize",
    "nw-resize",
    "se-resize",
    "sw-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "zoom-in",
    "zoom-out",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Owner {
    Unclaimed,
    User,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabSummary {
    pub id: String,
    pub url: String,
    pub title: String,
    pub loading: bool,
    /// A `data:` URL, so the UI never loads it from the page's origin.
    pub favicon: Option<String>,
    pub owner: Owner,
    /// The tab keeps its cookies and storage in a throwaway context of its own.
    pub incognito: bool,
    pub active: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub dialog: Option<Dialog>,
    pub file_chooser: Option<FileChooser>,
    /// The run that drives the tab, which the user can pause, step and steer.
    pub driving: Option<Driving>,
    /// Requests the tab's filter lists and policies blocked since its page loaded.
    pub blocked: u64,
    /// The user took the tab from a session that waits for them to hand it back.
    pub hold: Option<TabHold>,
    /// An op the agent waits for the user to approve before it runs.
    pub approval: Option<TabApproval>,
    /// What the agent emulates on the tab while it controls it, `None` when nothing.
    pub emulating: Option<Emulation>,
    /// The agent's routes of the tab's requests, oldest first, which stay through the user's
    /// takeover.
    pub routes: Vec<RouteSummary>,
}

/// An op on a tab the agent asked the user to approve, which runs only once they do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabApproval {
    pub id: String,
    /// The session that asked, which waits for the answer.
    pub session: String,
    /// The session's title, when the server knows the session.
    pub title: Option<String>,
    pub reason: String,
    pub op: ApprovalOp,
    /// The label of the element the op works on, `None` for an op on the page; for a `reveal`,
    /// the request's method and URL, its secrets masked.
    pub label: Option<String>,
    pub role: Option<String>,
    /// What the op types, chooses or presses, as typed but clipped, and `None` for a sensitive
    /// field.
    pub value: Option<String>,
    /// Whether `value` stops short of what the op types.
    pub clipped: bool,
    /// Where the element was in view when the agent asked: `x`, `y`, width and height in CSS
    /// pixels of the viewport.
    pub rect: Option<[i64; 4]>,
    /// When the agent asked, in milliseconds since the Unix epoch.
    pub since: u64,
}

/// What an approval does once the user approves it: an op on the page, or one of the browser's
/// own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ApprovalOp {
    Page(Op),
    Browser(BrowserOp),
}

/// What an approval does in the browser rather than on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserOp {
    /// Shows the agent one request with the secrets it otherwise sees masked.
    Reveal,
}

/// The user's hold of a tab, while the session that used it waits for the hand-back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabHold {
    pub session: String,
    /// The session's title, when the server knows the session.
    pub title: Option<String>,
    /// Why the agent asked for the handoff, when it did.
    pub reason: Option<String>,
    /// When the user took the tab, in milliseconds since the Unix epoch.
    pub since: u64,
}

/// A JavaScript dialog the page opened, which pauses it until answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Dialog {
    /// Numbers the dialog, so an answer meant for one that closed reaches no other.
    pub id: u64,
    /// `alert`, `confirm`, `prompt` or `beforeunload`.
    pub kind: String,
    pub message: String,
    pub default_prompt: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChooser {
    /// `selectSingle` or `selectMultiple`.
    pub mode: String,
    /// The session of the document that opened it, the tab's own or a frame's.
    #[serde(skip)]
    pub session: String,
    #[serde(skip)]
    pub backend_node_id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleEntry {
    /// `log`, `info`, `warning`, `error`, `debug` or `result`.
    pub level: String,
    pub text: String,
    pub url: Option<String>,
    pub ts: f64,
}

/// A request a tab's policies blocked: what it asked for, as what, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedRequest {
    pub url: String,
    /// Chromium's resource type, such as `Script` or `Image`.
    pub resource: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DownloadState {
    InProgress,
    Completed,
    Canceled,
    /// Its incognito context closed, which deleted the file.
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Download {
    pub guid: String,
    pub url: String,
    pub name: String,
    pub state: DownloadState,
    pub bytes: Option<u64>,
}

/// A `<select>` the user clicked: Chromium draws its popup outside the screencast, so the UI draws
/// these options and answers with [`ClientMessage::Pick`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Picker {
    pub selected: i64,
    /// `x`, `y`, width and height in page CSS pixels.
    pub rect: [f64; 4],
    pub options: Vec<PickerOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerOption {
    pub label: String,
    pub disabled: bool,
    pub group: Option<String>,
}

/// The part of the shown page a [`ClientMessage::Screenshot`] takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ShotArea {
    Visible,
    /// The whole page, up to [`crate::render::MAX_FULL_PAGE_HEIGHT`] CSS pixels tall.
    Full,
    /// A rectangle of the viewport, in viewport CSS pixels.
    Region {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
}

/// A screenshot of the shown page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shot {
    /// `image/png`, or `image/jpeg` for a page too large as a PNG.
    pub mime: String,
    /// Base64 of the image.
    pub data: String,
    pub width: u32,
    pub height: u32,
    /// Image pixels per CSS pixel.
    pub scale: f64,
    /// The captured part of the page in document CSS pixels: `x`, `y`, width and height.
    pub clip: [f64; 4],
}

/// How a viewer shows its tab. Each kind is a socket of its own, and every kind counts as watching
/// the tab it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ViewerKind {
    /// JPEG frames from Chromium's screencast, with input sent back as CDP input events.
    #[default]
    Screencast,
    /// Experimental: a sanitized copy of the page's DOM for a sandboxed frame, with input sent
    /// back aimed at nodes.
    Dom,
}

/// A node of the copy a DOM viewer sent, and a point inside its box as fractions of its width
/// and height.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DomTarget {
    pub doc: String,
    pub generation: u32,
    pub node: u32,
    #[serde(default = "middle")]
    pub fx: f64,
    #[serde(default = "middle")]
    pub fy: f64,
}

fn middle() -> f64 {
    0.5
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DomTouchPoint {
    pub target: DomTarget,
    #[serde(default)]
    pub id: u32,
}

/// What a DOM viewer's input does, aimed at a node where it needs one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum DomInputKind {
    Mouse {
        target: DomTarget,
        event: MouseEvent,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        buttons: u32,
        #[serde(default)]
        click_count: u32,
        #[serde(default)]
        modifiers: u32,
    },
    Wheel {
        target: DomTarget,
        dx: f64,
        dy: f64,
        #[serde(default)]
        modifiers: u32,
    },
    /// Scrolls the node, or the document for the document node, to this offset.
    Scroll {
        target: DomTarget,
        left: f64,
        top: f64,
    },
    /// Sets an input's, a textarea's or a select's value, as a native picker in the copy chose.
    Value {
        target: DomTarget,
        value: String,
    },
    Focus {
        target: DomTarget,
    },
    Select {
        target: DomTarget,
        start: u32,
        end: u32,
        #[serde(default)]
        direction: Option<String>,
    },
    Key(KeyInput),
    Text {
        text: String,
    },
    Ime {
        text: String,
        sel_start: u32,
        sel_end: u32,
    },
    /// Presses on `target`, moves to `to` and releases there, as an HTML drag and drop when the
    /// page starts one.
    Drag {
        target: DomTarget,
        to: DomTarget,
    },
    /// Touch events as the screencast viewer sends them, each point aimed at a node.
    Touch {
        event: TouchEvent,
        points: Vec<DomTouchPoint>,
    },
}

/// Why a DOM viewer's input did not reach the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DomInputError {
    /// The page shows another document now.
    Document,
    /// The document took a fresh snapshot, which numbered its nodes anew.
    Generation,
    /// The node is gone from the page.
    Stale,
    /// The node has no element to aim at.
    Detached,
    NotFormControl,
    /// The agent controls the tab.
    Blocked,
    /// The browser did not answer.
    Failed,
}

/// Why a DOM viewer cannot show its tab, so the panel shows the screencast instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DomFallbackReason {
    /// A batch over [`crate::dom::MAX_BATCH_BYTES`].
    TooLarge,
    /// No snapshot came within [`crate::dom::SNAPSHOT_DEADLINE`] of opening or navigating.
    NoSnapshot,
    /// The page is no HTML document, such as a PDF or a `chrome://` page.
    NotHtml,
    RecorderFailed,
}

/// The header of a DOM viewer's binary frame: a JPEG of the part of a canvas, video or frame
/// node the copy cannot draw itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionHeader {
    pub node: u32,
    pub doc: String,
    pub generation: u32,
    /// The captured part's size in page CSS pixels.
    pub width: u32,
    pub height: u32,
    /// The captured part of the node's box as fractions of it: left, top, right, bottom.
    pub part: [f64; 4],
}

/// The body of `POST /api/n/<node>/browser/{project}/dom/frame-ticket`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DomFrameTicketRequest {
    pub capability: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomFrameTicketReply {
    /// The frame document, relative to the server, which works once within 30 seconds. Load it in
    /// an iframe sandboxed with `allow-scripts` alone.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ServerMessage {
    Hello {
        protocol: u32,
        frame_format: u32,
        kind: ViewerKind,
        /// Whether this browser ships Chrome's DevTools frontend.
        devtools: bool,
    },
    Tabs {
        tabs: Vec<TabSummary>,
        active: Option<String>,
    },
    Viewport {
        width: u32,
        height: u32,
        dpr: f64,
        mobile: bool,
    },
    Console {
        tab: String,
        entry: ConsoleEntry,
    },
    /// The latest requests the shown tab's policies blocked since its page loaded, oldest first,
    /// answering a [`ClientMessage::BlockedRequests`].
    BlockedRequests {
        tab: String,
        requests: Vec<BlockedRequest>,
    },
    Picker {
        tab: String,
        picker: Picker,
    },
    /// The page's selected text, for the client's copy event.
    Selection {
        tab: String,
        text: String,
    },
    Download {
        download: Download,
        /// Where a finished download lies on the server, for the user to copy; never the agent's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<PathBuf>,
        /// The project whose tab started it, which only that project's viewers hear of.
        #[serde(skip)]
        project: String,
    },
    /// Where the agent is about to act, in page CSS pixels.
    AgentCursor {
        tab: String,
        x: f64,
        y: f64,
        action: String,
    },
    /// The page's own mouse cursor under the screencast viewer's pointer, one of
    /// [`CURSOR_KEYWORDS`].
    Cursor {
        tab: String,
        cursor: String,
    },
    /// One decision of the run that drives the tab: the op it takes, the element it acts on in
    /// page CSS pixels, and the likeliest actions it weighed.
    RunStep {
        tab: String,
        run: String,
        op: Option<String>,
        target: Option<[f64; 4]>,
        top: Vec<Likely>,
        status: StepStatus,
    },
    /// The tab this viewer showed is gone; show `id`, the active one, instead.
    NeedSwitch {
        id: Option<String>,
    },
    Stats {
        produced: u64,
        sent: u64,
        acked: u64,
        bytes: u64,
        rtt_ms: f64,
        level: usize,
        quality: u8,
        scale: f64,
    },
    /// The element the user picked in grab mode. `payload` comes from the page: untrusted.
    Grab {
        payload: Option<Value>,
        error: Option<String>,
    },
    /// The answer to a [`ClientMessage::Screenshot`]. `context` describes the elements in the
    /// shot and comes from the page: untrusted. It is `None` when the page did not answer.
    Screenshot {
        tab: String,
        area: ShotArea,
        shot: Option<Shot>,
        context: Option<Value>,
        error: Option<String>,
    },
    /// Chromium stopped and started again; tabs reopened by URL.
    Restarted {
        reason: String,
    },
    /// A DOM viewer attached to a tab: trade `capability` for the frame with
    /// [`DomFrameTicketRequest`]. Each attach has a new one, and the old one stops working.
    DomSession {
        capability: String,
    },
    /// Sanitized rrweb events of document `doc`, whose node ids hold until `generation` changes.
    DomBatch {
        doc: String,
        generation: u32,
        events: Vec<Value>,
    },
    DomInputResult {
        seq: u64,
        error: Option<DomInputError>,
    },
    DomFallback {
        reason: DomFallbackReason,
    },
    Pong {
        t: f64,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseEvent {
    #[serde(rename = "mousePressed")]
    Pressed,
    #[serde(rename = "mouseReleased")]
    Released,
    #[serde(rename = "mouseMoved")]
    Moved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    None,
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyEvent {
    KeyDown,
    KeyUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TouchEvent {
    TouchStart,
    TouchMove,
    TouchEnd,
    TouchCancel,
}

/// A key press or release, sent to the focused element of either viewer's tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyInput {
    pub event: KeyEvent,
    pub key: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub key_code: u32,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub modifiers: u32,
    #[serde(default)]
    pub location: u32,
    #[serde(default)]
    pub repeat: bool,
    /// Editing commands such as `selectAll`, which a headless page does not derive from keys.
    #[serde(default)]
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TouchPoint {
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub id: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadFile {
    pub name: String,
    /// Base64 of the file's bytes.
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ClientMessage {
    /// The client drew frame `seq` and every one before it.
    Ack {
        seq: u64,
    },
    /// Show tab `id`, or the active tab.
    Attach {
        #[serde(default)]
        id: Option<String>,
    },
    Resize {
        width: u32,
        height: u32,
        dpr: f64,
        #[serde(default)]
        mobile: bool,
    },
    Mouse {
        event: MouseEvent,
        x: f64,
        y: f64,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        buttons: u32,
        #[serde(default)]
        click_count: u32,
        #[serde(default)]
        modifiers: u32,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        #[serde(default)]
        modifiers: u32,
    },
    Key(KeyInput),
    Touch {
        event: TouchEvent,
        points: Vec<TouchPoint>,
    },
    /// An IME composition in progress.
    Ime {
        text: String,
        sel_start: u32,
        sel_end: u32,
    },
    InsertText {
        text: String,
    },
    Paste {
        text: String,
    },
    Navigate {
        url: String,
    },
    Back,
    Forward,
    Reload,
    Stop,
    NewTab {
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        incognito: bool,
    },
    CloseTab {
        id: String,
    },
    /// Clears what the agent emulates on tab `id`.
    ClearEmulation {
        id: String,
    },
    /// Removes every route the agent added to tab `id`.
    ClearRoutes {
        id: String,
    },
    SwitchTab {
        id: String,
    },
    /// Grab mode: hovering highlights, a click picks an element instead of reaching the page.
    Grab {
        on: bool,
    },
    /// Captures `area` of the shown page, with the elements in it. Reads the tab without
    /// claiming it, so it works while the agent drives the tab.
    Screenshot {
        area: ShotArea,
    },
    /// The option the user chose in the [`Picker`].
    Pick {
        index: i64,
    },
    /// Answers the tab's open [`Dialog`] `id`, unless it closed.
    Dialog {
        id: u64,
        accept: bool,
        #[serde(default)]
        text: String,
    },
    /// Answers the tab's open [`FileChooser`].
    Files {
        files: Vec<UploadFile>,
    },
    TakeControl,
    /// Asks for the requests the shown tab's policies blocked, which needs no control of the tab.
    BlockedRequests,
    /// Gives the tab back, waking the session that waits for it with the user's `note`.
    HandBack {
        #[serde(default)]
        note: Option<String>,
    },
    /// Keeps the tab and tells the session that waits for it to stop using it.
    StopWaiting,
    /// Runs the op of approval `approval` as the agent's.
    Approve {
        approval: String,
    },
    /// Refuses the op of approval `approval`, telling the agent why in `note`.
    Reject {
        approval: String,
        #[serde(default)]
        note: Option<String>,
    },
    /// Takes the tab over to do the op of approval `approval` by hand: the agent waits for the
    /// hand-back.
    TakeOverApproval {
        approval: String,
    },
    /// Text the run that drives the tab reads as guidance before its next step.
    Steer {
        text: String,
    },
    /// Holds the run that drives the tab before its next action.
    Pause,
    /// Lets the run go on, out of a pause or past what it waited for the user for.
    Resume,
    /// Lets one step of the run through, then pauses it.
    Step,
    /// Ends the run that drives a computer's desktop: its next look finds it no longer drives it.
    EndRun,
    Ping {
        t: f64,
    },
    /// A DOM viewer's input, answered by a [`ServerMessage::DomInputResult`] with the same `seq`.
    DomInput {
        seq: u64,
        input: DomInputKind,
    },
    /// The canvas, video and frame nodes a DOM viewer paints from captures, at most
    /// [`crate::dom::MAX_REGIONS`].
    DomRegions {
        nodes: Vec<u32>,
    },
    /// Asks a DOM viewer for a fresh full snapshot.
    DomSnapshot,
    /// The element a DOM viewer's user picked, answered by a [`ServerMessage::Grab`]. Reading it
    /// sends the page no input, so it needs no control of the tab.
    DomGrab {
        target: DomTarget,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameHeader {
    pub seq: u64,
    /// Chromium's capture time, seconds since the epoch.
    pub ts: f64,
    pub width: u32,
    pub height: u32,
    pub level: usize,
    pub offset_top: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
    /// A full-quality capture sent once the page went still. Acked like any frame.
    pub still: bool,
}

/// How a viewer trades sharpness for bandwidth: the ladder's own choice, its best step, or a
/// low one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Picture {
    #[default]
    Auto,
    Sharp,
    DataSaver,
}

/// How a frame's image is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    #[default]
    Jpeg,
    Png,
}

/// The body of `POST /api/n/<node>/browser/{project}/devtools-ticket`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DevtoolsTicketRequest {
    pub tab: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevtoolsTicketReply {
    /// The frontend page, relative to the server. Load it in an iframe sandboxed without
    /// `allow-same-origin`, after `?ws=<host><socket>` names the socket.
    pub frontend: String,
    /// The socket path, which the single-use ticket is part of.
    pub socket: String,
}

/// `GET /api/n/<node>/browser/{project}/status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStatus {
    pub executable: Option<Found>,
    /// Why no browser can start, with how to install one.
    pub missing: Option<String>,
    /// Why the browser does not start: Chromium's sandbox cannot run, and
    /// `[browser] allow_unsandboxed` is off.
    pub refused: Option<String>,
    /// Why Chromium runs without its sandbox, which `[browser] allow_unsandboxed` permits.
    pub unsandboxed: Option<String>,
    pub running: bool,
    pub devtools: bool,
    /// The named profile the project uses, `None` while it uses its own.
    pub profile: Option<String>,
    /// The filter lists of the profile the project uses: its own follows `[browser]
    /// filter_lists`.
    pub filter_lists: Vec<FilterList>,
    /// The unpacked extensions of the profile the project uses: its own follows `[browser]
    /// extensions`.
    pub extensions: Vec<Extension>,
    pub tabs: Vec<TabSummary>,
    pub install: InstallProgress,
}

/// A named profile, as `GET /api/n/<node>/browser/profiles` lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileView {
    pub name: String,
    pub created_ms: u64,
    pub running: bool,
    /// The projects that use it.
    pub projects: Vec<String>,
    pub filter_lists: Vec<FilterList>,
    pub extensions: Vec<Extension>,
}

/// A running browser, as `GET /api/n/<node>/browser/running` lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningBrowser {
    /// The profile it runs with, by which `DELETE /api/n/<node>/browser/running/{name}` stops it.
    pub profile: String,
    /// The projects that use the profile or have tabs open in it.
    pub projects: Vec<RunningProject>,
    pub pid: Option<u32>,
    /// What its processes hold that no other process shares, `None` where the system does not
    /// tell.
    pub memory_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningProject {
    pub id: String,
    /// `None` once the project is not listed any more.
    pub name: Option<String>,
    pub tabs: usize,
}

/// The body of `PUT /api/n/<node>/browser/profiles/{name}/filters`: the named profile's lists, in
/// the order they apply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetFilterLists {
    pub filter_lists: Vec<FilterList>,
}

/// The body of `PUT /api/n/<node>/browser/profiles/{name}/extensions`: the absolute directories of
/// the named profile's unpacked extensions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetExtensions {
    pub extensions: Vec<PathBuf>,
}

/// The body of a cookie import's preview and of the import itself: the store on the server to
/// read, the domains to take cookies for, each with its subdomains, and the domains the user
/// declined, whose cookies stay out even under a domain taken.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CookieImport {
    pub from: PathBuf,
    pub domains: Vec<String>,
    pub declined: Vec<String>,
}

/// What a cookie store holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CookieFormat {
    /// The `Cookies` database of a Chrome-family profile.
    Chrome,
    /// A Netscape `cookies.txt`.
    Netscape,
    /// A JSON array of cookies in the CDP `Network.Cookie` shape.
    Json,
}

/// A cookie import's preview, or what it imported: counts per domain asked for, never a value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CookieReport {
    pub format: CookieFormat,
    pub domains: Vec<DomainCookies>,
    /// Why some cookies could not be read, such as a key store that did not answer.
    pub notes: Vec<String>,
}

/// One domain's cookies in a [`CookieReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DomainCookies {
    pub domain: String,
    /// The cookies that import, or that did.
    pub cookies: u32,
    pub expired: u32,
    /// Encrypted with a key this machine did not give.
    pub undecryptable: u32,
    /// Encrypted in a way Caudra cannot read, such as Chrome's app-bound encryption.
    pub unsupported: u32,
    /// Refused by the browser as it imported them.
    pub refused: u32,
}

/// The body of `POST /api/n/<node>/browser/profiles`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateProfile {
    pub name: String,
    /// The space it belongs to, General when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceId>,
}

/// The body of `PUT /api/n/<node>/browser/{project}/profile`: a named profile, or `null` for the
/// project's own. The field is required, so a body that leaves it out changes nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssignProfile {
    #[serde(deserialize_with = "required")]
    pub profile: Option<String>,
}

/// Reads an `Option` field that must be present, as a value or `null`.
fn required<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

/// The body of `POST /api/n/<node>/browser/install`: the user's own go-ahead to download Chrome for Testing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallRequest {
    pub flavor: Flavor,
    pub consent: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum InstallProgress {
    #[default]
    Idle,
    Resolving,
    Downloading {
        version: String,
        received: u64,
        total: Option<u64>,
    },
    Unpacking {
        version: String,
    },
    Done {
        version: String,
        path: PathBuf,
    },
    Failed {
        error: String,
    },
}

impl InstallProgress {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Resolving | Self::Downloading { .. } | Self::Unpacking { .. }
        )
    }
}

/// A screencast's [`FrameHeader`] or a DOM viewer's [`RegionHeader`], then the JPEG.
pub fn encode_frame(header: &impl Serialize, jpeg: &[u8]) -> Vec<u8> {
    let header = serde_json::to_vec(header).unwrap_or_default();
    let mut bytes = Vec::with_capacity(HEADER_LENGTH_BYTES + header.len() + jpeg.len());
    bytes.extend_from_slice(&(header.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(jpeg);
    bytes
}

pub fn decode_frame<H: DeserializeOwned>(bytes: &[u8]) -> Option<(H, &[u8])> {
    let (length, rest) = bytes.split_first_chunk::<HEADER_LENGTH_BYTES>()?;
    let (header, jpeg) = rest.split_at_checked(u32::from_be_bytes(*length) as usize)?;
    Some((serde_json::from_slice(header).ok()?, jpeg))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xD9];

    #[test_case(json!({"profile": "work"}), Some(Some("work")) ; "named")]
    #[test_case(json!({"profile": null}), Some(None) ; "own")]
    #[test_case(json!({}), None ; "missing")]
    fn an_assignment_names_its_profile_or_null(body: Value, expected: Option<Option<&str>>) {
        let parsed = serde_json::from_value::<AssignProfile>(body).ok();
        assert_eq!(
            parsed.map(|assigned| assigned.profile),
            expected.map(|profile| profile.map(str::to_owned))
        );
    }

    #[test]
    fn a_frame_reads_back_as_written() {
        let header = FrameHeader {
            seq: 7,
            ts: 1.5,
            width: 1280,
            height: 800,
            level: 2,
            offset_top: 0.0,
            scroll_x: 0.0,
            scroll_y: 40.0,
            still: false,
        };
        let bytes = encode_frame(&header, JPEG);
        assert_eq!(decode_frame(&bytes), Some((header, JPEG)));
    }

    #[test_case(&[0, 0, 0, 9, b'{'] ; "header_longer_than_message")]
    #[test_case(&[0, 0] ; "no_length")]
    fn a_short_frame_is_refused(bytes: &[u8]) {
        assert_eq!(decode_frame::<FrameHeader>(bytes), None);
    }

    #[test]
    fn a_region_frame_names_its_node() {
        let header = RegionHeader {
            node: 12,
            doc: "d1".to_owned(),
            generation: 3,
            width: 300,
            height: 150,
            part: [0.0, 0.25, 1.0, 1.0],
        };
        let bytes = encode_frame(&header, JPEG);
        assert_eq!(decode_frame(&bytes), Some((header, JPEG)));
    }

    #[test_case(json!({"type": "domInput", "seq": 4, "input": {"kind": "mouse", "target": {"doc": "d", "generation": 1, "node": 7}, "event": "mousePressed", "button": "left"}}), ClientMessage::DomInput { seq: 4, input: DomInputKind::Mouse { target: DomTarget { doc: "d".to_owned(), generation: 1, node: 7, fx: 0.5, fy: 0.5 }, event: MouseEvent::Pressed, button: MouseButton::Left, buttons: 0, click_count: 0, modifiers: 0 } } ; "dom_mouse_aims_at_the_middle")]
    #[test_case(json!({"type": "domInput", "seq": 5, "input": {"kind": "touch", "event": "touchEnd", "points": []}}), ClientMessage::DomInput { seq: 5, input: DomInputKind::Touch { event: TouchEvent::TouchEnd, points: Vec::new() } } ; "dom_touch_end")]
    #[test_case(json!({"type": "domSnapshot"}), ClientMessage::DomSnapshot ; "dom_snapshot")]
    #[test_case(json!({"type": "domGrab", "target": {"doc": "d", "generation": 2, "node": 9}}), ClientMessage::DomGrab { target: DomTarget { doc: "d".to_owned(), generation: 2, node: 9, fx: 0.5, fy: 0.5 } } ; "dom_grab")]
    fn dom_messages_parse(value: Value, expected: ClientMessage) {
        assert_eq!(
            serde_json::from_value::<ClientMessage>(value).unwrap(),
            expected
        );
    }

    #[test]
    fn a_dom_input_with_an_unknown_field_is_refused() {
        let parsed = serde_json::from_value::<ClientMessage>(
            json!({"type": "domInput", "seq": 1, "input": {"kind": "text", "text": "a", "x": 1}}),
        );
        assert!(parsed.is_err());
    }

    #[test_case(json!({"type": "ack", "seq": 3}), ClientMessage::Ack { seq: 3 } ; "ack")]
    #[test_case(json!({"type": "mouse", "event": "mousePressed", "x": 1.0, "y": 2.0, "button": "left", "clickCount": 1}), ClientMessage::Mouse { event: MouseEvent::Pressed, x: 1.0, y: 2.0, button: MouseButton::Left, buttons: 0, click_count: 1, modifiers: 0 } ; "mouse")]
    #[test_case(json!({"type": "takeControl"}), ClientMessage::TakeControl ; "unit")]
    #[test_case(json!({"type": "endRun"}), ClientMessage::EndRun ; "end_run")]
    #[test_case(json!({"type": "steer", "text": "use the work address"}), ClientMessage::Steer { text: "use the work address".to_owned() } ; "steer")]
    #[test_case(json!({"type": "screenshot", "area": {"kind": "full"}}), ClientMessage::Screenshot { area: ShotArea::Full } ; "screenshot_full_page")]
    #[test_case(json!({"type": "screenshot", "area": {"kind": "region", "x": 1.0, "y": 2.0, "width": 30.0, "height": 40.0}}), ClientMessage::Screenshot { area: ShotArea::Region { x: 1.0, y: 2.0, width: 30.0, height: 40.0 } } ; "screenshot_region")]
    fn client_messages_parse(value: Value, expected: ClientMessage) {
        assert_eq!(
            serde_json::from_value::<ClientMessage>(value).unwrap(),
            expected
        );
    }

    #[test_case(ServerMessage::Cursor { tab: "t1".to_owned(), cursor: "pointer".to_owned() }, json!({"type": "cursor", "tab": "t1", "cursor": "pointer"}) ; "cursor")]
    fn server_messages_serialize(message: ServerMessage, expected: Value) {
        assert_eq!(serde_json::to_value(message).unwrap(), expected);
    }

    #[test_case(json!({"type": "ack", "seq": 1, "x": 0}) ; "message")]
    #[test_case(json!({"type": "screenshot", "area": {"kind": "region", "x": 0.0, "y": 0.0, "width": 9.0, "height": 9.0, "scale": 2.0}}) ; "shot_area")]
    fn an_unknown_field_is_refused(value: Value) {
        assert!(serde_json::from_value::<ClientMessage>(value).is_err());
    }
}
