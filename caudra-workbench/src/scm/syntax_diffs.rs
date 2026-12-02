//! Works out a diff tab's syntax diff off the UI thread, and the change summary
//! of a file the host summarizes. The tab opens on the line engine's rows and
//! takes the syntax rows when they land, if it is still the tab they were
//! worked out for.

use std::iter;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use smol::channel::{self, Receiver, Sender};
use tracing::error;

use super::diff::{DiffRow, DiffSides};
use super::media::{self, MediaJob};

const THREAD_NAME: &str = "workbench-diff";
/// The most bytes of sides, text and summary alike, the queue holds. A diff that would pass it,
/// with others queued, is not queued: its tab keeps the line engine's rows, and its summary lands
/// as busy.
const MAX_QUEUED_BYTES: usize = 64 * 1024 * 1024;
/// Why a diff kept the line engine's rows when the queue held too many bytes for it, read after
/// "Line diff because ".
pub(crate) const QUEUE_FULL: &str = "other diffs were still being worked out";

struct DiffJob {
    token: u64,
    path: String,
    title: String,
    sides: DiffSides,
    media: Option<MediaJob>,
    _held: Held,
}

/// Bytes counted toward [`MAX_QUEUED_BYTES`], given back when dropped.
struct Held {
    bytes: usize,
    queued: Arc<AtomicUsize>,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.queued.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

impl DiffJob {
    fn run(self) -> Landed {
        let diff = self.sides.unified(&self.path);
        Landed {
            token: self.token,
            title: diff.titled(self.title),
            rows: Some(diff.rows),
            line_reason: diff.line_reason,
            summary: self.media.map(|job| job.rows(&self.path)),
        }
    }
}

/// A syntax diff, and the token of the tab it was worked out for.
pub(crate) struct Landed {
    pub token: u64,
    pub title: String,
    /// The syntax rows, or `None` when the diff was never queued and the tab keeps its rows.
    pub rows: Option<Vec<DiffRow>>,
    /// Why the syntax engine left the rows to the line engine.
    pub line_reason: Option<&'static str>,
    /// The change summary, for a file the host summarizes.
    pub summary: Option<Vec<DiffRow>>,
}

/// Who runs the queued jobs. One thread is started for the first, and it
/// works through the queue until the workbench goes away.
enum Runner {
    Idle(Receiver<DiffJob>),
    Running,
    #[cfg(test)]
    Manual(Receiver<DiffJob>),
}

pub(crate) struct SyntaxDiffs {
    next_token: u64,
    in_flight: usize,
    queued_bytes: Arc<AtomicUsize>,
    runner: Runner,
    jobs: Sender<DiffJob>,
    landed_tx: Sender<Landed>,
    landed_rx: Receiver<Landed>,
}

impl Default for SyntaxDiffs {
    fn default() -> Self {
        let (jobs, queued) = channel::unbounded();
        Self::with_runner(jobs, Runner::Idle(queued))
    }
}

impl SyntaxDiffs {
    #[cfg(test)]
    pub(crate) fn manual() -> Self {
        let (jobs, queued) = channel::unbounded();
        Self::with_runner(jobs, Runner::Manual(queued))
    }

    fn with_runner(jobs: Sender<DiffJob>, runner: Runner) -> Self {
        let (landed_tx, landed_rx) = channel::unbounded();
        Self {
            next_token: 0,
            in_flight: 0,
            queued_bytes: Arc::default(),
            runner,
            jobs,
            landed_tx,
            landed_rx,
        }
    }

    /// Queues the syntax diff of a change titled `title`, and its summary when
    /// `media` is set, and returns the token the tab showing it waits under.
    /// When the queue would hold more than [`MAX_QUEUED_BYTES`] of sides with
    /// them, the sides are dropped at once and the diff lands without rows,
    /// its summary busy.
    pub(crate) fn send(
        &mut self,
        path: &str,
        title: String,
        sides: DiffSides,
        media: Option<MediaJob>,
    ) -> u64 {
        self.next_token += 1;
        let token = self.next_token;
        let bytes = sides.old.len() + sides.new.len() + media.as_ref().map_or(0, MediaJob::bytes);
        let sent = match self.hold(bytes) {
            Some(held) => {
                let job = DiffJob {
                    token,
                    path: path.to_owned(),
                    title,
                    sides,
                    media,
                    _held: held,
                };
                let queued = self.jobs.try_send(job).is_ok();
                if queued {
                    self.start();
                }
                queued
            }
            None => {
                let refused = Landed {
                    token,
                    title,
                    rows: None,
                    line_reason: Some(QUEUE_FULL),
                    summary: media.map(|_| media::busy()),
                };
                self.landed_tx.try_send(refused).is_ok()
            }
        };
        if sent {
            self.in_flight += 1;
        }
        token
    }

    fn hold(&self, bytes: usize) -> Option<Held> {
        self.queued_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |queued| {
                (queued == 0 || queued + bytes <= MAX_QUEUED_BYTES).then_some(queued + bytes)
            })
            .ok()
            .map(|_| Held {
                bytes,
                queued: Arc::clone(&self.queued_bytes),
            })
    }

    fn start(&mut self) {
        let Runner::Idle(queued) = &self.runner else {
            return;
        };
        let (queued, landed) = (queued.clone(), self.landed_tx.clone());
        let spawned = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || {
                while let Ok(job) = queued.recv_blocking() {
                    if landed.send_blocking(job.run()).is_err() {
                        break;
                    }
                }
            });
        match spawned {
            Ok(_) => self.runner = Runner::Running,
            Err(error) => error!(%error, "failed to start the diff worker"),
        }
    }

    pub(crate) fn landed(&mut self) -> Vec<Landed> {
        let landed: Vec<Landed> = iter::from_fn(|| self.landed_rx.try_recv().ok()).collect();
        self.in_flight -= landed.len();
        landed
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.in_flight > 0
    }

    /// Counts the queue as holding all the bytes it may, as if other diffs were waiting.
    #[cfg(test)]
    pub(crate) fn fill(&self) {
        self.queued_bytes.store(MAX_QUEUED_BYTES, Ordering::Release);
    }

    /// Runs the oldest queued job on the calling thread, as the worker would.
    #[cfg(test)]
    pub(crate) fn finish_next(&self) {
        let Runner::Manual(queued) = &self.runner else {
            panic!("only a manual runner is driven by hand");
        };
        let job = queued.try_recv().unwrap();
        self.landed_tx.try_send(job.run()).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::super::diff::DiffSides;
    use super::super::media::{BUSY, MediaJob, MediaSummary};
    use super::{Landed, MAX_QUEUED_BYTES, Ordering, QUEUE_FULL, SyntaxDiffs};
    use std::sync::Arc;
    use test_case::test_case;

    const PATH: &str = "flow.excalidraw";
    const SUMMARIZED: &str = "summarized";
    const OPENS: usize = 3;

    struct Fixed;

    impl MediaSummary for Fixed {
        fn summarizes(&self, _path: &str) -> bool {
            true
        }

        fn summarize(
            &self,
            _path: &str,
            _old: Option<&[u8]>,
            _new: Option<&[u8]>,
        ) -> Result<String, String> {
            Ok(SUMMARIZED.to_owned())
        }
    }

    /// Opens a diff whose text sides hold over half of [`MAX_QUEUED_BYTES`], with a small
    /// summary when `summarized`.
    fn open(diffs: &mut SyntaxDiffs, summarized: bool) {
        let media = summarized.then(|| MediaJob {
            summary: Arc::new(Fixed),
            sides: (Some(vec![0]), Some(vec![1])),
        });
        let sides = DiffSides {
            old: "a".repeat(MAX_QUEUED_BYTES / 2),
            new: "b".to_owned(),
        };
        diffs.send(PATH, String::new(), sides, media);
    }

    fn summary(landed: &Landed) -> Option<Vec<String>> {
        landed
            .summary
            .as_ref()
            .map(|rows| rows.iter().map(|row| row.text.clone()).collect())
    }

    /// While the worker is paused, every diff opened past the first finds the queue full: it
    /// holds none of its sides and lands at once on the line engine's rows, its summary busy.
    #[test_case(false ; "raw_sides")]
    #[test_case(true ; "summarized")]
    fn diffs_opened_while_the_worker_is_paused_hold_no_more_than_the_queue_bound(summarized: bool) {
        let mut diffs = SyntaxDiffs::manual();

        for _ in 0..OPENS {
            open(&mut diffs, summarized);
        }

        let held = diffs.queued_bytes.load(Ordering::Acquire);
        assert!(held <= MAX_QUEUED_BYTES, "{held}");
        let refused = diffs.landed();
        assert_eq!(refused.len(), OPENS - 1);
        for landed in &refused {
            assert!(landed.rows.is_none());
            assert_eq!(landed.line_reason, Some(QUEUE_FULL));
            if let Some(rows) = summary(landed) {
                assert!(rows.iter().all(|row| row.ends_with(BUSY)), "{rows:?}");
            }
            assert_eq!(landed.summary.is_some(), summarized);
        }
        diffs.finish_next();
        let [ran] = diffs.landed().try_into().ok().unwrap();
        assert!(ran.rows.is_some());
        assert_eq!(
            summary(&ran),
            summarized.then(|| vec![SUMMARIZED.to_owned()])
        );
        assert_eq!(diffs.queued_bytes.load(Ordering::Acquire), 0);
        assert!(!diffs.is_pending());
        open(&mut diffs, summarized);
        diffs.finish_next();
        assert!(diffs.landed()[0].rows.is_some());
    }
}
