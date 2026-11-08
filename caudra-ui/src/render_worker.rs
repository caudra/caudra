//! Thread pool for syntax highlighting. Threads scale up to CPU count. Jobs
//! carry monotonic u64 IDs so callers can discard stale results.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

use crate::components::code_view::{BodySource, RowTarget};
use crate::components::tool_display::HighlightRequest;
use crate::provenance::LineProvenance;
use crate::worker_pool::WorkerPool;
use ratatui::text::Line;

const FALLBACK_MAX_THREADS: usize = 4;
const THREAD_NAME: &str = "render";

struct RenderJob {
    id: u64,
    request: HighlightRequest,
    cancelled: Arc<AtomicBool>,
}

impl RenderJob {
    fn render(self) -> RenderResult {
        if self.cancelled.load(Ordering::Relaxed) {
            return RenderResult {
                id: self.id,
                lines: Vec::new(),
                rows: Vec::new(),
                source_rows: None,
            };
        }
        let (input, output) = self.request.sources();
        let content = self.request.region.render(input, output);
        RenderResult {
            id: self.id,
            lines: content.lines,
            rows: content.rows,
            source_rows: content.source.map(|source: BodySource| source.rows),
        }
    }
}

pub struct RenderResult {
    pub id: u64,
    pub lines: Vec<Line<'static>>,
    /// Parallel to `lines`. Built by the same pass the main thread runs, so
    /// the highlighted lines carry the rows they replace.
    pub rows: Vec<Option<RowTarget>>,
    /// Where each highlighted line came from. Highlighting splits a code row
    /// into one span per token, so the rows built without it describe lines
    /// these no longer match and have to be replaced along with them.
    pub source_rows: Option<Vec<LineProvenance>>,
}

/// The claim on a queued job. Dropping it, because the segment it was for was
/// redrawn or went away, lets a worker skip the job instead of parsing a file
/// whose result nothing will read.
pub struct JobTicket {
    pub id: u64,
    cancelled: Arc<AtomicBool>,
}

impl Drop for JobTicket {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(0);

pub struct RenderWorker {
    pool: WorkerPool<RenderJob, RenderResult>,
}

impl RenderWorker {
    pub fn new() -> Self {
        let max_threads = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(FALLBACK_MAX_THREADS);
        Self {
            pool: WorkerPool::new(THREAD_NAME, max_threads, RenderJob::render),
        }
    }

    pub fn send(&self, request: HighlightRequest) -> JobTicket {
        let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.pool.send(RenderJob {
            id,
            request,
            cancelled: Arc::clone(&cancelled),
        });
        JobTicket { id, cancelled }
    }

    pub fn try_recv(&self) -> Option<RenderResult> {
        self.pool.try_recv()
    }

    #[cfg(test)]
    pub(crate) fn manual() -> Self {
        Self {
            pool: WorkerPool::new(THREAD_NAME, 0, RenderJob::render),
        }
    }

    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        self.pool.queued()
    }

    #[cfg(test)]
    pub(crate) fn render_next(&self) -> RenderResult {
        self.pool.run_next()
    }
}
