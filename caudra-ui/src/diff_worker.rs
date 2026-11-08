//! Works out the syntax diffs edit cards show, off the UI thread. A card drawn
//! before its change's syntax diff is cached shows the line engine's, and is
//! rebuilt once the syntax diff lands.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::Path;

use caudra_agent::ToolOutput;
use caudra_diff::{Diff, Engine, FallbackReason, diff};

use crate::components::code_view::{diff_key, has_syntax_diff, store_syntax_diff};
use crate::components::tool_display::HighlightRequest;
use crate::worker_pool::WorkerPool;

const THREAD_NAME: &str = "syntax-diff";
/// Each job runs to the diff crate's own budget of about half a second, so a
/// session restored with many edits open queues them rather than taking a
/// core per card away from the highlighter.
const MAX_THREADS: usize = 2;

struct DiffJob {
    key: u64,
    request: HighlightRequest,
}

struct Landed {
    key: u64,
    diff: Option<Diff>,
}

impl DiffJob {
    fn run(self) -> Landed {
        Landed {
            key: self.key,
            diff: diff_sides(&self.request)
                .map(|(path, before, after)| diff(Some(path), before, after)),
        }
    }
}

/// The change a highlight region draws, when it draws one.
fn diff_sides(request: &HighlightRequest) -> Option<(&Path, &str, &str)> {
    match request.sources().1? {
        ToolOutput::Diff {
            path,
            before,
            after,
            ..
        } => Some((Path::new(path), before, after)),
        _ => None,
    }
}

pub struct SyntaxDiffs {
    pool: WorkerPool<DiffJob, Landed>,
    /// The cards drawn without each queued change's syntax diff, by its key.
    waiting: HashMap<u64, Vec<String>>,
}

impl SyntaxDiffs {
    pub fn new() -> Self {
        Self::with_threads(MAX_THREADS)
    }

    #[cfg(test)]
    pub(crate) fn manual() -> Self {
        Self::with_threads(0)
    }

    fn with_threads(max_threads: usize) -> Self {
        Self {
            pool: WorkerPool::new(THREAD_NAME, max_threads, DiffJob::run),
            waiting: HashMap::new(),
        }
    }

    /// Queues the syntax diff of every change `highlights` drew without one,
    /// once however many cards show it.
    pub fn request(&mut self, tool_id: &str, highlights: &[HighlightRequest]) {
        for request in highlights {
            let Some(key) =
                diff_sides(request).map(|(path, before, after)| diff_key(path, before, after))
            else {
                continue;
            };
            if has_syntax_diff(key) {
                continue;
            }
            match self.waiting.entry(key) {
                Entry::Occupied(mut cards) => {
                    if !cards.get().iter().any(|card| card == tool_id) {
                        cards.get_mut().push(tool_id.to_owned());
                    }
                }
                Entry::Vacant(slot) => {
                    slot.insert(vec![tool_id.to_owned()]);
                    self.pool.send(DiffJob {
                        key,
                        request: request.clone(),
                    });
                }
            }
        }
    }

    /// Caches every syntax diff that landed, and names the cards to rebuild
    /// with it. A path no grammar reads lands as the line diff those cards
    /// already show, so it rebuilds none of them.
    pub fn landed(&mut self) -> Vec<String> {
        let mut cards = Vec::new();
        while let Some(Landed { key, diff }) = self.pool.try_recv() {
            let waiting = self.waiting.remove(&key).unwrap_or_default();
            let Some(diff) = diff else {
                continue;
            };
            let unchanged = diff.engine == Engine::Line(FallbackReason::NoGrammar);
            store_syntax_diff(key, diff);
            if !unchanged {
                cards.extend(waiting);
            }
        }
        cards.sort_unstable();
        cards.dedup();
        cards
    }

    pub fn is_pending(&self) -> bool {
        !self.waiting.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        self.pool.queued()
    }

    #[cfg(test)]
    pub(crate) fn finish_next(&self) {
        self.pool.finish_next();
    }
}
