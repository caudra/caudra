//! What the workbench keeps between diff requests: the structures it already
//! computed, and when each worktree may next preview a draft.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_diff::wire::Structure;
use caudra_diff::{Effort, Engine, FallbackReason, diff_with};
use http::StatusCode;
use lru::LruCache;
use serde_json::value::{RawValue, to_raw_value};

use super::ApiError;
use crate::link::spawn_blocking;

/// The most serialized structure JSON the cache holds, so a few huge diffs
/// cannot pin unbounded memory.
const CACHE_BYTES: usize = 32 * 1024 * 1024;
/// A worktree previews at most one draft per interval once its burst is spent:
/// well above an editor's debounced re-diffs, well below a flood.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(50);
const PREVIEW_BURST: u32 = 10;

/// What a structure depends on: both texts, the path its grammar comes from,
/// and the budget it was worked out within. The wire version and the engine
/// revision need no place here, since neither can change while a process
/// runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct StructureKey {
    pub old_hash: String,
    pub new_hash: String,
    pub path: String,
    pub effort: Effort,
}

/// A structure with both texts it was worked out from.
pub(super) struct Computed {
    pub structure: Arc<RawValue>,
    pub old: String,
    pub new: String,
    /// Whether a later request for the same texts gets the same structure,
    /// which it may not when the clock stopped the syntax engine.
    pub lasting: bool,
}

#[derive(Default)]
pub(crate) struct Diffs {
    structures: Mutex<Structures>,
    previews: Mutex<HashMap<String, Instant>>,
}

struct Structures {
    entries: LruCache<StructureKey, Arc<RawValue>>,
    bytes: usize,
}

impl Default for Structures {
    fn default() -> Self {
        Self {
            entries: LruCache::unbounded(),
            bytes: 0,
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Diffs {
    fn cached(&self, key: &StructureKey) -> Option<Arc<RawValue>> {
        locked(&self.structures).entries.get(key).cloned()
    }

    fn remember(&self, key: StructureKey, structure: Arc<RawValue>) {
        let size = structure.get().len();
        if size > CACHE_BYTES {
            return;
        }
        let mut structures = locked(&self.structures);
        if let Some(replaced) = structures.entries.put(key, structure) {
            structures.bytes -= replaced.get().len();
        }
        structures.bytes += size;
        while structures.bytes > CACHE_BYTES {
            let Some((_, evicted)) = structures.entries.pop_lru() else {
                break;
            };
            structures.bytes -= evicted.get().len();
        }
    }

    /// Whether `worktree` may preview another draft at `now`: a burst of
    /// [`PREVIEW_BURST`], then one per [`PREVIEW_INTERVAL`].
    pub(super) fn admit_preview(&self, worktree: &str, now: Instant) -> bool {
        let tolerance = PREVIEW_INTERVAL * (PREVIEW_BURST - 1);
        let mut previews = locked(&self.previews);
        let due = previews.get(worktree).map_or(now, |due| (*due).max(now));
        if due > now + tolerance {
            return false;
        }
        previews.insert(worktree.to_owned(), due + PREVIEW_INTERVAL);
        true
    }

    /// The structure of `old` to `new`, cached or computed on a blocking
    /// thread.
    pub(super) async fn structure(
        self: Arc<Self>,
        key: StructureKey,
        old: String,
        new: String,
    ) -> Result<Computed, ApiError> {
        if let Some(structure) = self.cached(&key) {
            return Ok(Computed {
                structure,
                old,
                new,
                lasting: true,
            });
        }
        spawn_blocking(move || {
            let diff = diff_with(Some(key.path.as_ref()), &old, &new, key.effort);
            let structure: Arc<RawValue> = to_raw_value(&Structure::new(&diff, &old, &new))
                .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
                .into();
            let lasting = !ran_out_of_time(diff.engine);
            if lasting {
                self.remember(key, Arc::clone(&structure));
            }
            Ok(Computed {
                structure,
                old,
                new,
                lasting,
            })
        })
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
    }
}

/// Whether the line engine stood in only because the clock ran out, which a
/// later request on a quieter machine may not.
fn ran_out_of_time(engine: Engine) -> bool {
    matches!(
        engine,
        Engine::Line(FallbackReason::ParseDeadline | FallbackReason::DiffDeadline)
    )
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use tokio::runtime::Builder;

    use super::*;

    const OLD: &str = "fn main() {}\n";
    const NEW: &str = "fn main() { run(); }\n";
    const PATH: &str = "main.rs";
    const WORKTREE: &str = "worktree";
    const OTHER_WORKTREE: &str = "other";
    const LIMITED_APART: &str = "each worktree must have a budget of its own";
    const CACHED: &str = "a second request must reuse the structure the first computed";
    const EVICTED: &str = "the cache must drop its least recently used structures past its bound";
    const SEPARATE_BUDGETS: &str =
        "a structure worked out within the live budget must not answer a full diff";

    fn key(old: &str) -> StructureKey {
        StructureKey {
            old_hash: old.to_owned(),
            new_hash: NEW.to_owned(),
            path: PATH.to_owned(),
            effort: Effort::Full,
        }
    }

    fn raw(bytes: usize) -> Arc<RawValue> {
        RawValue::from_string(format!("\"{}\"", "x".repeat(bytes - 2)))
            .unwrap()
            .into()
    }

    #[test_case((); "hit")]
    fn a_repeated_structure_comes_from_the_cache(_: ()) {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let diffs = Arc::new(Diffs::default());
        let first = runtime.block_on(Arc::clone(&diffs).structure(
            key(OLD),
            OLD.to_owned(),
            NEW.to_owned(),
        ));
        let first = first.unwrap().structure;
        let second = runtime.block_on(Arc::clone(&diffs).structure(
            key(OLD),
            OLD.to_owned(),
            NEW.to_owned(),
        ));
        assert!(Arc::ptr_eq(&first, &second.unwrap().structure), "{CACHED}");
    }

    #[test_case((); "live then full")]
    fn a_live_structure_never_stands_in_for_a_full_one(_: ()) {
        let diffs = Diffs::default();
        diffs.remember(
            StructureKey {
                effort: Effort::Live,
                ..key(OLD)
            },
            raw(CACHE_BYTES / 2),
        );
        assert!(diffs.cached(&key(OLD)).is_none(), "{SEPARATE_BUDGETS}");
    }

    #[test_case((); "evicts")]
    fn the_cache_holds_a_bounded_number_of_bytes(_: ()) {
        let diffs = Diffs::default();
        let half = CACHE_BYTES / 2;
        for old in ["a", "b", "c"] {
            diffs.remember(key(old), raw(half));
        }
        assert!(diffs.cached(&key("a")).is_none(), "{EVICTED}");
        assert!(diffs.cached(&key("b")).is_some(), "{EVICTED}");
        assert!(diffs.cached(&key("c")).is_some(), "{EVICTED}");
        diffs.remember(key("huge"), raw(CACHE_BYTES + 1));
        assert!(diffs.cached(&key("huge")).is_none(), "{EVICTED}");
    }

    #[test_case(Duration::ZERO, PREVIEW_BURST, false; "burst spent")]
    #[test_case(Duration::ZERO, PREVIEW_BURST - 1, true; "within the burst")]
    #[test_case(PREVIEW_INTERVAL, PREVIEW_BURST, true; "one interval later")]
    fn previews_are_rate_limited_per_worktree(later: Duration, sent: u32, admitted: bool) {
        let diffs = Diffs::default();
        let start = Instant::now();
        for _ in 0..sent {
            assert!(diffs.admit_preview(WORKTREE, start));
        }
        assert_eq!(diffs.admit_preview(WORKTREE, start + later), admitted);
        assert!(
            diffs.admit_preview(OTHER_WORKTREE, start),
            "{LIMITED_APART}"
        );
    }
}
