//! What the workbench remembers of the merges it worked out: how merging one
//! commit into another goes, by repository and commits. A request for a merge
//! still being worked out waits on that one rather than starting another.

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

/// How many merges stay remembered, those still being worked out included.
const REMEMBERED_MERGES: NonZeroUsize = NonZeroUsize::new(64).unwrap();
const MERGE_FAILED: &str = "Working out the merge failed";

/// One merge: the repository's common git directory and both full commit
/// ids. A commit never changes, and neither does the merge engine while a
/// process runs, so nothing else can change the answer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct MergeKey {
    pub repository: PathBuf,
    pub base: String,
    pub head: String,
}

type Outcome = Result<Arc<Mergeability>, ApiError>;

enum Slot {
    Known(Arc<Mergeability>),
    /// Set to the outcome once the merge is worked out.
    Pending(watch::Receiver<Option<Outcome>>),
}

pub(crate) struct Merges {
    slots: Mutex<LruCache<MergeKey, Slot>>,
}

impl Default for Merges {
    fn default() -> Self {
        Self {
            slots: Mutex::new(LruCache::new(REMEMBERED_MERGES)),
        }
    }
}

impl Merges {
    fn slots(&self) -> MutexGuard<'_, LruCache<MergeKey, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How merging goes for `key`: remembered, or from the work already
    /// running for it, or from `work` started on a blocking thread. `None`
    /// when it outlasts `wait`, and the work then finishes into the cache.
    /// A failure is never remembered.
    pub(super) async fn mergeability(
        self: Arc<Self>,
        key: MergeKey,
        wait: Duration,
        work: impl FnOnce() -> Result<Mergeability, ApiError> + Send + 'static,
    ) -> Result<Option<Arc<Mergeability>>, ApiError> {
        let mut pending = {
            let mut slots = self.slots();
            match slots.get(&key) {
                Some(Slot::Known(known)) => return Ok(Some(Arc::clone(known))),
                Some(Slot::Pending(pending)) => pending.clone(),
                None => {
                    let (sender, pending) = watch::channel(None);
                    slots.put(key.clone(), Slot::Pending(pending.clone()));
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
            Ok(Err(_)) => {
                self.forget_abandoned(&key);
                Err(ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    MERGE_FAILED,
                ))
            }
        }
    }

    fn settle(&self, key: MergeKey, outcome: &Outcome) {
        let mut slots = self.slots();
        match outcome {
            Ok(known) => {
                slots.put(key, Slot::Known(Arc::clone(known)));
            }
            Err(_) => {
                slots.pop(&key);
            }
        }
    }

    /// Drops the slot of work that ended without an outcome, as a panic does,
    /// so that the next request starts it again.
    fn forget_abandoned(&self, key: &MergeKey) {
        let mut slots = self.slots();
        if let Some(Slot::Pending(pending)) = slots.peek(key)
            && pending.has_changed().is_err()
        {
            slots.pop(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use test_case::test_case;
    use tokio::runtime::{Builder, Runtime};

    use super::*;

    const BASE: &str = "base";
    const HEAD: &str = "head";
    const REPOSITORY: &str = "/repository";
    /// Long past any merge a test works out, which never actually waits it.
    const PATIENT: Duration = Duration::from_secs(600);
    const FAILURE: &str = "the merge could not be read";
    const RECOMPUTED: &str = "a remembered merge must not be worked out again";
    const NOT_SHARED: &str = "a request for a merge being worked out must wait on that one";
    const NOT_CHECKING: &str = "a merge that outlasts the wait must answer that it is checking";
    const REMEMBERED_FAILURE: &str = "a failed merge must be worked out again";

    fn key() -> MergeKey {
        MergeKey {
            repository: PathBuf::from(REPOSITORY),
            base: BASE.to_owned(),
            head: HEAD.to_owned(),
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
        let (release, released) = mpsc::channel::<()>();
        let blocked = {
            let runs = Arc::clone(&runs);
            move || {
                runs.fetch_add(1, Ordering::SeqCst);
                released.recv().unwrap();
                Ok(Mergeability::FastForward)
            }
        };

        let first =
            runtime.block_on(Arc::clone(&merges).mergeability(key(), Duration::ZERO, blocked));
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
}
