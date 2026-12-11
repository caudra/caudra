//! How a tab's page performs: captures that record it on a session of their own until the agent
//! stops them, what `inspect` reads of them, and `metrics`. A kind of capture that records over
//! time is a [`Recorder`] variant: how it starts, and how it writes its file once stopped.

mod cpu;
mod metrics;

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::{task, time};

use self::cpu::{CpuQuery, Place, Profile, ProfileError, Tree};
pub(crate) use self::metrics::{Activity, metrics};
use crate::BrowserError;
use crate::capture::{CaptureError, CaptureKind, CaptureSession, Spool};
use crate::origin::{self, Location, ORIGINS_DEADLINE};
use crate::tabs::{Browser, Rendered};

/// The longest a capture records before it stops itself, so a forgotten one ends.
pub const MAX_RECORDING: Duration = Duration::from_secs(5 * 60);
pub const DEFAULT_INTERVAL_US: u32 = 100;
const MIN_INTERVAL_US: u32 = 10;
const MAX_INTERVAL_US: u32 = 100_000;
/// How long Chromium may take to hand over a profile it stopped.
const STOP_DEADLINE: Duration = Duration::from_secs(60);
/// The largest capture file `inspect` reads.
const MAX_INSPECT_BYTES: u64 = 256 * 1024 * 1024;
/// The functions of a profile read through source maps, the hottest first.
const MAX_MAPPED: usize = 2000;
pub const NOT_RECORDABLE: &str =
    "this kind of capture is not supported yet; capture_start and measure record cpu captures";
pub const NOT_INSPECTABLE: &str = "inspect reads cpu captures only so far";
pub const BAD_QUERY: &str = "inspect could not read the query";
pub const NO_CPU_QUERY: &str = "inspect of a cpu capture needs `function`, `file` or both";
pub const TOO_LARGE_TO_INSPECT: &str = "the capture is larger than inspect reads, 256 MiB";
const BROWSER_CLOSED: &str = "the browser closed";
const STOPPED_ITSELF: &str = "recorded for 5 minutes, the most a capture records";

/// How a capture records, as `capture_start` and `measure` take it. Unknown fields are refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureOptions {
    /// For a cpu capture, the microseconds between samples: [`DEFAULT_INTERVAL_US`] by default,
    /// from [`MIN_INTERVAL_US`] to [`MAX_INTERVAL_US`].
    pub interval_us: Option<u32>,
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
    Cpu { interval_us: u32 },
}

/// How a recording ended before it was stopped to be written.
enum Interrupted {
    Ended,
    Closed,
}

/// Refuses kind `kind` unless `capture_start` records it.
pub(crate) fn recordable(kind: CaptureKind) -> Result<(), BrowserError> {
    match kind {
        CaptureKind::Cpu => Ok(()),
        _ => Err(BrowserError::Refused(NOT_RECORDABLE.to_owned())),
    }
}

impl Recorder {
    async fn start(
        kind: CaptureKind,
        session: &CaptureSession,
        options: &CaptureOptions,
    ) -> Result<Self, BrowserError> {
        recordable(kind)?;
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
        session.call("Profiler.start", json!({})).await?;
        Ok(Self::Cpu { interval_us })
    }

    /// What `capture_start` answers of the recording beside its id.
    fn described(&self) -> Map<String, Value> {
        match self {
            Self::Cpu { interval_us } => {
                Map::from_iter([("interval_us".to_owned(), json!(interval_us))])
            }
        }
    }

    /// Stops recording on `session`, writes the file into `spool` and answers its summary,
    /// mapped through tab `tab`'s source maps.
    async fn finish(
        self,
        browser: &Browser,
        tab: &str,
        session: CaptureSession,
        spool: &mut Spool,
    ) -> Result<Value, CaptureError> {
        match self {
            Self::Cpu { interval_us } => {
                let mut stopped = session
                    .call_within("Profiler.stop", json!({}), STOP_DEADLINE)
                    .await?;
                drop(session);
                let profile = stopped["profile"].take();
                let (bytes, tree) = task::spawn_blocking(move || {
                    let bytes = serde_json::to_vec(&profile).map_err(unreadable)?;
                    let tree = Tree::of(serde_json::from_value(profile).map_err(unreadable)?)?;
                    Ok::<_, ProfileError>((bytes, tree))
                })
                .await
                .map_err(|error| CaptureError::Io(error.to_string()))?
                .map_err(|error| CaptureError::Io(error.to_string()))?;
                spool.write(&bytes)?;
                let places = places(browser, Some(tab), &tree).await;
                Ok(tree.summary(&places, interval_us))
            }
        }
    }
}

impl Browser {
    /// Starts a capture of kind `kind` of tab `tab` for the agent of `session`, which records on
    /// a session of its own until the agent stops it, it is cancelled, or [`MAX_RECORDING`]
    /// passed. The tab's window renders meanwhile, so the capture holds what drawing costs.
    /// Answers with the capture's id.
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
            let recording = CaptureSession::attach(self, tab).await?;
            if let Ok(Err(error)) = time::timeout(ORIGINS_DEADLINE, self.capture_sources(tab)).await
            {
                tracing::debug!(%error, tab, "could not track the tab's sources");
            }
            let recorder = Recorder::start(kind, &recording, options).await?;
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
        if file.kind != CaptureKind::Cpu {
            return Err(BrowserError::Refused(NOT_INSPECTABLE.to_owned()));
        }
        let query: CpuQuery = serde_json::from_value(query)
            .map_err(|error| BrowserError::Refused(format!("{BAD_QUERY}: {error}")))?;
        if query.function.is_none() && query.file.is_none() {
            return Err(BrowserError::Refused(NO_CPU_QUERY.to_owned()));
        }
        let tree = task::spawn_blocking(move || read_profile(&file.path))
            .await
            .map_err(|error| BrowserError::Refused(error.to_string()))??;
        let tab = self.captures().tab_of(capture, project)?;
        let mappable = self.readable(&tab, session).is_ok();
        let places = places(self, mappable.then_some(tab.as_str()), &tree).await;
        let mut answer = tree.inspect(&query, &places);
        answer["capture"] = json!(capture);
        answer["kind"] = json!(file.kind);
        Ok(answer)
    }
}

/// Records until the capture is stopped, ended or [`MAX_RECORDING`] passed, then writes its file
/// and publishes it with its summary.
async fn record(
    browser: Arc<Browser>,
    tab: String,
    mut spool: Spool,
    session: CaptureSession,
    recorder: Recorder,
    rendered: Rendered,
) {
    let (ended, stopped, closed) = (
        spool.ended().clone(),
        spool.stopped().clone(),
        session.closed().clone(),
    );
    let interrupted = tokio::select! {
        () = ended.cancelled() => Some(Interrupted::Ended),
        () = closed.cancelled() => Some(Interrupted::Closed),
        () = stopped.cancelled() => None,
        () = time::sleep(MAX_RECORDING) => {
            tracing::info!(capture = spool.id(), "{STOPPED_ITSELF}");
            spool.finishing().err().map(|_| Interrupted::Ended)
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

/// Where each function of `tree` is: in its original file for the hottest [`MAX_MAPPED`] that
/// tab `tab`'s source maps cover, else where it ran. Functions are mapped a script at a time,
/// so each map is read once.
async fn places(browser: &Browser, tab: Option<&str>, tree: &Tree) -> Vec<Place> {
    let mut places: Vec<Place> = tree
        .functions
        .iter()
        .map(|function| {
            let at = Location::new(&function.url, function.line + 1, function.column + 1, None);
            Place {
                file: at.file,
                line: at.line,
                column: at.column,
                mapped: false,
            }
        })
        .collect();
    let Some(tab) = tab else {
        return places;
    };
    let mut mapped = tree.hottest();
    mapped.truncate(MAX_MAPPED);
    mapped.sort_by(|a, b| {
        let (a, b) = (&tree.functions[*a], &tree.functions[*b]);
        (&a.script, &a.url).cmp(&(&b.script, &b.url))
    });
    let frames: Vec<_> = mapped
        .iter()
        .map(|at| tree.functions[*at].frame())
        .collect();
    let originals = origin::original_frames(browser, tab, &frames).await;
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
