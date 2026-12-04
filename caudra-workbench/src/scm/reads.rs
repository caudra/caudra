//! Reads a local repository's status and a change's sides in the git engine, off the UI thread.
//! Each kind of read keeps only its newest request: asking again stops the read before it, whose
//! engine is killed, and an answer to any request but the newest is dropped when it lands.

use std::iter;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Instant;

use caudra_files::scm::engine::{Checked, Engine, SidesOf, StatusRead};
use smol::channel::{self, Receiver, Sender};
use tracing::{debug, error};

use super::repo::{BlobSides, Change, Repo, ScmError};

const THREAD_NAME: &str = "workbench-git";
const STATUS_READ: &str = "status";
const SIDES_READ: &str = "sides";
const MILLIS_PER_SECOND: f64 = 1000.0;

pub(crate) type StatusAnswer = Result<StatusRead, ScmError>;
pub(crate) type SidesAnswer = (Change, Result<BlobSides, ScmError>);

type Job = Box<dyn FnOnce() + Send + 'static>;

/// An answer, and the request it answers.
struct Landed<T> {
    generation: u64,
    answer: T,
}

/// One kind of read: the newest request, and the answers that landed.
struct Lane<T> {
    /// What the lane reads, as its log lines name it.
    read: &'static str,
    generation: u64,
    asked: Instant,
    stop: Arc<AtomicBool>,
    pending: bool,
    landed_tx: Sender<Landed<T>>,
    landed_rx: Receiver<Landed<T>>,
}

impl<T: Send + 'static> Lane<T> {
    fn new(read: &'static str) -> Self {
        let (landed_tx, landed_rx) = channel::unbounded();
        Self {
            read,
            generation: 0,
            asked: Instant::now(),
            stop: Arc::default(),
            pending: false,
            landed_tx,
            landed_rx,
        }
    }

    /// Stops the request before and has `runner` run `read` as the newest, until it is stopped.
    fn ask(&mut self, runner: &Runner, read: impl FnOnce(&dyn Fn() -> bool) -> T + Send + 'static) {
        self.stop.store(true, Ordering::Relaxed);
        self.generation += 1;
        self.asked = Instant::now();
        self.stop = Arc::default();
        self.pending = true;
        let (generation, stop, landed) = (
            self.generation,
            Arc::clone(&self.stop),
            self.landed_tx.clone(),
        );
        runner.run(Box::new(move || {
            let answer = read(&|| stop.load(Ordering::Relaxed));
            let _ = landed.try_send(Landed { generation, answer });
        }));
    }

    /// The answer to the newest request once it landed. Answers to older ones are dropped.
    fn landed(&mut self) -> Option<T> {
        let generation = self.generation;
        let newest = iter::from_fn(|| self.landed_rx.try_recv().ok())
            .filter(|landed| landed.generation == generation)
            .last()?;
        self.pending = false;
        debug!(
            read = self.read,
            generation,
            waited_ms = self.asked.elapsed().as_secs_f64() * MILLIS_PER_SECOND,
            "source control read landed"
        );
        Some(newest.answer)
    }
}

impl<T> Drop for Lane<T> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Who runs a read: a thread of its own, or, in tests, the asking thread at once or the test
/// by hand.
enum Runner {
    Thread,
    #[cfg(test)]
    Inline,
    #[cfg(test)]
    Manual(Sender<Job>, Receiver<Job>),
}

impl Runner {
    fn run(&self, job: Job) {
        match self {
            Self::Thread => {
                if let Err(error) = thread::Builder::new()
                    .name(THREAD_NAME.to_owned())
                    .spawn(job)
                {
                    error!(%error, "failed to start a source control read");
                }
            }
            #[cfg(test)]
            Self::Inline => job(),
            #[cfg(test)]
            Self::Manual(jobs, _) => jobs.try_send(job).unwrap(),
        }
    }
}

pub(crate) struct ScmReads {
    runner: Runner,
    status: Lane<StatusAnswer>,
    sides: Lane<SidesAnswer>,
}

impl Default for ScmReads {
    #[cfg(not(test))]
    fn default() -> Self {
        Self::with_runner(Runner::Thread)
    }

    /// Reads on the asking thread, so a test sees what a read changed as soon as it asked.
    #[cfg(test)]
    fn default() -> Self {
        Self::with_runner(Runner::Inline)
    }
}

impl ScmReads {
    fn with_runner(runner: Runner) -> Self {
        #[cfg(test)]
        caudra_engine::run_in_process();
        Self {
            runner,
            status: Lane::new(STATUS_READ),
            sides: Lane::new(SIDES_READ),
        }
    }

    #[cfg(test)]
    pub(crate) fn manual() -> Self {
        let (jobs, queued) = channel::unbounded();
        Self::with_runner(Runner::Manual(jobs, queued))
    }

    #[cfg(test)]
    pub(crate) fn threaded() -> Self {
        Self::with_runner(Runner::Thread)
    }

    /// Asks for the status of `repo`, its branch, upstream page and operation.
    pub(crate) fn ask_status(&mut self, repo: &Repo) {
        let repo = repo.clone();
        self.status.ask(&self.runner, move |stop| {
            Engine::current()
                .status(&Checked::worktree(&repo)?, stop)
                .map(Arc::unwrap_or_clone)
        });
    }

    /// Asks for a status that answers `answer`, as if the engine had read it.
    #[cfg(test)]
    pub(crate) fn ask_status_answering(&mut self, answer: StatusAnswer) {
        self.status.ask(&self.runner, move |_| answer);
    }

    /// Asks for both sides of `change` as bytes.
    pub(crate) fn ask_sides(&mut self, repo: &Repo, change: Change) {
        let repo = repo.clone();
        self.sides.ask(&self.runner, move |stop| {
            let sides = SidesOf::Change {
                relative: change.relative.clone(),
                from: change.from.clone(),
                staged: change.staged,
            };
            let read = Checked::worktree(&repo)
                .and_then(|checked| Engine::current().sides(&checked, sides, None, stop))
                .map(|sides| (sides.old, sides.new));
            (change, read)
        });
    }

    pub(crate) fn landed_status(&mut self) -> Option<StatusAnswer> {
        self.status.landed()
    }

    pub(crate) fn landed_sides(&mut self) -> Option<SidesAnswer> {
        self.sides.landed()
    }

    /// Whether a read owes an answer.
    pub(crate) fn is_pending(&self) -> bool {
        self.status.pending || self.sides.pending
    }

    /// Runs the oldest read asked on the calling thread, as its thread would.
    #[cfg(test)]
    pub(crate) fn finish_next(&self) {
        let Runner::Manual(_, queued) = &self.runner else {
            panic!("only a manual runner is driven by hand");
        };
        queued.try_recv().unwrap()();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_READ: &str = "test";

    /// A read that answers whether it was stopped by the time it ran.
    fn ask_stopped(lane: &mut Lane<bool>, runner: &Runner) {
        lane.ask(runner, |stop| stop());
    }

    #[test]
    fn a_superseded_request_is_stopped_and_its_answer_dropped() {
        let reads = ScmReads::manual();
        let mut lane = Lane::new(TEST_READ);
        let (seen, saw) = channel::unbounded();
        for _ in 0..2 {
            let seen = seen.clone();
            lane.ask(&reads.runner, move |stop| {
                seen.try_send(stop()).unwrap();
                stop()
            });
        }
        reads.finish_next();
        assert_eq!(saw.try_recv(), Ok(true));
        assert_eq!(lane.landed(), None);
        assert!(lane.pending);
        reads.finish_next();
        assert_eq!(saw.try_recv(), Ok(false));
        assert_eq!(lane.landed(), Some(false));
        assert!(!lane.pending);
    }

    #[test]
    fn the_newest_answer_landed_out_of_order_is_kept() {
        let reads = ScmReads::manual();
        let mut lane = Lane::new(TEST_READ);
        ask_stopped(&mut lane, &reads.runner);
        ask_stopped(&mut lane, &reads.runner);
        let Runner::Manual(_, queued) = &reads.runner else {
            unreachable!();
        };
        let (older, newer) = (queued.try_recv().unwrap(), queued.try_recv().unwrap());
        newer();
        older();
        assert_eq!(lane.landed(), Some(false));
        assert_eq!(lane.landed(), None);
    }

    #[test]
    fn asking_returns_while_the_read_still_runs() {
        let reads = ScmReads::threaded();
        let mut lane = Lane::new(TEST_READ);
        let (release, released) = channel::bounded::<()>(1);
        lane.ask(&reads.runner, move |_| released.recv_blocking().is_ok());
        assert_eq!(lane.landed(), None);
        assert!(lane.pending);
        release.try_send(()).unwrap();
        assert!(lane.landed_rx.recv_blocking().unwrap().answer);
    }

    #[test]
    fn a_dropped_lane_stops_its_read() {
        let reads = ScmReads::manual();
        let mut lane = Lane::new(TEST_READ);
        ask_stopped(&mut lane, &reads.runner);
        let landed = lane.landed_rx.clone();
        drop(lane);
        reads.finish_next();
        assert!(landed.try_recv().unwrap().answer);
    }
}
