//! Runs a script against its [`Journal`] so that a crash loses nothing: every host call is
//! journaled before it is dispatched, every settlement before it is applied, and a resume
//! re-executes the script in a fresh instance, feeding journaled settlements back in delivery
//! order without dispatching them. A call past the run's budget is journaled with the rest of
//! its step, then refused without being dispatched.
//!
//! The [`SyncHost`] must answer the same way on every attempt: its replies are not journaled.

use std::collections::VecDeque;
use std::error::Error as StdError;
use std::future::Future;
use std::mem;
use std::time::Duration;

use smol::future;

use crate::journal::{
    CallState, Entry, Journal, JournalDivergence, JournalError, Settlement, Signature,
    request_digest, source_digest,
};
use crate::{
    CallId, Error, HostCall, Image, Progress, Run, State, StopHandle, SyncHost, Termination,
    Unhandled,
};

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
    /// Whether the call counts against [`StartRecord::call_budget`](crate::StartRecord::call_budget).
    pub charged: bool,
    /// Whether the call's work outlives its start, which hands back a handle for
    /// [`DurableRun::started`]. It must be replay-safe: a crash between the start and the
    /// handle's write starts it again.
    pub durable: bool,
}

/// Why a run rejects a call without dispatching it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The call was in flight at a crash and is not replay-safe: it may have done part of its
    /// work, so dispatching it again could repeat that.
    Interrupted,
    /// The call is one past the run's budget of charged calls.
    OverBudget { budget: u32 },
}

/// Where a durable run persists its journal. Each method must be durable when it returns: the
/// driver dispatches an issued call, or applies a settlement, only afterwards.
pub trait JournalSink {
    type Error: StdError + Send + Sync + 'static;

    /// Calls the script just made, all from one step, before any of them is dispatched.
    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), Self::Error>;

    /// The handle a durable call's start returned, before the call is waited on.
    fn started(&mut self, call: CallId, handle: &str) -> Result<(), Self::Error>;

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
    #[error("{name} is classified durable but not replay-safe, and a durable call's start must be")]
    UnsafeDurable { name: String },
    #[error("the run has ended")]
    Ended,
}

/// What the caller does next: dispatch these calls, wait on these started ones, and the
/// script's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub dispatch: Vec<HostCall>,
    /// Durable calls a resume found started, each with its handle: wait on them, never
    /// dispatch them again.
    pub reattach: Vec<(HostCall, String)>,
    pub state: State,
    /// Set on the step that ends the run, as [`Progress::unhandled`] is.
    pub unhandled: Option<Unhandled>,
}

/// What becomes of the calls one step made, all of them already journaled.
#[derive(Default)]
struct Admitted {
    dispatch: Vec<HostCall>,
    reattach: Vec<(HostCall, String)>,
    refuse: Vec<(CallId, Refusal)>,
}

impl Admitted {
    fn extend(&mut self, other: Self) {
        self.dispatch.extend(other.dispatch);
        self.reattach.extend(other.reattach);
        self.refuse.extend(other.refuse);
    }
}

/// One script run backed by a [`Journal`]. Drop it to abandon the run; [`DurableRun::open`] on
/// the persisted journal resumes it.
pub struct DurableRun<S: JournalSink> {
    run: Run,
    image_fingerprint: String,
    journal: Journal,
    sink: S,
    policy: Box<dyn CallPolicy>,
    /// Charged calls admitted so far, in call order.
    charged: u32,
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
            charged: 0,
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
    /// refused with [`Refusal::OverBudget`] when it is past the budget, dispatched again when it
    /// was declared replay-safe, and otherwise refused with [`Refusal::Interrupted`]. A started
    /// call comes back in [`Step::reattach`].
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

    /// Settles host call `call`, issued or started, with its JSON result (`Ok`) or an error
    /// message (`Err`) at wall-clock `at_unix_micros`, which `Date` reads from then on unless it
    /// already reads later.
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
            Some(CallState::Issued | CallState::Started { .. })
        ) {
            return Err(DurableError::UnknownCall(call));
        }
        let step = self.settle_live(call, outcome, at_unix_micros);
        self.guard(step)
    }

    /// Journals `handle`, the JSON a durable call's start returned, before the caller waits on
    /// it, so a resume waits on it again instead of starting the call over.
    pub fn started(&mut self, call: CallId, handle: String) -> Result<(), DurableError> {
        if self.ended {
            return Err(DurableError::Ended);
        }
        if !matches!(
            self.journal.get(call).map(|entry| &entry.state),
            Some(CallState::Issued)
        ) {
            return Err(DurableError::UnknownCall(call));
        }
        let written = self
            .journal
            .start_call(call, handle.clone())
            .map_err(DurableError::from)
            .and_then(|()| {
                self.sink
                    .started(call, &handle)
                    .map_err(|error| DurableError::Sink(Box::new(error)))
            });
        self.guard(written)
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
        let mut progress = self.run.start(source)?;
        let mut admitted = self.admit(mem::take(&mut progress.calls), !deliveries.is_empty())?;
        for (index, (call, settlement)) in deliveries.iter().enumerate() {
            if matches!(progress.state, State::Terminated(_)) {
                break;
            }
            self.sink.replaying(index, deliveries.len());
            self.advance_clock_to(settlement.at_unix_micros);
            let outcome = outcome(settlement);
            let mut next = match self.run.settle(*call, outcome) {
                Err(Error::UnknownCall(_)) => Err(JournalDivergence::NotStarted {
                    seq: settlement.seq,
                    call: *call,
                }
                .into()),
                other => other.map_err(DurableError::from),
            }?;
            admitted.extend(self.admit(mem::take(&mut next.calls), index + 1 < deliveries.len())?);
            progress = progress.then(next);
        }
        let next = CallId(self.run.calls_made());
        if !matches!(progress.state, State::Terminated(_))
            && let Some(entry) = self.journal.get(next)
        {
            return Err(JournalDivergence::Missing {
                call: next,
                name: entry.name.clone(),
            }
            .into());
        }
        let step = self.resolve(admitted, progress, now_unix_micros)?;
        self.observe(&step.state)?;
        Ok(step)
    }

    fn settle_live(
        &mut self,
        call: CallId,
        outcome: Result<&str, &str>,
        at_unix_micros: u64,
    ) -> Result<Step, DurableError> {
        let (admitted, progress) = self.apply(call, outcome, at_unix_micros)?;
        self.resolve(admitted, progress, at_unix_micros)
    }

    /// Settles every call `admitted` refuses, then every call each refusal lets the script make
    /// that is refused too, in a loop: a script that keeps calling past its budget runs in
    /// constant stack.
    fn resolve(
        &mut self,
        admitted: Admitted,
        progress: Progress,
        at_unix_micros: u64,
    ) -> Result<Step, DurableError> {
        let Admitted {
            dispatch,
            reattach,
            refuse,
        } = admitted;
        let mut step = Step {
            dispatch,
            reattach,
            state: progress.state,
            unhandled: progress.unhandled,
        };
        let mut refusals = VecDeque::from(refuse);
        while let Some((call, refusal)) = refusals.pop_front() {
            if matches!(step.state, State::Terminated(_)) {
                break;
            }
            let rejection = self.policy.refusal(refusal);
            let (more, progress) = self.apply(call, Err(&rejection), at_unix_micros)?;
            step.dispatch.extend(more.dispatch);
            step.reattach.extend(more.reattach);
            refusals.extend(more.refuse);
            step.state = progress.state;
            step.unhandled = step.unhandled.take().or(progress.unhandled);
        }
        Ok(step)
    }

    /// Journals and applies one settlement, admitting the calls the script makes next. The
    /// progress it returns has its calls taken into the admitted ones.
    fn apply(
        &mut self,
        call: CallId,
        outcome: Result<&str, &str>,
        at_unix_micros: u64,
    ) -> Result<(Admitted, Progress), DurableError> {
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
        let mut progress = self.run.settle(call, outcome)?;
        let admitted = self.admit(mem::take(&mut progress.calls), false)?;
        self.observe(&progress.state)?;
        Ok((admitted, progress))
    }

    /// Checks calls the journal already holds against it and journals new ones, all in one
    /// write before any is dispatched or refused. A new call while journaled deliveries remain
    /// means the run took another path than the one recorded.
    fn admit(
        &mut self,
        calls: Vec<HostCall>,
        recorded_left: bool,
    ) -> Result<Admitted, DurableError> {
        let budget = self.journal.start().call_budget;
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
                Some(entry) => {
                    let over = charge(&mut self.charged, entry.charged, budget);
                    match &entry.state {
                        CallState::Settled(_) => {}
                        CallState::Started { handle } => {
                            admitted.reattach.push((call, handle.clone()));
                        }
                        CallState::Issued => {
                            match over.or((!entry.replay_safe).then_some(Refusal::Interrupted)) {
                                Some(refusal) => admitted.refuse.push((call.id, refusal)),
                                None => admitted.dispatch.push(call),
                            }
                        }
                    }
                }
                None if recorded_left => {
                    return Err(JournalDivergence::Unjournaled {
                        call: call.id,
                        name: call.name,
                    }
                    .into());
                }
                None => {
                    let class = self.policy.classify(&call);
                    if class.durable && !class.replay_safe {
                        return Err(DurableError::UnsafeDurable { name: call.name });
                    }
                    let entry =
                        Entry::issued(call.name.clone(), request, class.replay_safe, class.charged);
                    self.journal.issue(call.id, entry.clone())?;
                    issued.push((call.id, entry));
                    match charge(&mut self.charged, class.charged, budget) {
                        Some(refusal) => admitted.refuse.push((call.id, refusal)),
                        None => admitted.dispatch.push(call),
                    }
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

/// Counts a call against `budget` when it is charged, and refuses it when that takes the count
/// past the budget.
fn charge(count: &mut u32, charged: bool, budget: Option<u32>) -> Option<Refusal> {
    if !charged {
        return None;
    }
    *count = count.saturating_add(1);
    budget
        .filter(|budget| *count > *budget)
        .map(|budget| Refusal::OverBudget { budget })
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
