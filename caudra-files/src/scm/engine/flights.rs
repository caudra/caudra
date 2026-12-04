//! Reads that every request for the same repository shares: one runs while those asked before it
//! took its place wait for its answer, and every request made once it took its place waits for
//! the one read queued after it.

use std::collections::BTreeMap;
use std::path::PathBuf;
#[cfg(debug_assertions)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use tracing::error;

use super::ScmError;

/// How often a request waiting for a read asks its `stop`.
const STOP_POLL: Duration = Duration::from_millis(50);
const THREAD_NAME: &str = "git-flight";
/// What the requests of a read that panicked or never started are answered.
const READ_STOPPED: &str = "the read stopped unexpectedly";

/// The reads that took their place, for tests. Debug builds only.
#[cfg(debug_assertions)]
static BEGUN: AtomicUsize = AtomicUsize::new(0);

/// How many reads took their place in this process. Debug builds only.
#[cfg(debug_assertions)]
pub(super) fn begun() -> usize {
    BEGUN.load(Ordering::Relaxed)
}

/// What runs a read: until its `stop` answers true, calling `begun` once it took its place.
type Read<T> =
    Box<dyn FnOnce(&dyn Fn() -> bool, &dyn Fn()) -> Result<T, ScmError> + Send + 'static>;

/// The reads of each repository, by its canonical git directory.
pub(super) struct Flights<T> {
    queues: Mutex<BTreeMap<PathBuf, Queue<T>>>,
}

/// The read of one repository that runs, and the one queued after it.
struct Queue<T> {
    running: Arc<Flight<T>>,
    next: Option<Arc<Flight<T>>>,
}

/// The flight a request waits for: one already asked for, or one it started, after the flight
/// it runs after, if any.
enum Joined<T> {
    Waiting(Arc<Flight<T>>),
    Started {
        flight: Arc<Flight<T>>,
        after: Option<Arc<Flight<T>>>,
    },
}

struct Flight<T> {
    state: Mutex<FlightState<T>>,
    landed: Condvar,
}

struct FlightState<T> {
    /// The requests waiting for the answer.
    waiting: usize,
    /// Whether the read took its place, after which a request waits for the next one.
    begun: bool,
    answer: Option<Result<Arc<T>, ScmError>>,
}

impl<T: Send + Sync + 'static> Flights<T> {
    pub(super) const fn new() -> Self {
        Self {
            queues: Mutex::new(BTreeMap::new()),
        }
    }

    /// The answer of the read of the repository `key` that no request asked for before it took
    /// its place, `read` run for it if none is waiting to. Refused as busy when that read has not
    /// taken its place within `admission` of the request, and as cancelled once `stop` answers
    /// true.
    pub(super) fn ask(
        &'static self,
        key: PathBuf,
        admission: Duration,
        stop: &dyn Fn() -> bool,
        read: impl FnOnce(&dyn Fn() -> bool, &dyn Fn()) -> Result<T, ScmError> + Send + Clone + 'static,
    ) -> Result<Arc<T>, ScmError> {
        let admitted_by = Instant::now() + admission;
        loop {
            let flight = match self.join(&key) {
                Joined::Waiting(flight) => flight,
                Joined::Started { flight, after } => {
                    self.fly(
                        key.clone(),
                        Arc::clone(&flight),
                        after,
                        Box::new(read.clone()),
                    );
                    flight
                }
            };
            match flight.wait(stop, admitted_by) {
                Err(ScmError::Cancelled) if !stop() => continue,
                answer => return answer,
            }
        }
    }

    /// The flight a request made now waits for.
    fn join(&self, key: &PathBuf) -> Joined<T> {
        let mut queues = lock(&self.queues);
        let Some(queue) = queues.get_mut(key) else {
            let flight = Flight::joined();
            let queue = Queue {
                running: Arc::clone(&flight),
                next: None,
            };
            queues.insert(key.clone(), queue);
            return Joined::Started {
                flight,
                after: None,
            };
        };
        if queue.running.join_unbegun() {
            return Joined::Waiting(Arc::clone(&queue.running));
        }
        if let Some(next) = &queue.next {
            next.join();
            return Joined::Waiting(Arc::clone(next));
        }
        let flight = Flight::joined();
        queue.next = Some(Arc::clone(&flight));
        Joined::Started {
            flight,
            after: Some(Arc::clone(&queue.running)),
        }
    }

    /// Runs `read` for `flight` on a thread of its own once `after` landed, then lands it and
    /// has the read queued after it run in its place, whether `read` answered or panicked.
    fn fly(
        &'static self,
        key: PathBuf,
        flight: Arc<Flight<T>>,
        after: Option<Arc<Flight<T>>>,
        read: Read<T>,
    ) {
        let mut landing = Landing {
            flights: self,
            key,
            flight,
            answer: None,
        };
        let spawned = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || {
                if let Some(after) = after {
                    after.wait_landed();
                }
                let flown = &landing.flight;
                let abandoned = || flown.abandoned();
                let begun = || flown.begin();
                landing
                    .answer
                    .replace(read(&abandoned, &begun).map(Arc::new));
            });
        if let Err(error) = spawned {
            error!(%error, "failed to start a git read");
        }
    }

    fn land(&self, key: &PathBuf, flight: &Arc<Flight<T>>, answer: Result<Arc<T>, ScmError>) {
        {
            let mut queues = lock(&self.queues);
            if let Some(queue) = queues.get_mut(key) {
                if Arc::ptr_eq(&queue.running, flight) {
                    match queue.next.take() {
                        Some(next) => queue.running = next,
                        None => {
                            queues.remove(key);
                        }
                    }
                } else if queue
                    .next
                    .as_ref()
                    .is_some_and(|next| Arc::ptr_eq(next, flight))
                {
                    queue.next = None;
                }
            }
        }
        lock(&flight.state).answer = Some(answer);
        flight.landed.notify_all();
    }

    /// How many requests wait for a read of the repository `key`. Debug builds only.
    #[cfg(debug_assertions)]
    pub(super) fn waiting(&self, key: &PathBuf) -> usize {
        let queues = lock(&self.queues);
        queues.get(key).map_or(0, |queue| {
            [Some(&queue.running), queue.next.as_ref()]
                .into_iter()
                .flatten()
                .map(|flight| lock(&flight.state).waiting)
                .sum()
        })
    }
}

/// Lands a flight when it drops: with the answer its read gave, else with an error, so a read
/// that panics or whose thread never started still answers its requests and lets the read
/// queued after it run.
struct Landing<T: Send + Sync + 'static> {
    flights: &'static Flights<T>,
    key: PathBuf,
    flight: Arc<Flight<T>>,
    answer: Option<Result<Arc<T>, ScmError>>,
}

impl<T: Send + Sync + 'static> Drop for Landing<T> {
    fn drop(&mut self) {
        let answer = self
            .answer
            .take()
            .unwrap_or_else(|| Err(ScmError::Read(READ_STOPPED.to_owned())));
        self.flights.land(&self.key, &self.flight, answer);
    }
}

impl<T> Flight<T> {
    /// A flight one request waits for.
    fn joined() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FlightState {
                waiting: 1,
                begun: false,
                answer: None,
            }),
            landed: Condvar::new(),
        })
    }

    fn join(&self) {
        lock(&self.state).waiting += 1;
    }

    /// Waits for the flight unless its read already took its place. Answers whether it waits.
    fn join_unbegun(&self) -> bool {
        let mut state = lock(&self.state);
        if state.begun {
            return false;
        }
        state.waiting += 1;
        true
    }

    fn begin(&self) {
        lock(&self.state).begun = true;
        #[cfg(debug_assertions)]
        BEGUN.fetch_add(1, Ordering::Relaxed);
    }

    /// Whether every request for the flight ended.
    fn abandoned(&self) -> bool {
        lock(&self.state).waiting == 0
    }

    /// The flight's answer once it lands, busy once its read has not taken its place by
    /// `admitted_by`, or cancelled once `stop` answers true first.
    fn wait(&self, stop: &dyn Fn() -> bool, admitted_by: Instant) -> Result<Arc<T>, ScmError> {
        let mut state = lock(&self.state);
        loop {
            if let Some(answer) = state.answer.clone() {
                state.waiting -= 1;
                return answer;
            }
            let now = Instant::now();
            if !state.begun && now >= admitted_by {
                state.waiting -= 1;
                return Err(ScmError::Busy);
            }
            if stop() {
                state.waiting -= 1;
                return Err(ScmError::Cancelled);
            }
            let poll = match state.begun {
                true => STOP_POLL,
                false => STOP_POLL.min(admitted_by - now),
            };
            state = self
                .landed
                .wait_timeout(state, poll)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn wait_landed(&self) {
        let mut state = lock(&self.state);
        while state.answer.is_none() {
            state = self
                .landed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    const FOLLOWING: usize = 5;
    const SHARED: &str = "shared";
    const LEFT: &str = "left";
    const PANICKING: &str = "panicking";
    const QUEUED: &str = "queued";
    /// Long enough that no request here is refused for waiting.
    const UNBOUNDED: Duration = Duration::from_secs(3600);
    const ADMISSION: Duration = Duration::from_millis(1);
    const INJECTED_PANIC: &str = "a read that panics";

    static FLIGHTS: Flights<usize> = Flights::new();

    fn never() -> bool {
        false
    }

    #[test]
    fn requests_made_while_a_read_runs_share_the_one_read_after_it() {
        let key = PathBuf::from(SHARED);
        let reads = Arc::new(AtomicUsize::new(0));
        let (started, has_started) = flume::bounded(1);
        let (release, released) = flume::bounded(1);
        let read = move |_: &dyn Fn() -> bool, begun: &dyn Fn()| {
            begun();
            let read = reads.fetch_add(1, Ordering::Relaxed) + 1;
            if read == 1 {
                started.send(()).unwrap();
                released.recv().unwrap();
            }
            Ok(read)
        };
        thread::scope(|scope| {
            let first = scope.spawn(|| FLIGHTS.ask(key.clone(), UNBOUNDED, &never, read.clone()));
            has_started.recv().unwrap();
            let following: Vec<_> = (0..FOLLOWING)
                .map(|_| scope.spawn(|| FLIGHTS.ask(key.clone(), UNBOUNDED, &never, read.clone())))
                .collect();
            while FLIGHTS.waiting(&key) < FOLLOWING + 1 {
                thread::yield_now();
            }
            release.send(()).unwrap();
            assert_eq!(*first.join().unwrap().unwrap(), 1);
            for answer in following {
                assert_eq!(*answer.join().unwrap().unwrap(), 2);
            }
        });
        assert_eq!(FLIGHTS.waiting(&key), 0);
    }

    #[test]
    fn a_read_that_panics_answers_its_requests_and_the_next_read_runs() {
        let key = PathBuf::from(PANICKING);
        let (started, has_started) = flume::bounded(1);
        let (release, released) = flume::bounded(1);
        let panicking = move |_: &dyn Fn() -> bool, begun: &dyn Fn()| {
            begun();
            started.send(()).unwrap();
            released.recv().unwrap();
            panic!("{INJECTED_PANIC}")
        };
        let following = |_: &dyn Fn() -> bool, begun: &dyn Fn()| {
            begun();
            Ok(FOLLOWING)
        };
        thread::scope(|scope| {
            let first = scope.spawn(|| FLIGHTS.ask(key.clone(), UNBOUNDED, &never, panicking));
            has_started.recv().unwrap();
            let next = scope.spawn(|| FLIGHTS.ask(key.clone(), UNBOUNDED, &never, following));
            while FLIGHTS.waiting(&key) < 2 {
                thread::yield_now();
            }
            release.send(()).unwrap();
            assert!(matches!(first.join().unwrap(), Err(ScmError::Read(_))));
            assert_eq!(*next.join().unwrap().unwrap(), FOLLOWING);
        });
        assert_eq!(FLIGHTS.waiting(&key), 0);
    }

    #[test]
    fn a_request_whose_read_has_not_begun_in_time_is_refused_as_busy() {
        let key = PathBuf::from(QUEUED);
        let (started, has_started) = flume::bounded(1);
        let (release, released) = flume::bounded(1);
        let (ran, next_ran) = flume::unbounded();
        let running = move |_: &dyn Fn() -> bool, begun: &dyn Fn()| {
            begun();
            started.send(()).unwrap();
            released.recv().unwrap();
            Ok(FOLLOWING)
        };
        let queued = move |stop: &dyn Fn() -> bool, begun: &dyn Fn()| {
            ran.send(stop()).unwrap();
            begun();
            Ok(FOLLOWING)
        };
        thread::scope(|scope| {
            let first = scope.spawn(|| FLIGHTS.ask(key.clone(), UNBOUNDED, &never, running));
            has_started.recv().unwrap();
            let refused = FLIGHTS.ask(key.clone(), ADMISSION, &never, queued);
            assert!(matches!(refused, Err(ScmError::Busy)));
            release.send(()).unwrap();
            assert_eq!(*first.join().unwrap().unwrap(), FOLLOWING);
        });
        assert_eq!(next_ran.recv(), Ok(true));
        assert_eq!(FLIGHTS.waiting(&key), 0);
    }

    #[test]
    fn a_request_whose_read_has_begun_waits_past_its_admission() {
        let flight = Flight::<usize>::joined();
        flight.begin();

        let answer = flight.wait(&|| true, Instant::now());

        assert!(matches!(answer, Err(ScmError::Cancelled)));
    }

    #[test]
    fn a_read_every_request_left_is_stopped() {
        let left = AtomicBool::new(false);
        let (started, has_started) = flume::bounded(1);
        let (stopped, was_stopped) = flume::bounded(1);
        let read = move |stop: &dyn Fn() -> bool, begun: &dyn Fn()| {
            begun();
            started.send(()).unwrap();
            while !stop() {
                thread::yield_now();
            }
            stopped.send(()).unwrap();
            Err(ScmError::Cancelled)
        };
        thread::scope(|scope| {
            let request = scope.spawn(|| {
                FLIGHTS.ask(
                    PathBuf::from(LEFT),
                    UNBOUNDED,
                    &|| left.load(Ordering::Relaxed),
                    read,
                )
            });
            has_started.recv().unwrap();
            left.store(true, Ordering::Relaxed);
            assert!(matches!(request.join().unwrap(), Err(ScmError::Cancelled)));
        });
        was_stopped.recv().unwrap();
    }
}
