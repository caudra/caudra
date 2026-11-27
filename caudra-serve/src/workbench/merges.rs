//! What the workbench remembers of the merges it worked out: how merging one
//! commit into another goes, by worktree and commits. A request for a merge
//! still being worked out waits on that one rather than starting another, and
//! only a few merges are worked out at once.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_files::scm::repo::Mergeability;
use http::StatusCode;
use lru::LruCache;
use tokio::sync::watch;
use tokio::time::timeout;

use super::ApiError;
use crate::link::spawn_blocking;

/// How many worked-out merges stay remembered. Those still being worked out
/// are kept apart and never evicted.
const REMEMBERED_MERGES: NonZeroUsize = NonZeroUsize::new(64).unwrap();
/// How many merges are worked out at once. A request for another answers
/// that it is still being checked, and starts it once one finished.
const RUNNING_MERGES: usize = 3;
const MERGE_FAILED: &str = "Working out the merge failed";

/// One merge: the worktree it is read in and both full commit ids. A commit
/// never changes, and neither does the merge engine while a process runs.
/// The worktree stands for what else the merge reads, the attributes in its
/// index and its config, which this key takes as settled once read.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct MergeKey {
    pub worktree: PathBuf,
    pub base: String,
    pub head: String,
}

type Outcome = Result<Arc<Mergeability>, ApiError>;
/// Set to the outcome once the merge is worked out.
type Pending = watch::Receiver<Option<Outcome>>;

struct Slots {
    known: LruCache<MergeKey, Arc<Mergeability>>,
    pending: HashMap<MergeKey, Pending>,
}

pub(crate) struct Merges {
    slots: Mutex<Slots>,
}

impl Default for Merges {
    fn default() -> Self {
        Self {
            slots: Mutex::new(Slots {
                known: LruCache::new(REMEMBERED_MERGES),
                pending: HashMap::new(),
            }),
        }
    }
}

impl Merges {
    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How merging goes for `key`: remembered, or from the work already
    /// running for it, or from `work` started on a blocking thread. `None`
    /// when it outlasts `wait`, and the work then finishes into the cache, or
    /// when [`RUNNING_MERGES`] are already being worked out. A failure is
    /// never remembered.
    pub(super) async fn mergeability(
        self: Arc<Self>,
        key: MergeKey,
        wait: Duration,
        work: impl FnOnce() -> Result<Mergeability, ApiError> + Send + 'static,
    ) -> Result<Option<Arc<Mergeability>>, ApiError> {
        let mut pending = {
            let mut slots = self.slots();
            if let Some(known) = slots.known.get(&key) {
                return Ok(Some(Arc::clone(known)));
            }
            slots
                .pending
                .retain(|_, pending| pending.has_changed().is_ok());
            match slots.pending.get(&key) {
                Some(pending) => pending.clone(),
                None if slots.pending.len() >= RUNNING_MERGES => return Ok(None),
                None => {
                    let (sender, pending) = watch::channel(None);
                    slots.pending.insert(key.clone(), pending.clone());
                    let merges = Arc::clone(&self);
                    let key = key.clone();
                    spawn_blocking(move || {
                        let outcome = work().map(Arc::new);
                        merges.settle(key, &outcome);
                        sender.send_replace(Some(outcome));
                    });
                    pending
                }
            }
        };
        match timeout(wait, pending.wait_for(Option::is_some)).await {
            Err(_) => Ok(None),
            Ok(Ok(outcome)) => outcome.clone().transpose(),
            Ok(Err(_)) => Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                MERGE_FAILED,
            )),
        }
    }

    fn settle(&self, key: MergeKey, outcome: &Outcome) {
        let mut slots = self.slots();
        slots.pending.remove(&key);
        if let Ok(known) = outcome {
            slots.known.put(key, Arc::clone(known));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use caudra_files::scm::repo::Mergeability;
    use test_case::test_case;
    use tokio::runtime::{Builder, Runtime};
    use tokio::sync::watch;

    use super::{MergeKey, Merges, REMEMBERED_MERGES, RUNNING_MERGES};
    use crate::workbench::ApiError;

    const BASE: &str = "base";
    const HEAD: &str = "head";
    const WORKTREE: &str = "/worktree";
    /// Long past any merge a test works out, which never actually waits it.
    const PATIENT: Duration = Duration::from_secs(600);
    const FAILURE: &str = "the merge could not be read";
    const RECOMPUTED: &str = "a remembered merge must not be worked out again";
    const NOT_SHARED: &str = "a request for a merge being worked out must wait on that one";
    const NOT_CHECKING: &str = "a merge that outlasts the wait must answer that it is checking";
    const REMEMBERED_FAILURE: &str = "a failed merge must be worked out again";
    const EVICTED: &str = "a merge being worked out must never be evicted";
    const UNBOUNDED: &str = "a merge past the running ones must wait for one to finish";
    const ABANDONED: &str = "work that ended without an outcome must start again";

    fn key() -> MergeKey {
        keyed(HEAD)
    }

    fn keyed(head: &str) -> MergeKey {
        MergeKey {
            worktree: PathBuf::from(WORKTREE),
            base: BASE.to_owned(),
            head: head.to_owned(),
        }
    }

    fn runtime() -> Runtime {
        Builder::new_current_thread().enable_all().build().unwrap()
    }

    fn counted(
        runs: &Arc<AtomicUsize>,
        outcome: Result<Mergeability, ApiError>,
    ) -> impl FnOnce() -> Result<Mergeability, ApiError> + Send + 'static {
        let runs = Arc::clone(runs);
        move || {
            runs.fetch_add(1, Ordering::SeqCst);
            outcome
        }
    }

    /// Work that counts its run and finishes once `release` sends.
    fn blocked(
        runs: &Arc<AtomicUsize>,
        outcome: Mergeability,
    ) -> (
        mpsc::Sender<()>,
        impl FnOnce() -> Result<Mergeability, ApiError> + Send + 'static,
    ) {
        let (release, released) = mpsc::channel::<()>();
        let runs = Arc::clone(runs);
        let work = move || {
            runs.fetch_add(1, Ordering::SeqCst);
            released.recv().unwrap();
            Ok(outcome)
        };
        (release, work)
    }

    #[test_case((); "hit")]
    fn a_remembered_merge_is_not_worked_out_again(_: ()) {
        let runtime = runtime();
        let merges = Arc::new(Merges::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let ask = || {
            runtime
                .block_on(Arc::clone(&merges).mergeability(
                    key(),
                    PATIENT,
                    counted(&runs, Ok(Mergeability::Clean)),
                ))
                .unwrap()
                .unwrap()
        };

        let first = ask();
        let second = ask();

        assert!(Arc::ptr_eq(&first, &second), "{RECOMPUTED}");
        assert_eq!(runs.load(Ordering::SeqCst), 1, "{RECOMPUTED}");
    }

    #[test_case((); "checking")]
    fn a_merge_that_outlasts_the_wait_finishes_into_the_cache(_: ()) {
        let runtime = runtime();
        let merges = Arc::new(Merges::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let (release, work) = blocked(&runs, Mergeability::FastForward);

        let first = runtime.block_on(Arc::clone(&merges).mergeability(key(), Duration::ZERO, work));
        let second = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            Duration::ZERO,
            counted(&runs, Ok(Mergeability::Clean)),
        ));
        release.send(()).unwrap();
        let settled = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            PATIENT,
            counted(&runs, Ok(Mergeability::Clean)),
        ));

        assert!(first.unwrap().is_none(), "{NOT_CHECKING}");
        assert!(second.unwrap().is_none(), "{NOT_CHECKING}");
        assert_eq!(
            settled.unwrap().as_deref(),
            Some(&Mergeability::FastForward),
            "{NOT_SHARED}"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1, "{NOT_SHARED}");
    }

    #[test_case((); "failure")]
    fn a_failed_merge_is_not_remembered(_: ()) {
        let runtime = runtime();
        let merges = Arc::new(Merges::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let failure = || Err(ApiError::bad(FAILURE));

        let failed = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            PATIENT,
            counted(&runs, failure()),
        ));
        let retried = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            PATIENT,
            counted(&runs, Ok(Mergeability::Clean)),
        ));

        assert_eq!(failed.unwrap_err().message, FAILURE);
        assert_eq!(
            retried.unwrap().as_deref(),
            Some(&Mergeability::Clean),
            "{REMEMBERED_FAILURE}"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 2, "{REMEMBERED_FAILURE}");
    }

    #[test_case((); "full_cache")]
    fn a_merge_being_worked_out_outlives_the_remembered_ones(_: ()) {
        let runtime = runtime();
        let merges = Arc::new(Merges::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let (release, work) = blocked(&runs, Mergeability::FastForward);
        let first = runtime.block_on(Arc::clone(&merges).mergeability(key(), Duration::ZERO, work));

        for index in 0..=REMEMBERED_MERGES.get() {
            runtime
                .block_on(Arc::clone(&merges).mergeability(
                    keyed(&index.to_string()),
                    PATIENT,
                    counted(&runs, Ok(Mergeability::Clean)),
                ))
                .unwrap();
        }
        let repeated = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            Duration::ZERO,
            counted(&runs, Ok(Mergeability::Clean)),
        ));
        release.send(()).unwrap();
        let settled = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            PATIENT,
            counted(&runs, Ok(Mergeability::Clean)),
        ));

        assert!(first.unwrap().is_none(), "{NOT_CHECKING}");
        assert!(repeated.unwrap().is_none(), "{EVICTED}");
        assert_eq!(
            settled.unwrap().as_deref(),
            Some(&Mergeability::FastForward),
            "{EVICTED}"
        );
        assert_eq!(
            runs.load(Ordering::SeqCst),
            REMEMBERED_MERGES.get() + 2,
            "{EVICTED}"
        );
    }

    #[test_case((); "all_running")]
    fn a_merge_past_the_running_ones_waits_for_one_to_finish(_: ()) {
        let runtime = runtime();
        let merges = Arc::new(Merges::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let releases: Vec<_> = (0..RUNNING_MERGES)
            .map(|index| {
                let (release, work) = blocked(&runs, Mergeability::Clean);
                let started = runtime.block_on(Arc::clone(&merges).mergeability(
                    keyed(&index.to_string()),
                    Duration::ZERO,
                    work,
                ));
                assert!(started.unwrap().is_none(), "{NOT_CHECKING}");
                release
            })
            .collect();

        let turned_away = Arc::new(AtomicUsize::new(0));
        let refused = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            PATIENT,
            counted(&turned_away, Ok(Mergeability::FastForward)),
        ));
        let repeated = runtime.block_on(Arc::clone(&merges).mergeability(
            keyed(&0.to_string()),
            Duration::ZERO,
            counted(&turned_away, Ok(Mergeability::FastForward)),
        ));
        let ran_while_full = turned_away.load(Ordering::SeqCst);
        releases[0].send(()).unwrap();
        runtime
            .block_on(Arc::clone(&merges).mergeability(
                keyed(&0.to_string()),
                PATIENT,
                counted(&runs, Ok(Mergeability::FastForward)),
            ))
            .unwrap();
        let admitted = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            PATIENT,
            counted(&runs, Ok(Mergeability::FastForward)),
        ));
        for release in &releases[1..] {
            release.send(()).unwrap();
        }

        assert!(refused.unwrap().is_none(), "{UNBOUNDED}");
        assert!(repeated.unwrap().is_none(), "{NOT_SHARED}");
        assert_eq!(ran_while_full, 0, "{UNBOUNDED}");
        assert_eq!(
            admitted.unwrap().as_deref(),
            Some(&Mergeability::FastForward),
            "{UNBOUNDED}"
        );
    }

    #[test_case((); "sender_gone")]
    fn work_that_ended_without_an_outcome_starts_again(_: ()) {
        let runtime = runtime();
        let merges = Arc::new(Merges::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let (sender, abandoned) = watch::channel(None);
        drop(sender);
        merges.slots().pending.insert(key(), abandoned);

        let restarted = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            PATIENT,
            counted(&runs, Ok(Mergeability::Clean)),
        ));

        assert_eq!(
            restarted.unwrap().as_deref(),
            Some(&Mergeability::Clean),
            "{ABANDONED}"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1, "{ABANDONED}");
    }
}
