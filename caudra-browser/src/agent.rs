//! What the agent asks of the browser, as the `browser` module of `code` sends it, and what it
//! gets back. Anything the page wrote comes back marked `untrusted`.

use std::fmt;
use std::iter;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_config::spaces::CallerSpace;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time;
use url::Url;

use crate::approval::{self, APPROVAL_NEEDS_SESSION, Approval, Gate};
use crate::capture::{CaptureError, CaptureKind, CaptureSession, Captures};
use crate::codrive::{CoDrive, RunEvent};
use crate::deck_export::{EXPORT_NEEDS_SERVER, ExportOptions};
use crate::emulation::{Cache, Change, NetworkSetting};
use crate::frames::{self, FRAME_GONE, Locus, Page};
use crate::hold::{AWAIT_SLICE, HandBack, Held};
use crate::names;
use crate::network::{Filter, Secrets};
use crate::observe::{self, Lens, Op};
use crate::perform::{self, Action};
use crate::performance::{self, Activity, CaptureOptions};
use crate::policy::{self, RequestPolicy};
use crate::prerender::{self, NetworkRules};
use crate::render::{self, Frame};
use crate::routes::{Effect, Fulfill, Removal, Route};
use crate::supervisor::Supervisor;
use crate::tabs::{Browser, CAPTURE_DEADLINE, Naming, Settled, normalize_url};
use crate::wire::{Dialog, Download, Owner, TabSummary, UploadFile};
use crate::{BrowserError, CdpError, Flavor};
use crate::{upload, webgl};

pub const DIALOG_OPEN: &str =
    "a JavaScript dialog is open and pauses the page; answer it with browser.dialog(accept)";
pub const SCHEME_REFUSED: &str = "the agent may open http, https, data: and about:blank URLs only";
pub const SCREENSHOT_FAILED: &str = "no screenshot: the page kept navigating or did not answer; wait for it with browser.wait_for() and try again";
pub const NO_DOWNLOAD: &str = "no finished download of this project has that guid";
pub const NO_MATCH: &str = "no element of the page matches the selector";
pub const ONE_CONDITION: &str = "a wait takes one of text, selector and url";
pub const ONE_ACTION: &str = "measure takes exactly one of reload, navigate and perform";
pub const NO_FRAME: &str = "frame takes the id of a frame that observe listed, such as f1";
/// Nothing turns off what chrome-headless-shell loads ahead of a visit, and interception never sees
/// it.
pub const SHELL_PASSES_LIMITS: &str = "This space limits websites, but chrome-headless-shell can load pages without Caudra checking them. Install Chrome for Testing from the Browser panel of the web UI, or set [browser] executable to Chrome or Chromium";
/// What a terminal and the server it reaches over the control socket say to each other about the
/// agent's calls. Raise it when [`AgentCall`] or [`AgentReply`] changes shape or meaning.
pub const AGENT_PROTOCOL_VERSION: u32 = 24;
/// Where a terminal posts an [`AgentCall`], with the server's secret, below the prefix of the
/// server's own node.
pub const AGENT_PATH: &str = "/browser/agent";
/// The most of a page's HTML an `html` call returns, as much as webfetch reads of a page.
pub const MAX_HTML_BYTES: usize = 5 * 1024 * 1024;
const AGENT_SCHEMES: &[&str] = &["http", "https", "data"];
const BLANK: &str = "about:blank";
const DEFAULT_WAIT: Duration = Duration::from_secs(10);
const MAX_WAIT: Duration = Duration::from_secs(60);
const WAIT_POLL: Duration = Duration::from_millis(100);
/// How long the page may take to tell a screenshot its size and scroll.
const VIEW_WAIT: Duration = Duration::from_secs(1);
const EVALUATE: &str = "Runtime.evaluate";
/// Chromium can hold the capture after an overtaken one for about 10 s.
const RETRY_CAPTURE_DEADLINE: Duration = Duration::from_secs(15);
/// How long `measure` waits for its captures' files once the action ended, which keeps the call
/// within two minutes.
const MEASURE_STOP_SLICE: Duration = Duration::from_secs(30);
const LOADED: &str = "document.readyState === 'complete'";
const RELOAD: &str = "Page.reload";
const HELD_BY_USER: &str = "held_by_user";
pub const AWAITING_APPROVAL: &str = "awaiting_approval";
/// What `status` leaves out of a tab the user holds or is asked to approve an op on: what its
/// page says, where it is, and what the op would do.
const HELD_HIDES: &[&str] = &["url", "title", "favicon", "dialog", "hold", "approval"];

/// A page's HTML after its scripts ran, for the agent to extract what it says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageHtml {
    pub tab: String,
    pub url: String,
    pub title: String,
    pub html: String,
    /// Whether `html` stops at [`MAX_HTML_BYTES`].
    pub truncated: bool,
    pub untrusted: bool,
}

/// A finished download and the file it wrote, which the agent reads on the same machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadedFile {
    pub guid: String,
    pub name: String,
    pub url: String,
    pub path: PathBuf,
    pub untrusted: bool,
}

/// What a wait waits for: text the page shows, an element a CSS selector matches, or a URL that
/// holds `url`; with none of them, the page loaded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Until {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub selector: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// The most it waits, [`DEFAULT_WAIT`] by default and [`MAX_WAIT`] at most.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl Until {
    /// The expression that is true in the page once the wait is over, refused when the wait
    /// names more than one thing to wait for.
    fn condition(&self) -> Result<String, BrowserError> {
        Ok(match (&self.text, &self.selector, &self.url) {
            (Some(text), None, None) => format!(
                "!!document.body && document.body.innerText.includes({})",
                json!(text)
            ),
            (None, Some(selector), None) => {
                format!("!!document.querySelector({})", json!(selector))
            }
            (None, None, Some(url)) => format!("location.href.includes({})", json!(url)),
            (None, None, None) => LOADED.to_owned(),
            _ => return Err(BrowserError::Refused(ONE_CONDITION.to_owned())),
        })
    }

    fn within(&self) -> Duration {
        self.timeout_ms
            .map_or(DEFAULT_WAIT, Duration::from_millis)
            .min(MAX_WAIT)
    }
}

/// How a wait ended: whether the page met what it waited for, and after how long.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waited {
    pub met: bool,
    pub waited_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentRequest {
    Status,
    Open {
        url: String,
        /// A named profile, or the project's own, to open the tab in instead of the project's
        /// usual one. The server picks the browser by it.
        #[serde(default)]
        profile: Option<String>,
        /// Opens the tab in a throwaway context of its own, which shares no cookies or storage.
        #[serde(default)]
        incognito: bool,
        /// What the tab's id spells after `tab_`, else what its page is called.
        #[serde(default)]
        name: Option<String>,
        /// What the page shows once it loaded, waited for before the answer.
        #[serde(default)]
        wait_for: Option<Until>,
    },
    Navigate {
        #[serde(default)]
        tab: Option<String>,
        url: String,
        /// What the page shows once it loaded, waited for before the answer.
        #[serde(default)]
        wait_for: Option<Until>,
    },
    /// What the agent may act on and the text in view, with [`observe::Observation`]'s shape.
    Observe {
        #[serde(default)]
        tab: Option<String>,
        /// Adds the viewport with a numbered box on each element in view.
        #[serde(default)]
        marks: bool,
        /// Element ids to add an image of each of.
        #[serde(default)]
        crops: Vec<String>,
        /// The run observing the tab it drives, which alone takes the user's steer texts.
        #[serde(default)]
        run: Option<String>,
        /// The origins a frame may be of for the observation to read it, any when left out.
        #[serde(default)]
        origins: Option<Vec<String>>,
    },
    /// Answers with the PNG, and with the size of the viewport and its view guard unless a dialog
    /// is open; the caller writes the file.
    Screenshot {
        #[serde(default)]
        tab: Option<String>,
    },
    /// One op, answered with [`perform::Outcome`]'s shape.
    Perform {
        #[serde(default)]
        tab: Option<String>,
        op: Op,
        /// An element id from the latest observation; the page for `press`, `scroll_*` and
        /// `wait` when the call names neither it nor a point.
        #[serde(default)]
        element: Option<String>,
        /// The element's guard from that observation, or for an op at a point the view guard of
        /// what the point was read from.
        #[serde(default)]
        guard: Option<String>,
        #[serde(default)]
        value: Option<String>,
        /// The element's label, in place of `element` and `guard`, found by an observation
        /// inside the call.
        #[serde(default)]
        label: Option<String>,
        /// The role of the element `label` names.
        #[serde(default)]
        role: Option<String>,
        /// The point `click`, `scroll_*` and `drag` work at, in CSS pixels of the viewport, in
        /// place of an element.
        #[serde(default)]
        at: Option<[f64; 2]>,
        /// The point `drag` ends at.
        #[serde(default)]
        to: Option<[f64; 2]>,
        /// Why the user approves the op before it runs, which asks them to. The call waits up
        /// to [`AWAIT_SLICE`] for the answer, then answers `waiting` with the approval to await.
        #[serde(default)]
        approve: Option<String>,
    },
    /// Attaches `files` to a file input of the page, or to the one whose file chooser a click
    /// opened when the call names no element, answered with [`upload::Uploaded`]'s shape.
    Upload {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        element: Option<String>,
        #[serde(default)]
        guard: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        role: Option<String>,
        /// A CSS selector of the file input, which finds one the page hides too.
        #[serde(default)]
        selector: Option<String>,
        files: Vec<UploadFile>,
    },
    /// Tells the tab's viewers of the run that drives it, answered with the tab. A start claims
    /// the tab for the agent.
    Drive {
        #[serde(default)]
        tab: Option<String>,
        event: RunEvent,
    },
    /// The page's HTML after its scripts ran, answered with [`PageHtml`]'s shape.
    Html {
        #[serde(default)]
        tab: Option<String>,
        /// A CSS selector: the HTML of the first element it matches alone.
        #[serde(default)]
        selector: Option<String>,
    },
    /// The file a finished download of the project wrote, answered with [`DownloadedFile`]'s
    /// shape.
    Download {
        guid: String,
    },
    Evaluate {
        #[serde(default)]
        tab: Option<String>,
        expression: String,
        /// The frame of another origin to run it in, by the id an observation gave, in place of
        /// the page.
        #[serde(default)]
        frame: Option<String>,
    },
    /// Ends the script the tab's page runs, such as a loop it is stuck in, without reloading it.
    StopScript {
        #[serde(default)]
        tab: Option<String>,
    },
    Console {
        #[serde(default)]
        tab: Option<String>,
    },
    /// The tab's requests that `filter` takes, a page of rows at a time, and a summary of them.
    Network {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        filter: Filter,
    },
    /// Everything the tab knows of request `id` from `network`, with its response body when
    /// `body`. With `reveal`, why the agent needs the request's secrets, which asks the user to
    /// approve showing them; the call then waits for the answer as an approved op does.
    Request {
        #[serde(default)]
        tab: Option<String>,
        id: u64,
        #[serde(default)]
        body: bool,
        #[serde(default)]
        reveal: Option<String>,
    },
    /// Writes a HAR file of the requests `filter` takes into a capture, with their response
    /// bodies when `bodies`.
    Har {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        filter: Filter,
        #[serde(default)]
        bodies: bool,
    },
    WaitFor {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        selector: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    Dialog {
        #[serde(default)]
        tab: Option<String>,
        accept: bool,
        #[serde(default)]
        text: Option<String>,
    },
    /// Draws `page` under the web UI's frame policy in a throwaway tab and answers with the PNG.
    Render {
        page: String,
        frame: Frame,
        /// A standalone SVG document rather than HTML.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        svg: bool,
    },
    /// Exports the deck of slides the drawing file `drawing`, in base64, holds, answered with
    /// [`crate::deck_export::Exported`]'s shape; the caller writes the files. Only the server runs it, which holds the
    /// print page.
    DrawingExport {
        drawing: String,
        options: ExportOptions,
    },
    /// Loads `url` for webfetch in a throwaway context nobody sees, every request it makes held
    /// to `rules`, and answers with [`PageHtml`]'s shape. Never the agent's to ask.
    Prerender {
        url: String,
        rules: NetworkRules,
        timeout_ms: u64,
    },
    /// Hands the tab to the user for `reason`, such as a login or a human check, and the calling
    /// session waits for it from then on. Answers with [`HandBack`]'s shape: `waiting` with the
    /// hold to await, or how the user ended the hold the session has not heard of yet.
    Handoff {
        #[serde(default)]
        tab: Option<String>,
        reason: String,
    },
    /// Waits up to [`AWAIT_SLICE`] for the user to end hold `hold` of `tab`, which the calling
    /// session waits for, answered with [`HandBack`]'s shape: `waiting` when they have not yet.
    AwaitHandBack {
        tab: String,
        hold: String,
    },
    /// The calling session stops waiting for hold `hold` of `tab`, which stays the user's as a
    /// tab nobody waits for.
    ForgetWait {
        tab: String,
        hold: String,
    },
    /// How capture `capture` of the project stands, answered with
    /// [`crate::capture::CaptureInfo`]'s shape and its summary once ready. One that is finishing
    /// is waited for up to [`AWAIT_SLICE`], then answered with `status: "waiting"` beside it.
    CaptureStatus {
        capture: String,
    },
    /// Cancels capture `capture` of the project and deletes its file, answered with
    /// [`crate::capture::CaptureInfo`]'s shape.
    CaptureCancel {
        capture: String,
    },
    /// The file of ready capture `capture` of the project, answered with
    /// [`crate::capture::CapturedFile`]'s shape. Never the agent's to ask.
    CaptureFile {
        capture: String,
    },
    /// Starts recording a capture of kind `kind` of the tab, which goes on after the answer until
    /// `capture_stop`. Answered with its id.
    CaptureStart {
        #[serde(default)]
        tab: Option<String>,
        kind: CaptureKind,
        #[serde(default)]
        options: CaptureOptions,
    },
    /// Stops recording capture `capture` of the project and writes its file, answered as
    /// `CaptureStatus` is once the file is ready or [`AWAIT_SLICE`] passed.
    CaptureStop {
        capture: String,
    },
    /// Reads further into ready capture `capture` of the project, as `query` asks: for a cpu
    /// capture, a [`crate::performance`] query of functions or files; for a trace, one of a long
    /// task or a stretch of time.
    Inspect {
        capture: String,
        query: Value,
    },
    /// Chromium's counters for the tab's page, and the page's timings and web vitals.
    Metrics {
        #[serde(default)]
        tab: Option<String>,
    },
    /// Records captures of `kinds`, a cpu one when empty, around one action on the tab: a
    /// `reload`, a `navigate` to a URL, or a `perform` of an op. Answered with the action's
    /// answer, each capture as `CaptureStop` answers it, the metrics after it, and the summary of
    /// the requests it made.
    Measure {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        kinds: Vec<CaptureKind>,
        #[serde(default)]
        options: CaptureOptions,
        #[serde(default)]
        reload: bool,
        #[serde(default)]
        navigate: Option<String>,
        #[serde(default)]
        perform: Option<Box<Action>>,
        #[serde(default)]
        wait_for: Option<Until>,
    },
    /// Chromium's count of the tab's JavaScript heap and DOM, after a garbage collection when
    /// `gc`.
    Memory {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        gc: bool,
    },
    /// Takes a heap snapshot of the tab into a capture, after a garbage collection when `gc`,
    /// answered as `CaptureStatus` is once its summary is ready or [`AWAIT_SLICE`] passed. The
    /// page freezes meanwhile.
    HeapSnapshot {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        gc: bool,
    },
    /// What changed from heap snapshot capture `a` of the project to heap snapshot capture `b`.
    HeapDiff {
        a: String,
        b: String,
    },
    /// Emulates a slower or offline `network`, a CPU `cpu` times slower and a disabled `cache`
    /// on the tab while the agent controls it, keeping each setting left out, or clears them all
    /// on `reset`.
    Emulate {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        network: Option<NetworkSetting>,
        #[serde(default)]
        cpu: Option<f64>,
        #[serde(default)]
        cache: Option<Cache>,
        #[serde(default)]
        reset: bool,
    },
    /// Adds a route to the tab: the requests whose URL matches pattern `url`, and whose method
    /// is `method` when it names one, are blocked, answered with `fulfill`, or held back
    /// `delay_ms` before they go on, the first `times` of them or every one.
    Route {
        #[serde(default)]
        tab: Option<String>,
        url: String,
        #[serde(default)]
        method: Option<String>,
        #[serde(default)]
        block: bool,
        #[serde(default)]
        fulfill: Option<Fulfill>,
        #[serde(default)]
        delay_ms: Option<u64>,
        #[serde(default)]
        times: Option<u32>,
    },
    /// Removes route `route` of the tab, or every one on `all`.
    Unroute {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        route: Option<String>,
        #[serde(default)]
        all: bool,
    },
}

/// One agent call a terminal sends the running server: `request` on the browser of the project
/// `directory` belongs to, made by session `session`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCall {
    pub version: u32,
    pub directory: PathBuf,
    /// The session whose agent makes the call, which waits for a tab the user takes from it.
    #[serde(default)]
    pub session: Option<String>,
    /// The space the agent works in. A session the server has stored counts in the space it is
    /// stored under instead.
    #[serde(default)]
    pub space: CallerSpace,
    pub request: AgentRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentReply {
    Ok(Value),
    Error(String),
    /// The calling session waits for the user to hand back the tab the call needs.
    Held(Held),
}

/// Why an agent call got no answer: the user holds the tab for the calling session, or anything
/// else in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    Held(Held),
    Refused(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held(held) => BrowserError::UserHolds(held.clone()).fmt(formatter),
            Self::Refused(message) => formatter.write_str(message),
        }
    }
}

impl From<BrowserError> for AgentError {
    fn from(error: BrowserError) -> Self {
        match error {
            BrowserError::UserHolds(held) => Self::Held(held),
            error => Self::Refused(error.to_string()),
        }
    }
}

impl From<String> for AgentError {
    fn from(message: String) -> Self {
        Self::Refused(message)
    }
}

impl From<&str> for AgentError {
    fn from(message: &str) -> Self {
        Self::Refused(message.to_owned())
    }
}

impl From<AgentError> for String {
    fn from(error: AgentError) -> Self {
        error.to_string()
    }
}

impl From<Result<Value, AgentError>> for AgentReply {
    fn from(answer: Result<Value, AgentError>) -> Self {
        match answer {
            Ok(value) => Self::Ok(value),
            Err(AgentError::Held(held)) => Self::Held(held),
            Err(AgentError::Refused(message)) => Self::Error(message),
        }
    }
}

impl From<Result<Value, String>> for AgentReply {
    fn from(answer: Result<Value, String>) -> Self {
        answer.map_err(AgentError::Refused).into()
    }
}

impl From<AgentReply> for Result<Value, AgentError> {
    fn from(reply: AgentReply) -> Self {
        match reply {
            AgentReply::Ok(value) => Ok(value),
            AgentReply::Error(message) => Err(AgentError::Refused(message)),
            AgentReply::Held(held) => Err(AgentError::Held(held)),
        }
    }
}

impl From<AgentReply> for Result<Value, String> {
    fn from(reply: AgentReply) -> Self {
        Result::<Value, AgentError>::from(reply).map_err(String::from)
    }
}

impl AgentRequest {
    /// Whether the call changes nothing the user sees: these also read tabs nobody controls.
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Status
                | Self::Observe { .. }
                | Self::Html { .. }
                | Self::Download { .. }
                | Self::Screenshot { .. }
                | Self::Console { .. }
                | Self::Network { .. }
                | Self::Request { reveal: None, .. }
                | Self::Har { .. }
                | Self::WaitFor { .. }
                | Self::Render { .. }
                | Self::DrawingExport { .. }
                | Self::Prerender { .. }
                | Self::AwaitHandBack { .. }
                | Self::CaptureStatus { .. }
                | Self::CaptureFile { .. }
                | Self::Inspect { .. }
                | Self::Metrics { .. }
                | Self::Memory { gc: false, .. }
                | Self::HeapDiff { .. }
        )
    }

    /// The tab the call names, when it names one.
    pub fn tab(&self) -> Option<&str> {
        match self {
            Self::Navigate { tab, .. }
            | Self::Observe { tab, .. }
            | Self::Html { tab, .. }
            | Self::Screenshot { tab }
            | Self::Perform { tab, .. }
            | Self::Upload { tab, .. }
            | Self::Drive { tab, .. }
            | Self::Evaluate { tab, .. }
            | Self::StopScript { tab }
            | Self::Console { tab }
            | Self::Network { tab, .. }
            | Self::Request { tab, .. }
            | Self::Har { tab, .. }
            | Self::WaitFor { tab, .. }
            | Self::Dialog { tab, .. }
            | Self::Handoff { tab, .. }
            | Self::CaptureStart { tab, .. }
            | Self::Metrics { tab }
            | Self::Measure { tab, .. }
            | Self::Memory { tab, .. }
            | Self::HeapSnapshot { tab, .. }
            | Self::Emulate { tab, .. }
            | Self::Route { tab, .. }
            | Self::Unroute { tab, .. } => tab.as_deref(),
            Self::AwaitHandBack { tab, .. } | Self::ForgetWait { tab, .. } => Some(tab),
            Self::Status
            | Self::Open { .. }
            | Self::Render { .. }
            | Self::DrawingExport { .. }
            | Self::Prerender { .. }
            | Self::Download { .. }
            | Self::CaptureStatus { .. }
            | Self::CaptureCancel { .. }
            | Self::CaptureFile { .. }
            | Self::CaptureStop { .. }
            | Self::Inspect { .. }
            | Self::HeapDiff { .. } => None,
        }
    }

    /// Whether the call waits for the tab's page to answer, so that a page stuck meanwhile ends
    /// it with why. `wait_for` waits such a page out, a heap snapshot and a collection stop the
    /// page themselves, and `capture_start` and `measure` hold a stuck page paused to record it.
    fn waits_on_the_page(&self) -> bool {
        matches!(
            self,
            Self::Navigate { .. }
                | Self::Observe { .. }
                | Self::Html { .. }
                | Self::Screenshot { .. }
                | Self::Perform { .. }
                | Self::Upload { .. }
                | Self::Drive { .. }
                | Self::Evaluate { .. }
                | Self::Metrics { .. }
                | Self::Memory { gc: false, .. }
                | Self::Emulate { .. }
                | Self::Route { .. }
                | Self::Unroute { .. }
        )
    }

    /// The capture the call names, when it names one.
    pub fn capture(&self) -> Option<&str> {
        match self {
            Self::CaptureStatus { capture }
            | Self::CaptureCancel { capture }
            | Self::CaptureFile { capture }
            | Self::CaptureStop { capture }
            | Self::Inspect { capture, .. }
            | Self::HeapDiff { a: capture, .. } => Some(capture),
            _ => None,
        }
    }
}

/// Whose agent makes a call, and what its tabs may load.
#[derive(Clone, Default)]
pub struct Caller<'a> {
    pub session: Option<&'a str>,
    /// Holds every request of a tab the agent uses, besides the profile's filters, and every page
    /// it reads.
    pub policy: Option<Arc<dyn RequestPolicy>>,
}

impl<'a> From<Option<&'a str>> for Caller<'a> {
    fn from(session: Option<&'a str>) -> Self {
        Self {
            session,
            policy: None,
        }
    }
}

impl Caller<'_> {
    /// Refuses tab `tab` while it shows a page the policy would not let it load: one from before
    /// the policy, from the page cache, or from the time the user controlled the tab.
    fn check_page(&self, browser: &Browser, tab: &str) -> Result<(), BrowserError> {
        let refused = self.policy.as_deref().and_then(|policy| {
            let url = browser.with_tab(tab, |tab| tab.url.clone())?;
            policy::refusal(policy, &url)
        });
        refused.map_or(Ok(()), |reason| Err(BrowserError::Refused(reason)))
    }
}

/// Runs `request` of `caller` on project `project`'s tabs of `supervisor`'s browser, starting it
/// unless the request only asks for status or awaits a hand-back. A call that waits for a page
/// stuck in script or elsewhere ends with [`BrowserError::Busy`], which says where.
pub async fn run<'a>(
    supervisor: &Arc<Supervisor>,
    project: &str,
    caller: impl Into<Caller<'a>>,
    request: AgentRequest,
) -> Result<Value, BrowserError> {
    let caller = caller.into();
    let session = caller.session;
    if let Some(tab) = request.tab() {
        names::parse(tab)?;
    }
    match &request {
        AgentRequest::Status => return Ok(status(supervisor, project).await),
        AgentRequest::AwaitHandBack { tab, .. }
            if !supervisor
                .current()
                .is_some_and(|browser| browser.belongs(tab, project)) =>
        {
            return Ok(json!(HandBack::closed(tab)));
        }
        AgentRequest::ForgetWait { tab, hold } => {
            if let Some(browser) = supervisor
                .current()
                .filter(|browser| browser.belongs(tab, project))
            {
                browser.forget_wait(tab, hold, session);
            }
            return Ok(json!({ "tab": tab }));
        }
        AgentRequest::CaptureStatus { capture }
        | AgentRequest::CaptureCancel { capture }
        | AgentRequest::CaptureFile { capture }
        | AgentRequest::CaptureStop { capture }
        | AgentRequest::Inspect { capture, .. }
        | AgentRequest::HeapDiff { a: capture, .. }
            if supervisor.current().is_none() =>
        {
            return Err(CaptureError::Missing(capture.clone()).into());
        }
        _ => {}
    }
    if caller.policy.is_some() && supervisor.executable().flavor == Flavor::HeadlessShell {
        return Err(BrowserError::Refused(SHELL_PASSES_LIMITS.to_owned()));
    }
    let browser = supervisor.browser().await?;
    if opens_without_a_tab(&request)
        && let Some(held) = browser.awaited_by(project, session)
    {
        return Err(BrowserError::UserHolds(held));
    }
    let watched = request
        .waits_on_the_page()
        .then(|| browser.resolve(project, request.tab()).ok())
        .flatten();
    let watcher = Arc::clone(&browser);
    // The calls of every op together outgrow a thread's stack.
    let answered = Box::pin(dispatch(supervisor, browser, project, &caller, request));
    let Some(tab) = watched else {
        return answered.await;
    };
    tokio::select! {
        answered = answered => answered,
        (busy, _) = watcher.stuck(&tab) => Err(busy.into()),
    }
}

/// Runs `request` of `caller` on project `project`'s tabs of `browser`.
async fn dispatch(
    supervisor: &Arc<Supervisor>,
    browser: Arc<Browser>,
    project: &str,
    caller: &Caller<'_>,
    request: AgentRequest,
) -> Result<Value, BrowserError> {
    let session = caller.session;
    match request {
        AgentRequest::Status => Ok(status(supervisor, project).await),
        AgentRequest::ForgetWait { tab, .. } => Ok(json!({ "tab": tab })),
        AgentRequest::AwaitHandBack { tab, hold } => Ok(json!(
            browser
                .await_hand_back(&tab, &hold, session, AWAIT_SLICE)
                .await?
        )),
        AgentRequest::Open {
            url,
            incognito,
            name,
            wait_for,
            ..
        } => {
            let url = reachable(&url)?;
            wait_for.as_ref().map(Until::condition).transpose()?;
            let naming = Naming::Agent(name.as_deref());
            let tab = browser
                .open_blank(&url, Owner::Agent, project, incognito, naming)
                .await?;
            let admitted = claimed(&browser, project, caller, Some(&tab)).await?;
            match url == BLANK {
                true => admitted.arrived(wait_for).await,
                false => admitted.navigated(&url, wait_for).await,
            }
        }
        AgentRequest::Navigate { tab, url, wait_for } => {
            let url = reachable(&url)?;
            wait_for.as_ref().map(Until::condition).transpose()?;
            claimed(&browser, project, caller, tab.as_deref())
                .await?
                .navigated(&url, wait_for)
                .await
        }
        AgentRequest::Observe {
            tab,
            marks,
            crops,
            run,
            origins,
        } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            let lens = Lens {
                origins: origins.as_deref(),
                policy: caller.policy.as_deref(),
                ..Lens::default()
            };
            let observing = observe::observe(&browser, &admitted.tab, marks, &crops, &lens);
            let mut observation = admitted.kept(observing.await)?;
            observation.run = browser.run_control(&admitted.tab, run.as_deref());
            Ok(json!(observation))
        }
        AgentRequest::Html { tab, selector } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            admitted.kept(html(&browser, &admitted.tab, selector.as_deref()).await)
        }
        AgentRequest::Download { guid } => {
            downloaded(browser.agent_download(&guid, project), &guid)
        }
        AgentRequest::Screenshot { tab } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            let view = view(&browser, &admitted.tab).await;
            let shot = admitted
                .kept(screenshot(&browser, &admitted.tab, json!({ "format": "png" })).await)?;
            let mut answer = json!({ "tab": admitted.tab, "png": shot["data"] });
            if let Some(page) = view {
                answer["viewport"] = json!({ "width": page.width, "height": page.height });
                answer["view_guard"] = json!(observe::view_guard(&page));
            }
            Ok(answer)
        }
        AgentRequest::Perform {
            tab,
            op,
            element,
            guard,
            value,
            label,
            role,
            at,
            to,
            approve,
        } => {
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let action = Action {
                op,
                element,
                guard,
                value,
                label,
                role,
                at,
                to,
            };
            match approve {
                Some(reason) => admitted.approved(action, &reason).await,
                None => admitted.performed(project, action, None).await,
            }
        }
        AgentRequest::Upload {
            tab,
            element,
            guard,
            label,
            role,
            selector,
            files,
        } => {
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let tab = &admitted.tab;
            let target = upload::Target {
                element,
                guard,
                label,
                role,
                selector,
            };
            admitted
                .acting(async {
                    browser.admit_action(tab)?;
                    let uploaded = upload::upload(&browser, tab, target, &files).await?;
                    browser.co_drive(tab, CoDrive::stepped)?;
                    Ok(json!(uploaded))
                })
                .await
        }
        AgentRequest::Drive { tab, event } => {
            let tab = browser.resolve(project, tab.as_deref())?;
            browser.on_run(&tab, session, event)?;
            Ok(json!({ "tab": tab }))
        }
        AgentRequest::Handoff { tab, reason } => {
            let tab = browser.resolve(project, tab.as_deref())?;
            Ok(json!(browser.handoff(&tab, session, &reason)?))
        }
        AgentRequest::Evaluate {
            tab,
            expression,
            frame,
        } => {
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let tab = &admitted.tab;
            let evaluated = match frame {
                Some(frame) => {
                    let evaluating = evaluate_in(&browser, tab, &frame, &expression);
                    admitted.acting(Box::pin(evaluating)).await
                }
                None => admitted.acting(evaluate(&browser, tab, &expression)).await,
            };
            admitted.kept(evaluated)
        }
        AgentRequest::StopScript { tab } => {
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            admitted.kept(browser.stop_script(&admitted.tab).await)
        }
        AgentRequest::Console { tab } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            let entries = browser.with_tab(&admitted.tab, |tab| json!(tab.console));
            admitted.kept(Ok(
                json!({ "tab": admitted.tab, "entries": entries, "untrusted": true }),
            ))
        }
        AgentRequest::Network { tab, filter } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            admitted.kept(browser.network_answer(&admitted.tab, &filter))
        }
        AgentRequest::Request {
            tab,
            id,
            body,
            reveal,
        } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            if let Some(reason) = reveal {
                return admitted.revealed(id, body, &reason).await;
            }
            let answer = browser
                .request_answer(&admitted.tab, session, id, body, Secrets::Masked)
                .await;
            admitted.kept(answer)
        }
        AgentRequest::Har {
            tab,
            filter,
            bodies,
        } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            let answer = browser
                .har_answer(&admitted.tab, session, &filter, bodies)
                .await;
            admitted.kept(answer)
        }
        AgentRequest::WaitFor {
            tab,
            text,
            selector,
            url,
            timeout_ms,
        } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            let until = Until {
                text,
                selector,
                url,
                timeout_ms,
            };
            match browser
                .settle(&admitted.tab, admitted.wait_until(&until))
                .await?
            {
                Settled::Dialog(dialog) => admitted.kept(Ok(paused(&admitted.tab, &dialog))),
                Settled::Done(waited) => {
                    let mut answer = json!({ "tab": admitted.tab, "met": waited.met, "waited_ms": waited.waited_ms });
                    if !waited.met
                        && let Some((busy, _)) = browser.diagnose(&admitted.tab).await
                    {
                        answer["busy"] = busy.described();
                    }
                    Ok(answer)
                }
            }
        }
        AgentRequest::Dialog { tab, accept, text } => {
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let text = text.as_deref().unwrap_or_default();
            admitted.kept(Ok(()))?;
            browser.answer_dialog(&admitted.tab, accept, text).await?;
            Ok(json!({ "tab": admitted.tab, "ok": true }))
        }
        AgentRequest::Render { page, frame, svg } => {
            render::screenshot(&browser, &page, frame, svg, caller.policy.clone()).await
        }
        AgentRequest::DrawingExport { .. } => {
            Err(BrowserError::Refused(EXPORT_NEEDS_SERVER.to_owned()))
        }
        AgentRequest::Prerender {
            url,
            rules,
            timeout_ms,
        } => {
            let within = Duration::from_millis(timeout_ms);
            Ok(json!(
                prerender::prerender(&browser, &url, rules, caller.policy.clone(), within).await?
            ))
        }
        AgentRequest::CaptureStatus { capture } => Ok(browser
            .captures()
            .settled(&capture, project, AWAIT_SLICE)
            .await?),
        AgentRequest::CaptureCancel { capture } => {
            Ok(json!(browser.captures().cancel(&capture, project)?))
        }
        AgentRequest::CaptureFile { capture } => {
            Ok(json!(browser.captures().file(&capture, project)?))
        }
        AgentRequest::CaptureStart { tab, kind, options } => {
            performance::recordable(kind)?;
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let started = browser
                .capture_start(&admitted.tab, session, kind, &options)
                .await;
            admitted.kept(started.map(|started| json!(started)))
        }
        AgentRequest::CaptureStop { capture } => {
            browser.captures().stop(&capture, project)?;
            Ok(browser
                .captures()
                .settled(&capture, project, AWAIT_SLICE)
                .await?)
        }
        AgentRequest::Inspect { capture, query } => {
            browser.inspect(project, session, &capture, query).await
        }
        AgentRequest::Metrics { tab } => {
            let admitted = readable(&browser, project, caller, tab.as_deref())?;
            admitted.kept(performance::metrics(&browser, &admitted.tab).await)
        }
        AgentRequest::Measure {
            tab,
            kinds,
            options,
            reload,
            navigate,
            perform,
            wait_for,
        } => {
            let step = Step::of(reload, navigate, perform)?;
            wait_for.as_ref().map(Until::condition).transpose()?;
            let kinds = match kinds.is_empty() {
                true => vec![CaptureKind::Cpu],
                false => kinds,
            };
            for kind in &kinds {
                performance::recordable(*kind)?;
            }
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            measure(
                &browser, &admitted, project, &kinds, &options, step, wait_for,
            )
            .await
        }
        AgentRequest::Memory { tab, gc } => {
            let admitted = match gc {
                true => agents(&browser, project, caller, tab.as_deref()).await?,
                false => readable(&browser, project, caller, tab.as_deref())?,
            };
            admitted.kept(performance::memory(&browser, &admitted.tab, gc).await)
        }
        AgentRequest::HeapSnapshot { tab, gc } => {
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let capture = browser.heap_snapshot(&admitted.tab, session, gc).await;
            let capture = admitted.kept(capture)?;
            let mut answer = browser
                .captures()
                .settled(&capture, project, AWAIT_SLICE)
                .await?;
            answer["warning"] = json!(performance::FREEZES);
            answer["untrusted"] = json!(true);
            Ok(answer)
        }
        AgentRequest::HeapDiff { a, b } => browser.heap_diff(project, &a, &b).await,
        AgentRequest::Emulate {
            tab,
            network,
            cpu,
            cache,
            reset,
        } => {
            let change = Change::of(network, cpu, cache, reset)?;
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let emulation = admitted
                .acting(browser.emulate(&admitted.tab, session, admitted.takeovers, &change))
                .await?;
            Ok(emulation.answer(&admitted.tab))
        }
        AgentRequest::Route {
            tab,
            url,
            method,
            block,
            fulfill,
            delay_ms,
            times,
        } => {
            let route = Route::new(url, method, Effect::of(block, fulfill, delay_ms)?, times)?;
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let (route, routes) = admitted
                .acting(browser.add_route(&admitted.tab, session, admitted.takeovers, route))
                .await?;
            Ok(json!({ "tab": admitted.tab, "route": route, "routes": routes }))
        }
        AgentRequest::Unroute { tab, route, all } => {
            let removal = Removal::of(route, all)?;
            let admitted = agents(&browser, project, caller, tab.as_deref()).await?;
            let routes = admitted
                .acting(browser.remove_routes(&admitted.tab, session, admitted.takeovers, &removal))
                .await?;
            Ok(json!({ "tab": admitted.tab, "routes": routes }))
        }
    }
}

/// The one action `measure` records around.
enum Step {
    Reload,
    Navigate(String),
    Perform(Action),
}

impl Step {
    fn of(
        reload: bool,
        navigate: Option<String>,
        perform: Option<Box<Action>>,
    ) -> Result<Self, BrowserError> {
        match (reload, navigate, perform) {
            (true, None, None) => Ok(Self::Reload),
            (false, Some(url), None) => Ok(Self::Navigate(reachable(&url)?)),
            (false, None, Some(action)) => Ok(Self::Perform(*action)),
            _ => Err(BrowserError::Refused(ONE_ACTION.to_owned())),
        }
    }
}

/// Records captures of `kinds` of the admitted tab around `step` and the wait for `until`, and
/// the wait for the page's first paint, which Chromium reports only once it reaches the screen, and
/// answers with what the step answered, each capture as `capture_stop` answers it, the page's
/// metrics after it, the layout, style and script work it cost, and the summary of the requests
/// since it began. A capture whose file takes longer than [`MEASURE_STOP_SLICE`] answers
/// `waiting`; one of a call that fails or goes first is cancelled. A page that gets stuck
/// during the step ends it: the answer says why under `busy`, and the captures, stopped while
/// the page is held paused, record the stuck script.
async fn measure(
    browser: &Arc<Browser>,
    admitted: &Admitted<'_>,
    project: &str,
    kinds: &[CaptureKind],
    options: &CaptureOptions,
    step: Step,
    until: Option<Until>,
) -> Result<Value, BrowserError> {
    let tab = &admitted.tab;
    let since = browser.network_cursor(tab)?;
    let mut recording = Recording {
        captures: browser.captures(),
        project,
        ids: Vec::new(),
    };
    for kind in kinds {
        let started = browser
            .capture_start(tab, admitted.session, *kind, options)
            .await?;
        recording.ids.push(started.capture);
    }
    let activity = browser
        .while_held(tab, Activity::start(browser, tab))
        .await?;
    let stepped = async {
        match step {
            Step::Reload => admitted.reloaded(until).await,
            Step::Navigate(url) => admitted.navigated(&url, until).await,
            Step::Perform(action) => admitted.performed(project, action, until).await,
        }
    };
    let (acted, stuck) = tokio::select! {
        acted = stepped => match acted {
            Ok(acted) => (acted, None),
            Err(error) => match browser.diagnose(tab).await {
                Some(stuck) => (json!({ "error": error.to_string() }), Some(stuck)),
                None => return Err(error),
            },
        },
        stuck = browser.stuck(tab) => (json!({ "error": stuck.0.to_string() }), Some(stuck)),
    };
    let busy = stuck.as_ref().map(|(busy, _)| busy.clone());
    if busy.is_none()
        && let Err(error) = performance::painted(browser, tab).await
    {
        tracing::debug!(%error, tab, "could not wait for the page's first paint");
    }
    let activity = activity
        .read()
        .await
        .unwrap_or_else(|error| json!({ "error": error.to_string() }));
    let stopping = Instant::now();
    for id in &recording.ids {
        browser.captures().stop(id, project)?;
    }
    let ids = mem::take(&mut recording.ids);
    let mut captures = Vec::with_capacity(ids.len());
    for id in &ids {
        let slice = MEASURE_STOP_SLICE.saturating_sub(stopping.elapsed());
        captures.push(browser.captures().settled(id, project, slice).await?);
    }
    drop(stuck);
    let metrics = match &busy {
        Some(busy) => json!({ "error": busy.to_string() }),
        None => performance::metrics(browser, tab)
            .await
            .unwrap_or_else(|error| json!({ "error": error.to_string() })),
    };
    let network = browser.network_since(tab, since)?;
    let mut measured = json!({
        "tab": tab,
        "action": acted,
        "captures": captures,
        "metrics": metrics,
        "activity": activity,
        "network": network,
        "untrusted": true,
    });
    if let Some(busy) = busy {
        measured["busy"] = busy.described();
    }
    admitted.kept(Ok(measured))
}

/// Cancels the captures `measure` started when the call fails or goes before it stopped them.
struct Recording<'a> {
    captures: &'a Captures,
    project: &'a str,
    ids: Vec<String>,
}

impl Drop for Recording<'_> {
    fn drop(&mut self) {
        for id in &self.ids {
            if let Err(error) = self.captures.cancel(id, self.project) {
                tracing::debug!(%error, capture = id, "could not cancel a capture");
            }
        }
    }
}

async fn status(supervisor: &Supervisor, project: &str) -> Value {
    let browser = supervisor.current();
    let webgl = match &browser {
        Some(browser) => webgl::rendering(&browser.cdp).await,
        None => None,
    };
    json!({
        "running": browser.is_some(),
        "executable": supervisor.executable(),
        "devtools": supervisor.executable().flavor == Flavor::Full,
        "webgl": webgl,
        "profile": supervisor.profile().name,
        "tabs": browser.as_ref().map(|browser| listed(&browser.summaries(project))).unwrap_or_default(),
        "active": browser.as_ref().and_then(|browser| browser.active(project)),
        "downloads": browser.as_ref().map(|browser| browser.downloads(project)).unwrap_or_default(),
        "captures": browser.map(|browser| browser.captures().listed(project)).unwrap_or_default(),
        "untrusted": true,
    })
}

/// `url` as the agent may open it: a web page, a blank page or an inline document, never a local
/// file or one of the browser's own pages, which the agent's file permissions would not cover.
fn reachable(url: &str) -> Result<String, BrowserError> {
    let url = normalize_url(url);
    let allowed = url == BLANK
        || Url::parse(&url).is_ok_and(|parsed| AGENT_SCHEMES.contains(&parsed.scheme()));
    match allowed {
        true => Ok(url),
        false => Err(BrowserError::Refused(SCHEME_REFUSED.to_owned())),
    }
}

/// Whether `request` opens a tab or starts a run on the active one, which a session waiting for
/// a tab the user holds may not until the user stops it.
pub fn opens_without_a_tab(request: &AgentRequest) -> bool {
    matches!(
        request,
        AgentRequest::Open { .. }
            | AgentRequest::Drive {
                tab: None,
                event: RunEvent::Start { .. },
            }
    )
}

/// Project `project`'s tabs as `status` lists them to the agent: one the user controls shows as
/// `held_by_user`, and one with an op waiting for their approval as `awaiting_approval`, without
/// its title, URL, icon, dialog, hold or approval.
pub fn listed(tabs: &[TabSummary]) -> Vec<Value> {
    tabs.iter()
        .map(|summary| {
            let mut listed = json!(summary);
            let marker = match (summary.owner, &summary.approval) {
                (Owner::User, _) => Some(HELD_BY_USER),
                (_, Some(_)) => Some(AWAITING_APPROVAL),
                _ => None,
            };
            if let Some(marker) = marker
                && let Some(fields) = listed.as_object_mut()
            {
                for hidden in HELD_HIDES {
                    fields.remove(*hidden);
                }
                fields.insert(marker.to_owned(), json!(true));
            }
            listed
        })
        .collect()
}

/// A tab the agent of `session` may use, and the user's takeovers of it by then.
struct Admitted<'a> {
    browser: &'a Arc<Browser>,
    session: Option<&'a str>,
    tab: String,
    takeovers: u64,
}

impl Admitted<'_> {
    /// `answer`, unless the user took the tab over since the agent was let use it.
    fn kept<T>(&self, answer: Result<T, BrowserError>) -> Result<T, BrowserError> {
        self.browser.kept(&self.tab, self.session, self.takeovers)?;
        answer
    }

    /// `work` once the agent's action under way on the tab finished, unless the user took the
    /// tab over meanwhile. The user's input waits for it.
    async fn acting<T>(
        &self,
        work: impl Future<Output = Result<T, BrowserError>>,
    ) -> Result<T, BrowserError> {
        let fence = self.browser.fence(&self.tab)?;
        let _acting = fence.lock().await;
        self.kept(Ok(()))?;
        work.await
    }

    /// What `action` did once the user approved it for `reason`, which the call waits up to
    /// [`AWAIT_SLICE`] for: else `waiting`, with the approval to await. The page is checked as
    /// for any op first, so the user never answers one it would refuse.
    async fn approved(&self, action: Action, reason: &str) -> Result<Value, BrowserError> {
        let waiter = self.waiter()?;
        let id = self
            .acting(async {
                self.browser.admit_action(&self.tab)?;
                let (action, subject) = perform::prepare(self.browser, &self.tab, action).await?;
                self.kept(Ok(()))?;
                let gate = Gate::Op {
                    action: Box::new(action),
                    subject,
                };
                let approval = Approval::new(waiter, reason, gate, self.takeovers);
                self.browser.ask_approval(&self.tab, approval)
            })
            .await?;
        self.answered(waiter, &id).await
    }

    /// Request `request` of the tab with its secrets, and its body when `body`, once the user
    /// approved showing them for `reason`, which the call waits up to [`AWAIT_SLICE`] for: else
    /// `waiting`, with the approval to await.
    async fn revealed(
        &self,
        request: u64,
        body: bool,
        reason: &str,
    ) -> Result<Value, BrowserError> {
        let waiter = self.waiter()?;
        let shown = self.kept(self.browser.shown_request(&self.tab, request))?;
        let gate = Gate::Reveal {
            request,
            body,
            shown,
        };
        let approval = Approval::new(waiter, reason, gate, self.takeovers);
        let id = self.browser.ask_approval(&self.tab, approval)?;
        self.answered(waiter, &id).await
    }

    /// The session that waits for an approval's answer.
    fn waiter(&self) -> Result<&str, BrowserError> {
        self.session
            .ok_or_else(|| BrowserError::Refused(APPROVAL_NEEDS_SESSION.to_owned()))
    }

    /// What approval `id`, which `waiter` asked for, came to within [`AWAIT_SLICE`]: else
    /// `waiting`, with the approval to await. The approval is withdrawn if the call goes first.
    async fn answered(&self, waiter: &str, id: &str) -> Result<Value, BrowserError> {
        let withdraw = Withdraw {
            browser: self.browser,
            tab: &self.tab,
            approval: id,
            waiter,
        };
        let answer = self
            .browser
            .await_hand_back(&self.tab, id, self.session, AWAIT_SLICE)
            .await;
        mem::forget(withdraw);
        approval::answered(&self.tab, id, answer?)
    }

    /// Where the tab ended up once its page loaded, or as far as it got within
    /// [`DEFAULT_WAIT`], or the dialog the page opened meanwhile.
    async fn loaded(&self) -> Result<Value, BrowserError> {
        let waited = async { Ok::<_, BrowserError>(self.wait_until(&Until::default()).await) };
        let complete = match self.browser.settle(&self.tab, waited).await? {
            Settled::Dialog(dialog) => return self.kept(Ok(paused(&self.tab, &dialog))),
            Settled::Done(waited) => waited.is_ok_and(|waited| waited.met),
        };
        let target = self.browser.target_of(&self.tab)?;
        let info = self
            .browser
            .cdp
            .call("Target.getTargetInfo", json!({ "targetId": target }), None)
            .await;
        let info = &self.kept(info.map_err(BrowserError::from))?["targetInfo"];
        Ok(
            json!({ "tab": self.tab, "url": info["url"], "title": info["title"], "loaded": complete, "untrusted": true }),
        )
    }

    /// Where the tab ended up once it loaded `url`, as [`Self::arrived`] says, or the dialog that
    /// held the navigation.
    async fn navigated(&self, url: &str, until: Option<Until>) -> Result<Value, BrowserError> {
        match self.acting(self.browser.navigate(&self.tab, url)).await? {
            Some(dialog) => Ok(paused(&self.tab, &dialog)),
            None => self.arrived(until).await,
        }
    }

    /// Where the tab ended up once it reloaded, as [`Self::arrived`] says, or the dialog that held
    /// the reload. The page counts as reloaded once its new document committed, or after
    /// [`DEFAULT_WAIT`].
    async fn reloaded(&self, until: Option<Until>) -> Result<Value, BrowserError> {
        let loader = || self.browser.with_tab(&self.tab, |tab| tab.loader.clone());
        let before = loader();
        if let Some(dialog) = self
            .acting(self.browser.page_call(&self.tab, RELOAD))
            .await?
        {
            return Ok(paused(&self.tab, &dialog));
        }
        let committed = async {
            let mut poll = time::interval(WAIT_POLL);
            while loader() == before {
                poll.tick().await;
            }
        };
        if time::timeout(DEFAULT_WAIT, committed).await.is_err() {
            tracing::debug!(
                tab = self.tab,
                "the reloaded page committed no new document"
            );
        }
        self.arrived(until).await
    }

    /// What `action` did on the tab, and then how the wait for `until` ended, or the dialog the
    /// page opened meanwhile.
    async fn performed(
        &self,
        project: &str,
        action: Action,
        until: Option<Until>,
    ) -> Result<Value, BrowserError> {
        let tab = &self.tab;
        let mut outcome = self
            .acting(async {
                self.browser.admit_action(tab)?;
                let outcome =
                    Box::pin(perform::perform(self.browser, tab, project, action)).await?;
                self.browser.co_drive(tab, CoDrive::stepped)?;
                Ok(json!(outcome))
            })
            .await?;
        let Some(until) = until else {
            return Ok(outcome);
        };
        match self.browser.settle(tab, self.wait_until(&until)).await? {
            Settled::Dialog(dialog) => self.kept(Ok(paused(tab, &dialog))),
            Settled::Done(waited) => {
                outcome["waited"] = json!(waited);
                Ok(outcome)
            }
        }
    }

    /// Where the tab ended up, as [`Self::loaded`] says, and then how the wait for `until` ended,
    /// or the dialog the page opened meanwhile.
    async fn arrived(&self, until: Option<Until>) -> Result<Value, BrowserError> {
        let mut arrived = self.loaded().await?;
        let Some(until) = until.filter(|_| arrived["dialog"].is_null()) else {
            return Ok(arrived);
        };
        match self
            .browser
            .settle(&self.tab, self.wait_until(&until))
            .await?
        {
            Settled::Dialog(dialog) => self.kept(Ok(paused(&self.tab, &dialog))),
            Settled::Done(waited) => {
                arrived["waited"] = json!(waited);
                Ok(arrived)
            }
        }
    }

    /// How the wait for `until` ended, polled until the page met it, its time passed, or the
    /// user took the tab over. A page that throws on the condition, as on a selector that is not
    /// one, ends it with the error; a page that does not answer, as while it navigates, is asked
    /// again until the time passes.
    async fn wait_until(&self, until: &Until) -> Result<Waited, BrowserError> {
        let (condition, within) = (until.condition()?, until.within());
        let started = Instant::now();
        let session = self.browser.session_of(&self.tab)?;
        let mut poll = time::interval(WAIT_POLL);
        loop {
            poll.tick().await;
            let asked = self.browser.cdp.call(
                "Runtime.evaluate",
                json!({ "expression": &condition, "returnByValue": true }),
                Some(&session),
            );
            let reply = time::timeout(within.saturating_sub(started.elapsed()), asked).await;
            self.kept(Ok(()))?;
            let met = match reply {
                Ok(Ok(reply)) => {
                    page_exception(&reply)?;
                    reply["result"]["value"] == json!(true)
                }
                Ok(Err(_)) | Err(_) => false,
            };
            if met || started.elapsed() >= within {
                return Ok(Waited {
                    met,
                    waited_ms: started.elapsed().as_millis() as u64,
                });
            }
        }
    }
}

/// Withdraws approval `approval` of `tab` when the call that asked for it goes before it ends.
struct Withdraw<'a> {
    browser: &'a Browser,
    tab: &'a str,
    approval: &'a str,
    waiter: &'a str,
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        self.browser
            .forget_wait(self.tab, self.approval, Some(self.waiter));
    }
}

/// A tab of project `project` the agent of `caller` may read: any but one the user controls or
/// one that shows a page the caller's policy blocks.
fn readable<'a>(
    browser: &'a Arc<Browser>,
    project: &str,
    caller: &Caller<'a>,
    tab: Option<&str>,
) -> Result<Admitted<'a>, BrowserError> {
    let tab = browser.resolve(project, tab)?;
    let takeovers = browser.readable(&tab, caller.session)?;
    caller.check_page(browser, &tab)?;
    Ok(Admitted {
        browser,
        session: caller.session,
        tab,
        takeovers,
    })
}

/// A tab of project `project` the agent of `caller` controls from then on, whose requests are held
/// to the caller's policy.
async fn claimed<'a>(
    browser: &'a Arc<Browser>,
    project: &str,
    caller: &Caller<'a>,
    tab: Option<&str>,
) -> Result<Admitted<'a>, BrowserError> {
    let tab = browser.resolve(project, tab)?;
    let takeovers = browser.claim_for_agent(&tab, caller.session)?;
    browser.hold_to(&tab, caller.policy.clone()).await?;
    Ok(Admitted {
        browser,
        session: caller.session,
        tab,
        takeovers,
    })
}

/// A [`claimed`] tab the agent may change, unless it shows a page the caller's policy blocks.
async fn agents<'a>(
    browser: &'a Arc<Browser>,
    project: &str,
    caller: &Caller<'a>,
    tab: Option<&str>,
) -> Result<Admitted<'a>, BrowserError> {
    let admitted = claimed(browser, project, caller, tab).await?;
    caller.check_page(browser, &admitted.tab)?;
    Ok(admitted)
}

/// `Page.captureScreenshot` of `tab` with `params`. A capture that a navigation overtook, or that
/// Chromium left unanswered, is taken once more after the page stopped loading.
pub(crate) async fn screenshot(
    browser: &Browser,
    tab: &str,
    params: Value,
) -> Result<Value, BrowserError> {
    let session = browser.session_of(tab)?;
    match browser
        .capture(tab, &session, params.clone(), CAPTURE_DEADLINE)
        .await
    {
        Err(BrowserError::Navigated | BrowserError::Cdp(CdpError::Timeout(_))) => {
            let _ = time::timeout(DEFAULT_WAIT, browser.stopped_loading(tab)).await;
            browser
                .capture(tab, &session, params, RETRY_CAPTURE_DEADLINE)
                .await
                .map_err(|error| BrowserError::Refused(format!("{SCREENSHOT_FAILED} ({error})")))
        }
        shot => shot,
    }
}

/// The page of tab `tab` as it shows before a screenshot, `None` when a dialog is open or the page
/// is too busy to tell.
async fn view(browser: &Browser, tab: &str) -> Option<Page> {
    let locus = Locus::page(browser, tab).ok()?;
    let viewed = browser.unless_dialog(tab, frames::page(browser, &locus));
    time::timeout(VIEW_WAIT, viewed).await.ok()??.ok()
}

async fn evaluate(browser: &Browser, tab: &str, expression: &str) -> Result<Value, BrowserError> {
    let session = browser.session_of(tab)?;
    let call = browser
        .cdp
        .call(EVALUATE, evaluation(expression), Some(&session));
    evaluated(tab, browser.settle(tab, call).await?)
}

/// Evaluates `expression` in frame `frame` of tab `tab` as the frame's own scripts run, through a
/// session of its own: only one with the runtime domain on hears of a frame's contexts.
async fn evaluate_in(
    browser: &Browser,
    tab: &str,
    frame: &str,
    expression: &str,
) -> Result<Value, BrowserError> {
    let number = frames::numbered(frame)
        .ok_or_else(|| BrowserError::Refused(format!("{NO_FRAME}; got {frame:?}")))?;
    let gone = || BrowserError::Refused(format!("{frame}: {FRAME_GONE}"));
    let locating = frames::answering(frames::locate(browser, tab, number));
    let locus = match browser.settle(tab, locating).await? {
        Settled::Dialog(dialog) => return Ok(paused(tab, &dialog)),
        Settled::Done(locus) => locus,
    };
    let target = browser
        .with_tab(tab, |tab| tab.target_of_session(&locus.session).to_owned())
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))?;
    let mut session = CaptureSession::attach_to(browser, &target).await?;
    session.call("Runtime.enable", json!({})).await?;
    let context = iter::from_fn(|| session.events.try_recv().ok())
        .map(|event| event["params"]["context"].clone())
        .find(|context| {
            let of = &context["auxData"];
            of["isDefault"] == true && of["frameId"] == *locus.frame
        })
        .ok_or_else(gone)?;
    let mut params = evaluation(expression);
    params["uniqueContextId"] = context["uniqueId"].clone();
    evaluated(
        tab,
        browser.settle(tab, session.call(EVALUATE, params)).await?,
    )
}

/// The parameters of a `Runtime.evaluate` of `expression`.
fn evaluation(expression: &str) -> Value {
    json!({ "expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true })
}

/// What an evaluation on `tab` answered, or the dialog that stopped it.
fn evaluated(tab: &str, settled: Settled<Value>) -> Result<Value, BrowserError> {
    match settled {
        Settled::Dialog(dialog) => Ok(paused(tab, &dialog)),
        Settled::Done(reply) => {
            page_exception(&reply)?;
            Ok(json!({ "tab": tab, "value": reply["result"]["value"], "untrusted": true }))
        }
    }
}

/// The answer to a call that `dialog` stopped on `tab`, which the agent answers with
/// `browser.dialog` or hands to the user.
fn paused(tab: &str, dialog: &Dialog) -> Value {
    json!({ "tab": tab, "dialog": dialog, "hint": DIALOG_OPEN, "untrusted": true })
}

/// Tab `tab`'s HTML as its scripts left it, or that of the first element `selector` matches, up
/// to [`MAX_HTML_BYTES`].
async fn html(browser: &Browser, tab: &str, selector: Option<&str>) -> Result<Value, BrowserError> {
    let session = browser.session_of(tab)?;
    let markup = async {
        let document = browser
            .cdp
            .call("DOM.getDocument", json!({ "depth": 0 }), Some(&session))
            .await?;
        let mut node = document["root"]["nodeId"].clone();
        if let Some(selector) = selector {
            let found = browser
                .cdp
                .call(
                    "DOM.querySelector",
                    json!({ "nodeId": node, "selector": selector }),
                    Some(&session),
                )
                .await
                .map_err(|error| BrowserError::Refused(format!("{selector:?}: {error}")))?;
            node = found["nodeId"].clone();
            if node == json!(0) {
                return Err(BrowserError::Refused(format!("{NO_MATCH} {selector:?}")));
            }
        }
        Ok(browser
            .cdp
            .call(
                "DOM.getOuterHTML",
                json!({ "nodeId": node }),
                Some(&session),
            )
            .await?)
    };
    let markup = browser
        .unless_dialog(tab, markup)
        .await
        .ok_or_else(|| BrowserError::Refused(DIALOG_OPEN.to_owned()))??;
    let mut html = markup["outerHTML"].as_str().unwrap_or_default().to_owned();
    let truncated = html.len() > MAX_HTML_BYTES;
    html.truncate(html.floor_char_boundary(MAX_HTML_BYTES));
    let (url, title) = browser
        .with_tab(tab, |state| (state.url.clone(), state.title.clone()))
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))?;
    Ok(json!(PageHtml {
        tab: tab.to_owned(),
        url,
        title,
        html,
        truncated,
        untrusted: true,
    }))
}

/// The answer to a `download` call that found `found` for `guid`.
pub fn downloaded(found: Option<(Download, PathBuf)>, guid: &str) -> Result<Value, BrowserError> {
    let (download, path) =
        found.ok_or_else(|| BrowserError::Refused(format!("{NO_DOWNLOAD}: {guid}")))?;
    Ok(json!(DownloadedFile {
        guid: download.guid,
        name: download.name,
        url: download.url,
        path,
        untrusted: true,
    }))
}

pub(crate) fn page_exception(reply: &Value) -> Result<(), BrowserError> {
    match reply.get("exceptionDetails") {
        Some(details) => Err(BrowserError::Page(
            details["exception"]["description"]
                .as_str()
                .or(details["text"].as_str())
                .unwrap_or("exception")
                .to_owned(),
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::emulation::{Preset, Throttle};
    use crate::render::Theme;

    const CAPTURE: &str = "cap_0123456789ab";
    const OTHER_CAPTURE: &str = "cap_ba9876543210";

    #[test_case(json!({"action": "status"}), AgentRequest::Status ; "status")]
    #[test_case(json!({"action": "perform", "tab": "T", "op": "type", "element": "e2", "guard": "g", "value": "hi"}), AgentRequest::Perform { tab: Some("T".to_owned()), op: Op::Type, element: Some("e2".to_owned()), guard: Some("g".to_owned()), value: Some("hi".to_owned()), label: None, role: None, at: None, to: None, approve: None } ; "perform")]
    #[test_case(json!({"action": "perform", "op": "click", "label": "Save", "role": "button"}), AgentRequest::Perform { tab: None, op: Op::Click, element: None, guard: None, value: None, label: Some("Save".to_owned()), role: Some("button".to_owned()), at: None, to: None, approve: None } ; "perform_by_label")]
    #[test_case(json!({"action": "perform", "op": "click", "label": "Send", "approve": "Send the reply"}), AgentRequest::Perform { tab: None, op: Op::Click, element: None, guard: None, value: None, label: Some("Send".to_owned()), role: None, at: None, to: None, approve: Some("Send the reply".to_owned()) } ; "perform_once_approved")]
    #[test_case(json!({"action": "perform", "op": "scroll_down"}), AgentRequest::Perform { tab: None, op: Op::ScrollDown, element: None, guard: None, value: None, label: None, role: None, at: None, to: None, approve: None } ; "perform_on_the_page")]
    #[test_case(json!({"action": "drive", "tab": "T", "event": {"kind": "end", "run": "brn_sign-up", "waiting": "solve the check"}}), AgentRequest::Drive { tab: Some("T".to_owned()), event: RunEvent::End { run: "brn_sign-up".to_owned(), waiting: Some("solve the check".to_owned()) } } ; "drive_ends_waiting")]
    #[test_case(json!({"action": "observe", "marks": true, "crops": ["e1"]}), AgentRequest::Observe { tab: None, marks: true, crops: vec!["e1".to_owned()], run: None, origins: None } ; "observe")]
    #[test_case(json!({"action": "wait_for", "text": "Done"}), AgentRequest::WaitFor { tab: None, text: Some("Done".to_owned()), selector: None, url: None, timeout_ms: None } ; "wait_for")]
    #[test_case(json!({"action": "open", "url": "a"}), AgentRequest::Open { url: "a".to_owned(), profile: None, incognito: false, name: None, wait_for: None } ; "open_in_the_projects_profile")]
    #[test_case(json!({"action": "open", "url": "a", "profile": "work", "incognito": true}), AgentRequest::Open { url: "a".to_owned(), profile: Some("work".to_owned()), incognito: true, name: None, wait_for: None } ; "open_incognito_in_a_named_profile")]
    #[test_case(json!({"action": "open", "url": "a", "name": "docs login"}), AgentRequest::Open { url: "a".to_owned(), profile: None, incognito: false, name: Some("docs login".to_owned()), wait_for: None } ; "open_named")]
    #[test_case(json!({"action": "navigate", "url": "a", "wait_for": {"text": "Feed", "timeout_ms": 5000}}), AgentRequest::Navigate { tab: None, url: "a".to_owned(), wait_for: Some(Until { text: Some("Feed".to_owned()), timeout_ms: Some(5000), ..Until::default() }) } ; "navigate_waiting_for_text")]
    #[test_case(json!({"action": "html", "selector": "main"}), AgentRequest::Html { tab: None, selector: Some("main".to_owned()) } ; "html_of_an_element")]
    #[test_case(json!({"action": "capture_status", "capture": CAPTURE}), AgentRequest::CaptureStatus { capture: CAPTURE.to_owned() } ; "capture_status")]
    #[test_case(json!({"action": "capture_cancel", "capture": CAPTURE}), AgentRequest::CaptureCancel { capture: CAPTURE.to_owned() } ; "capture_cancel")]
    #[test_case(json!({"action": "capture_file", "capture": CAPTURE}), AgentRequest::CaptureFile { capture: CAPTURE.to_owned() } ; "capture_file")]
    #[test_case(json!({"action": "capture_start", "kind": "cpu", "options": {"interval_us": 50}}), AgentRequest::CaptureStart { tab: None, kind: CaptureKind::Cpu, options: CaptureOptions { interval_us: Some(50), screenshots: None } } ; "capture_start")]
    #[test_case(json!({"action": "capture_start", "kind": "trace", "options": {"screenshots": true}}), AgentRequest::CaptureStart { tab: None, kind: CaptureKind::Trace, options: CaptureOptions { interval_us: None, screenshots: Some(true) } } ; "capture_start_a_trace")]
    #[test_case(json!({"action": "capture_stop", "capture": CAPTURE}), AgentRequest::CaptureStop { capture: CAPTURE.to_owned() } ; "capture_stop")]
    #[test_case(json!({"action": "inspect", "capture": CAPTURE, "query": {"function": "hot"}}), AgentRequest::Inspect { capture: CAPTURE.to_owned(), query: json!({"function": "hot"}) } ; "inspect")]
    #[test_case(json!({"action": "metrics", "tab": "T"}), AgentRequest::Metrics { tab: Some("T".to_owned()) } ; "metrics")]
    #[test_case(json!({"action": "measure", "reload": true}), AgentRequest::Measure { tab: None, kinds: Vec::new(), options: CaptureOptions::default(), reload: true, navigate: None, perform: None, wait_for: None } ; "measure_a_reload")]
    #[test_case(json!({"action": "measure", "kinds": ["cpu"], "perform": {"op": "click", "label": "Sort"}, "wait_for": {"text": "Sorted"}}), AgentRequest::Measure { tab: None, kinds: vec![CaptureKind::Cpu], options: CaptureOptions::default(), reload: false, navigate: None, perform: Some(Box::new(Action { op: Op::Click, element: None, guard: None, value: None, label: Some("Sort".to_owned()), role: None, at: None, to: None })), wait_for: Some(Until { text: Some("Sorted".to_owned()), ..Until::default() }) } ; "measure_an_op")]
    #[test_case(json!({"action": "memory", "tab": "T"}), AgentRequest::Memory { tab: Some("T".to_owned()), gc: false } ; "memory")]
    #[test_case(json!({"action": "heap_snapshot", "gc": true}), AgentRequest::HeapSnapshot { tab: None, gc: true } ; "heap_snapshot_after_a_gc")]
    #[test_case(json!({"action": "heap_diff", "a": CAPTURE, "b": OTHER_CAPTURE}), AgentRequest::HeapDiff { a: CAPTURE.to_owned(), b: OTHER_CAPTURE.to_owned() } ; "heap_diff")]
    #[test_case(json!({"action": "capture_start", "kind": "heap_sampling"}), AgentRequest::CaptureStart { tab: None, kind: CaptureKind::HeapSampling, options: CaptureOptions::default() } ; "capture_start_heap_sampling")]
    #[test_case(json!({"action": "capture_start", "kind": "coverage"}), AgentRequest::CaptureStart { tab: None, kind: CaptureKind::Coverage, options: CaptureOptions::default() } ; "capture_start_coverage")]
    #[test_case(json!({"action": "emulate", "tab": "T", "network": "slow-3g", "cpu": 4, "cache": "disabled"}), AgentRequest::Emulate { tab: Some("T".to_owned()), network: Some(NetworkSetting::Preset(Preset::Slow3g)), cpu: Some(4.0), cache: Some(Cache::Disabled), reset: false } ; "emulate")]
    #[test_case(json!({"action": "emulate", "network": {"latency_ms": 300, "download_kbps": 750, "upload_kbps": 250}}), AgentRequest::Emulate { tab: None, network: Some(NetworkSetting::Custom(Throttle { latency_ms: 300.0, download_kbps: 750.0, upload_kbps: 250.0 })), cpu: None, cache: None, reset: false } ; "emulate_a_network_of_its_own")]
    #[test_case(json!({"action": "emulate", "reset": true}), AgentRequest::Emulate { tab: None, network: None, cpu: None, cache: None, reset: true } ; "emulate_reset")]
    #[test_case(json!({"action": "route", "tab": "T", "url": "*/api/*", "method": "POST", "fulfill": {"status": 503, "headers": {"Retry-After": "5"}, "body": "down"}, "times": 1}), AgentRequest::Route { tab: Some("T".to_owned()), url: "*/api/*".to_owned(), method: Some("POST".to_owned()), block: false, fulfill: Some(Fulfill { status: Some(503), headers: [("Retry-After".to_owned(), "5".to_owned())].into(), body: "down".to_owned() }), delay_ms: None, times: Some(1) } ; "route_fulfill")]
    #[test_case(json!({"action": "route", "url": "*.png", "block": true}), AgentRequest::Route { tab: None, url: "*.png".to_owned(), method: None, block: true, fulfill: None, delay_ms: None, times: None } ; "route_block")]
    #[test_case(json!({"action": "unroute", "all": true}), AgentRequest::Unroute { tab: None, route: None, all: true } ; "unroute_all")]
    #[test_case(json!({"action": "stop_script", "tab": "T"}), AgentRequest::StopScript { tab: Some("T".to_owned()) } ; "stop_script")]
    fn requests_parse_as_the_module_sends_them(value: Value, expected: AgentRequest) {
        assert_eq!(
            serde_json::from_value::<AgentRequest>(value).unwrap(),
            expected
        );
    }

    #[test_case(false ; "legacy_html")]
    #[test_case(true ; "native_svg")]
    fn only_svg_adds_a_flag_to_the_render_request(svg: bool) {
        let frame = Frame::new(None, None, false, Theme::Light).unwrap();
        let page = "<svg/>".to_owned();
        let mut wire = json!({ "action": "render", "page": page, "frame": frame });
        if svg {
            wire["svg"] = json!(true);
        }
        let request = AgentRequest::Render { page, frame, svg };
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<AgentRequest>(wire).unwrap(),
            request
        );
    }

    #[test_case(AgentRequest::Status, true ; "status_reads")]
    #[test_case(AgentRequest::Observe { tab: None, marks: true, crops: Vec::new(), run: None, origins: None }, true ; "observe_reads")]
    #[test_case(AgentRequest::Html { tab: None, selector: None }, true ; "html_reads")]
    #[test_case(AgentRequest::Perform { tab: None, op: Op::Wait, element: None, guard: None, value: None, label: None, role: None, at: None, to: None, approve: None }, false ; "perform_changes")]
    #[test_case(AgentRequest::Evaluate { tab: None, expression: "1".to_owned(), frame: None }, false ; "evaluate_changes")]
    #[test_case(AgentRequest::Drive { tab: None, event: RunEvent::End { run: "brn_sign-up".to_owned(), waiting: None } }, false ; "drive_changes")]
    #[test_case(AgentRequest::Open { url: "a".to_owned(), profile: None, incognito: true, name: None, wait_for: None }, false ; "open_changes")]
    #[test_case(AgentRequest::CaptureStatus { capture: CAPTURE.to_owned() }, true ; "capture_status_reads")]
    #[test_case(AgentRequest::CaptureFile { capture: CAPTURE.to_owned() }, true ; "capture_file_reads")]
    #[test_case(AgentRequest::CaptureCancel { capture: CAPTURE.to_owned() }, false ; "capture_cancel_changes")]
    #[test_case(AgentRequest::CaptureStart { tab: None, kind: CaptureKind::Cpu, options: CaptureOptions::default() }, false ; "capture_start_changes")]
    #[test_case(AgentRequest::CaptureStop { capture: CAPTURE.to_owned() }, false ; "capture_stop_changes")]
    #[test_case(AgentRequest::Inspect { capture: CAPTURE.to_owned(), query: json!({}) }, true ; "inspect_reads")]
    #[test_case(AgentRequest::Metrics { tab: None }, true ; "metrics_reads")]
    #[test_case(AgentRequest::Measure { tab: None, kinds: Vec::new(), options: CaptureOptions::default(), reload: true, navigate: None, perform: None, wait_for: None }, false ; "measure_changes")]
    #[test_case(AgentRequest::Memory { tab: None, gc: false }, true ; "memory_reads")]
    #[test_case(AgentRequest::Memory { tab: None, gc: true }, false ; "memory_after_a_gc_changes")]
    #[test_case(AgentRequest::HeapSnapshot { tab: None, gc: false }, false ; "heap_snapshot_changes")]
    #[test_case(AgentRequest::HeapDiff { a: CAPTURE.to_owned(), b: OTHER_CAPTURE.to_owned() }, true ; "heap_diff_reads")]
    #[test_case(AgentRequest::Emulate { tab: None, network: None, cpu: None, cache: None, reset: true }, false ; "emulate_changes")]
    #[test_case(AgentRequest::Route { tab: None, url: "*".to_owned(), method: None, block: true, fulfill: None, delay_ms: None, times: None }, false ; "route_changes")]
    #[test_case(AgentRequest::Unroute { tab: None, route: None, all: true }, false ; "unroute_changes")]
    #[test_case(AgentRequest::StopScript { tab: None }, false ; "stop_script_changes")]
    fn read_only_requests_are_the_reads(request: AgentRequest, read_only: bool) {
        assert_eq!(request.is_read_only(), read_only);
    }

    #[test_case(AgentRequest::Evaluate { tab: None, expression: "1".to_owned(), frame: None }, true ; "evaluate_is_watched")]
    #[test_case(AgentRequest::WaitFor { tab: None, text: None, selector: None, url: None, timeout_ms: None }, false ; "wait_for_is_not")]
    #[test_case(AgentRequest::Memory { tab: None, gc: false }, true ; "memory_is_watched")]
    #[test_case(AgentRequest::Memory { tab: None, gc: true }, false ; "memory_after_a_gc_is_not")]
    #[test_case(AgentRequest::HeapSnapshot { tab: None, gc: false }, false ; "heap_snapshot_is_not")]
    #[test_case(AgentRequest::CaptureStart { tab: None, kind: CaptureKind::Cpu, options: CaptureOptions::default() }, false ; "capture_start_is_not")]
    #[test_case(AgentRequest::Measure { tab: None, kinds: Vec::new(), options: CaptureOptions::default(), reload: true, navigate: None, perform: None, wait_for: None }, false ; "measure_is_not")]
    #[test_case(AgentRequest::StopScript { tab: None }, false ; "stop_script_is_not")]
    #[test_case(AgentRequest::Open { url: "a".to_owned(), profile: None, incognito: false, name: None, wait_for: None }, false ; "open_is_not")]
    fn the_watchdog_watches_calls_that_wait_on_the_page(request: AgentRequest, watched: bool) {
        assert_eq!(request.waits_on_the_page(), watched);
    }

    #[test_case(json!({"action": "capture_start", "kind": "cpu", "options": {"interval": 50}}) ; "an_unknown_capture_option")]
    #[test_case(json!({"action": "measure", "reload": true, "perform": {"op": "click", "selector": "b"}}) ; "an_unknown_op_field")]
    fn requests_with_unknown_fields_are_refused(value: Value) {
        assert!(serde_json::from_value::<AgentRequest>(value).is_err());
    }

    #[test_case(true, None, false, true ; "a_reload")]
    #[test_case(false, Some("example.com"), false, true ; "a_navigation")]
    #[test_case(false, None, true, true ; "an_op")]
    #[test_case(false, None, false, false ; "nothing")]
    #[test_case(true, Some("example.com"), false, false ; "a_reload_and_a_navigation")]
    #[test_case(true, None, true, false ; "a_reload_and_an_op")]
    fn measure_records_around_exactly_one_action(
        reload: bool,
        navigate: Option<&str>,
        perform: bool,
        accepted: bool,
    ) {
        let action = perform.then(|| {
            Box::new(Action {
                op: Op::Click,
                element: Some("e1".to_owned()),
                guard: None,
                value: None,
                label: None,
                role: None,
                at: None,
                to: None,
            })
        });

        let step = Step::of(reload, navigate.map(str::to_owned), action);

        match accepted {
            true => assert!(step.is_ok()),
            false => assert_eq!(
                step.err(),
                Some(BrowserError::Refused(ONE_ACTION.to_owned()))
            ),
        }
    }

    #[test_case(Owner::User, false, Some(HELD_BY_USER) ; "the_users_tab_is_hidden")]
    #[test_case(Owner::Agent, true, Some(AWAITING_APPROVAL) ; "a_tab_awaiting_approval_is_hidden")]
    #[test_case(Owner::Agent, false, None ; "the_agents_tab_shows")]
    #[test_case(Owner::Unclaimed, false, None ; "a_free_tab_shows")]
    fn status_hides_tabs_the_user_controls_or_is_asked_about(
        owner: Owner,
        asking: bool,
        marker: Option<&str>,
    ) {
        let approval = asking.then(|| {
            json!({ "id": "apr_send-1", "session": "s1", "title": null, "reason": "Send",
                "op": "type", "label": "Message", "role": "textbox", "value": "secret plan",
                "clipped": false, "rect": null, "since": 0 })
        });
        let summary: TabSummary = serde_json::from_value(json!({
            "id": "T", "url": "https://bank.example/", "title": "Bank", "loading": false,
            "favicon": "data:,", "owner": owner, "incognito": false, "active": true,
            "canBack": false, "canForward": false, "dialog": null, "fileChooser": null,
            "driving": null, "blocked": 0,
            "hold": { "session": "s1", "title": null, "reason": null, "since": 0 },
            "approval": approval, "routes": [],
        }))
        .unwrap();

        let [listed] = listed(&[summary]).try_into().unwrap();

        let shown: Vec<_> = HELD_HIDES
            .iter()
            .filter(|field| listed.get(**field).is_some())
            .collect();
        assert_eq!(shown.is_empty(), marker.is_some(), "{listed}");
        for flag in [HELD_BY_USER, AWAITING_APPROVAL] {
            assert_eq!(listed.get(flag).is_some(), marker == Some(flag), "{listed}");
        }
    }

    #[test_case("localhost:5173", Some("http://localhost:5173") ; "dev_server")]
    #[test_case("about:blank", Some("about:blank") ; "blank")]
    #[test_case("data:text/html,hi", Some("data:text/html,hi") ; "inline")]
    #[test_case("file:///etc/passwd", None ; "local_file")]
    #[test_case("chrome://settings", None ; "browser_page")]
    #[test_case("about:settings", None ; "about_alias")]
    #[test_case("javascript:alert(1)", None ; "script")]
    fn the_agent_opens_web_pages_only(url: &str, expected: Option<&str>) {
        let opened = reachable(url);
        match expected {
            Some(expected) => assert_eq!(opened, Ok(expected.to_owned())),
            None => assert_eq!(
                opened,
                Err(BrowserError::Refused(SCHEME_REFUSED.to_owned()))
            ),
        }
    }
}
