//! A Chromium trace, as `Tracing.end` streams it and DevTools' Performance panel opens it, read
//! for the tab that recorded it: what its renderer's main thread spent the time on, its long
//! tasks and forced layouts, and its paint and layout-shift vitals. A trace recorded on a tab
//! lists that tab's frames as it starts, which tells the tab's renderers from the rest. The file is
//! read twice, streaming, so a large trace never sits in memory whole.
//!
//! The main thread's time is split as DevTools splits it: each event DevTools names counts its
//! own time, less its children's, to its category, and a task's time outside any of them is
//! `system`. Events DevTools never shows leave their time to the event around them.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;
use std::sync::LazyLock;

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use super::cpu::{Place, millis};
use crate::network::StackFrame;

/// The categories DevTools' Performance panel records with JavaScript samples on, less the full
/// text of every script.
const CATEGORIES: &[&str] = &[
    "blink.console",
    "blink.user_timing",
    "loading",
    "devtools.timeline",
    "disabled-by-default-devtools.target-rundown",
    "disabled-by-default-devtools.timeline.frame",
    "disabled-by-default-devtools.timeline.stack",
    "disabled-by-default-devtools.timeline",
    "disabled-by-default-devtools.v8-source-rundown",
    "disabled-by-default-layout_shift.debug",
    "disabled-by-default-v8.inspector",
    "disabled-by-default-v8.cpu_profiler.hires",
    "disabled-by-default-v8.cpu_profiler",
    "disabled-by-default-lighthouse",
    "v8.execute",
    "v8",
    "cppgc",
    "navigation",
    "rail",
];
const SCREENSHOTS: &str = "disabled-by-default-devtools.screenshot";
const EVERY_OTHER_CATEGORY: &str = "*";
/// What Chromium keeps of a trace while it records, in KiB; past it, it records no more.
const BUFFER_KIB: u64 = 512 * 1024;
const MIB: u64 = 1024 * 1024;
/// The largest trace a summary or `inspect` reads.
pub(crate) const MAX_READ_BYTES: u64 = 256 * MIB;
/// A task of the main thread longer than this is a long task, as the web's Long Tasks API counts.
const LONG_TASK_US: f64 = 50_000.0;
const MICROS_PER_MILLI: f64 = 1000.0;
const THOUSANDTHS: f64 = 1000.0;
/// The most long tasks and forced layouts a summary lists.
const TOP: usize = 10;
const TOP_SHIFTS: usize = 5;
const DEFAULT_INSPECT_LIMIT: usize = 10;
const MAX_INSPECT_LIMIT: usize = 50;
/// The frames of a forced layout's stack kept, innermost first.
const STACK_FRAMES: usize = 3;
/// A layout shift this long after the previous one, or this long after its window's first, opens
/// a new session window of CLS.
const SHIFT_GAP_US: f64 = 1_000_000.0;
const SHIFT_WINDOW_US: f64 = 5_000_000.0;
const ANONYMOUS: &str = "(anonymous)";
const EVENTS: &str = "traceEvents";
/// Trace call frames count lines and columns from 1, a CPU profile's from 0.
const ONE_BASED: u64 = 1;
const ZERO_BASED: u64 = 0;
const METADATA: &str = "M";
const COMPLETE: &str = "X";
const BEGIN: &str = "B";
const END: &str = "E";
const THREAD_NAME: &str = "thread_name";
const RENDERER_MAIN: &str = "CrRendererMain";
const TRACING_STARTED: &str = "TracingStartedInBrowser";
const FRAME_COMMITTED: &str = "FrameCommittedInBrowser";
const PROCESS_READY: &str = "ProcessReadyInBrowser";
const RUN_TASK: &str = "RunTask";
const FUNCTION_CALL: &str = "FunctionCall";
const LAYOUT: &str = "Layout";
const UPDATE_LAYOUT_TREE: &str = "UpdateLayoutTree";
const PROFILE: &str = "Profile";
const PROFILE_CHUNK: &str = "ProfileChunk";
const NAVIGATION_START: &str = "navigationStart";
const FIRST_CONTENTFUL_PAINT: &str = "firstContentfulPaint";
const LCP_CANDIDATE: &str = "largestContentfulPaint::Candidate";
const LAYOUT_SHIFT: &str = "LayoutShift";
/// DevTools' categories of what the main thread does, by event name (`Styles.ts`).
const SCRIPTING: &[&str] = &[
    "EventDispatch",
    "TimerInstall",
    "TimerRemove",
    "TimerFire",
    "XHRLoad",
    "XHRReadyStateChange",
    "v8.compile",
    "v8.produceCache",
    "V8.CompileCode",
    "V8.OptimizeCode",
    "EvaluateScript",
    "V8.CompileModule",
    "v8.produceModuleCache",
    "v8.evaluateModule",
    "v8.parseOnBackgroundParsing",
    "v8.deserializeOnBackground",
    "TimeStamp",
    "ConsoleTime",
    "UserTiming",
    "RunMicrotasks",
    FUNCTION_CALL,
    "GCEvent",
    "MajorGC",
    "MinorGC",
    "CppGC.IncrementalSweep",
    "BlinkGC.AtomicPhase",
    "RequestAnimationFrame",
    "CancelAnimationFrame",
    "FireAnimationFrame",
    "RequestIdleCallback",
    "CancelIdleCallback",
    "FireIdleCallback",
    "WebSocketCreate",
    "WebSocketDestroy",
    "WebSocketSend",
    "WebSocketReceive",
    "WebSocketSendHandshakeRequest",
    "WebSocketReceiveHandshakeResponse",
    "EmbedderCallback",
    "SchedulePostTaskCallback",
    "RunPostTaskCallback",
    "AbortPostTaskCallback",
    "V8Console::runTask",
    "HandlePostMessage",
    "SchedulePostMessage",
];
const RENDERING: &[&str] = &[
    "Animation",
    "HitTest",
    UPDATE_LAYOUT_TREE,
    "Layerize",
    LAYOUT,
    "UpdateLayerTree",
    "PrePaint",
    "ScrollLayer",
    "RequestMainThreadFrame",
    "BeginFrame",
    "BeginMainThreadFrame",
    "DrawFrame",
    "ScheduleStyleRecalculation",
    "InvalidateLayout",
    "ComputeIntersections",
];
const PAINTING: &[&str] = &[
    "PaintSetup",
    "Paint",
    "PaintImage",
    "UpdateLayer",
    "RasterTask",
    "Commit",
    "CompositeLayers",
    "Decode Image",
];
const LOADING: &[&str] = &[
    "ParseHTML",
    "ParseAuthorStyleSheet",
    "ResourceWillSendRequest",
    "ResourceSendRequest",
    "ResourceReceiveResponse",
    "ResourceReceivedData",
    "ResourceFinish",
    "FrameStartedLoading",
];
pub(crate) const NO_TRACE_QUERY: &str =
    "inspect of a trace capture needs `long_task`, or `from_ms` and `to_ms` with from_ms < to_ms";
pub(crate) const NO_LONG_TASK: &str =
    "the trace has no long task at that index; its summary numbers them from 0, longest first";

static KINDS: LazyLock<HashMap<&'static str, Kind>> = LazyLock::new(|| {
    let mut kinds = HashMap::from([(RUN_TASK, Kind::Task)]);
    for (names, kind) in [
        (SCRIPTING, Kind::Scripting),
        (RENDERING, Kind::Rendering),
        (PAINTING, Kind::Painting),
        (LOADING, Kind::Loading),
    ] {
        kinds.extend(names.iter().map(|name| (*name, kind)));
    }
    kinds
});

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub(crate) enum TraceError {
    #[error(
        "the trace is {} MiB, more than the {} MiB a summary reads; Chrome's DevTools opens it",
        .bytes / MIB,
        .limit / MIB
    )]
    TooLarge { bytes: u64, limit: u64 },
    #[error("the trace is not one Chromium writes: {0}")]
    Unreadable(String),
    #[error("the trace names no tab, so no tab recorded it")]
    NoTab,
    #[error("{0}")]
    Query(&'static str),
}

/// What `Tracing.start` takes to record what DevTools' Performance panel records, as JSON
/// streamed once stopped, with screenshots when `screenshots`.
pub(crate) fn start_params(screenshots: bool) -> Value {
    let mut included = CATEGORIES.to_vec();
    if screenshots {
        included.push(SCREENSHOTS);
    }
    json!({
        "transferMode": "ReturnAsStream",
        "streamFormat": "json",
        "traceConfig": {
            "recordMode": "recordUntilFull",
            "traceBufferSizeInKb": BUFFER_KIB,
            "includedCategories": included,
            "excludedCategories": [EVERY_OTHER_CATEGORY],
        },
    })
}

/// What `inspect` asks of a trace capture: long task `long_task` of the summary, or the time
/// from `from_ms` to `to_ms` after the trace started, with at most `limit` functions listed.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct TraceQuery {
    pub long_task: Option<usize>,
    pub from_ms: Option<f64>,
    pub to_ms: Option<f64>,
    pub limit: Option<usize>,
}

impl TraceQuery {
    pub(crate) fn limit(&self) -> usize {
        self.limit
            .unwrap_or(DEFAULT_INSPECT_LIMIT)
            .min(MAX_INSPECT_LIMIT)
    }
}

#[derive(Deserialize)]
struct Event {
    #[serde(default)]
    name: String,
    #[serde(default)]
    ph: String,
    #[serde(default)]
    ts: f64,
    #[serde(default)]
    dur: f64,
    #[serde(default)]
    pid: Value,
    #[serde(default)]
    tid: Value,
    #[serde(default)]
    id: Value,
    #[serde(default)]
    args: Value,
}

/// A thread of a process, as `(pid, tid)`.
type Thread = (u64, u64);

impl Event {
    fn thread(&self) -> Thread {
        (number(&self.pid), number(&self.tid))
    }
}

/// The trace's top-level value: an object holding `traceEvents`, or the events alone.
struct TraceFile<'a, F>(&'a mut F);

impl<'de, F: FnMut(Event)> Visitor<'de> for TraceFile<'_, F> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an object holding traceEvents, or an array of trace events")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            match key == EVENTS {
                true => map.next_value_seed(TraceEvents(&mut *self.0))?,
                false => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
        TraceEvents(self.0).visit_seq(seq)
    }
}

/// The events, each handed over as it is read.
struct TraceEvents<'a, F>(&'a mut F);

impl<'de, F: FnMut(Event)> DeserializeSeed<'de> for TraceEvents<'_, F> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, F: FnMut(Event)> Visitor<'de> for TraceEvents<'_, F> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an array of trace events")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(event) = seq.next_element::<Event>()? {
            (self.0)(event);
        }
        Ok(())
    }
}

/// Hands each event of the trace at `path` to `visit`, in the file's order.
fn each_event(path: &Path, mut visit: impl FnMut(Event)) -> Result<(), TraceError> {
    let file = File::open(path).map_err(|error| TraceError::Unreadable(error.to_string()))?;
    let mut deserializer = serde_json::Deserializer::from_reader(BufReader::new(file));
    deserializer
        .deserialize_any(TraceFile(&mut visit))
        .and_then(|()| deserializer.end())
        .map_err(|error| TraceError::Unreadable(error.to_string()))
}

/// A frame of the trace as its browser process tells of it: the renderer it runs in, and its
/// parent frame.
struct FrameSeen {
    frame: String,
    parent: Option<String>,
    process: Option<u64>,
}

impl FrameSeen {
    fn of(data: &Value) -> Option<Self> {
        Some(Self {
            frame: data["frame"]
                .as_str()
                .filter(|id| !id.is_empty())?
                .to_owned(),
            parent: data["parent"].as_str().map(str::to_owned),
            process: data["processId"].as_u64(),
        })
    }
}

/// What the first read of a trace learns: when it started and ended, the tab's frames, and the
/// main threads of every renderer.
#[derive(Default)]
struct Scan {
    started: Option<f64>,
    first: Option<f64>,
    last: f64,
    /// The tab's frames as the trace started.
    frames: Vec<FrameSeen>,
    /// The frames that committed a document, or whose renderer got ready, since.
    since: Vec<FrameSeen>,
    renderers: HashSet<Thread>,
}

impl Scan {
    fn add(&mut self, event: Event) {
        if event.ph == METADATA {
            if event.name == THREAD_NAME && event.args["name"] == RENDERER_MAIN {
                self.renderers.insert(event.thread());
            }
            return;
        }
        if event.ts > 0.0 {
            self.first = Some(self.first.map_or(event.ts, |first| first.min(event.ts)));
            self.last = self.last.max(event.ts + event.dur);
        }
        let data = &event.args["data"];
        match event.name.as_str() {
            TRACING_STARTED => {
                self.started = Some(event.ts);
                self.frames = data["frames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(FrameSeen::of)
                    .collect();
            }
            FRAME_COMMITTED | PROCESS_READY => self.since.extend(FrameSeen::of(data)),
            _ => {}
        }
    }

    /// Which frames, renderers and threads are the tab's.
    fn scope(self) -> Result<Scope, TraceError> {
        let main = self
            .frames
            .iter()
            .find(|frame| frame.parent.is_none())
            .ok_or(TraceError::NoTab)?
            .frame
            .clone();
        let mut frames: HashSet<String> =
            self.frames.iter().map(|seen| seen.frame.clone()).collect();
        loop {
            let added: Vec<String> = self
                .since
                .iter()
                .filter(|seen| {
                    !frames.contains(&seen.frame)
                        && seen
                            .parent
                            .as_ref()
                            .is_some_and(|parent| frames.contains(parent))
                })
                .map(|seen| seen.frame.clone())
                .collect();
            if added.is_empty() {
                break;
            }
            frames.extend(added);
        }
        let seen = || self.frames.iter().chain(&self.since);
        let processes = |of: &dyn Fn(&FrameSeen) -> bool| -> HashSet<u64> {
            seen()
                .filter(|seen| of(seen))
                .filter_map(|seen| seen.process)
                .collect()
        };
        let main_processes = processes(&|seen| seen.frame == main);
        let tab_processes = processes(&|seen| frames.contains(&seen.frame));
        let threads = self
            .renderers
            .iter()
            .filter(|(pid, _)| main_processes.contains(pid))
            .copied()
            .collect();
        let other_renderers = self
            .renderers
            .iter()
            .filter(|(pid, _)| !tab_processes.contains(pid))
            .count();
        let start = self.started.or(self.first).unwrap_or_default();
        Ok(Scope {
            main,
            frames,
            processes: main_processes,
            threads,
            other_renderers,
            start,
            end: self.last.max(start),
        })
    }
}

/// The tab in a trace: its top frame, every frame of it, and the renderers and main threads of
/// its top frame.
struct Scope {
    main: String,
    frames: HashSet<String>,
    processes: HashSet<u64>,
    threads: HashSet<Thread>,
    other_renderers: usize,
    start: f64,
    end: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Task,
    Scripting,
    Rendering,
    Painting,
    Loading,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Forced {
    Layout,
    Style,
}

/// An event of the main thread that DevTools shows.
#[derive(Debug, Clone)]
struct Slice {
    start: f64,
    end: f64,
    kind: Kind,
    /// The frame a `FunctionCall` called.
    call: Option<usize>,
    /// A layout or style recalculation a script forced, and the script's stack, innermost first.
    forced: Option<(Forced, Vec<usize>)>,
    parent: Option<usize>,
    /// The top-level slice it runs in: itself when it is one.
    task: usize,
}

impl Slice {
    fn length(&self) -> f64 {
        self.end - self.start
    }
}

/// A `B` or `E` event of the main thread, paired once the thread is read.
enum Nested {
    Begin(f64, Option<Slice>),
    End(f64),
}

impl Nested {
    fn at(&self) -> f64 {
        match self {
            Self::Begin(at, _) | Self::End(at) => *at,
        }
    }
}

/// A sample of the JavaScript the main thread ran: when, for how long until the next one, and
/// the function on top of the stack.
#[derive(Debug, Clone)]
struct Sample {
    at: f64,
    us: f64,
    frame: usize,
}

/// One V8 CPU profile of the trace, as its `ProfileChunk`s add to it.
#[derive(Default)]
struct ChunkedProfile {
    thread: Option<u64>,
    start: f64,
    /// Each node's function, none for V8's own nodes such as `(program)`.
    nodes: HashMap<u64, Option<usize>>,
    samples: Vec<(u64, f64)>,
}

/// One main thread of the tab, its slices sorted with each parent before its children.
#[derive(Debug, Default)]
struct Track {
    slices: Vec<Slice>,
    samples: Vec<Sample>,
}

impl Track {
    fn of(mut slices: Vec<Slice>, samples: Vec<Sample>) -> Self {
        slices.sort_by(|a, b| a.start.total_cmp(&b.start).then(b.end.total_cmp(&a.end)));
        let mut open: Vec<usize> = Vec::new();
        for at in 0..slices.len() {
            while open
                .last()
                .is_some_and(|top| slices[*top].end <= slices[at].start)
            {
                open.pop();
            }
            let parent = open.last().copied();
            if let Some(parent) = parent {
                slices[at].end = slices[at].end.min(slices[parent].end);
            }
            slices[at].parent = parent;
            slices[at].task = parent.map_or(at, |parent| slices[parent].task);
            open.push(at);
        }
        Self { slices, samples }
    }
}

#[derive(Debug, Clone)]
struct Candidate {
    at: f64,
    navigation: String,
    size: Option<f64>,
    kind: Option<String>,
    node: Option<i64>,
    node_name: Option<String>,
}

/// The tab's top frame's navigations, first paints, LCP candidates, and the layout shifts of
/// its frames that no input caused, as `(at, score)`.
#[derive(Debug, Default)]
struct Vitals {
    navigations: Vec<(f64, String)>,
    paints: Vec<(f64, String)>,
    candidates: Vec<Candidate>,
    shifts: Vec<(f64, f64)>,
}

/// The functions the trace names, each once.
#[derive(Default)]
struct Frames {
    list: Vec<StackFrame>,
    index: HashMap<StackFrame, usize>,
}

impl Frames {
    /// The frame `value` names, a trace's or a CPU profile's call frame counting lines from
    /// `base`; none for a frame of no script, such as V8's own.
    fn of(&mut self, value: &Value, base: u64) -> Option<usize> {
        let url = value["url"].as_str().filter(|url| !url.is_empty())?;
        let position = |field: &Value| {
            u32::try_from(field.as_u64().unwrap_or_default().saturating_sub(base))
                .unwrap_or_default()
        };
        let frame = StackFrame {
            function: value["functionName"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(ANONYMOUS)
                .to_owned(),
            url: url.to_owned(),
            script: match &value["scriptId"] {
                Value::String(script) => script.clone(),
                Value::Number(script) => script.to_string(),
                _ => String::new(),
            },
            line: position(&value["lineNumber"]),
            column: position(&value["columnNumber"]),
        };
        let next = self.list.len();
        let at = *self.index.entry(frame.clone()).or_insert(next);
        if at == next {
            self.list.push(frame);
        }
        Some(at)
    }
}

/// What the second read of a trace keeps of the tab.
struct Builder<'a> {
    scope: &'a Scope,
    frames: Frames,
    slices: HashMap<Thread, Vec<Slice>>,
    nested: HashMap<Thread, Vec<Nested>>,
    profiles: HashMap<(u64, String), ChunkedProfile>,
    vitals: Vitals,
    other_frames: HashSet<String>,
}

impl<'a> Builder<'a> {
    fn new(scope: &'a Scope) -> Self {
        Self {
            scope,
            frames: Frames::default(),
            slices: HashMap::new(),
            nested: HashMap::new(),
            profiles: HashMap::new(),
            vitals: Vitals::default(),
            other_frames: HashSet::new(),
        }
    }

    fn add(&mut self, event: Event) {
        let thread = event.thread();
        match event.name.as_str() {
            NAVIGATION_START | FIRST_CONTENTFUL_PAINT | LCP_CANDIDATE | LAYOUT_SHIFT => {
                return self.vital(&event);
            }
            PROFILE | PROFILE_CHUNK if self.scope.processes.contains(&thread.0) => {
                return self.profile(event);
            }
            _ => {}
        }
        if !self.scope.threads.contains(&thread) {
            return;
        }
        self.note_frames(&event.args);
        match event.ph.as_str() {
            COMPLETE => {
                if let Some(slice) = self.slice(&event, event.ts + event.dur) {
                    self.slices.entry(thread).or_default().push(slice);
                }
            }
            BEGIN => {
                let slice = self.slice(&event, event.ts);
                self.nested
                    .entry(thread)
                    .or_default()
                    .push(Nested::Begin(event.ts, slice));
            }
            END => self
                .nested
                .entry(thread)
                .or_default()
                .push(Nested::End(event.ts)),
            _ => {}
        }
    }

    /// The slice `event` is, ending at `end`, when DevTools shows events of its name.
    fn slice(&mut self, event: &Event, end: f64) -> Option<Slice> {
        let kind = *KINDS.get(event.name.as_str())?;
        let call = match event.name == FUNCTION_CALL {
            true => self.frames.of(&event.args["data"], ONE_BASED),
            false => None,
        };
        let forced = match event.name.as_str() {
            LAYOUT => Some(Forced::Layout),
            UPDATE_LAYOUT_TREE => Some(Forced::Style),
            _ => None,
        }
        .and_then(|forced| {
            let begun = &event.args["beginData"]["stackTrace"];
            let stack = begun
                .as_array()
                .or_else(|| event.args["data"]["stackTrace"].as_array())?;
            let frames: Vec<usize> = stack
                .iter()
                .filter_map(|frame| self.frames.of(frame, ONE_BASED))
                .take(STACK_FRAMES)
                .collect();
            (!frames.is_empty()).then_some((forced, frames))
        });
        Some(Slice {
            start: event.ts,
            end: end.max(event.ts),
            kind,
            call,
            forced,
            parent: None,
            task: 0,
        })
    }

    /// Counts the frames an event of the tab's main thread names that are no frame of the tab:
    /// another tab's that shares its renderer.
    fn note_frames(&mut self, args: &Value) {
        for frame in [
            &args["frame"],
            &args["data"]["frame"],
            &args["beginData"]["frame"],
        ] {
            if let Some(frame) = frame.as_str().filter(|frame| !frame.is_empty())
                && !self.scope.frames.contains(frame)
            {
                self.other_frames.insert(frame.to_owned());
            }
        }
    }

    fn vital(&mut self, event: &Event) {
        let frame = event.args["frame"].as_str().unwrap_or_default();
        let data = &event.args["data"];
        let navigation = data["navigationId"].as_str().unwrap_or_default().to_owned();
        let main = frame == self.scope.main;
        match event.name.as_str() {
            NAVIGATION_START
                if main
                    && data["isLoadingMainFrame"].as_bool() == Some(true)
                    && data["documentLoaderURL"]
                        .as_str()
                        .is_some_and(|url| !url.is_empty()) =>
            {
                self.vitals.navigations.push((event.ts, navigation));
            }
            FIRST_CONTENTFUL_PAINT if main => self.vitals.paints.push((event.ts, navigation)),
            LCP_CANDIDATE if main => self.vitals.candidates.push(Candidate {
                at: event.ts,
                navigation,
                size: data["size"].as_f64(),
                kind: data["type"].as_str().map(str::to_owned),
                node: data["nodeId"].as_i64(),
                node_name: data["nodeName"].as_str().map(str::to_lowercase),
            }),
            LAYOUT_SHIFT
                if self.scope.frames.contains(frame)
                    && data["had_recent_input"].as_bool() != Some(true) =>
            {
                let score = data["weighted_score_delta"]
                    .as_f64()
                    .or_else(|| data["score"].as_f64())
                    .unwrap_or_default();
                self.vitals.shifts.push((event.ts, score));
            }
            _ => {}
        }
    }

    fn profile(&mut self, event: Event) {
        let key = (number(&event.pid), event.id.to_string());
        let data = &event.args["data"];
        if event.name == PROFILE {
            let profile = self.profiles.entry(key).or_default();
            profile.thread = Some(number(&event.tid));
            profile.start = event.ts;
            return;
        }
        let chunk = &data["cpuProfile"];
        let mut nodes = Vec::new();
        for node in chunk["nodes"].as_array().into_iter().flatten() {
            if let Some(id) = node["id"].as_u64() {
                nodes.push((id, self.frames.of(&node["callFrame"], ZERO_BASED)));
            }
        }
        let samples = chunk["samples"].as_array().into_iter().flatten();
        let deltas = data["timeDeltas"].as_array().into_iter().flatten();
        let profile = self.profiles.entry(key).or_default();
        profile.nodes.extend(nodes);
        profile.samples.extend(
            samples
                .zip(deltas)
                .filter_map(|(node, delta)| Some((node.as_u64()?, delta.as_f64()?))),
        );
    }

    fn finish(mut self) -> Timeline {
        let mut samples: HashMap<Thread, Vec<Sample>> = HashMap::new();
        for ((pid, _), profile) in self.profiles {
            let Some(thread) = profile.thread.map(|tid| (pid, tid)) else {
                continue;
            };
            if !self.scope.threads.contains(&thread) {
                continue;
            }
            let mut at = profile.start;
            let stamps: Vec<(f64, Option<usize>)> = profile
                .samples
                .iter()
                .map(|(node, delta)| {
                    at += delta;
                    (at, profile.nodes.get(node).copied().flatten())
                })
                .collect();
            let thread_samples = samples.entry(thread).or_default();
            for (index, (at, frame)) in stamps.iter().enumerate() {
                let next = stamps.get(index + 1).map_or(*at, |(next, _)| *next);
                if let Some(frame) = frame {
                    thread_samples.push(Sample {
                        at: *at,
                        us: (next - at).max(0.0),
                        frame: *frame,
                    });
                }
            }
        }
        for (thread, mut nested) in self.nested {
            nested.sort_by(|a, b| a.at().total_cmp(&b.at()));
            let mut open: Vec<Option<Slice>> = Vec::new();
            let slices = self.slices.entry(thread).or_default();
            for mark in nested {
                match mark {
                    Nested::Begin(_, slice) => open.push(slice),
                    Nested::End(at) => {
                        if let Some(Some(mut slice)) = open.pop() {
                            slice.end = at.max(slice.start);
                            slices.push(slice);
                        }
                    }
                }
            }
        }
        let threads: HashSet<Thread> = self.slices.keys().chain(samples.keys()).copied().collect();
        let tracks = threads
            .into_iter()
            .map(|thread| {
                let mut samples = samples.remove(&thread).unwrap_or_default();
                samples.sort_by(|a, b| a.at.total_cmp(&b.at));
                Track::of(self.slices.remove(&thread).unwrap_or_default(), samples)
            })
            .collect();
        Timeline {
            start: self.scope.start,
            end: self.scope.end,
            frames: self.frames.list,
            tracks,
            vitals: self.vitals,
            other_renderers: self.scope.other_renderers,
            other_frames: self.other_frames.len(),
        }
    }
}

/// A long task: a top-level task of a main thread of the tab longer than [`LONG_TASK_US`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LongTask {
    track: usize,
    slice: usize,
    start: f64,
    end: f64,
}

/// Where a long task's function comes from: the JavaScript samples within it, or, without them,
/// the first function it called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Samples,
    Call,
}

/// The stretch of a trace `inspect` reads: a long task's, or one the agent named.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Window {
    from: f64,
    to: f64,
    task: Option<(usize, LongTask)>,
}

/// What the main threads of the tab spent their time on, in microseconds.
#[derive(Debug, Default)]
struct Breakdown {
    scripting: f64,
    rendering: f64,
    painting: f64,
    loading: f64,
    system: f64,
    idle: f64,
}

impl Breakdown {
    fn add(&mut self, kind: Kind, us: f64) {
        let total = match kind {
            Kind::Task => &mut self.system,
            Kind::Scripting => &mut self.scripting,
            Kind::Rendering => &mut self.rendering,
            Kind::Painting => &mut self.painting,
            Kind::Loading => &mut self.loading,
        };
        *total += us;
    }

    fn answer(&self) -> Value {
        json!({
            "scripting": millis(self.scripting),
            "rendering": millis(self.rendering),
            "painting": millis(self.painting),
            "loading": millis(self.loading),
            "system": millis(self.system),
            "idle": millis(self.idle),
        })
    }
}

/// A trace read for its tab.
#[derive(Debug)]
pub(crate) struct Timeline {
    start: f64,
    end: f64,
    /// Every function a long task, forced layout or sample names.
    pub frames: Vec<StackFrame>,
    tracks: Vec<Track>,
    vitals: Vitals,
    other_renderers: usize,
    other_frames: usize,
}

impl Timeline {
    /// The trace at `path`, unless it is larger than [`MAX_READ_BYTES`].
    pub(crate) fn read(path: &Path) -> Result<Self, TraceError> {
        Self::read_within(path, MAX_READ_BYTES)
    }

    fn read_within(path: &Path, limit: u64) -> Result<Self, TraceError> {
        let bytes = fs::metadata(path)
            .map_err(|error| TraceError::Unreadable(error.to_string()))?
            .len();
        if bytes > limit {
            return Err(TraceError::TooLarge { bytes, limit });
        }
        let mut scan = Scan::default();
        each_event(path, |event| scan.add(event))?;
        let scope = scan.scope()?;
        let mut builder = Builder::new(&scope);
        each_event(path, |event| builder.add(event))?;
        Ok(builder.finish())
    }

    /// The backend node id of the page's largest contentful paint.
    pub(crate) fn lcp_node(&self) -> Option<i64> {
        self.lcp().and_then(|(_, candidate)| candidate.node)
    }

    /// The long tasks, longest first.
    fn long_tasks(&self) -> Vec<LongTask> {
        let mut tasks: Vec<LongTask> = self
            .tracks
            .iter()
            .enumerate()
            .flat_map(|(track, slices)| {
                slices
                    .slices
                    .iter()
                    .enumerate()
                    .filter(|(_, slice)| {
                        slice.parent.is_none()
                            && slice.kind == Kind::Task
                            && slice.length() > LONG_TASK_US
                    })
                    .map(move |(at, slice)| LongTask {
                        track,
                        slice: at,
                        start: slice.start,
                        end: slice.end,
                    })
            })
            .collect();
        tasks.sort_by(|a, b| {
            (b.end - b.start)
                .total_cmp(&(a.end - a.start))
                .then(a.start.total_cmp(&b.start))
        });
        tasks
    }

    /// The forced layouts and style recalculations from `from` to `to`, longest first, as
    /// `(track, slice)`.
    fn forced(&self, from: f64, to: f64) -> Vec<(usize, usize)> {
        let mut forced: Vec<(usize, usize)> = self
            .tracks
            .iter()
            .enumerate()
            .flat_map(|(track, slices)| {
                slices
                    .slices
                    .iter()
                    .enumerate()
                    .filter(move |(_, slice)| {
                        slice.forced.is_some() && slice.start >= from && slice.start < to
                    })
                    .map(move |(at, _)| (track, at))
            })
            .collect();
        let slice = |(track, at): &(usize, usize)| &self.tracks[*track].slices[*at];
        forced.sort_by(|a, b| {
            let (a, b) = (slice(a), slice(b));
            b.length()
                .total_cmp(&a.length())
                .then(a.start.total_cmp(&b.start))
        });
        forced
    }

    /// The sampled functions from `from` to `to` and their own time there, the longest first.
    fn functions(&self, from: f64, to: f64) -> Vec<(usize, f64)> {
        let mut times: HashMap<usize, f64> = HashMap::new();
        for track in &self.tracks {
            let first = track.samples.partition_point(|sample| sample.at < from);
            for sample in track.samples[first..]
                .iter()
                .take_while(|sample| sample.at < to)
            {
                *times.entry(sample.frame).or_default() += sample.us;
            }
        }
        let mut functions: Vec<(usize, f64)> = times.into_iter().collect();
        functions.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        functions
    }

    /// The function long task `task` spent the most time in, and where that comes from.
    fn top_function(&self, task: &LongTask) -> Option<(usize, Source)> {
        if let Some((frame, _)) = self.functions(task.start, task.end).first() {
            return Some((*frame, Source::Samples));
        }
        self.tracks[task.track]
            .slices
            .iter()
            .filter(|slice| slice.task == task.slice)
            .find_map(|slice| slice.call)
            .map(|frame| (frame, Source::Call))
    }

    /// What the main threads did from `from` to `to`: each slice's own time there to its
    /// category, and the time no task ran as idle.
    fn breakdown(&self, from: f64, to: f64) -> Breakdown {
        let mut breakdown = Breakdown::default();
        let mut busy = 0.0;
        for track in &self.tracks {
            let clipped: Vec<f64> = track
                .slices
                .iter()
                .map(|slice| (slice.end.min(to) - slice.start.max(from)).max(0.0))
                .collect();
            let mut own = clipped.clone();
            for (at, slice) in track.slices.iter().enumerate() {
                match slice.parent {
                    Some(parent) => own[parent] -= clipped[at],
                    None => busy += clipped[at],
                }
            }
            for (slice, own) in track.slices.iter().zip(own) {
                breakdown.add(slice.kind, own.max(0.0));
            }
        }
        breakdown.idle = (to - from - busy).max(0.0);
        breakdown
    }

    /// The frames the summary names, which are worth mapping to their sources.
    pub(crate) fn summary_frames(&self) -> Vec<usize> {
        let tasks = self.long_tasks();
        let calls = tasks
            .iter()
            .take(TOP)
            .filter_map(|task| self.top_function(task))
            .map(|(frame, _)| frame);
        let stacks = self.forced_frames(self.start, self.end);
        unique(calls.chain(stacks).collect())
    }

    /// The frames `inspect` of `window` names, listing `limit` functions.
    pub(crate) fn inspect_frames(&self, window: &Window, limit: usize) -> Vec<usize> {
        let task = window
            .task
            .iter()
            .filter_map(|(_, task)| self.top_function(task))
            .map(|(frame, _)| frame);
        let functions = self
            .functions(window.from, window.to)
            .into_iter()
            .take(limit)
            .map(|(frame, _)| frame);
        let stacks = self.forced_frames(window.from, window.to);
        unique(task.chain(functions).chain(stacks).collect())
    }

    fn forced_frames(&self, from: f64, to: f64) -> Vec<usize> {
        self.forced(from, to)
            .into_iter()
            .take(TOP)
            .filter_map(|(track, at)| self.tracks[track].slices[at].forced.as_ref())
            .flat_map(|(_, stack)| stack.iter().copied())
            .collect()
    }

    /// The summary, each frame at `places[index]`.
    pub(crate) fn summary(&self, places: &[Place]) -> Value {
        let tasks = self.long_tasks();
        let forced = self.forced(self.start, self.end);
        let forced_us: f64 = forced
            .iter()
            .map(|(track, at)| self.tracks[*track].slices[*at].length())
            .sum();
        json!({
            "duration_ms": millis(self.end - self.start),
            "main_thread_ms": self.breakdown(self.start, self.end).answer(),
            "js_samples": self.tracks.iter().any(|track| !track.samples.is_empty()),
            "long_tasks": {
                "count": tasks.len(),
                "total_ms": millis(tasks.iter().map(|task| task.end - task.start).sum()),
                "top": tasks.iter().take(TOP).enumerate().map(|(index, task)| self.task_entry(index, task, places)).collect::<Vec<_>>(),
            },
            "forced_layouts": {
                "count": forced.len(),
                "total_ms": millis(forced_us),
                "top": self.forced_entries(&forced, places),
            },
            "vitals": self.vitals_entry(),
            "other_tabs": { "renderers": self.other_renderers, "frames": self.other_frames },
            "untrusted": true,
        })
    }

    /// Which stretch of the trace `query` asks about.
    pub(crate) fn window(&self, query: &TraceQuery) -> Result<Window, TraceError> {
        match (query.long_task, query.from_ms, query.to_ms) {
            (Some(index), None, None) => {
                let task = self
                    .long_tasks()
                    .into_iter()
                    .nth(index)
                    .ok_or(TraceError::Query(NO_LONG_TASK))?;
                Ok(Window {
                    from: task.start,
                    to: task.end,
                    task: Some((index, task)),
                })
            }
            (None, Some(from), Some(to)) if from < to => Ok(Window {
                from: self.start + from * MICROS_PER_MILLI,
                to: self.start + to * MICROS_PER_MILLI,
                task: None,
            }),
            _ => Err(TraceError::Query(NO_TRACE_QUERY)),
        }
    }

    /// What the main threads did in `window`: its split, the `limit` functions with the most
    /// sampled time in it, and the layouts forced in it, each frame at `places[index]`.
    pub(crate) fn inspect(&self, window: &Window, limit: usize, places: &[Place]) -> Value {
        let functions: Vec<Value> = self
            .functions(window.from, window.to)
            .into_iter()
            .take(limit)
            .map(|(frame, us)| {
                let mut entry = self.located(frame, places);
                entry["self_ms"] = json!(millis(us));
                entry
            })
            .collect();
        let mut answer = json!({
            "from_ms": millis(window.from - self.start),
            "to_ms": millis(window.to - self.start),
            "main_thread_ms": self.breakdown(window.from, window.to).answer(),
            "functions": functions,
            "forced_layouts": self.forced_entries(&self.forced(window.from, window.to), places),
            "untrusted": true,
        });
        if let Some((index, task)) = &window.task {
            answer["long_task"] = self.task_entry(*index, task, places);
        }
        answer
    }

    fn task_entry(&self, index: usize, task: &LongTask, places: &[Place]) -> Value {
        let top = self.top_function(task);
        json!({
            "index": index,
            "at_ms": millis(task.start - self.start),
            "duration_ms": millis(task.end - task.start),
            "function": top.map(|(frame, _)| self.located(frame, places)),
            "from": top.map(|(_, source)| source),
        })
    }

    fn forced_entries(&self, forced: &[(usize, usize)], places: &[Place]) -> Vec<Value> {
        forced
            .iter()
            .take(TOP)
            .filter_map(|(track, at)| {
                let slice = &self.tracks[*track].slices[*at];
                let (kind, stack) = slice.forced.as_ref()?;
                Some(json!({
                    "kind": kind,
                    "at_ms": millis(slice.start - self.start),
                    "duration_ms": millis(slice.length()),
                    "stack": stack.iter().map(|frame| {
                        let place = &places[*frame];
                        format!("{} {}:{}", self.frames[*frame].function, place.file, place.line)
                    }).collect::<Vec<_>>(),
                }))
            })
            .collect()
    }

    fn located(&self, frame: usize, places: &[Place]) -> Value {
        let place = &places[frame];
        json!({
            "function": self.frames[frame].function,
            "file": place.file,
            "line": place.line,
            "column": place.column,
            "mapped": place.mapped,
        })
    }

    /// The last navigation of the tab's top frame and its largest contentful paint.
    fn lcp(&self) -> Option<(&(f64, String), &Candidate)> {
        let navigation = self.navigation()?;
        let candidate = self
            .vitals
            .candidates
            .iter()
            .filter(|candidate| candidate.navigation == navigation.1)
            .max_by(|a, b| a.at.total_cmp(&b.at))?;
        Some((navigation, candidate))
    }

    fn navigation(&self) -> Option<&(f64, String)> {
        self.vitals
            .navigations
            .iter()
            .max_by(|a, b| a.0.total_cmp(&b.0))
    }

    /// FCP and LCP of the trace's last navigation, none without one, and CLS as its largest
    /// session window of shifts.
    fn vitals_entry(&self) -> Value {
        let fcp = self.navigation().and_then(|(at, navigation)| {
            self.vitals
                .paints
                .iter()
                .find(|(_, painted)| painted == navigation)
                .map(|(painted, _)| millis(painted - at))
        });
        let lcp = self.lcp().map(|((at, _), candidate)| {
            json!({
                "ms": millis(candidate.at - at),
                "size": candidate.size,
                "type": candidate.kind,
                "node_id": candidate.node,
                "element": candidate.node_name,
            })
        });
        let mut shifts = self.vitals.shifts.clone();
        shifts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut largest, mut window, mut window_start, mut previous) = (0.0_f64, 0.0, 0.0, 0.0);
        for (at, score) in &shifts {
            if window > 0.0
                && (at - previous >= SHIFT_GAP_US || at - window_start >= SHIFT_WINDOW_US)
            {
                window = 0.0;
            }
            if window == 0.0 {
                window_start = *at;
            }
            window += score;
            previous = *at;
            largest = largest.max(window);
        }
        let mut top = shifts.clone();
        top.sort_by(|a, b| b.1.total_cmp(&a.1));
        json!({
            "fcp_ms": fcp,
            "lcp": lcp,
            "cls": {
                "score": thousandths(largest),
                "total": thousandths(shifts.iter().map(|(_, score)| score).sum()),
                "shifts": shifts.len(),
                "top": top.iter().take(TOP_SHIFTS).map(|(at, score)| json!({ "at_ms": millis(at - self.start), "score": thousandths(*score) })).collect::<Vec<_>>(),
            },
        })
    }
}

fn number(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or_default()
}

fn thousandths(value: f64) -> f64 {
    (value * THOUSANDTHS).round() / THOUSANDTHS + 0.0
}

fn unique(mut frames: Vec<usize>) -> Vec<usize> {
    frames.sort_unstable();
    frames.dedup();
    frames
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::NamedTempFile;
    use test_case::test_case;

    use super::*;
    use crate::origin::Location;

    const BROWSER: u64 = 1;
    const RENDERER: u64 = 2;
    const OTHER_RENDERER: u64 = 3;
    const MAIN_THREAD: u64 = 20;
    const COMPOSITOR: u64 = 21;
    const SAMPLER: u64 = 22;
    const OTHER_MAIN_THREAD: u64 = 30;
    const TAB_FRAME: &str = "F1";
    const IFRAME: &str = "F2";
    const OTHER_TAB_FRAME: &str = "F9";
    const NAVIGATION: &str = "N1";
    const PAGE: &str = "http://localhost:5173/";
    const APP: &str = "http://localhost:5173/src/app.js";
    const BOOT: &str = "boot";
    const MEASURE: &str = "measure";
    const HOT: &str = "hot";
    const STARTED_US: f64 = 1000.0;
    const LCP_NODE: i64 = 42;
    /// The column, from 1, of every function the trace names.
    const COLUMN: u64 = 5;

    fn complete(name: &str, ts: f64, dur: f64, args: Value) -> Value {
        json!({ "name": name, "ph": COMPLETE, "ts": ts, "dur": dur, "pid": RENDERER, "tid": MAIN_THREAD, "args": args })
    }

    fn mark(name: &str, ts: f64, args: Value) -> Value {
        json!({ "name": name, "ph": "R", "ts": ts, "pid": RENDERER, "tid": MAIN_THREAD, "args": args })
    }

    fn thread_name(pid: u64, tid: u64, name: &str) -> Value {
        json!({ "name": THREAD_NAME, "ph": METADATA, "ts": 0, "pid": pid, "tid": tid, "args": { "name": name } })
    }

    fn shift(ts: f64, score: f64, had_recent_input: bool) -> Value {
        json!({ "name": LAYOUT_SHIFT, "ph": "I", "ts": ts, "pid": RENDERER, "tid": MAIN_THREAD, "args": { "frame": TAB_FRAME, "data": { "weighted_score_delta": score, "had_recent_input": had_recent_input } } })
    }

    /// The tab's renderer runs three top-level tasks: a 100 ms one calling `boot` that forces a
    /// layout from `measure`, a 20 ms one that paints, and a 60 ms one whose samples land in
    /// `hot`. A style recalculation for a frame of another tab sharing the renderer follows, as
    /// `B` and `E`. Another renderer's main thread is in the trace too. The page navigated at
    /// 0.5 ms, painted first at 50.5 ms and largest at 150.5 ms, and shifted 0.15 then 0.2 in
    /// two session windows, beside a shift input caused.
    fn events() -> Vec<Value> {
        let frame = |name: &str, line: u64, column: u64| json!({ "functionName": name, "url": APP, "scriptId": 7, "lineNumber": line, "columnNumber": column });
        vec![
            json!({ "name": TRACING_STARTED, "ph": "I", "ts": STARTED_US, "pid": BROWSER, "tid": 1, "args": { "data": { "frames": [
                { "frame": TAB_FRAME, "url": PAGE, "processId": RENDERER },
                { "frame": IFRAME, "parent": TAB_FRAME, "url": PAGE, "processId": OTHER_RENDERER + 1 },
            ] } } }),
            thread_name(RENDERER, MAIN_THREAD, RENDERER_MAIN),
            thread_name(RENDERER, COMPOSITOR, "Compositor"),
            thread_name(OTHER_RENDERER, OTHER_MAIN_THREAD, RENDERER_MAIN),
            mark(
                NAVIGATION_START,
                1500.0,
                json!({ "frame": TAB_FRAME, "data": { "navigationId": NAVIGATION, "isLoadingMainFrame": true, "documentLoaderURL": PAGE } }),
            ),
            complete(RUN_TASK, 2000.0, 100_000.0, json!({})),
            complete(
                FUNCTION_CALL,
                2000.0,
                90_000.0,
                json!({ "data": frame(BOOT, 3, COLUMN) }),
            ),
            complete("v8.run", 3000.0, 1000.0, json!({})),
            complete(
                LAYOUT,
                92_000.0,
                8000.0,
                json!({ "beginData": { "frame": TAB_FRAME, "stackTrace": [frame(MEASURE, 10, COLUMN)] } }),
            ),
            mark(
                FIRST_CONTENTFUL_PAINT,
                51_500.0,
                json!({ "frame": TAB_FRAME, "data": { "navigationId": NAVIGATION } }),
            ),
            mark(
                LCP_CANDIDATE,
                61_500.0,
                json!({ "frame": TAB_FRAME, "data": { "navigationId": NAVIGATION, "size": 100, "nodeId": 7 } }),
            ),
            mark(
                LCP_CANDIDATE,
                151_500.0,
                json!({ "frame": TAB_FRAME, "data": { "navigationId": NAVIGATION, "size": 400, "type": "image", "nodeId": LCP_NODE, "nodeName": "IMG" } }),
            ),
            shift(70_000.0, 0.1, false),
            shift(80_000.0, 0.05, false),
            shift(90_000.0, 0.3, true),
            shift(3_000_000.0, 0.2, false),
            complete(RUN_TASK, 200_000.0, 20_000.0, json!({})),
            complete(
                "Paint",
                200_000.0,
                10_000.0,
                json!({ "data": { "frame": TAB_FRAME } }),
            ),
            complete(RUN_TASK, 300_000.0, 60_000.0, json!({})),
            json!({ "name": PROFILE, "ph": "P", "id": "0x1", "ts": 300_000.0, "pid": RENDERER, "tid": MAIN_THREAD, "args": { "data": { "startTime": 9 } } }),
            json!({ "name": PROFILE_CHUNK, "ph": "P", "id": "0x1", "ts": 360_000.0, "pid": RENDERER, "tid": SAMPLER, "args": { "data": {
                "cpuProfile": {
                    "nodes": [
                        { "id": 1, "callFrame": { "functionName": "(root)", "url": "", "scriptId": 0, "lineNumber": -1, "columnNumber": -1 } },
                        { "id": 2, "parent": 1, "callFrame": frame(HOT, 20, COLUMN - 1) },
                    ],
                    "samples": [2, 2, 2, 1],
                },
                "timeDeltas": [1000, 20_000, 20_000, 10_000],
            } } }),
            json!({ "name": UPDATE_LAYOUT_TREE, "ph": BEGIN, "ts": 400_000.0, "pid": RENDERER, "tid": MAIN_THREAD, "args": { "beginData": { "frame": OTHER_TAB_FRAME } } }),
            json!({ "ph": END, "ts": 405_000.0, "pid": RENDERER, "tid": MAIN_THREAD }),
            json!({ "name": RUN_TASK, "ph": COMPLETE, "ts": 500_000.0, "dur": 90_000.0, "pid": OTHER_RENDERER, "tid": OTHER_MAIN_THREAD, "args": {} }),
        ]
    }

    fn written(trace: &Value) -> NamedTempFile {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(trace.to_string().as_bytes()).unwrap();
        file
    }

    fn timeline() -> Timeline {
        let file = written(&json!({ EVENTS: events(), "metadata": { "trace-config": "" } }));
        Timeline::read(file.path()).unwrap()
    }

    fn generated(timeline: &Timeline) -> Vec<Place> {
        timeline.frames.iter().map(Place::generated).collect()
    }

    /// Function `name` of [`APP`] at `line`, from 1, where it ran.
    fn at(name: &str, line: u32) -> Value {
        let file = Location::new(APP, line, 1, None).file;
        json!({ "function": name, "file": file, "line": line, "column": COLUMN, "mapped": false })
    }

    #[test_case(json!({ EVENTS: events() }) ; "an_object_of_events")]
    #[test_case(json!(events()) ; "an_array_of_events")]
    fn a_trace_splits_the_main_threads_time_as_devtools_does(trace: Value) {
        let timeline = Timeline::read(written(&trace).path()).unwrap();

        let summary = timeline.summary(&generated(&timeline));

        assert_eq!(
            summary["main_thread_ms"],
            json!({ "scripting": 90.0, "rendering": 13.0, "painting": 10.0, "loading": 0.0, "system": 72.0, "idle": 2814.0 })
        );
        assert_eq!(summary["duration_ms"], json!(2999.0));
        assert_eq!(summary["js_samples"], json!(true));
    }

    #[test]
    fn long_tasks_name_their_hottest_sampled_function_or_else_the_first_they_called() {
        let timeline = timeline();

        let summary = timeline.summary(&generated(&timeline));

        assert_eq!(
            summary["long_tasks"],
            json!({
                "count": 2,
                "total_ms": 160.0,
                "top": [
                    { "index": 0, "at_ms": 1.0, "duration_ms": 100.0, "function": at(BOOT, 3), "from": "call" },
                    { "index": 1, "at_ms": 299.0, "duration_ms": 60.0, "function": at(HOT, 21), "from": "samples" },
                ],
            })
        );
    }

    #[test]
    fn a_layout_a_script_forced_names_the_scripts_stack() {
        let timeline = timeline();

        let summary = timeline.summary(&generated(&timeline));

        let file = Location::new(APP, 1, 1, None).file;
        assert_eq!(
            summary["forced_layouts"],
            json!({
                "count": 1,
                "total_ms": 8.0,
                "top": [{ "kind": "layout", "at_ms": 91.0, "duration_ms": 8.0, "stack": [format!("{MEASURE} {file}:10")] }],
            })
        );
    }

    #[test]
    fn the_vitals_are_the_last_navigations_and_cls_its_largest_session_window() {
        let timeline = timeline();

        let summary = timeline.summary(&generated(&timeline));

        assert_eq!(
            summary["vitals"],
            json!({
                "fcp_ms": 50.0,
                "lcp": { "ms": 150.0, "size": 400.0, "type": "image", "node_id": LCP_NODE, "element": "img" },
                "cls": {
                    "score": 0.2,
                    "total": 0.35,
                    "shifts": 3,
                    "top": [{ "at_ms": 2999.0, "score": 0.2 }, { "at_ms": 69.0, "score": 0.1 }, { "at_ms": 79.0, "score": 0.05 }],
                },
            })
        );
        assert_eq!(timeline.lcp_node(), Some(LCP_NODE));
    }

    #[test]
    fn other_tabs_count_without_naming_them() {
        let timeline = timeline();

        let summary = timeline.summary(&generated(&timeline));

        assert_eq!(
            summary["other_tabs"],
            json!({ "renderers": 1, "frames": 1 })
        );
        let text = summary.to_string();
        assert!(!text.contains(OTHER_TAB_FRAME), "{text}");
    }

    #[test]
    fn inspecting_a_long_task_reads_its_split_and_sampled_functions() {
        let timeline = timeline();
        let query = TraceQuery {
            long_task: Some(1),
            ..TraceQuery::default()
        };

        let window = timeline.window(&query).unwrap();
        let inspected = timeline.inspect(&window, query.limit(), &generated(&timeline));

        let mut hot = at(HOT, 21);
        hot["self_ms"] = json!(50.0);
        assert_eq!(
            inspected,
            json!({
                "from_ms": 299.0,
                "to_ms": 359.0,
                "main_thread_ms": { "scripting": 0.0, "rendering": 0.0, "painting": 0.0, "loading": 0.0, "system": 60.0, "idle": 0.0 },
                "functions": [hot],
                "forced_layouts": [],
                "long_task": { "index": 1, "at_ms": 299.0, "duration_ms": 60.0, "function": at(HOT, 21), "from": "samples" },
                "untrusted": true,
            })
        );
        assert_eq!(timeline.inspect_frames(&window, query.limit()).len(), 1);
    }

    #[test]
    fn inspecting_a_window_splits_only_the_time_inside_it() {
        let timeline = timeline();
        let query = TraceQuery {
            from_ms: Some(51.0),
            to_ms: Some(101.0),
            ..TraceQuery::default()
        };

        let window = timeline.window(&query).unwrap();
        let inspected = timeline.inspect(&window, query.limit(), &generated(&timeline));

        assert_eq!(
            inspected["main_thread_ms"],
            json!({ "scripting": 40.0, "rendering": 8.0, "painting": 0.0, "loading": 0.0, "system": 2.0, "idle": 0.0 })
        );
        assert_eq!(inspected["forced_layouts"][0]["kind"], json!("layout"));
    }

    #[test_case(TraceQuery { long_task: Some(2), ..TraceQuery::default() }, NO_LONG_TASK ; "a_long_task_past_the_last")]
    #[test_case(TraceQuery::default(), NO_TRACE_QUERY ; "nothing_asked")]
    #[test_case(TraceQuery { from_ms: Some(5.0), to_ms: Some(1.0), ..TraceQuery::default() }, NO_TRACE_QUERY ; "a_window_ending_before_it_starts")]
    #[test_case(TraceQuery { long_task: Some(0), from_ms: Some(0.0), to_ms: Some(1.0), ..TraceQuery::default() }, NO_TRACE_QUERY ; "both")]
    fn a_query_that_names_no_stretch_is_refused(query: TraceQuery, refusal: &'static str) {
        assert_eq!(timeline().window(&query), Err(TraceError::Query(refusal)));
    }

    #[test]
    fn a_trace_past_the_byte_cap_is_not_read() {
        let file = written(&json!(events()));
        let bytes = fs::metadata(file.path()).unwrap().len();

        let read = Timeline::read_within(file.path(), bytes - 1);

        assert_eq!(
            read.err(),
            Some(TraceError::TooLarge {
                bytes,
                limit: bytes - 1
            })
        );
    }

    #[test_case("{\"traceEvents\": [" ; "a_cut_off_trace")]
    #[test_case("{\"traceEvents\": 7}" ; "events_that_are_no_list")]
    fn a_trace_chromium_never_writes_is_unreadable(text: &str) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(text.as_bytes()).unwrap();

        let read = Timeline::read(file.path());

        assert!(matches!(read, Err(TraceError::Unreadable(_))), "{read:?}");
    }

    #[test]
    fn a_trace_no_tab_recorded_names_no_tab() {
        let file = written(&json!([thread_name(RENDERER, MAIN_THREAD, RENDERER_MAIN)]));

        assert_eq!(Timeline::read(file.path()).err(), Some(TraceError::NoTab));
    }

    #[test]
    fn the_trace_records_what_devtools_records_and_screenshots_only_when_asked() {
        let categories =
            |screenshots| start_params(screenshots)["traceConfig"]["includedCategories"].clone();

        assert!(
            !categories(false)
                .as_array()
                .unwrap()
                .contains(&json!(SCREENSHOTS))
        );
        assert!(
            categories(true)
                .as_array()
                .unwrap()
                .contains(&json!(SCREENSHOTS))
        );
        assert_eq!(start_params(false)["transferMode"], json!("ReturnAsStream"));
    }
}
