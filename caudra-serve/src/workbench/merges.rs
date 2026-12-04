//! What the workbench remembers of the merges it worked out: how merging one
//! commit into another goes, by worktree and commits. A request for a merge
//! still being worked out waits on that one rather than starting another, and
//! only a few merges are worked out at once. A merge every request for which
//! left before it answered stops.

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

/// A merge being worked out: set to its outcome once it is, and who still
/// wants it.
struct Running {
    outcome: watch::Receiver<Option<Outcome>>,
    interest: Arc<Interest>,
}

/// The requests for one merge being worked out. The work stops once every
/// one of them left before it answered, unless one answered that the merge is
/// still being checked, which promises it to the next request.
#[derive(Default)]
struct Interest(Mutex<Askers>);

#[derive(Default)]
struct Askers {
    waiting: usize,
    promised: bool,
    abandoned: bool,
}

impl Interest {
    fn askers(&self) -> MutexGuard<'_, Askers> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts one more request waiting, unless the work was already
    /// abandoned.
    fn join(&self) -> bool {
        let mut askers = self.askers();
        if !askers.abandoned {
            askers.waiting += 1;
        }
        !askers.abandoned
    }

    /// Whether the work should stop: once it is, it stays so.
    fn abandoned(&self) -> bool {
        let mut askers = self.askers();
        askers.abandoned |= askers.waiting == 0 && !askers.promised;
        askers.abandoned
    }
}

/// One request waiting on a merge, for as long as it is asked.
struct Asking {
    interest: Arc<Interest>,
    promised: bool,
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut askers = self.interest.askers();
        askers.waiting -= 1;
        askers.promised |= self.promised;
    }
}

struct Slots {
    known: LruCache<MergeKey, Arc<Mergeability>>,
    pending: HashMap<MergeKey, Running>,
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
    /// running for it, or from `work` started on a blocking thread and handed
    /// what tells it to stop. `None` when it outlasts `wait`, and the work
    /// then finishes into the cache, or when [`RUNNING_MERGES`] are already
    /// being worked out. A failure is never remembered, and neither is work
    /// stopped once every request for it left before it answered. Work that
    /// finished before it was told to stop is remembered even when its last
    /// request left since: the merge of two commits never changes.
    pub(super) async fn mergeability(
        self: Arc<Self>,
        key: MergeKey,
        wait: Duration,
        work: impl FnOnce(&dyn Fn() -> bool) -> Result<Mergeability, ApiError> + Send + 'static,
    ) -> Result<Option<Arc<Mergeability>>, ApiError> {
        let (mut outcome, interest) = {
            let mut slots = self.slots();
            if let Some(known) = slots.known.get(&key) {
                return Ok(Some(Arc::clone(known)));
            }
            slots
                .pending
                .retain(|_, running| running.outcome.has_changed().is_ok());
            match slots.pending.get(&key) {
                Some(running) if running.interest.join() => {
                    (running.outcome.clone(), Arc::clone(&running.interest))
                }
                None if slots.pending.len() >= RUNNING_MERGES => return Ok(None),
                _ => {
                    let interest = Arc::new(Interest::default());
                    interest.join();
                    let (sender, outcome) = watch::channel(None);
                    let running = Running {
                        outcome: outcome.clone(),
                        interest: Arc::clone(&interest),
                    };
                    slots.pending.insert(key.clone(), running);
                    let merges = Arc::clone(&self);
                    let wanted = Arc::clone(&interest);
                    spawn_blocking(move || {
                        let worked = work(&|| wanted.abandoned()).map(Arc::new);
                        merges.settle(key, &wanted, &worked);
                        sender.send_replace(Some(worked));
                    });
                    (outcome, interest)
                }
            }
        };
        let mut asking = Asking {
            interest,
            promised: false,
        };
        match timeout(wait, outcome.wait_for(Option::is_some)).await {
            Err(_) => {
                asking.promised = true;
                Ok(None)
            }
            Ok(Ok(outcome)) => outcome.clone().transpose(),
            Ok(Err(_)) => Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                MERGE_FAILED,
            )),
        }
    }

    /// Ends the work for `key` that `interest` wanted, remembering what it
    /// worked out. Work started again since leaves its place to that.
    fn settle(&self, key: MergeKey, interest: &Arc<Interest>, worked: &Outcome) {
        let mut slots = self.slots();
        if slots
            .pending
            .get(&key)
            .is_some_and(|running| Arc::ptr_eq(&running.interest, interest))
        {
            slots.pending.remove(&key);
        }
        if let Ok(known) = worked {
            slots.known.put(key, Arc::clone(known));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::Duration;

    use caudra_files::scm::repo::Mergeability;
    use test_case::test_case;
    use tokio::runtime::{Builder, Runtime};
    use tokio::sync::watch;
    use tokio::time::timeout;

    use super::{MergeKey, Merges, REMEMBERED_MERGES, RUNNING_MERGES, Running};
    use crate::workbench::ApiError;

    const BASE: &str = "base";
    const HEAD: &str = "head";
    const WORKTREE: &str = "/worktree";
    /// Long past any merge a test works out, which never actually waits it.
    const PATIENT: Duration = Duration::from_secs(600);
    /// How long a merge started afresh may take to begin while the stopped one still runs, well
    /// inside the test runner's own time limit.
    const FRESH_START: Duration = Duration::from_secs(60);
    const FAILURE: &str = "the merge could not be read";
    const RECOMPUTED: &str = "a remembered merge must not be worked out again";
    const NOT_SHARED: &str = "a request for a merge being worked out must wait on that one";
    const NOT_CHECKING: &str = "a merge that outlasts the wait must answer that it is checking";
    const REMEMBERED_FAILURE: &str = "a failed merge must be worked out again";
    const EVICTED: &str = "a merge being worked out must never be evicted";
    const UNBOUNDED: &str = "a merge past the running ones must wait for one to finish";
    const ABANDONED: &str = "work that ended without an outcome must start again";
    const STOPPED: &str = "the merge was told to stop";
    const LEFT: &str = "a request that outlasts no wait must leave without an answer";
    const JOINED_STOPPED: &str = "a request for a stopped merge must work it out afresh";
    const FRESH_DROPPED: &str = "a stopped merge must leave the one started afresh running";

    type Work = Box<dyn FnOnce(&dyn Fn() -> bool) -> Result<Mergeability, ApiError> + Send>;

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

    fn counted(runs: &Arc<AtomicUsize>, outcome: Result<Mergeability, ApiError>) -> Work {
        let runs = Arc::clone(runs);
        Box::new(move |_| {
            runs.fetch_add(1, Ordering::SeqCst);
            outcome
        })
    }

    /// Work that counts its run and finishes once `release` sends, failing
    /// had it been told to stop by then.
    fn blocked(runs: &Arc<AtomicUsize>, outcome: Mergeability) -> (mpsc::Sender<()>, Work) {
        let (release, released) = mpsc::channel::<()>();
        let runs = Arc::clone(runs);
        let work: Work = Box::new(move |stop| {
            runs.fetch_add(1, Ordering::SeqCst);
            released.recv().unwrap();
            match stop() {
                true => Err(ApiError::bad(STOPPED)),
                false => Ok(outcome),
            }
        });
        (release, work)
    }

    /// Work that counts its run and computes until told to stop, then sends
    /// on `stopped` and fails once `release` sends.
    fn endless(
        runs: &Arc<AtomicUsize>,
        stopped: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    ) -> Work {
        let runs = Arc::clone(runs);
        Box::new(move |stop| {
            runs.fetch_add(1, Ordering::SeqCst);
            while !stop() {
                thread::yield_now();
            }
            stopped.send(()).unwrap();
            release.recv().unwrap();
            Err(ApiError::bad(STOPPED))
        })
    }

    #[test_case((); "left")]
    fn a_merge_every_request_left_before_it_answered_stops_and_starts_afresh(_: ()) {
        let runtime = runtime();
        let merges = Arc::new(Merges::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let (stopped, ended) = mpsc::channel();
        let (release_stopped, released) = mpsc::channel();

        let asked =
            Arc::clone(&merges).mergeability(key(), PATIENT, endless(&runs, stopped, released));
        let left = runtime.block_on(async { timeout(Duration::ZERO, asked).await });
        ended.recv().unwrap();
        let mut stopped_outcome = merges.slots().pending[&key()].outcome.clone();
        let (release_fresh, fresh) = blocked(&runs, Mergeability::Clean);
        let (began, began_fresh) = mpsc::channel();
        let fresh: Work = Box::new(move |stop| {
            began.send(()).unwrap();
            fresh(stop)
        });
        let asked_again =
            runtime.block_on(Arc::clone(&merges).mergeability(key(), Duration::ZERO, fresh));
        let started_afresh = began_fresh.recv_timeout(FRESH_START).is_ok();
        release_stopped.send(()).unwrap();
        runtime
            .block_on(stopped_outcome.wait_for(Option::is_some))
            .unwrap();
        let fresh_kept = merges.slots().pending.contains_key(&key());
        release_fresh.send(()).unwrap();
        let settled = runtime.block_on(Arc::clone(&merges).mergeability(
            key(),
            PATIENT,
            counted(&runs, Ok(Mergeability::FastForward)),
        ));

        assert!(left.is_err(), "{LEFT}");
        assert!(asked_again.unwrap().is_none(), "{NOT_CHECKING}");
        assert!(started_afresh, "{JOINED_STOPPED}");
        assert!(fresh_kept, "{FRESH_DROPPED}");
        assert_eq!(
            settled.unwrap().as_deref(),
            Some(&Mergeability::Clean),
            "{JOINED_STOPPED}"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 2, "{JOINED_STOPPED}");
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
        let running = Running {
            outcome: abandoned,
            interest: Arc::default(),
        };
        merges.slots().pending.insert(key(), running);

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
