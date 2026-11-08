//! A thread pool that grows up to a cap as jobs arrive. Each thread exits
//! after `IDLE_TIMEOUT` (5 s) of inactivity.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use tracing::error;

const IDLE_TIMEOUT: Duration = Duration::from_secs(5);

struct PoolInner<Job, Done> {
    job_rx: flume::Receiver<Job>,
    result_tx: flume::Sender<Done>,
    active_threads: AtomicUsize,
    max_threads: usize,
    name: &'static str,
    run: fn(Job) -> Done,
}

pub struct WorkerPool<Job, Done> {
    job_tx: flume::Sender<Job>,
    inner: Arc<PoolInner<Job, Done>>,
    result_rx: flume::Receiver<Done>,
}

impl<Job: Send + 'static, Done: Send + 'static> WorkerPool<Job, Done> {
    /// A pool that never spawns when `max_threads` is zero, so a test runs
    /// its jobs one at a time with [`Self::run_next`].
    pub fn new(name: &'static str, max_threads: usize, run: fn(Job) -> Done) -> Self {
        let (job_tx, job_rx) = flume::unbounded();
        let (result_tx, result_rx) = flume::unbounded();
        Self {
            job_tx,
            inner: Arc::new(PoolInner {
                job_rx,
                result_tx,
                active_threads: AtomicUsize::new(0),
                max_threads,
                name,
                run,
            }),
            result_rx,
        }
    }

    pub fn send(&self, job: Job) {
        let _ = self.job_tx.send(job);
        self.maybe_spawn_thread();
    }

    pub fn try_recv(&self) -> Option<Done> {
        self.result_rx.try_recv().ok()
    }

    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        self.inner.job_rx.len()
    }

    /// Runs the oldest queued job on the calling thread and hands its result
    /// back directly.
    #[cfg(test)]
    pub(crate) fn run_next(&self) -> Done {
        (self.inner.run)(self.inner.job_rx.try_recv().unwrap())
    }

    /// Runs the oldest queued job on the calling thread and leaves its result
    /// where [`Self::try_recv`] finds it, as a pool thread would.
    #[cfg(test)]
    pub(crate) fn finish_next(&self) {
        let done = self.run_next();
        self.inner.result_tx.send(done).unwrap();
    }

    fn maybe_spawn_thread(&self) {
        let current = self.inner.active_threads.load(Ordering::Acquire);
        if current >= self.inner.max_threads {
            return;
        }
        if self
            .inner
            .active_threads
            .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }

        let inner = Arc::clone(&self.inner);
        if let Err(e) = thread::Builder::new()
            .name(self.inner.name.into())
            .spawn(move || worker_loop(&inner))
        {
            self.inner.active_threads.fetch_sub(1, Ordering::AcqRel);
            error!(pool = self.inner.name, "failed to spawn worker thread: {e}");
        }
    }
}

fn worker_loop<Job, Done>(inner: &PoolInner<Job, Done>) {
    while let Ok(job) = inner.job_rx.recv_timeout(IDLE_TIMEOUT) {
        if inner.result_tx.send((inner.run)(job)).is_err() {
            break;
        }
    }
    inner.active_threads.fetch_sub(1, Ordering::AcqRel);
}

#[cfg(test)]
mod tests {
    use super::*;

    const POOL_NAME: &str = "test";

    fn echo(job: usize) -> usize {
        job
    }

    #[test]
    fn does_not_spawn_when_at_cap() {
        let pool = WorkerPool::new(POOL_NAME, 2, echo);
        pool.inner.active_threads.store(2, Ordering::SeqCst);
        pool.maybe_spawn_thread();
        assert_eq!(pool.inner.active_threads.load(Ordering::SeqCst), 2);
    }
}
