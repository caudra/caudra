//! How a tab's page performs: captures that record it on a session of their own until the agent
//! stops them, what `inspect` reads of them, and `metrics`. A kind of capture that records over
//! time is a [`Recorder`] variant: how it starts, and how it writes its file once stopped.

mod allocation;
mod coverage;
mod cpu;
mod memory;
mod metrics;
mod snapshot;
mod threads;
mod trace;

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::{task, time};

use self::allocation::{Allocations, SamplingProfile};
pub use self::coverage::NO_COVERAGE_QUERY;
use self::coverage::Sheets;
use self::cpu::{CpuQuery, Function, Place, Profile, ProfileError, Tree};
pub(crate) use self::memory::memory;
pub use self::memory::{FREEZES, NOT_A_SNAPSHOT};
pub(crate) use self::metrics::{Activity, metrics, painted};
pub use self::snapshot::NO_HEAP_QUERY;
use self::threads::Threads;
use self::trace::{Timeline, TraceQuery};
use crate::capture::{CaptureError, CaptureKind, CaptureSession, Spool};
use crate::cdp::Event;
use crate::codrive::clip;
use crate::network::StackFrame;
use crate::origin::{self, ORIGINS_DEADLINE};
use crate::tabs::{Browser, Rendered};
use crate::{BrowserError, CdpError};

/// The longest a capture records before it stops itself, so a forgotten one ends.
pub const MAX_RECORDING: Duration = Duration::from_secs(5 * 60);
pub const DEFAULT_INTERVAL_US: u32 = 100;
/// The bytes between a heap sampling capture's samples, as DevTools samples.
pub const SAMPLING_INTERVAL_BYTES: u32 = 32 * 1024;
const MIN_INTERVAL_US: u32 = 10;
const MAX_INTERVAL_US: u32 = 100_000;
/// How long Chromium may take to hand over a profile or trace it stopped.
const STOP_DEADLINE: Duration = Duration::from_secs(60);
/// The largest capture file `inspect` reads.
const MAX_INSPECT_BYTES: u64 = 256 * 1024 * 1024;
/// The functions of a profile read through source maps, the hottest first.
const MAX_MAPPED: usize = 2000;
const MAX_ELEMENT_CHARS: usize = 80;
const TRACING_COMPLETE: &str = "Tracing.tracingComplete";
/// Sent before `Profiler.start`: V8 never tells a new profile of the loop code it optimized
/// before, and puts that code's samples on its caller, so the collection drops that code and V8
/// optimizes it again while the profile listens.
const COLLECT_GARBAGE: &str = "HeapProfiler.collectGarbage";
/// How long [`COLLECT_GARBAGE`] may take before the profile starts without it: V8 collects in a
/// task of its own, which a page that runs script, or that is held paused, never gets to.
const COLLECT_DEADLINE: Duration = Duration::from_secs(1);
/// What Chromium answers a `Tracing.start` while anything else traces the browser.
const CHROMIUM_ALREADY_TRACING: &str = "Tracing has already been started";
pub const NOT_RECORDABLE: &str =
    "capture_start and measure record cpu, trace, heap_sampling and coverage captures only";
pub const NOT_INSPECTABLE: &str =
    "inspect reads cpu, trace, heap_snapshot and coverage captures only";
pub const BAD_QUERY: &str = "inspect could not read the query";
pub const NO_CPU_QUERY: &str = "inspect of a cpu capture needs `function`, `file` or both";
pub const TOO_LARGE_TO_INSPECT: &str = "the capture is larger than inspect reads, 256 MiB";
pub const ALREADY_TRACING: &str = "the browser is already tracing, perhaps in the DevTools Performance panel; stop that recording first";
/// What a trace holds beyond its tab, as `capture_start` and its summary say.
pub const TRACE_SCOPE: &str = "the trace file covers this browser profile's browser and GPU processes and this tab's renderers, so it may hold work of other tabs of the profile, never of another profile; the summary reads this tab only";
const NO_STREAM: &str = "Chromium finished the trace without a stream to read it from";
const BROWSER_CLOSED: &str = "the browser closed";
const HEAP_PROFILE_UNREADABLE: &str = "the heap profile is not one Chromium writes";
const STOPPED_ITSELF: &str = "recorded for 5 minutes, the most a capture records";

/// How a capture records, as `capture_start` and `measure` take it. Unknown fields are refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureOptions {
    /// For a cpu capture, the microseconds between samples: [`DEFAULT_INTERVAL_US`] by default,
    /// from [`MIN_INTERVAL_US`] to [`MAX_INTERVAL_US`]. Other kinds ignore it.
    pub interval_us: Option<u32>,
    /// For a trace, whether it records screenshots of the page, which DevTools shows as a
    /// filmstrip: off by default, since they make the file much larger.
    pub screenshots: Option<bool>,
}

/// What `capture_start` answers: the capture's id, and how it records.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Started {
    pub capture: String,
    pub kind: CaptureKind,
    pub tab: String,
    /// When it stops itself, [`MAX_RECORDING`] after it started.
    pub max_ms: u64,
    #[serde(flatten)]
    pub recording: Map<String, Value>,
}

/// What records a capture on its session until stopped.
enum Recorder {
    Cpu { interval_us: u32, threads: Threads },
    Trace { screenshots: bool },
    HeapSampling { interval_bytes: u32 },
    Coverage(Sheets),
}

/// How a recording ended before it was stopped to be written.
enum Interrupted {
    Ended,
    Closed,
}

/// Refuses kind `kind` unless `capture_start` records it.
pub(crate) fn recordable(kind: CaptureKind) -> Result<(), BrowserError> {
    match kind {
        CaptureKind::Cpu
        | CaptureKind::Trace
        | CaptureKind::HeapSampling
        | CaptureKind::Coverage => Ok(()),
        _ => Err(BrowserError::Refused(NOT_RECORDABLE.to_owned())),
    }
}

impl Recorder {
    /// Starts recording on `session`. A trace records the whole browser, so Chromium refuses one
    /// while anything else traces it, such as the user's DevTools.
    async fn start(
        kind: CaptureKind,
        session: &mut CaptureSession,
        options: &CaptureOptions,
    ) -> Result<Self, BrowserError> {
        recordable(kind)?;
        if kind == CaptureKind::Coverage {
            coverage::start(session).await?;
            return Ok(Self::Coverage(Sheets::default()));
        }
        if kind == CaptureKind::HeapSampling {
            session.call("HeapProfiler.enable", json!({})).await?;
            session
                .call(
                    "HeapProfiler.startSampling",
                    json!({ "samplingInterval": SAMPLING_INTERVAL_BYTES }),
                )
                .await?;
            return Ok(Self::HeapSampling {
                interval_bytes: SAMPLING_INTERVAL_BYTES,
            });
        }
        if kind == CaptureKind::Trace {
            let screenshots = options.screenshots.unwrap_or_default();
            session
                .call("Tracing.start", trace::start_params(screenshots))
                .await
                .map_err(tracing_refused)?;
            return Ok(Self::Trace { screenshots });
        }
        let interval_us = options
            .interval_us
            .unwrap_or(DEFAULT_INTERVAL_US)
            .clamp(MIN_INTERVAL_US, MAX_INTERVAL_US);
        session.call("Profiler.enable", json!({})).await?;
        session
            .call(
                "Profiler.setSamplingInterval",
                json!({ "interval": interval_us }),
            )
            .await?;
        if let Err(error) = session
            .call_within(COLLECT_GARBAGE, json!({}), COLLECT_DEADLINE)
            .await
        {
            tracing::debug!(%error, "profiling without collecting garbage first");
        }
        session.call("Profiler.start", json!({})).await?;
        let mut recorder = Self::Cpu {
            interval_us,
            threads: Threads::watch(session).await?,
        };
        while let Ok(attached) = session.events.try_recv() {
            recorder.heard(session, &attached).await;
        }
        Ok(recorder)
    }

    /// Whether the recording takes in what its session hears while it records.
    fn hears(&self) -> bool {
        matches!(self, Self::Cpu { .. } | Self::Coverage(_))
    }

    /// Takes in `event` its session heard while it records.
    async fn heard(&mut self, session: &CaptureSession, event: &Value) {
        match self {
            Self::Cpu {
                interval_us,
                threads,
            } => threads.heard(session, event, *interval_us).await,
            Self::Coverage(sheets) => sheets.heard(event),
            _ => {}
        }
    }

    /// What `capture_start` answers of the recording beside its id.
    fn described(&self) -> Map<String, Value> {
        match self {
            Self::Cpu { interval_us, .. } => {
                Map::from_iter([("interval_us".to_owned(), json!(interval_us))])
            }
            Self::Trace { screenshots } => Map::from_iter([
                ("screenshots".to_owned(), json!(screenshots)),
                ("scope".to_owned(), json!(TRACE_SCOPE)),
            ]),
            Self::HeapSampling { interval_bytes } => {
                Map::from_iter([("interval_bytes".to_owned(), json!(interval_bytes))])
            }
            Self::Coverage(_) => Map::new(),
        }
    }

    /// Stops recording on `session`, writes the file into `spool` and answers its summary,
    /// mapped through tab `tab`'s source maps.
    async fn finish(
        self,
        browser: &Browser,
        tab: &str,
        mut session: CaptureSession,
        spool: &mut Spool,
    ) -> Result<Value, CaptureError> {
        match self {
            Self::Trace { .. } => {
                session
                    .call_within("Tracing.end", json!({}), STOP_DEADLINE)
                    .await?;
                let complete = time::timeout(STOP_DEADLINE, completed(&mut session.events))
                    .await
                    .map_err(|_| CdpError::Timeout(TRACING_COMPLETE.to_owned()))??;
                let stream = complete["params"]["stream"]
                    .as_str()
                    .ok_or_else(|| CdpError::Protocol(NO_STREAM.to_owned()))?;
                session.stream_to(stream, spool).await?;
                let path = spool.path();
                let read = task::spawn_blocking(move || Timeline::read(&path))
                    .await
                    .map_err(|error| CaptureError::Io(error.to_string()))?;
                let mut summary = match read {
                    Ok(timeline) => traced(browser, tab, session, &timeline).await,
                    Err(error) => json!({ "error": error.to_string(), "untrusted": true }),
                };
                summary["data_loss"] = json!(
                    complete["params"]["dataLossOccurred"]
                        .as_bool()
                        .unwrap_or_default()
                );
                summary["scope"] = json!(TRACE_SCOPE);
                Ok(summary)
            }
            Self::Cpu {
                interval_us,
                threads,
            } => {
                let stop = session.call_within("Profiler.stop", json!({}), STOP_DEADLINE);
                let mut stopped = browser.while_held(tab, stop).await?;
                let (threads, mut left_out) = threads.stop(&session).await;
                drop(session);
                let profile = stopped["profile"].take();
                let (bytes, tree, briefs) = task::spawn_blocking(move || {
                    let bytes = serde_json::to_vec(&profile).map_err(unreadable)?;
                    let tree = Tree::of(serde_json::from_value(profile).map_err(unreadable)?)?;
                    let briefs: Vec<Result<Value, ProfileError>> =
                        threads.into_iter().map(|thread| thread.brief()).collect();
                    Ok::<_, ProfileError>((bytes, tree, briefs))
                })
                .await
                .map_err(|error| CaptureError::Io(error.to_string()))?
                .map_err(|error| CaptureError::Io(error.to_string()))?;
                spool.write(&bytes)?;
                let places = profile_places(browser, Some(tab), &tree).await;
                let mut summary = tree.summary(&places, interval_us);
                let stopped = briefs.len();
                let threads: Vec<Value> = briefs
                    .into_iter()
                    .filter_map(|brief| {
                        brief
                            .inspect_err(|error| tracing::debug!(%error, tab, "a worker's or frame's profile is unreadable"))
                            .ok()
                    })
                    .collect();
                left_out += stopped - threads.len();
                summary["threads"] = json!(threads);
                summary["threads_left_out"] = json!(left_out);
                Ok(summary)
            }
            Self::HeapSampling { interval_bytes } => {
                let stop =
                    session.call_within("HeapProfiler.stopSampling", json!({}), STOP_DEADLINE);
                let mut stopped = browser.while_held(tab, stop).await?;
                drop(session);
                let profile = stopped["profile"].take();
                let (bytes, allocations) = task::spawn_blocking(move || {
                    let bytes = serde_json::to_vec(&profile)?;
                    let profile: SamplingProfile = serde_json::from_value(profile)?;
                    Ok::<_, serde_json::Error>((bytes, Allocations::of(profile)))
                })
                .await
                .map_err(|error| CaptureError::Io(error.to_string()))?
                .map_err(|error| CaptureError::Io(format!("{HEAP_PROFILE_UNREADABLE}: {error}")))?;
                spool.write(&bytes)?;
                let frames = allocations.frames();
                let places =
                    places(browser, Some(tab), &frames, allocations.summary_functions()).await;
                Ok(allocations.summary(&places, interval_bytes))
            }
            Self::Coverage(sheets) => {
                let finish = coverage::finish(browser, tab, session, sheets, spool);
                browser.while_held(tab, finish).await
            }
        }
    }
}

impl Browser {
    /// Starts a capture of kind `kind` of tab `tab` for the agent of `session`, which records on
    /// a session of its own until the agent stops it, it is cancelled, or [`MAX_RECORDING`]
    /// passed. The tab's window renders meanwhile, so the capture holds what drawing costs.
    /// Answers with the capture's id. A page stuck in script is held paused while the capture
    /// starts and while it stops, so the capture records the stuck script.
    pub(crate) async fn capture_start(
        self: &Arc<Self>,
        tab: &str,
        session: Option<&str>,
        kind: CaptureKind,
        options: &CaptureOptions,
    ) -> Result<Started, BrowserError> {
        recordable(kind)?;
        let spool = self.begin_capture(tab, session, kind)?;
        let started = async {
            let rendered = self.rendered(tab).await?;
            let mut recording = CaptureSession::attach(self, tab).await?;
            if let Ok(Err(error)) = time::timeout(ORIGINS_DEADLINE, self.capture_sources(tab)).await
            {
                tracing::debug!(%error, tab, "could not track the tab's sources");
            }
            let recorder = self
                .while_held(tab, Recorder::start(kind, &mut recording, options))
                .await?;
            Ok::<_, BrowserError>((rendered, recording, recorder))
        };
        let (rendered, recording, recorder) = match started.await {
            Ok(started) => started,
            Err(error) => {
                spool.fail(&error.to_string());
                return Err(error);
            }
        };
        let started = Started {
            capture: spool.id().to_owned(),
            kind,
            tab: tab.to_owned(),
            max_ms: MAX_RECORDING.as_millis() as u64,
            recording: recorder.described(),
        };
        tokio::spawn(record(
            Arc::clone(self),
            tab.to_owned(),
            spool,
            recording,
            recorder,
            rendered,
        ));
        Ok(started)
    }

    /// What `inspect` answers of capture `capture` of project `project` for `query`, its
    /// functions mapped through its tab's source maps while the agent of `session` may read it.
    pub(crate) async fn inspect(
        &self,
        project: &str,
        session: Option<&str>,
        capture: &str,
        query: Value,
    ) -> Result<Value, BrowserError> {
        let file = self.captures().file(capture, project)?;
        let tab = self.captures().tab_of(capture, project)?;
        let mappable = self.readable(&tab, session).is_ok().then_some(tab.as_str());
        let mut answer = match file.kind {
            CaptureKind::Cpu => self.inspect_profile(mappable, file.path, query).await,
            CaptureKind::Trace => self.inspect_trace(mappable, file.path, query).await,
            CaptureKind::HeapSnapshot => memory::inspect_snapshot(file.path, query).await,
            CaptureKind::Coverage => coverage::inspect(file.path, query).await,
            _ => Err(BrowserError::Refused(NOT_INSPECTABLE.to_owned())),
        }?;
        answer["capture"] = json!(capture);
        answer["kind"] = json!(file.kind);
        Ok(answer)
    }

    async fn inspect_profile(
        &self,
        tab: Option<&str>,
        path: PathBuf,
        query: Value,
    ) -> Result<Value, BrowserError> {
        let query: CpuQuery = serde_json::from_value(query).map_err(bad_query)?;
        if query.function.is_none() && query.file.is_none() {
            return Err(BrowserError::Refused(NO_CPU_QUERY.to_owned()));
        }
        let tree = task::spawn_blocking(move || read_profile(&path))
            .await
            .map_err(|error| BrowserError::Refused(error.to_string()))??;
        let places = profile_places(self, tab, &tree).await;
        Ok(tree.inspect(&query, &places))
    }

    async fn inspect_trace(
        &self,
        tab: Option<&str>,
        path: PathBuf,
        query: Value,
    ) -> Result<Value, BrowserError> {
        let query: TraceQuery = serde_json::from_value(query).map_err(bad_query)?;
        let refused = |error: trace::TraceError| BrowserError::Refused(error.to_string());
        let timeline = task::spawn_blocking(move || Timeline::read(&path))
            .await
            .map_err(|error| BrowserError::Refused(error.to_string()))?
            .map_err(refused)?;
        let window = timeline.window(&query).map_err(refused)?;
        let limit = query.limit();
        let mapped = timeline.inspect_frames(&window, limit);
        let places = places(self, tab, &timeline.frames, mapped).await;
        Ok(timeline.inspect(&window, limit, &places))
    }
}

/// The summary of trace `timeline` of tab `tab`, its functions mapped through the tab's source
/// maps and its LCP element named, while the tab still shows it, through `session`.
async fn traced(
    browser: &Browser,
    tab: &str,
    session: CaptureSession,
    timeline: &Timeline,
) -> Value {
    let element = match timeline.lcp_node() {
        Some(node) => element(&session, node).await,
        None => None,
    };
    drop(session);
    let places = places(
        browser,
        Some(tab),
        &timeline.frames,
        timeline.summary_frames(),
    )
    .await;
    let mut summary = timeline.summary(&places);
    if let Some(element) = element {
        summary["vitals"]["lcp"]["element"] = json!(element);
    }
    summary
}

/// Element `node` as a selector would start naming it, such as `img#hero.wide`, unless the page
/// no longer holds it.
async fn element(session: &CaptureSession, node: i64) -> Option<String> {
    let described = session
        .call("DOM.describeNode", json!({ "backendNodeId": node }))
        .await
        .ok()?;
    let node = &described["node"];
    let mut element = node["localName"]
        .as_str()
        .filter(|name| !name.is_empty())?
        .to_owned();
    for pair in node["attributes"].as_array()?.chunks(2) {
        let (name, value) = (&pair[0], pair.get(1).and_then(Value::as_str));
        match (name.as_str(), value) {
            (Some("id"), Some(id)) if !id.is_empty() => element = format!("{element}#{id}"),
            (Some("class"), Some(classes)) => {
                if let Some(class) = classes.split_whitespace().next() {
                    element = format!("{element}.{class}");
                }
            }
            _ => {}
        }
    }
    Some(clip(&element, MAX_ELEMENT_CHARS))
}

/// The `Tracing.tracingComplete` among `events`, which names the trace's stream.
async fn completed(events: &mut mpsc::UnboundedReceiver<Event>) -> Result<Event, CaptureError> {
    while let Some(event) = events.recv().await {
        if event["method"] == TRACING_COMPLETE {
            return Ok(event);
        }
    }
    Err(CdpError::Closed.into())
}

/// Chromium's refusal of a second trace as the agent hears it.
fn tracing_refused(error: CdpError) -> BrowserError {
    match &error {
        CdpError::Protocol(message) if message.contains(CHROMIUM_ALREADY_TRACING) => {
            BrowserError::Refused(ALREADY_TRACING.to_owned())
        }
        _ => error.into(),
    }
}

fn bad_query(error: serde_json::Error) -> BrowserError {
    BrowserError::Refused(format!("{BAD_QUERY}: {error}"))
}

/// Records until the capture is stopped, ended or [`MAX_RECORDING`] passed, then writes its file
/// and publishes it with its summary.
async fn record(
    browser: Arc<Browser>,
    tab: String,
    mut spool: Spool,
    mut session: CaptureSession,
    mut recorder: Recorder,
    rendered: Rendered,
) {
    let (ended, stopped, closed) = (
        spool.ended().clone(),
        spool.stopped().clone(),
        session.closed().clone(),
    );
    let limit = time::sleep(MAX_RECORDING);
    tokio::pin!(limit);
    let interrupted = loop {
        tokio::select! {
            () = ended.cancelled() => break Some(Interrupted::Ended),
            () = closed.cancelled() => break Some(Interrupted::Closed),
            () = stopped.cancelled() => break None,
            () = &mut limit => {
                tracing::info!(capture = spool.id(), "{STOPPED_ITSELF}");
                break spool.finishing().err().map(|_| Interrupted::Ended);
            }
            Some(event) = session.events.recv(), if recorder.hears() => {
                recorder.heard(&session, &event).await;
            }
        }
    };
    drop(rendered);
    match interrupted {
        Some(Interrupted::Ended) => return,
        Some(Interrupted::Closed) => return spool.fail(BROWSER_CLOSED),
        None => {}
    }
    match recorder.finish(&browser, &tab, session, &mut spool).await {
        Ok(summary) => {
            if let Err(error) = spool.publish(Some(summary)) {
                tracing::warn!(%error, tab, "could not publish a capture");
            }
        }
        Err(error) => {
            tracing::warn!(%error, tab, capture = spool.id(), "a capture failed");
            spool.fail(&error.to_string());
        }
    }
}

/// The profile at `path`, read whole, unless it is larger than [`MAX_INSPECT_BYTES`].
fn read_profile(path: &Path) -> Result<Tree, BrowserError> {
    let file = File::open(path).map_err(|error| BrowserError::Refused(error.to_string()))?;
    let bytes = file
        .metadata()
        .map_err(|error| BrowserError::Refused(error.to_string()))?
        .len();
    if bytes > MAX_INSPECT_BYTES {
        return Err(BrowserError::Refused(TOO_LARGE_TO_INSPECT.to_owned()));
    }
    let profile: Profile = serde_json::from_reader(BufReader::new(file))
        .map_err(|error| BrowserError::Refused(unreadable(error).to_string()))?;
    Tree::of(profile).map_err(|error| BrowserError::Refused(error.to_string()))
}

fn unreadable(error: serde_json::Error) -> ProfileError {
    ProfileError::Unreadable(error.to_string())
}

/// Where each function of `tree` is, the hottest [`MAX_MAPPED`] of them mapped as [`places`]
/// maps.
async fn profile_places(browser: &Browser, tab: Option<&str>, tree: &Tree) -> Vec<Place> {
    let frames: Vec<StackFrame> = tree.functions.iter().map(Function::frame).collect();
    let mut hottest = tree.hottest();
    hottest.truncate(MAX_MAPPED);
    places(browser, tab, &frames, hottest).await
}

/// Where each of `frames` is: in its original file for those of `mapped` that tab `tab`'s
/// source maps cover, else where it ran. Frames are mapped a script at a time, so each map is
/// read once.
pub(crate) async fn places(
    browser: &Browser,
    tab: Option<&str>,
    frames: &[StackFrame],
    mut mapped: Vec<usize>,
) -> Vec<Place> {
    let mut places: Vec<Place> = frames.iter().map(Place::generated).collect();
    let Some(tab) = tab else {
        return places;
    };
    mapped.sort_by(|a, b| {
        let (a, b) = (&frames[*a], &frames[*b]);
        (&a.script, &a.url).cmp(&(&b.script, &b.url))
    });
    let wanted: Vec<StackFrame> = mapped.iter().map(|at| frames[*at].clone()).collect();
    let originals = origin::original_frames(browser, tab, &wanted).await;
    for (at, original) in mapped.into_iter().zip(originals) {
        if let Some(original) = original {
            places[at] = Place {
                file: original.file,
                line: original.line,
                column: original.column,
                mapped: true,
            };
        }
    }
    places
}
