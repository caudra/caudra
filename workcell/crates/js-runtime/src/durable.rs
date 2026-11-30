//! Runs a script against its [`Journal`] so that a crash loses nothing: every host call is
//! journaled before it is dispatched, every settlement before it is applied, and a resume
//! re-executes the script in a fresh instance, feeding journaled settlements back in delivery
//! order without dispatching them.
//!
//! The [`SyncHost`] must answer the same way on every attempt: its replies are not journaled.

use std::error::Error as StdError;
use std::future::Future;
use std::time::Duration;

use smol::future;

use crate::journal::{
    CallState, Entry, Journal, JournalDivergence, JournalError, Settlement, Signature,
    request_digest, source_digest,
};
use crate::{CallId, Error, HostCall, Image, Run, State, StopHandle, SyncHost, Termination};

const MICROS_PER_MILLI: u64 = 1_000;

/// What the embedder decides about the calls of a durable run.
pub trait CallPolicy: Send {
    /// How a new call is journaled.
    fn classify(&self, call: &HostCall) -> CallClass;

    /// The rejection payload the guest's decoder receives for a call the run refuses itself.
    fn refusal(&self, refusal: Refusal) -> String;
}

/// How a call is journaled when it is made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallClass {
    /// Whether a resume may dispatch the call again when it was in flight at a crash.
    pub replay_safe: bool,
}

/// Why a run rejects a call without dispatching it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The call was in flight at a crash and is not replay-safe: it may have done part of its
    /// work, so dispatching it again could repeat that.
    Interrupted,
}

/// Where a durable run persists its journal. Each method must be durable when it returns: the
/// driver dispatches an issued call, or applies a settlement, only afterwards.
pub trait JournalSink {
    type Error: StdError + Send + Sync + 'static;

    /// Calls the script just made, all from one step, before any of them is dispatched.
    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), Self::Error>;

    /// A settlement, before the run applies it.
    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), Self::Error>;

    /// How the run ended. Called once, when the script settles or the run cannot go on.
    fn finish(&mut self, ending: &Ending) -> Result<(), Self::Error>;

    /// A resume is about to feed journaled delivery `delivered` (from 0) of `total` back in, for
    /// a status line. Nothing is written.
    fn replaying(&mut self, _delivered: usize, _total: usize) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The JSON of the script's result, or `None` for `undefined`.
    Fulfilled(Option<String>),
    Rejected(String),
    Terminated(Termination),
    /// The driver ended the run: it diverged, its runtime or script changed, its deadline
    /// passed, or the journal could not be written.
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
pub enum DurableError {
    #[error(transparent)]
    Run(#[from] Error),
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error(transparent)]
    Divergence(#[from] JournalDivergence),
    #[error("could not write the journal: {0}")]
    Sink(Box<dyn StdError + Send + Sync>),
    #[error(
        "the JavaScript runtime changed since this run started (fingerprint {recorded}, now \
         {current}), so the run cannot resume"
    )]
    FingerprintChanged { recorded: String, current: String },
    #[error(
        "the script changed since this run started (source digest {recorded}, now {current}), so \
         the run cannot resume"
    )]
    SourceChanged { recorded: String, current: String },
    #[error("the run's deadline passed ({deadline_unix_ms} ms since the Unix epoch)")]
    DeadlineExpired { deadline_unix_ms: u64 },
    #[error("no host call {} is waiting for a result", .0.0)]
    UnknownCall(CallId),
    #[error("the run has ended")]
    Ended,
}

/// What the caller does next: dispatch these calls, and the script's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub dispatch: Vec<HostCall>,
    pub state: State,
}

/// Calls one step made: new ones, journaled and ready to dispatch, and journaled ones that were
/// in flight at the crash.
#[derive(Default)]
struct Admitted {
    new: Vec<HostCall>,
    in_flight: Vec<HostCall>,
}

/// One script run backed by a [`Journal`]. Drop it to abandon the run; [`DurableRun::open`] on
/// the persisted journal resumes it.
pub struct DurableRun<S: JournalSink> {
    run: Run,
    image_fingerprint: String,
    journal: Journal,
    sink: S,
    policy: Box<dyn CallPolicy>,
    drain: bool,
    /// The script's own ending, held back while calls it made are still unsettled.
    held: Option<Ending>,
    finished: bool,
    ended: bool,
}

impl<S: JournalSink> DurableRun<S> {
    /// [`DurableRun::new`] then [`DurableRun::start`], for a caller that need not stop the start.
    pub fn open(
        image: &Image,
        source: &str,
        journal: Journal,
        sync: impl SyncHost + 'static,
        sink: S,
        policy: impl CallPolicy + 'static,
        now_unix_micros: u64,
    ) -> Result<(Self, Step), DurableError> {
        let mut durable = Self::new(image, journal, sync, sink, policy)?;
        let step = durable.start(source, now_unix_micros)?;
        Ok((durable, step))
    }

    /// A run of `journal` on a fresh instance of `image`, not yet started, so its
    /// [`DurableRun::stop_handle`] can stop the start. `policy` classifies every new call and
    /// words the rejections the run makes itself.
    pub fn new(
        image: &Image,
        journal: Journal,
        sync: impl SyncHost + 'static,
        sink: S,
        policy: impl CallPolicy + 'static,
    ) -> Result<Self, DurableError> {
        let run = match image.instantiate(journal.start().options(), sync) {
            Ok(run) => run,
            Err(error) => return Err(fail(sink, error.into())),
        };
        Ok(Self {
            run,
            image_fingerprint: image.fingerprint().digest(),
            journal,
            sink,
            policy: Box::new(policy),
            drain: false,
            held: None,
            finished: false,
            ended: false,
        })
    }

    /// Records the script's ending only once every call it made has settled, so a call it never
    /// awaited still runs and is journaled, and a crash before then resumes the run.
    #[must_use]
    pub fn draining(mut self) -> Self {
        self.drain = true;
        self
    }

    /// Starts `source`, or resumes it when the journal already holds calls. A resume re-executes
    /// the script and checks each call against the journal. A call journaled without a result is
    /// dispatched again when it was declared replay-safe, and otherwise rejected with the
    /// policy's [`Refusal::Interrupted`].
    pub fn start(&mut self, source: &str, now_unix_micros: u64) -> Result<Step, DurableError> {
        let step = match refusal(
            &self.image_fingerprint,
            source,
            &self.journal,
            now_unix_micros,
        ) {
            Some(refusal) => Err(refusal),
            None => self.replay(source, now_unix_micros),
        };
        self.guard(step)
    }

    /// Settles host call `call` with its JSON result (`Ok`) or an error message (`Err`) at
    /// wall-clock `at_unix_micros`, which `Date` reads from then on unless it already reads later.
    pub fn settle(
        &mut self,
        call: CallId,
        outcome: Result<&str, &str>,
        at_unix_micros: u64,
    ) -> Result<Step, DurableError> {
        if self.ended {
            return Err(DurableError::Ended);
        }
        if !matches!(
            self.journal.get(call).map(|entry| &entry.state),
            Some(CallState::Issued)
        ) {
            return Err(DurableError::UnknownCall(call));
        }
        let step = self.settle_live(call, outcome, at_unix_micros);
        self.guard(step)
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    pub fn stop_handle(&self) -> StopHandle {
        self.run.stop_handle()
    }

    /// QuickJS interrupt polls so far, the unit of [`crate::Limits::polls`].
    pub fn polls(&self) -> u64 {
        self.run.polls()
    }

    /// Ends a run its caller stopped, such as one the user cancelled while it waited on host
    /// calls, so it is recorded rather than left for a resume: with the script's own ending when
    /// the script had settled, and as cancelled otherwise. A run that already ended keeps its
    /// ending.
    pub fn cancel(mut self) -> Result<(), DurableError> {
        if self.finished {
            return Ok(());
        }
        let ending = self
            .held
            .take()
            .unwrap_or(Ending::Terminated(Termination::Cancelled));
        self.sink
            .finish(&ending)
            .map_err(|error| DurableError::Sink(Box::new(error)))
    }

    /// Runs `work` on a blocking thread and hands the run back with what it returned. When
    /// `cancelled` completes first the guest is stopped uncatchably, and `work` returns once it has.
    pub async fn off_thread<T: Send + 'static>(
        mut self,
        cancelled: impl Future<Output = ()>,
        work: impl FnOnce(&mut Self) -> T + Send + 'static,
    ) -> (Self, T)
    where
        S: Send + 'static,
    {
        let stop = self.stop_handle();
        let task = smol::unblock(move || {
            let done = work(&mut self);
            (self, done)
        });
        future::or(task, async {
            cancelled.await;
            stop.stop();
            future::pending().await
        })
        .await
    }

    fn replay(&mut self, source: &str, now_unix_micros: u64) -> Result<Step, DurableError> {
        let mut deliveries: Vec<(CallId, Settlement)> = self
            .journal
            .deliveries()
            .map(|(call, settlement)| (call, settlement.clone()))
            .collect();
        deliveries.sort_by_key(|(_, settlement)| settlement.seq);
        let progress = self.run.start(source)?;
        let mut admitted = self.admit(progress.calls, !deliveries.is_empty())?;
        let mut state = progress.state;
        for (index, (call, settlement)) in deliveries.iter().enumerate() {
            if matches!(state, State::Terminated(_)) {
                break;
            }
            self.sink.replaying(index, deliveries.len());
            self.advance_clock_to(settlement.at_unix_micros);
            let outcome = outcome(settlement);
            let progress = match self.run.settle(*call, outcome) {
                Err(Error::UnknownCall(_)) => Err(JournalDivergence::NotStarted {
                    seq: settlement.seq,
                    call: *call,
                }
                .into()),
                other => other.map_err(DurableError::from),
            }?;
            let more = self.admit(progress.calls, index + 1 < deliveries.len())?;
            admitted.new.extend(more.new);
            admitted.in_flight.extend(more.in_flight);
            state = progress.state;
        }
        let made = admitted.new.len() + admitted.in_flight.len() + deliveries.len();
        let next = CallId(u32::try_from(made).map_err(|_| JournalError::Full)?);
        if !matches!(state, State::Terminated(_))
            && let Some(entry) = self.journal.get(next)
        {
            return Err(JournalDivergence::Missing {
                call: next,
                name: entry.name.clone(),
            }
            .into());
        }
        let mut dispatch = admitted.new;
        for call in admitted.in_flight {
            if self
                .journal
                .get(call.id)
                .is_some_and(|entry| entry.replay_safe)
            {
                dispatch.push(call);
            } else if !matches!(state, State::Terminated(_)) {
                let interrupted = self.policy.refusal(Refusal::Interrupted);
                let step = self.settle_live(call.id, Err(&interrupted), now_unix_micros)?;
                dispatch.extend(step.dispatch);
                state = step.state;
            }
        }
        self.observe(&state)?;
        Ok(Step { dispatch, state })
    }

    fn settle_live(
        &mut self,
        call: CallId,
        outcome: Result<&str, &str>,
        at_unix_micros: u64,
    ) -> Result<Step, DurableError> {
        if let Some(deadline_unix_ms) = expired(&self.journal, at_unix_micros) {
            return Err(DurableError::DeadlineExpired { deadline_unix_ms });
        }
        let (ok, result) = match outcome {
            Ok(json) => (true, json),
            Err(message) => (false, message),
        };
        let settlement = Settlement {
            seq: u32::try_from(self.journal.settled()).map_err(|_| JournalError::Full)?,
            ok,
            result: result.to_owned(),
            at_unix_micros: at_unix_micros.max(self.run.clock_unix_micros()),
        };
        self.journal.settle(call, settlement.clone())?;
        self.sink
            .settled(call, &settlement)
            .map_err(|error| DurableError::Sink(Box::new(error)))?;
        self.advance_clock_to(settlement.at_unix_micros);
        let progress = self.run.settle(call, outcome)?;
        let admitted = self.admit(progress.calls, false)?;
        self.observe(&progress.state)?;
        Ok(Step {
            dispatch: admitted.new,
            state: progress.state,
        })
    }

    /// Checks calls the journal already holds against it and journals new ones. A new call
    /// while journaled deliveries remain means the run took another path than the one recorded.
    fn admit(
        &mut self,
        calls: Vec<HostCall>,
        recorded_left: bool,
    ) -> Result<Admitted, DurableError> {
        let mut admitted = Admitted::default();
        let mut issued = Vec::new();
        for call in calls {
            let request = request_digest(&call.name, &call.args);
            match self.journal.get(call.id) {
                Some(entry) if entry.name != call.name || entry.request != request => {
                    return Err(JournalDivergence::Request {
                        call: call.id,
                        expected: Signature {
                            name: entry.name.clone(),
                            request: entry.request.clone(),
                        },
                        actual: Signature {
                            name: call.name,
                            request,
                        },
                    }
                    .into());
                }
                Some(Entry {
                    state: CallState::Issued,
                    ..
                }) => admitted.in_flight.push(call),
                Some(_) => {}
                None if recorded_left => {
                    return Err(JournalDivergence::Unjournaled {
                        call: call.id,
                        name: call.name,
                    }
                    .into());
                }
                None => {
                    let class = self.policy.classify(&call);
                    let entry = Entry::issued(call.name.clone(), request, class.replay_safe);
                    self.journal.issue(call.id, entry.clone())?;
                    issued.push((call.id, entry));
                    admitted.new.push(call);
                }
            }
        }
        if !issued.is_empty() {
            self.sink
                .issued(&issued)
                .map_err(|error| DurableError::Sink(Box::new(error)))?;
        }
        Ok(admitted)
    }

    fn observe(&mut self, state: &State) -> Result<(), DurableError> {
        let ending = match state {
            State::Pending => return Ok(()),
            State::Fulfilled(json) => Ending::Fulfilled(json.clone()),
            State::Rejected(message) => Ending::Rejected(message.clone()),
            State::Terminated(termination) => {
                self.ended = true;
                Ending::Terminated(termination.clone())
            }
        };
        if self.finished {
            return Ok(());
        }
        if self.drain && !self.ended && self.journal.len() > self.journal.settled() {
            self.held = Some(ending);
            return Ok(());
        }
        self.finished = true;
        self.held = None;
        self.sink
            .finish(&ending)
            .map_err(|error| DurableError::Sink(Box::new(error)))
    }

    /// Ends the run on an error, with the script's own ending when it had already settled.
    /// Recording it is best effort: the error that ended the run is what the caller needs, even
    /// when the sink is what failed.
    fn guard<T>(&mut self, result: Result<T, DurableError>) -> Result<T, DurableError> {
        result.inspect_err(|error| {
            self.ended = true;
            if !self.finished {
                self.finished = true;
                let ending = self
                    .held
                    .take()
                    .unwrap_or_else(|| Ending::Failed(error.to_string()));
                let _ = self.sink.finish(&ending);
            }
        })
    }

    fn advance_clock_to(&mut self, unix_micros: u64) {
        let behind = unix_micros.saturating_sub(self.run.clock_unix_micros());
        self.run.advance_clock(Duration::from_micros(behind));
    }
}

fn refusal(
    fingerprint: &str,
    source: &str,
    journal: &Journal,
    now_unix_micros: u64,
) -> Option<DurableError> {
    let start = journal.start();
    if start.fingerprint != fingerprint {
        return Some(DurableError::FingerprintChanged {
            recorded: start.fingerprint.clone(),
            current: fingerprint.to_owned(),
        });
    }
    let current = source_digest(source);
    if start.source != current {
        return Some(DurableError::SourceChanged {
            recorded: start.source.clone(),
            current,
        });
    }
    expired(journal, now_unix_micros)
        .map(|deadline_unix_ms| DurableError::DeadlineExpired { deadline_unix_ms })
}

fn expired(journal: &Journal, at_unix_micros: u64) -> Option<u64> {
    journal
        .start()
        .deadline_unix_ms
        .filter(|deadline| at_unix_micros > deadline.saturating_mul(MICROS_PER_MILLI))
}

fn outcome(settlement: &Settlement) -> Result<&str, &str> {
    if settlement.ok {
        Ok(&settlement.result)
    } else {
        Err(&settlement.result)
    }
}

/// Records why a run could not open. Best effort, as in [`DurableRun::guard`].
fn fail<S: JournalSink>(mut sink: S, error: DurableError) -> DurableError {
    let _ = sink.finish(&Ending::Failed(error.to_string()));
    error
}
