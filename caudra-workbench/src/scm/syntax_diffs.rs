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
/// The most bytes of summary sides the queue holds. A summary that would pass it, with others
/// queued, lands as busy instead of holding its sides.
const MAX_QUEUED_MEDIA_BYTES: usize = 64 * 1024 * 1024;

struct DiffJob {
    token: u64,
    path: String,
    title: String,
    sides: DiffSides,
    media: Option<QueuedMedia>,
}

/// A summary as queued: its sides, which count toward [`MAX_QUEUED_MEDIA_BYTES`] until the job
/// ends, or none when they did not fit.
enum QueuedMedia {
    Held(MediaJob, Held),
    Busy,
}

/// Bytes counted toward [`MAX_QUEUED_MEDIA_BYTES`], given back when dropped.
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
            rows: diff.rows,
            line_reason: diff.line_reason,
            summary: self.media.map(|queued| match queued {
                QueuedMedia::Held(job, _held) => job.rows(&self.path),
                QueuedMedia::Busy => media::busy(),
            }),
        }
    }
}

/// A syntax diff, and the token of the tab it was worked out for.
pub(crate) struct Landed {
    pub token: u64,
    pub title: String,
    pub rows: Vec<DiffRow>,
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
    queued_media_bytes: Arc<AtomicUsize>,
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
            queued_media_bytes: Arc::default(),
            runner,
            jobs,
            landed_tx,
            landed_rx,
        }
    }

    /// Queues the syntax diff of a change titled `title`, and its summary when
    /// `media` is set, and returns the token the tab showing it waits under.
    /// The summary's sides are dropped at once, and it lands as busy, when the
    /// queue would hold more than [`MAX_QUEUED_MEDIA_BYTES`] of them.
    pub(crate) fn send(
        &mut self,
        path: &str,
        title: String,
        sides: DiffSides,
        media: Option<MediaJob>,
    ) -> u64 {
        self.next_token += 1;
        let token = self.next_token;
        let job = DiffJob {
            token,
            path: path.to_owned(),
            title,
            sides,
            media: media.map(|media| self.hold(media)),
        };
        if self.jobs.try_send(job).is_ok() {
            self.in_flight += 1;
            self.start();
        }
        token
    }

    fn hold(&self, media: MediaJob) -> QueuedMedia {
        let bytes = media.bytes();
        let fits = self
            .queued_media_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |queued| {
                (queued == 0 || queued + bytes <= MAX_QUEUED_MEDIA_BYTES).then_some(queued + bytes)
            })
            .is_ok();
        match fits {
            true => QueuedMedia::Held(
                media,
                Held {
                    bytes,
                    queued: Arc::clone(&self.queued_media_bytes),
                },
            ),
            false => QueuedMedia::Busy,
        }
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
    use super::{MAX_QUEUED_MEDIA_BYTES, Ordering, SyntaxDiffs};
    use std::sync::Arc;

    const PATH: &str = "flow.excalidraw";
    const SUMMARIZED: &str = "summarized";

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

    /// Opens a summarized diff whose sides hold over half of [`MAX_QUEUED_MEDIA_BYTES`].
    fn open(diffs: &mut SyntaxDiffs) {
        let media = MediaJob {
            summary: Arc::new(Fixed),
            sides: (Some(vec![0; MAX_QUEUED_MEDIA_BYTES / 2]), Some(vec![1])),
        };
        let sides = DiffSides {
            old: String::new(),
            new: String::new(),
        };
        diffs.send(PATH, String::new(), sides, Some(media));
    }

    fn summaries(diffs: &mut SyntaxDiffs) -> Vec<String> {
        diffs
            .landed()
            .into_iter()
            .flat_map(|landed| landed.summary.unwrap_or_default())
            .map(|row| row.text)
            .collect()
    }

    #[test]
    fn summaries_opened_while_the_worker_is_busy_hold_no_more_than_the_queue_bound() {
        let mut diffs = SyntaxDiffs::manual();

        for _ in 0..3 {
            open(&mut diffs);
        }

        let held = diffs.queued_media_bytes.load(Ordering::Acquire);
        assert!(held <= MAX_QUEUED_MEDIA_BYTES, "{held}");
        for _ in 0..3 {
            diffs.finish_next();
        }
        let landed = summaries(&mut diffs);
        assert_eq!(landed[0], SUMMARIZED);
        assert!(
            landed[1..].iter().all(|row| row.ends_with(BUSY)),
            "{landed:?}"
        );
        assert_eq!(diffs.queued_media_bytes.load(Ordering::Acquire), 0);
        open(&mut diffs);
        diffs.finish_next();
        assert_eq!(summaries(&mut diffs), [SUMMARIZED]);
    }
}
