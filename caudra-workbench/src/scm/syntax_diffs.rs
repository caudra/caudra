//! Works out a diff tab's syntax diff off the UI thread, and the change summary
//! of a file the host summarizes. The tab opens on the line engine's rows and
//! takes the syntax rows when they land, if it is still the tab they were
//! worked out for.

use std::iter;
use std::thread;

use smol::channel::{self, Receiver, Sender};
use tracing::error;

use super::diff::{DiffRow, DiffSides};
use super::media::MediaJob;

const THREAD_NAME: &str = "workbench-diff";

struct DiffJob {
    token: u64,
    path: String,
    title: String,
    sides: DiffSides,
    media: Option<MediaJob>,
}

impl DiffJob {
    fn run(self) -> Landed {
        let diff = self.sides.unified(&self.path);
        Landed {
            token: self.token,
            title: diff.titled(self.title),
            rows: diff.rows,
            line_reason: diff.line_reason,
            summary: self.media.map(|media| media.rows(&self.path)),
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
            runner,
            jobs,
            landed_tx,
            landed_rx,
        }
    }

    /// Queues the syntax diff of a change titled `title`, and its summary when
    /// `media` is set, and returns the token the tab showing it waits under.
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
            media,
        };
        if self.jobs.try_send(job).is_ok() {
            self.in_flight += 1;
            self.start();
        }
        token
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
