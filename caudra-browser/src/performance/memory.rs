//! What `memory`, `heap_snapshot` and `heap_diff` read of a tab's page: Chromium's count of its
//! heap and DOM, heap snapshots written into captures as they stream, and what changed between
//! two of them.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::task;

use super::snapshot::{HeapQuery, Snapshot, SnapshotError};
use super::{BROWSER_CLOSED, MAX_RECORDING, bad_query};
use crate::BrowserError;
use crate::capture::{CaptureError, CaptureKind, CaptureSession, Spool};
use crate::tabs::Browser;

const CHUNK: &str = "HeapProfiler.addHeapSnapshotChunk";
/// What `heap_snapshot` tells the agent of the page while it was taken.
pub const FREEZES: &str = "the page froze while the snapshot was taken, for longer the larger its heap, so time nothing across it";
pub const NOT_A_SNAPSHOT: &str = "heap_diff compares two heap_snapshot captures";

/// Chromium's count of tab `tab`'s JavaScript heap and DOM, after it collected the garbage when
/// `gc`.
pub(crate) async fn memory(browser: &Browser, tab: &str, gc: bool) -> Result<Value, BrowserError> {
    let session = CaptureSession::attach(browser, tab).await?;
    if gc {
        session
            .call("HeapProfiler.collectGarbage", json!({}))
            .await?;
    }
    let heap = session.call("Runtime.getHeapUsage", json!({})).await?;
    let dom = session.call("Memory.getDOMCounters", json!({})).await?;
    Ok(json!({
        "tab": tab,
        "gc": gc,
        "js_heap": {
            "used_bytes": heap["usedSize"],
            "total_bytes": heap["totalSize"],
            "embedder_bytes": heap["embedderHeapUsedSize"],
            "backing_storage_bytes": heap["backingStorageSize"],
        },
        "dom": {
            "documents": dom["documents"],
            "nodes": dom["nodes"],
            "listeners": dom["jsEventListeners"],
        },
        "untrusted": true,
    }))
}

impl Browser {
    /// Starts a heap snapshot of tab `tab` for the agent of `session` into a capture, after a
    /// garbage collection when `gc`, and answers with its id at once: the capture finishes
    /// once the snapshot is written and summarized. A takeover of the tab cancels it.
    pub(crate) async fn heap_snapshot(
        self: &Arc<Self>,
        tab: &str,
        session: Option<&str>,
        gc: bool,
    ) -> Result<String, BrowserError> {
        let spool = self.begin_capture(tab, session, CaptureKind::HeapSnapshot)?;
        let attached = async {
            spool.finishing()?;
            let recording = CaptureSession::attach(self, tab).await?;
            if gc {
                recording
                    .call("HeapProfiler.collectGarbage", json!({}))
                    .await?;
            }
            Ok::<_, BrowserError>(recording)
        };
        let recording = match attached.await {
            Ok(recording) => recording,
            Err(error) => {
                spool.fail(&error.to_string());
                return Err(error);
            }
        };
        let id = spool.id().to_owned();
        tokio::spawn(snapshot(spool, recording));
        Ok(id)
    }

    /// What changed from heap snapshot `before` to heap snapshot `after`, both of project
    /// `project`.
    pub(crate) async fn heap_diff(
        &self,
        project: &str,
        before: &str,
        after: &str,
    ) -> Result<Value, BrowserError> {
        let (was, now) = (
            self.snapshot_file(project, before)?,
            self.snapshot_file(project, after)?,
        );
        let refused = |error: SnapshotError| BrowserError::Refused(error.to_string());
        let mut diff = task::spawn_blocking(move || {
            let was = Snapshot::read(&was, false)?;
            Ok::<_, SnapshotError>(Snapshot::read(&now, false)?.diff(&was))
        })
        .await
        .map_err(|error| BrowserError::Refused(error.to_string()))?
        .map_err(refused)?;
        diff["a"] = json!(before);
        diff["b"] = json!(after);
        Ok(diff)
    }

    /// The file of ready heap snapshot `capture` of project `project`.
    fn snapshot_file(&self, project: &str, capture: &str) -> Result<PathBuf, BrowserError> {
        let file = self.captures().file(capture, project)?;
        match file.kind {
            CaptureKind::HeapSnapshot => Ok(file.path),
            _ => Err(BrowserError::Refused(format!(
                "{NOT_A_SNAPSHOT}: {capture}"
            ))),
        }
    }
}

/// What `inspect` answers of the heap snapshot at `path` for `query`: the paths that retain the
/// nodes it asks for.
pub(super) async fn inspect_snapshot(path: PathBuf, query: Value) -> Result<Value, BrowserError> {
    let query: HeapQuery = serde_json::from_value(query).map_err(bad_query)?;
    task::spawn_blocking(move || Snapshot::read(&path, true)?.retainers(&query))
        .await
        .map_err(|error| BrowserError::Refused(error.to_string()))?
        .map_err(|error| BrowserError::Refused(error.to_string()))
}

/// Takes the heap snapshot `session` streams into `spool`, unless the capture ends or the
/// browser closes first, then publishes it with its summary.
async fn snapshot(mut spool: Spool, mut session: CaptureSession) {
    let (ended, closed) = (spool.ended().clone(), session.closed().clone());
    let written = tokio::select! {
        () = ended.cancelled() => return,
        () = closed.cancelled() => return spool.fail(BROWSER_CLOSED),
        written = written(&mut session, &mut spool) => written,
    };
    drop(session);
    let summary = match written {
        Ok(()) => summarize(spool.path()).await,
        Err(error) => Err(error),
    };
    match summary {
        Ok(summary) => {
            if let Err(error) = spool.publish(Some(summary)) {
                tracing::warn!(%error, "could not publish a heap snapshot");
            }
        }
        Err(error) => {
            tracing::warn!(%error, capture = spool.id(), "a heap snapshot failed");
            spool.fail(&error.to_string());
        }
    }
}

/// Streams the heap snapshot Chromium takes on `session` into `spool`, chunk by chunk, so it is
/// never held whole; past the quota, the capture fails and the file goes.
async fn written(session: &mut CaptureSession, spool: &mut Spool) -> Result<(), CaptureError> {
    session
        .call_hearing(
            "HeapProfiler.takeHeapSnapshot",
            json!({ "reportProgress": false }),
            MAX_RECORDING,
            |event| match event["method"] == CHUNK {
                true => spool.write(
                    event["params"]["chunk"]
                        .as_str()
                        .unwrap_or_default()
                        .as_bytes(),
                ),
                false => Ok(()),
            },
        )
        .await
        .map(drop)
}

/// The summary of the heap snapshot at `path`, or why it has none, which leaves the file usable
/// in Chrome's DevTools.
async fn summarize(path: PathBuf) -> Result<Value, CaptureError> {
    let read = task::spawn_blocking(move || {
        Snapshot::read_for_summary(&path).map(|snapshot| snapshot.summary())
    })
    .await
    .map_err(|error| CaptureError::Io(error.to_string()))?;
    Ok(read.unwrap_or_else(|error| json!({ "error": error.to_string(), "untrusted": true })))
}
